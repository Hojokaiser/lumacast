//! LumaCast app: the shared TV UI on top of the receiver engine.
//!
//! * Linux (and the Flatpak): `run_desktop`, video drawn in the window through GStreamer.
//! * Android TV: `android_main`, the same UI through Slint's Android backend.
//! * Windows: `run_desktop`, received and decoded by LumaCast itself, as on Linux.

mod app;
pub mod credit;
#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod self_adb;
#[cfg(target_os = "linux")]
mod sister;
#[cfg(any(target_os = "linux", windows))]
pub(crate) mod website;
pub mod state;
mod trim;
#[cfg(not(target_os = "android"))]
pub mod logging;
#[cfg(not(target_os = "android"))]
pub mod crash;
#[cfg(target_os = "linux")]
pub mod commands;
#[cfg(any(target_os = "linux", windows))]
mod openh264;
#[cfg(any(target_os = "linux", windows))]
pub mod components;

/// `lumacast --check-openh264 <library>` (see components.rs).
#[cfg(any(target_os = "linux", windows))]
pub fn check_openh264(path: &std::path::Path) -> anyhow::Result<()> {
    openh264::check_library(path)
}
#[cfg(any(target_os = "linux", windows))]
mod own_media;

slint::include_modules!();

pub use app::run;

/// Desktop entry point (Linux and Windows).
#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> anyhow::Result<()> {
    let config_path = lumacast_receiver::config::default_path();
    logging::init(lumacast_receiver::config::load(&config_path).is_ok_and(|c| c.ui.log));
    #[cfg(target_os = "linux")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(result) = commands::run(&args) {
            return result;
        }
    }
    #[cfg(target_os = "linux")]
    let (platform, media) = {
        app::follow_phone_state();
        (state::Platform::Linux, app::frame_backend(own_media::OwnMedia::new))
    };
    #[cfg(windows)]
    let (platform, media) = {
        app::follow_p2p_state();
        // LumaCast decodes with Cisco's OpenH264, fetched from Cisco once.
        std::thread::spawn(|| {
            if let Err(e) = openh264::ensure_installed() {
                tracing::warn!(error = format!("{e:#}"), "OpenH264 is not installed yet");
            }
        });
        (state::Platform::Windows, app::frame_backend(own_media::OwnMedia::new))
    };
    #[cfg(not(any(target_os = "linux", windows)))]
    let (platform, media): (_, std::sync::Arc<dyn lumacast_receiver::MediaBackend>) =
        (state::Platform::Linux, std::sync::Arc::new(lumacast_receiver::GstLaunch));
    run(platform, config_path, media)
}

#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    android::main(app);
}
