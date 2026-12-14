// Windows: a GUI app, no console window (logs go to %LOCALAPPDATA%\Lumacast\lumacast.log).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(target_os = "android"))]
fn main() -> anyhow::Result<()> {
    lumacast::run_desktop()
}

// On Android the app starts from `android_main` in the library; this binary is unused.
#[cfg(target_os = "android")]
fn main() {}
