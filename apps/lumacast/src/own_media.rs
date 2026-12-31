//! LumaCast's own playback, on Linux and Windows: no GStreamer, no Media Foundation.
//!
//! RTP/MPEG-TS arrives on UDP, `lumacast_receiver::reorder` puts the packets in order (the
//! latency setting), and `lumacast_receiver::ts` splits them into H.264 and sound. Cisco's
//! OpenH264 decodes the video (see `openh264`); frames are converted to RGBA for the Slint UI.
//! Sound is LPCM (uncompressed) or AAC-LC (decoded in Rust, see `lumacast_receiver::aac`),
//! played through PulseAudio/PipeWire on Linux and WASAPI on Windows.
//!
//! Windows and Linux use the same code: LumaCast receives and decodes everything itself.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lumacast_receiver::reorder::Reorder;
use lumacast_receiver::ts::{lpcm_samples, Demuxer, StreamKind};
use lumacast_receiver::{Config, MediaBackend, MediaSession};
use tracing::{error, info, warn};
use wfd_core::MediaParams;

use crate::app::FrameSink;
use crate::openh264::VideoDecoder;

/// Wi-Fi Display LPCM as LumaCast asks for it: 48 kHz, 2 channels, 16-bit.
const LPCM_RATE: u32 = 48_000;
const LPCM_CHANNELS: u16 = 2;

pub struct OwnMedia {
    on_frame: FrameSink,
}

impl OwnMedia {
    pub fn new(on_frame: FrameSink) -> Self {
        Self { on_frame }
    }
}

struct Playing {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    video: Option<Arc<VideoQueue>>,
    failed: Arc<Mutex<Option<String>>>,
}

impl MediaSession for Playing {
    fn needs_key_frame(&self) -> bool {
        self.video.as_ref().is_some_and(|v| v.ask_for_key_frame(Instant::now()))
    }

    fn failed(&self) -> Option<String> {
        self.failed.lock().unwrap().clone()
    }
}

/// H.264 frames on their way from the network thread to the video thread. The network thread
/// never waits for the decoder, so on a slow PC the sound goes on and no packets are lost.
#[derive(Default)]
struct VideoQueue {
    inner: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    ended: bool,
    /// Frames are left out until the next key frame.
    skipping: bool,
    /// The picture has errors that only a key frame repairs, and how often we asked for one.
    damaged: bool,
    asked: u8,
    last_asked: Option<Instant>,
}

/// About a second of video: further behind than this, catching up means skipping.
const MAX_WAITING: usize = 60;
const MAX_WAITING_BYTES: usize = 16 * 1024 * 1024;
/// Key frames are large, so on bad Wi-Fi asking too often makes things worse.
const ASK_EVERY: Duration = Duration::from_secs(2);
const MAX_ASKED: u8 = 5;

/// Whether an H.264 frame starts afresh (contains an IDR picture).
fn is_key_frame(h264: &[u8]) -> bool {
    h264.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 5)
}

impl VideoQueue {
    fn push(&self, frame: Vec<u8>) {
        let mut q = self.inner.lock().unwrap();
        if q.frames.len() >= MAX_WAITING || q.bytes >= MAX_WAITING_BYTES {
            info!(frames = q.frames.len(), "the decoder is behind: skipping to the next key frame");
            q.frames.clear();
            q.bytes = 0;
            q.skipping = true;
            q.damage();
        }
        if q.skipping {
            if !is_key_frame(&frame) {
                return;
            }
            q.skipping = false;
        }
        q.bytes += frame.len();
        q.frames.push_back(frame);
        drop(q);
        self.changed.notify_one();
    }

    /// The next frame; None after `wait` without one. `ended` tells whether to stop.
    fn next(&self, wait: Option<Duration>) -> (Option<Vec<u8>>, bool) {
        let mut q = self.inner.lock().unwrap();
        while q.frames.is_empty() && !q.ended {
            match wait {
                None => q = self.changed.wait(q).unwrap(),
                Some(wait) => {
                    q = self.changed.wait_timeout(q, wait).unwrap().0;
                    break;
                }
            }
        }
        if q.ended {
            return (None, true);
        }
        let frame = q.frames.pop_front();
        q.bytes -= frame.as_ref().map_or(0, Vec::len);
        (frame, false)
    }

    fn end(&self) {
        self.inner.lock().unwrap().ended = true;
        self.changed.notify_all();
    }

