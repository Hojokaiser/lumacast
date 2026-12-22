//! In-window video on Linux: GStreamer decodes, an appsink hands RGBA frames to Slint.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};

use anyhow::{anyhow, bail, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use lumacast_receiver::media::{audio_description, source_description};
use lumacast_receiver::{Config, MediaBackend, MediaSession};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tracing::{info, warn};
use wfd_core::{AudioCodec, MediaParams};

use crate::app::FrameSink;

pub struct GstAppSink {
    on_frame: FrameSink,
}

impl GstAppSink {
    pub fn new(on_frame: FrameSink) -> Self {
        Self { on_frame }
    }
}

struct Playing {
    pipeline: gst::Pipeline,
    stop: Arc<AtomicBool>,
}

impl MediaSession for Playing {}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn init_gstreamer() -> Result<()> {
    static INIT: Once = Once::new();
    let mut result = Ok(());
    INIT.call_once(|| {
        // GStreamer remembers plugins that failed to load. In the Flatpak, openh264dec fails until
        // Cisco's OpenH264 extension is installed, so keep a separate plugin list once it is.
        if std::env::var_os("FLATPAK_ID").is_some()
            && std::env::var_os("GST_REGISTRY_1_0").is_none()
            && std::path::Path::new("/app/lib/openh264/extra/libopenh264.so.7").exists()
        {
            if let Some(cache) = std::env::var_os("XDG_CACHE_HOME") {
                let path = std::path::Path::new(&cache).join("gstreamer-1.0/registry-openh264.bin");
                std::env::set_var("GST_REGISTRY_1_0", path);
            }
        }
        result = gst::init().map_err(|e| anyhow!("GStreamer: {e}"))
    });
    result
}

/// H.264 comes from Cisco's OpenH264, which is installed separately (packaging/openh264).
fn check_h264_decoder() -> Result<()> {
    if ["openh264dec", "avdec_h264"].iter().any(|name| gst::ElementFactory::find(name).is_some()) {
        return Ok(());
    }
    if std::env::var_os("FLATPAK_ID").is_some() {
        bail!(
            "The H.264 video decoder from Cisco (OpenH264) is missing. Install it with: \
             flatpak install flathub org.freedesktop.Platform.openh264//2.5.1"
        );
    }
    bail!(
        "The H.264 video decoder from Cisco (OpenH264) is missing. LunaCast downloads it when it \
         starts: connect to the internet and start LunaCast again."
    )
}

impl MediaBackend for GstAppSink {
    fn plays_aac(&self) -> bool {
        true
    }

    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>> {
        init_gstreamer()?;
        if params.video.is_some() {
            check_h264_decoder()?;
        }
        let aac = cfg.audio.enabled && params.audio == Some(AudioCodec::Aac);
        let mut description = source_description(cfg, params);
        if aac {
            // AAC-LC is decoded in Rust (lumacast_receiver::aac): decodebin hands it over undecoded.
            description = description.replacen(
                "decodebin name=dec",
                "decodebin name=dec caps=\"video/x-raw(ANY);audio/x-raw(ANY);audio/mpeg\"",
                1,
            );
        }
        description.push_str(
            " dec. ! videoconvert ! video/x-raw,format=RGBA ! appsink name=video max-buffers=1 drop=true sync=false",
        );
        if aac {
            description.push_str(&format!(
                " dec. ! audio/mpeg ! appsink name=aac sync=false \
                 appsrc name=pcm format=time is-live=true do-timestamp=true \
                 caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2 \
                 ! audioconvert ! audioresample ! queue ! {} sync=false",
                cfg.audio.sink
            ));
        } else if let Some(audio) = audio_description(cfg, params) {
            description.push_str(&audio);
        }
        info!(pipeline = %description, "starting in-window playback");

        let pipeline = gst::parse::launch(&description)
            .context("building the GStreamer pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("GStreamer description is not a pipeline"))?;
        let sink = pipeline
            .by_name("video")
            .context("video sink missing")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| anyhow!("video sink is not an appsink"))?;

        let on_frame = self.on_frame.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                    let info = gst_video::VideoInfo::from_caps(caps).map_err(|_| gst::FlowError::Error)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
                        .map_err(|_| gst::FlowError::Error)?;
                    let (width, height) = (info.width(), info.height());
                    let stride = frame.plane_stride()[0] as usize;
                    let data = frame.plane_data(0).map_err(|_| gst::FlowError::Error)?;

                    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
                    let row = width as usize * 4;
                    let dst = pixels.make_mut_bytes();
                    for y in 0..height as usize {
                        dst[y * row..(y + 1) * row].copy_from_slice(&data[y * stride..y * stride + row]);
                    }
                    on_frame(pixels);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        if aac {
            connect_aac(&pipeline)?;
        }
        pipeline.set_state(gst::State::Playing).context("starting playback")?;

        let stop = Arc::new(AtomicBool::new(false));
        let bus = pipeline.bus().context("pipeline has no bus")?;
        let watching = stop.clone();
        std::thread::Builder::new().name("gst-bus".into()).spawn(move || {
            while !watching.load(Ordering::Relaxed) {
                let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(200)) else { continue };
                match msg.view() {
                    gst::MessageView::Error(e) => {
                        warn!(error = %e.error(), debug = ?e.debug(), "playback error");
                    }
                    gst::MessageView::Eos(_) => break,
                    _ => {}
                }
            }
        })?;

        Ok(Box::new(Playing { pipeline, stop }))
    }
}

/// Feeds ADTS frames from the `aac` appsink through the AAC-LC decoder into the `pcm` appsrc.
fn connect_aac(pipeline: &gst::Pipeline) -> Result<()> {
    let input = pipeline
        .by_name("aac")
        .context("AAC sink missing")?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| anyhow!("AAC sink is not an appsink"))?;
    let output = pipeline
        .by_name("pcm")
        .context("PCM source missing")?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| anyhow!("PCM source is not an appsrc"))?;
    let decoder = std::sync::Mutex::new((lumacast_receiver::aac::AacLc::new(), (48_000u32, 2u16)));
    input.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let mut state = decoder.lock().unwrap_or_else(|e| e.into_inner());
                let (rate, channels, samples) = match state.0.decode(map.as_slice()) {
                    Ok(decoded) => decoded,
                    Err(e) => {
                        warn!(error = %e, "AAC sound skipped");
                        return Ok(gst::FlowSuccess::Ok);
                    }
                };
                if samples.is_empty() {
                    return Ok(gst::FlowSuccess::Ok);
                }
                if state.1 != (rate, channels) {
                    state.1 = (rate, channels);
                    output.set_caps(Some(
                        &gst::Caps::builder("audio/x-raw")
                            .field("format", "S16LE")
                            .field("layout", "interleaved")
                            .field("rate", rate as i32)
                            .field("channels", i32::from(channels))
                            .build(),
                    ));
                }
                let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                let _ = output.push_buffer(gst::Buffer::from_mut_slice(bytes));
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(())
}
