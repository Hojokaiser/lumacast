//! When LumaCast fails, say so, even with the log switched off.
//!
//! A crash closes the whole app at once (`panic = "abort"`), and on Windows a GUI app has no
//! console, so without this it would just vanish. Writes `crash.txt` next to the log and, on
//! Windows, shows a message box with the reason.

use std::path::PathBuf;

/// Catch crashes from here on.
pub fn watch() {
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| format!(" ({}:{})", l.file(), l.line())).unwrap_or_default();
        let why = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown reason".into());
        report(&format!("LumaCast stopped because of an error:\n\n{why}{place}"));
    }));
}

/// Tell the user why LumaCast stopped.
pub fn report(text: &str) {
    tracing::error!("{text}");
    eprintln!("{text}");
    let file = file();
    if let Some(file) = &file {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = std::fs::write(file, format!("LumaCast {}, unix time {stamp}\n\n{text}\n", env!("CARGO_PKG_VERSION")));
    }
    #[cfg(windows)]
    show(text, file.as_deref());
}

/// `crash.txt`, next to the log file.
pub fn file() -> Option<PathBuf> {
    Some(crate::logging::path()?.with_file_name("crash.txt"))
}

#[cfg(windows)]
fn show(text: &str, file: Option<&std::path::Path>) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let saved = file.map(|f| format!("\n\nSaved in {}", f.display())).unwrap_or_default();
    // SAFETY: a plain message box without an owner window.
    unsafe { MessageBoxW(None, &HSTRING::from(format!("{text}{saved}")), &HSTRING::from("LumaCast"), MB_OK | MB_ICONERROR) };
}