    fn set_damaged(&self) {
        self.inner.lock().unwrap().damage();
    }

    fn repaired(&self) {
        let mut q = self.inner.lock().unwrap();
        q.damaged = false;
        q.asked = 0;
    }

    fn ask_for_key_frame(&self, now: Instant) -> bool {
        let mut q = self.inner.lock().unwrap();
        if !q.damaged || q.last_asked.is_some_and(|t| now.duration_since(t) < ASK_EVERY) {
            return false;
        }
        q.last_asked = Some(now);
        q.asked += 1;
        if q.asked >= MAX_ASKED {
            // This source doesn't answer; the next damage asks again.
            q.damaged = false;
            q.asked = 0;
        }
        true
    }
}

impl Waiting {
    fn damage(&mut self) {
        self.damaged = true;
    }
}

/// Decodes and shows video until the queue ends.
fn show_video(mut decoder: VideoDecoder, queue: &VideoQueue, on_frame: &FrameSink) {
    // A decoded picture the window had no time for yet. It is shown as soon as there is, so
    // what stands on the screen is always the newest.
    let mut unseen = false;
    loop {
        let (frame, ended) = queue.next(unseen.then_some(Duration::from_millis(5)));
        if ended {
            return;
        }
        if let Some(frame) = frame {
            let decoded = decoder.decode(&frame);
            unseen = decoded.picture;
            if decoded.damaged {
                queue.set_damaged();
            } else if decoded.picture && is_key_frame(&frame) {
                queue.repaired();
            }
        }
        if unseen && crate::app::window_wants_picture() {
            unseen = false;
            if let Some(picture) = decoder.picture() {
                on_frame(picture);
            }
        }
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // The cast's pictures and decoder are freed now; give that memory back to the system
        // instead of keeping it for a cast that may never come.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: malloc_trim only returns already free memory to the system.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

impl MediaBackend for OwnMedia {
    fn plays_aac(&self) -> bool {
        true
    }

    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>> {
        let socket = bind_rtp(params.rtp_port)?;
        let video = params.video.map(|v| (u32::from(v.width), u32::from(v.height)));
        let audio = cfg.audio.enabled && params.audio.is_some();
        let wait = Duration::from_millis(u64::from(cfg.video.latency_ms));
        // Fail now (with a clear message) rather than in the media thread.
        let decoder = match video {
            Some((w, h)) => Some(VideoDecoder::new(w, h)?),
            None => None,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let failed: Arc<Mutex<Option<String>>> = Arc::default();
        let queue = decoder.is_some().then(Arc::<VideoQueue>::default);
        // Made first: if a thread can't start, dropping this ends the other.
        let mut playing = Playing { stop: stop.clone(), thread: None, video: queue.clone(), failed: failed.clone() };
        let video_thread = match (decoder, queue.clone()) {
            (Some(decoder), Some(queue)) => {
                let on_frame = self.on_frame.clone();
                Some(std::thread::Builder::new().name("lumacast-video".into()).spawn(move || show_video(decoder, &queue, &on_frame))?)
            }
            _ => None,
        };
        playing.thread = Some(std::thread::Builder::new().name("lumacast-media".into()).spawn(move || {
            #[cfg(windows)]
            // SAFETY: COM for this thread (WASAPI), balanced below.
            let com = unsafe {
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
            };
            if let Err(e) = play(socket, queue.as_deref(), audio, wait, &stop) {
                error!(error = format!("{e:#}"), "playback stopped");
                *failed.lock().unwrap() = Some(format!("{e:#}"));
            }
            #[cfg(windows)]
            if com.is_ok() {
                // SAFETY: balanced with the call above.
                unsafe { windows::Win32::System::Com::CoUninitialize() };
            }
            if let Some(queue) = queue {
                queue.end();
            }
            if let Some(video) = video_thread {
                let _ = video.join();
            }
        })?);
        info!(?video, audio, latency_ms = wait.as_millis() as u64, "playback started");
        Ok(Box::new(playing))
    }
}

/// A larger receive buffer so bursts of 1080p packets aren't dropped.
const RECEIVE_BUFFER: i32 = 4 * 1024 * 1024;

#[cfg(windows)]
fn enlarge_receive_buffer(socket: &UdpSocket) -> bool {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF};
    let size = RECEIVE_BUFFER.to_ne_bytes();
    // SAFETY: valid socket and a correctly sized option value.
    unsafe { setsockopt(SOCKET(socket.as_raw_socket() as usize), SOL_SOCKET, SO_RCVBUF, Some(&size)) == 0 }
}

#[cfg(not(windows))]
fn enlarge_receive_buffer(socket: &UdpSocket) -> bool {
    use std::os::fd::AsRawFd;
    let size: libc::c_int = RECEIVE_BUFFER;
    // SAFETY: valid socket and a correctly sized option value.
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&size as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) == 0
    }
}

