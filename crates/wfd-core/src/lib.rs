//! Wi-Fi Display (Miracast) sink protocol core.
//!
//! This crate does no I/O. You feed it RTSP bytes and get back [`session::Event`]s
//! (messages to send, media to start or stop, UIBC changes). The same core runs in the
//! Linux daemon and, through JNI, in the Android TV app.

pub mod params;
pub mod rtsp;
pub mod session;
pub mod video;

pub use params::{AudioCodec, UibcCapability};
pub use rtsp::{Decoder, Message, ParseError, StartLine};
pub use session::{Event, MediaParams, SinkConfig, State, WfdSink};
pub use video::{VideoLimits, VideoMode};
