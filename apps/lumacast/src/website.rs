//! LumaCast's website, opened in the PC's own browser from the corner of the window.

const SITE: &str = "https://hojokaiser.github.io/lumacast/";

/// Opens a section of the website ("coffee", "download"). Takes a moment, so not for the UI thread.
pub fn open(section: &str) {
    let section: String = section.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let url = format!("{SITE}#{section}");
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