fn bind_rtp(port: u16) -> Result<UdpSocket> {
    let socket = UdpSocket::bind(("0.0.0.0", port)).with_context(|| format!("UDP port {port}"))?;
    socket.set_read_timeout(Some(Duration::from_millis(10)))?;
    if !enlarge_receive_buffer(&socket) {
        warn!("couldn't enlarge the UDP receive buffer");
    }
    Ok(socket)
}

fn play(socket: UdpSocket, video: Option<&VideoQueue>, audio: bool, wait: Duration, stopping: &AtomicBool) -> Result<()> {
    let mut sound = audio.then(|| Sound::new(wait));
    let mut reorder = Reorder::new(wait);
    let mut demux = Demuxer::new();
    let mut packet = vec![0u8; 65_536];
    let mut play = |rtp: &[u8]| {
        for frame in demux.push_rtp(rtp) {
            match (frame.kind, video, &mut sound) {
                (StreamKind::H264, Some(video), _) => video.push(frame.data),
                (StreamKind::Lpcm | StreamKind::Aac, _, Some(sound)) => sound.play(frame.kind, &frame.data),
                _ => {}
            }
        }
    };
    while !stopping.load(Ordering::Relaxed) {
        match socket.recv(&mut packet) {
            Ok(n) => reorder.push(&packet[..n], Instant::now(), &mut play),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => reorder.poll(Instant::now(), &mut play),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
        if reorder.take_lost() {
            if let Some(video) = video {
                video.set_damaged();
            }
        }
    }
    Ok(())
}

/// The sound of a cast. A lost output (headphones unplugged, sound server restarted) is opened
/// again a few seconds later.
struct Sound {
    wait: Duration,
    aac: lumacast_receiver::aac::AacLc,
    out: Option<AudioOut>,
    retry_at: Option<Instant>,
    /// Said once per cast, not for every frame.
    warned: bool,
}

const SOUND_RETRY: Duration = Duration::from_secs(3);

impl Sound {
    fn new(wait: Duration) -> Self {
        Self { wait, aac: lumacast_receiver::aac::AacLc::new(), out: None, retry_at: None, warned: false }
    }

    fn play(&mut self, kind: StreamKind, data: &[u8]) {
        if self.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let (rate, channels, samples) = if kind == StreamKind::Aac {
            match self.aac.decode(data) {
                Ok(decoded) => decoded,
                Err(e) => {
                    if !std::mem::replace(&mut self.warned, true) {
                        warn!(error = format!("{e:#}"), "AAC sound skipped");
                    }
                    return;
                }
            }
        } else {
            (LPCM_RATE, LPCM_CHANNELS, lpcm_samples(data))
        };
        if samples.is_empty() {
            return;
        }
        if self.out.as_ref().is_some_and(|s| s.format != (rate, channels)) {
            self.out = None;
        }
        let played = match &mut self.out {
            Some(out) => out.play(&samples),
            None => AudioOut::new(rate, channels, self.wait).and_then(|mut out| {
                out.play(&samples)?;
                self.out = Some(out);
                Ok(())
            }),
        };
        match played {
            Ok(()) => self.retry_at = None,
            Err(e) => {
                if self.retry_at.is_none() {
                    warn!(error = format!("{e:#}"), "no sound; trying again");
                }
                self.out = None;
                self.retry_at = Some(Instant::now() + SOUND_RETRY);
            }
        }
    }
}

// ---------------------------------------------------------------- sound: Windows (WASAPI)

#[cfg(windows)]
struct AudioOut {
    client: windows::Win32::Media::Audio::IAudioClient,
    render: windows::Win32::Media::Audio::IAudioRenderClient,
    buffer_frames: u32,
    format: (u32, u16),
}

#[cfg(windows)]
impl Drop for AudioOut {
    fn drop(&mut self) {
        // SAFETY: valid client.
        let _ = unsafe { self.client.Stop() };
    }
}

#[cfg(windows)]
impl AudioOut {
    fn new(rate: u32, channels: u16, _wait: Duration) -> Result<Self> {
        use windows::Win32::Media::Audio::{
            eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
            AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            WAVEFORMATEX,
        };
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
        const WAVE_FORMAT_PCM: u16 = 1;
        // SAFETY: opening and configuring the default audio output.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).context("no audio output")?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let block_align = channels * 2;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM,
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * u32::from(block_align),
                nBlockAlign: block_align,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // 100 ms of buffer (in 100 ns units); Windows converts to the device's format.
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000,
                0,
                &format,
                None,
            )?;
            let buffer_frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            info!(rate, channels, "audio output ready");
            Ok(Self { client, render, buffer_frames, format: (rate, channels) })
        }
    }

    /// Writes interleaved 16-bit samples. When the device buffer is full (the source runs
    /// ahead), the rest is dropped instead of letting the delay grow.
    fn play(&mut self, samples: &[i16]) -> Result<()> {
        let channels = usize::from(self.format.1);
        let frames_in = samples.len() / channels;
        // SAFETY: the render buffer is released with the number of frames written.
        unsafe {
            let padding = self.client.GetCurrentPadding().context("the sound output is gone")?;
            let frames = frames_in.min(self.buffer_frames.saturating_sub(padding) as usize);
            if frames > 0 {
                let dst = self.render.GetBuffer(frames as u32)?;
                std::ptr::copy_nonoverlapping(samples.as_ptr() as *const u8, dst, frames * channels * 2);
                self.render.ReleaseBuffer(frames as u32, 0)?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- sound: Linux (PulseAudio / PipeWire)

/// `libpulse-simple`, loaded at run time (PipeWire provides the same interface), so LumaCast
/// still starts on a PC without it, just without sound.
#[cfg(not(windows))]
struct AudioOut {
    format: (u32, u16),
    /// Sound goes to a writer thread: PulseAudio's write blocks, video must not wait for it.
    queue: Option<std::sync::mpsc::SyncSender<Vec<i16>>>,
    failed: Arc<AtomicBool>,
    /// Tells the writer thread to stop at its next frame.
    stopping: Arc<AtomicBool>,
    /// The PulseAudio stream, or 0 once the writer thread has freed it.
    stream: Arc<std::sync::Mutex<usize>>,
}

/// Ends the writer thread even when the sound output doesn't play: a write to a device that
/// stays suspended waits forever, and each cast would leave a thread and a stream behind.
#[cfg(not(windows))]
impl Drop for AudioOut {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.queue = None;
        // Emptying the stream releases a write that waits for room. It is done on a short-lived
        // thread, so a sound server that doesn't answer can't hold up the end of a cast.
        let stream = self.stream.clone();
        let _ = std::thread::Builder::new().name("lumacast-sound-end".into()).spawn(move || {
            let stream = stream.lock().unwrap();
            if *stream != 0 {
                if let Some(api) = pulse::api() {
                    let mut code = 0;
                    // SAFETY: the stream is valid while the lock is held (the writer frees it
                    // only after clearing it under the same lock).
                    unsafe { (api.flush)(*stream as *mut std::ffi::c_void, &mut code) };
                }
            }
        });
    }
}

#[cfg(not(windows))]
mod pulse {
    use std::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    pub struct SampleSpec {
        pub format: c_int, // PA_SAMPLE_S16LE = 3
        pub rate: u32,
        pub channels: u8,
    }

    #[repr(C)]
    pub struct BufferAttr {
        pub maxlength: u32,
        pub tlength: u32,
        pub prebuf: u32,
        pub minreq: u32,
        pub fragsize: u32,
    }

    pub type New = unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const SampleSpec,
        *const c_void,
        *const BufferAttr,
        *mut c_int,
    ) -> *mut c_void;
    pub type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
    pub type Free = unsafe extern "C" fn(*mut c_void);
    pub type Flush = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
    pub type Strerror = unsafe extern "C" fn(c_int) -> *const c_char;

    pub struct Api {
        pub new: New,
        pub write: Write,
        pub free: Free,
        pub flush: Flush,
        pub strerror: Strerror,
    }

    /// Loaded once for the whole run; every cast after the first reuses it.
    pub fn api() -> Option<&'static Api> {
        static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
        API.get_or_init(load).as_ref()
    }

    fn load() -> Option<Api> {
        // SAFETY: dlopen/dlsym with NUL-terminated names; the signatures are pulse/simple.h's.
        unsafe {
            let lib = libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| Some(libc::dlsym(lib, name.as_ptr())).filter(|p| !p.is_null());
            Some(Api {
                new: std::mem::transmute::<*mut c_void, New>(sym(c"pa_simple_new")?),
                write: std::mem::transmute::<*mut c_void, Write>(sym(c"pa_simple_write")?),
                free: std::mem::transmute::<*mut c_void, Free>(sym(c"pa_simple_free")?),
                flush: std::mem::transmute::<*mut c_void, Flush>(sym(c"pa_simple_flush")?),
                strerror: std::mem::transmute::<*mut c_void, Strerror>(sym(c"pa_strerror")?),
            })
        }
    }

    pub fn error(api: &Api, code: c_int) -> String {
        // SAFETY: pa_strerror returns a static string.
        unsafe { std::ffi::CStr::from_ptr((api.strerror)(code)) }.to_string_lossy().into_owned()
    }
}

