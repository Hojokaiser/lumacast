//! LumaCast's website and coffee link, opened in the PC's own browser. Both come from the sealed
//! credit (credit.rs) only: a changed copy has neither.

/// Opens the page (""), a section of it ("coffee", "download"), or the coffee link ("paypal").
/// Takes a moment, so not for the UI thread.
pub fn open(section: &str) {
    let section: String = section.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let url = match section.as_str() {
        "paypal" => crate::credit::coffee().to_string(),
        "" => crate::credit::page().to_string(),
        _ => format!("{}#{section}", crate::credit::page()),
    };
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut cmd = crate::sister::host("xdg-open");
        cmd.arg(&url);
        cmd
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = std::process::Command::new("explorer.exe");
        cmd.arg(&url);
        cmd
    };
    // Waiting for it keeps no zombie; the browser goes on by itself.
    if let Err(e) = cmd.stdin(std::process::Stdio::null()).status() {
        tracing::warn!("couldn't open {url}: {e}");
    }
}
