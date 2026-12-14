//! Windows: playback with Media Foundation and WASAPI.
//!
//! RTP/MPEG-TS arrives on UDP and `lumacast_receiver::ts` splits it into H.264 and AAC,
//! as on Android. Windows' built-in H.264 and AAC decoders (Media Foundation transforms)
//! decode. Video frames (NV12) are converted to RGBA for the shared Slint UI, and audio
//! plays through the default output device (WASAPI, shared mode).

use std::mem::ManuallyDrop;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use lumacast_receiver::ts::{Demuxer, StreamKind};
use lumacast_receiver::{Config, MediaBackend, MediaSession};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tracing::{error, info, warn};
use wfd_core::{AudioCodec, MediaParams};
use windows::core::GUID;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    WAVEFORMATEX,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use crate::app::FrameSink;

/// CLSID_CMSH264DecoderMFT (wmcodecdsp.h).
const CLSID_H264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
/// CLSID_CMSAACDecMFT (wmcodecdsp.h).
const CLSID_AAC_DECODER: GUID = GUID::from_u128(0x32d186a7_218f_4c75_8876_dd77273a8999);
/// MF_VERSION for Windows 7 and later (MF_SDK_VERSION << 16 | MF_API_VERSION).
const MF_VERSION_WIN7: u32 = 0x0002_0070;
const WAVE_FORMAT_PCM: u16 = 1;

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
        let audio = cfg.audio.enabled && params.audio == Some(AudioCodec::Aac);
        let stop = Arc::new(AtomicBool::new(false));
        let on_frame = self.on_frame.clone();
        let running = stop.clone();
        let thread = std::thread::Builder::new().name("lumacast-media".into()).spawn(move || {
            // SAFETY: COM for this thread, balanced below.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            // SAFETY: MFStartup/MFShutdown are reference counted per process.
            let mf = unsafe { MFStartup(MF_VERSION_WIN7, MFSTARTUP_FULL) };
            if let Err(e) = &mf {
                error!(%e, "Media Foundation is not available (Windows N editions need the Media Feature Pack)");
            } else if let Err(e) = play(socket, width, height, audio, on_frame, &running) {
                error!(error = format!("{e:#}"), "playback stopped");
            }
            // SAFETY: balanced with the calls above.
            unsafe {
                if mf.is_ok() {
                    let _ = MFShutdown();
                }
                if com.is_ok() {
                    CoUninitialize();
                }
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

    let mut demux = Demuxer::new();
    let mut packet = vec![0u8; 65_536];
    while !running.load(Ordering::Relaxed) {
        match socket.recv(&mut packet) {
            Ok(n) => {
                for frame in demux.push_rtp(&packet[..n]) {
                    match frame.kind {
                        StreamKind::H264 => {
                            for rgba in video.decode(&frame.data, frame.pts_us)? {
                                on_frame(rgba);
                            }
                        }
                        StreamKind::Aac if !sound_failed => {
                            if sound.is_none() {
                                match AudioOut::new(&frame.data) {
                                    Ok(a) => sound = Some(a),
                                    Err(e) => {
                                        warn!(error = format!("{e:#}"), "no sound");
                                        sound_failed = true;
                                        continue;
                                    }
                                }
                            }
                            if let Some(out) = &mut sound {
                                if let Err(e) = out.play(&frame.data, frame.pts_us) {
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

// ---------------------------------------------------------------- Media Foundation helpers

/// A sample holding `data`, stamped with `pts_us`.
fn sample(data: &[u8], pts_us: i64) -> Result<IMFSample> {
    // SAFETY: plain Media Foundation object creation; the buffer is locked only while copying.
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(data.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(pts_us.max(0) * 10)?;
        Ok(sample)
    }
}

enum Output {
    Sample(IMFSample),
    NeedMoreInput,
    FormatChanged,
}

/// One ProcessOutput call on stream 0.
fn process_output(mft: &IMFTransform) -> Result<Output> {
    // SAFETY: standard synchronous-MFT output protocol; ownership of the sample and
    // event collection in MFT_OUTPUT_DATA_BUFFER is taken back below.
    unsafe {
        let info = mft.GetOutputStreamInfo(0)?;
        let provides = info.dwFlags
            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
            != 0;
        let own = if provides {
            None
        } else {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1))?)?;
            Some(s)
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(own),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let result = mft.ProcessOutput(0, &mut buffers, &mut status);
        let sample = ManuallyDrop::take(&mut buffers[0].pSample);
        drop(ManuallyDrop::take(&mut buffers[0].pEvents));
        match result {
            Ok(()) => sample.map(Output::Sample).ok_or_else(|| anyhow!("decoder returned no sample")),
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::NeedMoreInput),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::FormatChanged),
            Err(e) => Err(e.into()),
        }
    }
}

/// Picks the first output type the decoder offers with `subtype`.
fn set_output_subtype(mft: &IMFTransform, subtype: &GUID) -> Result<IMFMediaType> {
    // SAFETY: enumerating and setting media types on a valid transform.
    unsafe {
        let mut i = 0;
        loop {
            let t = mft.GetOutputAvailableType(0, i).with_context(|| format!("decoder has no {subtype:?} output"))?;
            if t.GetGUID(&MF_MT_SUBTYPE)? == *subtype {
                mft.SetOutputType(0, &t, 0)?;
                return Ok(t);
            }
            i += 1;
        }
    }
}

fn start_streaming(mft: &IMFTransform) -> Result<()> {
    // SAFETY: valid transform.
    unsafe {
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }
    Ok(())
}

/// Feeds `input`, draining output first whenever the transform is full.
fn feed(mft: &IMFTransform, input: &IMFSample, mut drain: impl FnMut() -> Result<()>) -> Result<()> {
    for _ in 0..2 {
        // SAFETY: valid transform and sample.
        match unsafe { mft.ProcessInput(0, input, 0) } {
            Ok(()) => return Ok(()),
            Err(e) if e.code() == MF_E_NOTACCEPTING => drain()?,
            Err(e) => return Err(e.into()),
        }
    }
    warn!("decoder busy, dropped a frame");
    Ok(())
}

// ---------------------------------------------------------------- video

struct VideoDecoder {
    mft: IMFTransform,
    /// Size the source announced; frames are cropped to it (decoders pad 1080 to 1088).
    display: (u32, u32),
    /// Decoded frame size and row stride of the NV12 output.
    frame: (u32, u32),
    stride: u32,
    /// Frames fed in and decoded, for the log.
    fed: u64,
    decoded: u64,
}

impl VideoDecoder {
    fn new(width: u32, height: u32) -> Result<Self> {
        // SAFETY: creating and configuring Windows' H.264 decoder.
        let mft: IMFTransform = unsafe { CoCreateInstance(&CLSID_H264_DECODER, None, CLSCTX_INPROC_SERVER) }
            .context("Windows' H.264 decoder is missing (Windows N editions need the Media Feature Pack)")?;
        unsafe {
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(width) << 32) | u64::from(height))?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &input, 0).context("H.264 decoder input")?;
        }
        let mut dec = Self { mft, display: (width, height), frame: (width, height), stride: width, fed: 0, decoded: 0 };
        dec.configure_output()?;
        start_streaming(&dec.mft)?;
        info!(width, height, "H.264 decoder ready (Media Foundation)");
        Ok(dec)
    }

    fn configure_output(&mut self) -> Result<()> {
        let t = set_output_subtype(&self.mft, &MFVideoFormat_NV12)?;
        // SAFETY: reading attributes of a valid media type.
        unsafe {
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
            self.frame = ((size >> 32) as u32, size as u32);
            self.stride = match t.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
                Ok(s) if (s as i32) > 0 => s,
                _ => self.frame.0,
            };
        }
        Ok(())
    }

    fn decode(&mut self, h264: &[u8], pts_us: i64) -> Result<Vec<SharedPixelBuffer<Rgba8Pixel>>> {
        self.fed += 1;
        if self.fed == 1 {
            info!(bytes = h264.len(), "first H.264 frame received");
        }
        let input = sample(h264, pts_us)?;
        let mut frames = Vec::new();
        let mft = self.mft.clone();
        let mut pending = Vec::new();
        feed(&mft, &input, || {
            pending.extend(self.drain()?);
            Ok(())
        })?;
        frames.append(&mut pending);
        frames.extend(self.drain()?);
        Ok(frames)
    }

    fn drain(&mut self) -> Result<Vec<SharedPixelBuffer<Rgba8Pixel>>> {
        let mut frames = Vec::new();
        loop {
            match process_output(&self.mft)? {
                Output::Sample(s) => {
                    self.decoded += 1;
                    match self.to_rgba(&s)? {
                        Some(rgba) => {
                            if self.decoded == 1 {
                                info!(fed = self.fed, size = ?(rgba.width(), rgba.height()), "first picture decoded");
                            }
                            frames.push(rgba);
                        }
                        None if self.decoded == 1 => warn!(frame = ?self.frame, stride = self.stride, "decoded picture has an unexpected layout"),
                        None => {}
                    }
                }
                Output::FormatChanged => {
                    self.configure_output()?;
                    info!(frame = ?self.frame, stride = self.stride, "decoder output format");
                }
                Output::NeedMoreInput => return Ok(frames),
            }
        }
    }

    fn to_rgba(&self, sample: &IMFSample) -> Result<Option<SharedPixelBuffer<Rgba8Pixel>>> {
        // SAFETY: the buffer stays locked while `data` is read.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize);
            let out = nv12_to_rgba(data, self.stride as usize, self.frame, self.display);
            buffer.Unlock()?;
            Ok(out)
        }
    }
}

/// BT.601 limited-range NV12 to RGBA, cropped to `display`.
/// The luma plane's height is worked out from the buffer size, which covers decoder padding.
fn nv12_to_rgba(data: &[u8], stride: usize, frame: (u32, u32), display: (u32, u32)) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    if stride == 0 {
        return None;
    }
    let plane_rows = data.len() * 2 / 3 / stride;
    let width = display.0.min(frame.0) as usize;
    let height = (display.1.min(frame.1) as usize).min(plane_rows);
    if width == 0 || height == 0 {
        return None;
    }
    let uv_plane = &data[plane_rows * stride..];
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(width as u32, height as u32);
    let pixels = out.make_mut_slice();
    for y in 0..height {
        let y_row = &data[y * stride..y * stride + width];
        let uv_row = &uv_plane.get((y / 2) * stride..(y / 2) * stride + width)?;
        for x in 0..width {
            let c = y_row[x] as i32 - 16;
            let d = uv_row[x & !1] as i32 - 128;
            let e = uv_row[x | 1] as i32 - 128;
            let r = (298 * c + 409 * e + 128) >> 8;
            let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
            let b = (298 * c + 516 * d + 128) >> 8;
            pixels[y * width + x] =
                Rgba8Pixel { r: r.clamp(0, 255) as u8, g: g.clamp(0, 255) as u8, b: b.clamp(0, 255) as u8, a: 255 };
        }
    }
    Some(out)
}

// ---------------------------------------------------------------- audio

/// Sample rate and channel count from an ADTS header.
fn adts_config(frame: &[u8]) -> Option<(u32, u16)> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    if frame.len() < 7 || frame[0] != 0xFF || frame[1] & 0xF0 != 0xF0 {
        return None;
    }
    let rate = *RATES.get(((frame[2] >> 2) & 0x0F) as usize)?;
    let channels = (((frame[2] & 0x01) << 2) | (frame[3] >> 6)) as u16;
    Some((rate, if channels == 0 { 2 } else { channels }))
}

