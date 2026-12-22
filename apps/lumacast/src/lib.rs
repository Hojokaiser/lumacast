//! Lumacast app: the shared TV UI on top of the receiver engine.
//!
//! * Linux (and the Flatpak): `run_desktop`, video drawn in the window through GStreamer.
//! * Android TV: `android_main`, the same UI through Slint's Android backend.
//! * Windows: `run_desktop`, video decoded by Media Foundation.

mod app;
#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod self_adb;
pub mod state;
mod trim;
#[cfg(target_os = "linux")]
pub mod commands;
#[cfg(target_os = "linux")]
mod video_gst;
#[cfg(windows)]
mod openh264_win;
#[cfg(windows)]
mod windows_media;

slint::include_modules!();

pub use app::run;

/// Desktop entry point (Linux and Windows).
#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> anyhow::Result<()> {
    init_logging();
    #[cfg(target_os = "linux")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(result) = commands::run(&args) {
            return result;
        }
    }
    let config_path = lumacast_receiver::config::default_path();
    #[cfg(target_os = "linux")]
    let (platform, media) = {
        app::follow_phone_state();
        (state::Platform::Linux, app::frame_backend(video_gst::GstAppSink::new))
    };
    #[cfg(windows)]
    let (platform, media) = {
        app::follow_p2p_state();
        // LunaCast's own receiver decodes with Cisco's OpenH264, fetched from Cisco once.
        if lumacast_receiver::config::load(&config_path).is_ok_and(|c| c.receiver.windows_own) {
            std::thread::spawn(|| {
                if let Err(e) = openh264_win::ensure_installed() {
                    tracing::warn!(error = format!("{e:#}"), "OpenH264 is not installed yet");
                }
            });
        }
        (state::Platform::Windows, app::frame_backend(windows_media::WindowsMedia::new))
    };
    #[cfg(not(any(target_os = "linux", windows)))]
    let (platform, media): (_, std::sync::Arc<dyn lumacast_receiver::MediaBackend>) =
        (state::Platform::Linux, std::sync::Arc::new(lumacast_receiver::GstLaunch));
    run(platform, config_path, media)
}

#[cfg(not(target_os = "android"))]
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Windows: the release build has no console, so log to a file as well.
    #[cfg(windows)]
    if let Some(file) = windows_log_file() {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(file)).try_init();
        return;
    }
    // Linux: also keep a log file, so a failed cast can be looked at afterwards.
    #[cfg(target_os = "linux")]
    if let Some(file) = linux_log_file() {
        use tracing_subscriber::fmt::writer::MakeWriterExt;
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,lumacast_receiver=debug"));
        let writer = std::io::stderr.and(std::sync::Mutex::new(file));
        let _ = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(writer).try_init();
        return;
    }
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

/// `$XDG_CACHE_HOME/lumacast/lumacast.log` (Flatpak: `~/.var/app/io.github.lumacast.Lumacast/cache/`),
/// started fresh each run.
#[cfg(target_os = "linux")]
fn linux_log_file() -> Option<std::fs::File> {
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::path::PathBuf::from(std::env::var_os("HOME")?).join(".cache"),
    };
    let dir = base.join("lumacast");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::File::create(dir.join("lumacast.log")).ok()
}

/// `%LOCALAPPDATA%\Lumacast\lumacast.log`, started fresh each run.
#[cfg(windows)]
fn windows_log_file() -> Option<std::fs::File> {
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Lumacast");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::File::create(dir.join("lumacast.log")).ok()
}

#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    android::main(app);
}