#[cfg(not(windows))]
impl AudioOut {
    /// Returns at once. The sound thread connects to PulseAudio itself: a sound server that
    /// doesn't answer then holds up only the sound, never the picture or closing LumaCast.
    fn new(rate: u32, channels: u16, wait: Duration) -> Result<Self> {
        let api = pulse::api().ok_or_else(|| anyhow::anyhow!("no PulseAudio or PipeWire (libpulse-simple.so.0)"))?;
        // A few frames of slack; when the sound card is slower than the source, frames are
        // dropped instead of letting the delay grow.
        let (queue, frames) = std::sync::mpsc::sync_channel::<Vec<i16>>(6);
        let failed = Arc::new(AtomicBool::new(false));
        let failing = failed.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let stream = Arc::new(std::sync::Mutex::new(0usize));
        let owned = stream.clone();
        std::thread::Builder::new().name("lumacast-sound".into()).spawn(move || {
            let spec = pulse::SampleSpec { format: 3, rate, channels: channels as u8 };
            // Keep about as much sound buffered as the latency setting, at least 40 ms.
            let bytes_per_ms = rate * u32::from(channels) * 2 / 1000;
            let target = bytes_per_ms * (wait.as_millis() as u32).max(40);
            let attr = pulse::BufferAttr { maxlength: u32::MAX, tlength: target, prebuf: u32::MAX, minreq: u32::MAX, fragsize: u32::MAX };
            let mut code = 0;
            // SAFETY: all pointers are valid for the call; NULL server/device = the defaults.
            let raw = unsafe {
                (api.new)(
                    std::ptr::null(),
                    c"LumaCast".as_ptr(),
                    1, // PA_STREAM_PLAYBACK
                    std::ptr::null(),
                    c"Miracast sound".as_ptr(),
                    &spec,
                    std::ptr::null(),
                    &attr,
                    &mut code,
                )
            };
            if raw.is_null() {
                warn!(error = pulse::error(api, code), "no sound");
                failing.store(true, Ordering::Relaxed);
                return;
            }
            info!(rate, channels, "audio output ready (PulseAudio)");
            *owned.lock().unwrap() = raw as usize;
            for samples in frames {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let mut code = 0;
                // SAFETY: valid stream (freed only below); the buffer outlives the call.
                let rc = unsafe { (api.write)(raw, samples.as_ptr().cast(), samples.len() * 2, &mut code) };
                if rc < 0 {
                    warn!(error = pulse::error(api, code), "sound stopped");
                    failing.store(true, Ordering::Relaxed);
                    break;
                }
            }
            let mut stream = owned.lock().unwrap();
            *stream = 0;
            // SAFETY: freed once, after the last write; `AudioOut::drop` only uses it under the
            // lock while it is still set.
            unsafe { (api.free)(raw) };
        })?;
        Ok(Self { format: (rate, channels), queue: Some(queue), failed, stopping, stream })
    }

