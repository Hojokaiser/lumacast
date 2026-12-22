//! Windows: LunaCast's own playback with Cisco's OpenH264 and WASAPI. Used by the experimental
//! own receiver (`lumacast_receiver` windows_own.rs). With Windows' own Miracast receiver,
//! Windows decodes the stream itself and only hands frames to `frame_output`.
//!
//! RTP/MPEG-TS arrives on UDP and `lumacast_receiver::ts` splits it into H.264 and LPCM.
//! Cisco's OpenH264 decodes the video (downloaded from Cisco, see `openh264_win`); frames are
//! converted to RGBA for the shared Slint UI. Sound is LPCM (uncompressed) or AAC-LC (decoded in
//! Rust, see `lumacast_receiver::aac`), played through the default output device (WASAPI). No Media Foundation, so this
//! also works on Windows "N" editions.

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use lumacast_receiver::ts::{lpcm_samples, Demuxer, StreamKind};
use lumacast_receiver::{Config, MediaBackend, MediaSession};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tracing::{error, info, warn};
use wfd_core::MediaParams;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

use crate::app::FrameSink;
use crate::openh264_win::VideoDecoder;

const WAVE_FORMAT_PCM: u16 = 1;
/// Wi-Fi Display LPCM as LunaCast asks for it: 48 kHz, 2 channels, 16-bit.
const LPCM_RATE: u32 = 48_000;
const LPCM_CHANNELS: u16 = 2;

pub struct WindowsMedia {
    on_frame: FrameSink,
}

impl WindowsMedia {
    pub fn new(on_frame: FrameSink) -> Self {
        Self { on_frame }
    }
}

struct Playing {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MediaSession for Playing {}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl MediaBackend for WindowsMedia {
    fn plays_aac(&self) -> bool {
        true
    }

    fn frame_output(&self) -> Option<lumacast_receiver::media::FrameOutput> {
        let on_frame = self.on_frame.clone();
        Some(Arc::new(move |width, height, rgba: Vec<u8>| {
            let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height);
            on_frame(buffer);
        }))
    }

    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>> {
        let socket = bind_rtp(params.rtp_port)?;
        let (width, height) = params.video.map(|v| (u32::from(v.width), u32::from(v.height))).unwrap_or((1920, 1080));
        let audio = cfg.audio.enabled && params.audio.is_some();
        let stop = Arc::new(AtomicBool::new(false));
        let on_frame = self.on_frame.clone();
        let running = stop.clone();
        let thread = std::thread::Builder::new().name("lumacast-media".into()).spawn(move || {
            // SAFETY: COM for this thread (WASAPI), balanced below.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if let Err(e) = play(socket, width, height, audio, on_frame, &running) {
                error!(error = format!("{e:#}"), "playback stopped");
            }
            if com.is_ok() {
                // SAFETY: balanced with the call above.
                unsafe { CoUninitialize() };
            }
        })?;
        info!(width, height, audio, "playback started");
        Ok(Box::new(Playing { stop, thread: Some(thread) }))
    }
}

fn bind_rtp(port: u16) -> Result<UdpSocket> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF};

    let socket = UdpSocket::bind(("0.0.0.0", port)).with_context(|| format!("UDP port {port}"))?;
    socket.set_read_timeout(Some(Duration::from_millis(20)))?;
    // A larger receive buffer so bursts of 1080p packets aren't dropped.
    let size = (4 * 1024 * 1024i32).to_ne_bytes();
    // SAFETY: valid socket and a correctly sized option value.
    let rc = unsafe { setsockopt(SOCKET(socket.as_raw_socket() as usize), SOL_SOCKET, SO_RCVBUF, Some(&size)) };
    if rc != 0 {
        warn!("couldn't enlarge the UDP receive buffer");
    }
    Ok(socket)
}

fn play(socket: UdpSocket, width: u32, height: u32, audio: bool, on_frame: FrameSink, running: &AtomicBool) -> Result<()> {
    let mut video = VideoDecoder::new(width, height)?;
    let mut sound: Option<AudioOut> = None;
    let mut sound_failed = !audio;
    let mut aac = lumacast_receiver::aac::AacLc::new();

    let mut demux = Demuxer::new();
    let mut packet = vec![0u8; 65_536];
    while !running.load(Ordering::Relaxed) {
        match socket.recv(&mut packet) {
            Ok(n) => {
                for frame in demux.push_rtp(&packet[..n]) {
                    match frame.kind {
                        StreamKind::H264 => {
                            if let Some(rgba) = video.decode(&frame.data) {
                                on_frame(rgba);
                            }
                        }
                        StreamKind::Lpcm | StreamKind::Aac if !sound_failed => {
                            let (rate, channels, samples) = if frame.kind == StreamKind::Aac {
                                match aac.decode(&frame.data) {
                                    Ok(decoded) => decoded,
                                    Err(e) => {
                                        warn!(error = format!("{e:#}"), "AAC sound skipped");
                                        continue;
                                    }
                                }
                            } else {
                                (LPCM_RATE, LPCM_CHANNELS, lpcm_samples(&frame.data))
                            };
                            if samples.is_empty() {
                                continue;
                            }
                            if sound.as_ref().is_some_and(|s| s.format != (rate, channels)) {
                                sound = None;
                            }
                            if sound.is_none() {
                                match AudioOut::new(rate, channels) {
                                    Ok(a) => sound = Some(a),
                                    Err(e) => {
                                        warn!(error = format!("{e:#}"), "no sound");
                                        sound_failed = true;
                                        continue;
                                    }
                                }
                            }
                            if let Some(out) = &mut sound {
                                if let Err(e) = out.play(&samples) {
                                    warn!(error = format!("{e:#}"), "sound stopped");
                                    sound = None;
                                    sound_failed = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- audio

struct AudioOut {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    format: (u32, u16),
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        // SAFETY: valid client.
        let _ = unsafe { self.client.Stop() };
    }
}

impl AudioOut {
    fn new(rate: u32, channels: u16) -> Result<Self> {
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
            let padding = self.client.GetCurrentPadding().unwrap_or(self.buffer_frames);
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

#[cfg(test)]
mod tests {
    #[test]
    fn lpcm_frames_are_whole() {
        assert_eq!(lumacast_receiver::ts::lpcm_samples(&[0xA0, 6, 0, 0x11, 0, 1, 0, 2]).len() % 2, 0);
    }
}
