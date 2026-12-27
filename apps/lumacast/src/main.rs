// Windows: a GUI app, no console window (logs go to %LOCALAPPDATA%\Lumacast\lumacast.log).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(target_os = "android"))]
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A new OpenH264 from Cisco is checked in its own process (src/components.rs).
    if args.first().map(String::as_str) == Some(lumacast::components::CHECK_OPENH264) {
        let path = std::path::PathBuf::from(args.get(1).cloned().unwrap_or_default());
        return lumacast::check_openh264(&path);
    }
    lumacast::components::prepare(&args);
    lumacast::crash::watch();
    let result = lumacast::run_desktop();
    if let Err(e) = &result {
        lumacast::crash::report(&format!("LumaCast could not start:\n\n{e:#}"));
    }
    result
}

// On Android the app starts from `android_main` in the library; this binary is unused.
#[cfg(target_os = "android")]
fn main() {}