struct AudioOut {
    mft: IMFTransform,
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    block_align: usize,
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        // SAFETY: valid client.
        let _ = unsafe { self.client.Stop() };
    }
}

impl AudioOut {
    fn new(first_frame: &[u8]) -> Result<Self> {
        let (rate, channels) = adts_config(first_frame).ok_or_else(|| anyhow!("not an ADTS AAC stream"))?;
        // SAFETY: creating and configuring Windows' AAC decoder and the default audio output.
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_AAC_DECODER, None, CLSCTX_INPROC_SERVER)
                .context("Windows' AAC decoder is missing")?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels.into())?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 1)?; // ADTS
            input.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            // The HEAACWAVEINFO fields after WAVEFORMATEX: payload type 1 (ADTS), profile 0xFE.
            input.SetBlob(&MF_MT_USER_DATA, &[1, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0])?;
            mft.SetInputType(0, &input, 0).context("AAC decoder input")?;
            let output = set_output_subtype(&mft, &MFAudioFormat_PCM)?;
            let bits = output.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(16);
            if bits != 16 {
                bail!("AAC decoder gives {bits}-bit audio");
            }
            start_streaming(&mft)?;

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
            info!(rate, channels, "AAC decoder and audio output ready");
            Ok(Self { mft, client, render, buffer_frames, block_align: block_align.into() })
        }
    }

    fn play(&mut self, aac: &[u8], pts_us: i64) -> Result<()> {
        let input = sample(aac, pts_us)?;
        let mft = self.mft.clone();
        feed(&mft, &input, || self.drain())?;
        self.drain()
    }

    fn drain(&mut self) -> Result<()> {
        loop {
            match process_output(&self.mft)? {
                Output::Sample(s) => self.write(&s)?,
                Output::FormatChanged => {
                    set_output_subtype(&self.mft, &MFAudioFormat_PCM)?;
                }
                Output::NeedMoreInput => return Ok(()),
            }
        }
    }

    /// Writes PCM to the output device. When the device buffer is full (the source runs
    /// ahead), the rest is dropped instead of letting the delay grow.
    fn write(&mut self, pcm: &IMFSample) -> Result<()> {
        // SAFETY: the media buffer stays locked while read; the render buffer is
        // released with the number of frames written.
        unsafe {
            let buffer = pcm.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let frames_in = len as usize / self.block_align;
            let padding = self.client.GetCurrentPadding().unwrap_or(self.buffer_frames);
            let frames = frames_in.min(self.buffer_frames.saturating_sub(padding) as usize);
            if frames > 0 {
                let dst = self.render.GetBuffer(frames as u32)?;
                std::ptr::copy_nonoverlapping(ptr, dst, frames * self.block_align);
                self.render.ReleaseBuffer(frames as u32, 0)?;
            }
            buffer.Unlock()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_header() {
        // AAC-LC, 48 kHz (index 3), 2 channels.
        assert_eq!(adts_config(&[0xFF, 0xF1, 0x4C, 0x80, 0x00, 0x1F, 0xFC]), Some((48_000, 2)));
        assert_eq!(adts_config(&[0x00, 0x01, 0x02]), None);
    }

    #[test]
    fn nv12_crops_decoder_padding() {
        // 4x2 display inside a 4x4 padded frame (stride 4): Y=235 (white), neutral chroma.
        let stride = 4;
        let mut data = vec![235u8; stride * 4];
        data.extend(vec![128u8; stride * 2]);
        let rgba = nv12_to_rgba(&data, stride, (4, 4), (4, 2)).unwrap();
        assert_eq!((rgba.width(), rgba.height()), (4, 2));
        assert!(rgba.as_slice().iter().all(|p| p.r == 255 && p.g == 255 && p.b == 255));
    }
}
