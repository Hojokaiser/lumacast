//! LumaCast receiver engine.
//!
//! [`engine::Engine`] advertises the receiver, accepts Miracast-over-Infrastructure
//! connections, runs the WFD session and hands the stream to a [`media::MediaBackend`].
//! It reports what it is doing through [`engine::Status`] so a UI can follow along.

pub mod config;
pub mod discovery;
pub mod engine;
pub mod input;
#[cfg(target_os = "linux")]
pub mod linux_setup;
pub mod media;
#[cfg(target_os = "linux")]
mod p2p_dbus;
#[cfg(target_os = "linux")]
mod p2p_phones;
#[cfg(windows)]
mod p2p_windows;
pub mod ts;
pub mod wifi_hardware;
pub mod adapters;
pub mod aac;
pub mod reorder;
#[cfg(target_os = "linux")]
pub mod wifi_link;
#[cfg(windows)]
mod windows_receiver;
#[cfg(windows)]
mod windows_own;

/// When this release was built, yyyy.MM.dd.HH.mm (see packaging/stamp-version.sh). Ends in a newline.
pub const VERSION: &str = include_str!("../../../VERSION");

pub use config::Config;
pub use engine::{CastInfo, DirectSource, Engine, Status};
pub use media::{GstLaunch, MediaBackend, MediaSession};