    fn play(&mut self, samples: &[i16]) -> Result<()> {
        if self.failed.load(Ordering::Relaxed) {
            anyhow::bail!("the sound output closed");
        }
        // Full: the sound card is behind. Drop this frame to keep the delay short.
        if let Some(queue) = &self.queue {
            let _ = queue.try_send(samples.to_vec());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 6] = [0, 0, 0, 1, 0x65, 1];
    const DELTA: [u8; 6] = [0, 0, 0, 1, 0x41, 1];

    #[test]
    fn a_slow_decoder_skips_to_the_next_key_frame() {
        let q = VideoQueue::default();
        let now = Instant::now();
        q.push(KEY.to_vec());
        assert!(!q.ask_for_key_frame(now));
        for _ in 0..MAX_WAITING {
            q.push(DELTA.to_vec());
        }
        assert!(q.next(Some(Duration::ZERO)).0.is_none(), "the backlog is gone, and deltas are no use");
        assert!(q.ask_for_key_frame(now));
        assert!(!q.ask_for_key_frame(now + Duration::from_millis(500)), "not too often");
        assert!(q.ask_for_key_frame(now + ASK_EVERY));
        q.push(KEY.to_vec());
        q.push(DELTA.to_vec());
        assert_eq!(q.next(None).0.unwrap(), KEY);
        assert_eq!(q.next(None).0.unwrap(), DELTA);
        q.repaired();
        assert!(!q.ask_for_key_frame(now + ASK_EVERY * 2));
        q.end();
        assert!(q.next(None).1);
    }

    #[test]
    fn a_source_that_never_answers_is_left_alone() {
        let q = VideoQueue::default();
        q.set_damaged();
        let now = Instant::now();
        assert_eq!((0..20).filter(|i| q.ask_for_key_frame(now + ASK_EVERY * *i)).count(), usize::from(MAX_ASKED));
    }

    #[test]
    fn lpcm_frames_are_whole() {
        assert_eq!(lumacast_receiver::ts::lpcm_samples(&[0xA0, 6, 0, 0x11, 0, 1, 0, 2]).len() % 2, 0);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod playback_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Plays a real MPEG-TS file (H.264 + sound) sent as RTP to the receiver, a little out of order.
    /// Needs Cisco's libopenh264.so.7 on the library path:
    /// LUMACAST_TS=stream.ts LD_LIBRARY_PATH=<folder> cargo test -p lumacast -- --ignored plays_rtp
    #[test]
    #[ignore]
    fn plays_rtp_stream() {
        let ts = std::fs::read(std::env::var("LUMACAST_TS").expect("LUMACAST_TS")).unwrap();
        let frames = Arc::new(AtomicUsize::new(0));
        let counted = frames.clone();
        let size = Arc::new(std::sync::Mutex::new((0, 0)));
        let seen = size.clone();
        let media = OwnMedia::new(Arc::new(move |f| {
            *seen.lock().unwrap() = (f.width(), f.height());
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        let mut cfg = Config::default();
        cfg.video.latency_ms = 40;
        let params = MediaParams {
            rtp_port: 19_990,
            video: Some(wfd_core::VideoMode { width: 1280, height: 720, fps: 30, interlaced: false }),
            audio: Some(wfd_core::AudioCodec::Aac),
        };
        let session = media.start(&cfg, &params).unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut packets: Vec<Vec<u8>> = ts
            .chunks(188 * 7)
            .enumerate()
            .map(|(i, chunk)| {
                let mut p = vec![0x80, 33];
                p.extend_from_slice(&(i as u16).to_be_bytes());
                p.extend_from_slice(&[0; 8]);
                p.extend_from_slice(chunk);
                p
            })
            .collect();
        // Swap neighbours now and then, as Wi-Fi sometimes does.
        for i in (5..packets.len() - 1).step_by(37) {
            packets.swap(i, i + 1);
        }
        for (i, p) in packets.iter().enumerate() {
            tx.send_to(p, "127.0.0.1:19990").unwrap();
            if i % 20 == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
        drop(session);
        let n = frames.load(Ordering::Relaxed);
        eprintln!("pictures {n}, size {:?}", size.lock().unwrap());
        assert!(n > 50, "only {n} pictures");
        assert_eq!(*size.lock().unwrap(), (1280, 720));
    }

    /// Plays half a second of a quiet tone through PulseAudio/PipeWire.
    #[test]
    #[ignore]
    fn plays_sound() {
        let mut out = AudioOut::new(48_000, 2, Duration::from_millis(80)).unwrap();
        for block in 0..50 {
            let samples: Vec<i16> = (0..480 * 2)
                .map(|i| ((((block * 480 + i / 2) as f32) * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 2000.0) as i16)
                .collect();
            out.play(&samples).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(!out.failed.load(Ordering::Relaxed));
    }
}
