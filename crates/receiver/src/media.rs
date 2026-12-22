//! Media playback hand-off.
//!
//! The engine asks a [`MediaBackend`] to start playing the RTP/MPEG-TS stream on a
//! UDP port and keeps the returned [`MediaSession`] alive while casting; dropping
//! it stops playback.
//!
//! * [`GstLaunch`] runs `gst-launch-1.0` in its own window (headless daemon).
//! * The Lumacast app supplies a backend that draws video inside its UI.

use anyhow::{Context, Result};
use tokio::process::{Child, Command};
use tracing::info;
use wfd_core::MediaParams;

use crate::config::Config;

pub trait MediaBackend: Send + Sync {
    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>>;

    /// Windows: where frames decoded by Windows' own Miracast receiver go.
    /// `None` means video is not shown.
    fn frame_output(&self) -> Option<FrameOutput> {
        None
    }

    /// Whether this backend plays AAC-LC sound (LPCM is always played).
    fn plays_aac(&self) -> bool {
        false
    }
}

/// Receives decoded frames: width, height and tightly packed RGBA pixels.
pub type FrameOutput = std::sync::Arc<dyn Fn(u32, u32, Vec<u8>) + Send + Sync>;

/// Playback in progress. Dropping it must stop playback.
pub trait MediaSession: Send {
    /// True when the picture can't continue without a fresh key frame. Asked about twice a second.
    fn needs_key_frame(&self) -> bool {
        false
    }
}

/// Plays the stream with the `gst-launch-1.0` command-line tool.
pub struct GstLaunch;

struct LaunchedPipeline {
    _child: Child,
}

impl MediaSession for LaunchedPipeline {}

impl MediaBackend for GstLaunch {
    fn start(&self, cfg: &Config, params: &MediaParams) -> Result<Box<dyn MediaSession>> {
        let description = describe(cfg, params);
        info!(pipeline = %description, ?params, "starting GStreamer");
        let child = Command::new(&cfg.video.launcher)
            .arg("-q")
            // One argument per word: gst-launch escapes the spaces inside a single argument.
            .args(description.split_whitespace())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {} (is GStreamer installed?)", cfg.video.launcher))?;
        Ok(Box::new(LaunchedPipeline { _child: child }))
    }
}

/// The RTP/MPEG-TS caps every backend's `udpsrc` uses.
pub const RTP_MP2T_CAPS: &str =
    "application/x-rtp,media=(string)video,clock-rate=(int)90000,encoding-name=(string)MP2T";

/// Source part of the pipeline, up to and including a `decodebin` named `dec`.
pub fn source_description(cfg: &Config, params: &MediaParams) -> String {
    format!(
        "udpsrc port={port} buffer-size=2097152 caps={RTP_MP2T_CAPS} \
         ! rtpjitterbuffer latency={latency} ! rtpmp2tdepay ! decodebin name=dec",
        port = params.rtp_port,
        latency = cfg.video.latency_ms,
    )
}

/// Audio branch, if audio is enabled and the source sends it.
pub fn audio_description(cfg: &Config, params: &MediaParams) -> Option<String> {
    (cfg.audio.enabled && params.audio.is_some()).then(|| {
        format!(" dec. ! audioconvert ! audioresample ! queue ! {} sync=false", cfg.audio.sink)
    })
}

/// Builds the gst-launch description: RTP/MPEG-TS on UDP -> decode -> video/audio sinks.
pub fn describe(cfg: &Config, params: &MediaParams) -> String {
    if let Some(custom) = &cfg.video.custom_pipeline {
        return custom
            .replace("{port}", &params.rtp_port.to_string())
            .replace("{latency}", &cfg.video.latency_ms.to_string());
    }
    let mut desc = source_description(cfg, params);
    desc.push_str(&format!(
        " dec. ! videoconvert ! queue max-size-buffers=3 leaky=downstream ! {} sync=false",
        cfg.video.sink
    ));
    if let Some(audio) = audio_description(cfg, params) {
        desc.push_str(&audio);
    }
    desc
}

#[cfg(test)]
mod tests {
    use super::*;
    use wfd_core::AudioCodec;

    #[test]
    fn default_pipeline_has_video_and_audio() {
        let cfg = Config::default();
        let p = MediaParams { rtp_port: 1028, video: None, audio: Some(AudioCodec::Aac) };
        let d = describe(&cfg, &p);
        assert!(d.starts_with("udpsrc port=1028 "));
        assert!(d.contains("rtpjitterbuffer latency=80"));
        assert!(d.contains("autovideosink sync=false"));
        assert!(d.contains("autoaudiosink sync=false"));
    }

    #[test]
    fn custom_pipeline_substitution() {
        let mut cfg = Config::default();
        cfg.video.custom_pipeline = Some("udpsrc port={port} ! fakesink latency={latency}".into());
        let p = MediaParams { rtp_port: 5000, video: None, audio: None };
        assert_eq!(describe(&cfg, &p), "udpsrc port=5000 ! fakesink latency=80");
    }
}
