//! In-window video on Linux: GStreamer decodes, an appsink hands RGBA frames to Slint.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};

use anyhow::{anyhow, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use lumacast_receiver::media::{audio_description, source_description};
use lumacast_receiver::{Config, MediaBackend, MediaSession};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tracing::{info, warn};
use wfd_core::MediaParams;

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
    INIT.call_once(|| result = gst::init().map_err(|e| anyhow!("GStreamer: {e}")));
    result
}

impl MediaBackend for GstAppSink {
    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>> {
        init_gstreamer()?;
        let mut description = source_description(cfg, params);
        description.push_str(
            " dec. ! videoconvert ! video/x-raw,format=RGBA ! appsink name=video max-buffers=1 drop=true sync=false",
        );
        if let Some(audio) = audio_description(cfg, params) {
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
