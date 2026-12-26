//! LumaPort, the sister app for iPhone, iPad and Mac. It is a program of its own.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PAGE: &str = "https://github.com/Hojokaiser/lumaport/releases/latest";

/// Opens LumaPort: the installed Flatpak, or an AppImage beside this one. Without either, its
/// download page. Takes a moment, so not for the UI thread.
pub fn open() {
    let there = host("flatpak").args(["info", "io.github.hojokaiser.LumaPort"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let mut cmd = if there.is_ok_and(|s| s.success()) {
        let mut cmd = host("flatpak");
        cmd.args(["run", "io.github.hojokaiser.LumaPort"]);
        cmd
    } else if let Some(file) = std::env::var_os("APPIMAGE").and_then(|me| beside(Path::new(&me), ".AppImage")) {
        host(file)
    } else {
        let mut cmd = host("xdg-open");
        cmd.arg(PAGE);
        cmd
    };
    // Waiting for it keeps no zombie; it goes on when this app closes.
    if let Err(e) = cmd.stdin(Stdio::null()).status() {
        eprintln!("couldn't open LumaPort: {e}");
    }
}

/// A program of the PC itself, outside the Flatpak's sandbox and without the AppImage's settings.
pub(crate) fn host(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = if std::env::var_os("FLATPAK_ID").is_some() {
        let mut cmd = Command::new("flatpak-spawn");
        cmd.arg("--host").arg(program);
        cmd
    } else {
        Command::new(program)
    };
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "SLINT_BACKEND", "XKB_CONFIG_ROOT", "XLOCALEDIR", "FONTCONFIG_FILE", "GIO_USE_VFS", "GIO_MODULE_DIR"] {
        cmd.env_remove(name);
    }
    cmd
}

/// The newest "lumaport-<version>...<ending>" in the folder of `me`.
fn beside(me: &Path, ending: &str) -> Option<PathBuf> {
    let names = std::fs::read_dir(me.parent()?).ok()?.filter_map(|e| e.ok()?.file_name().into_string().ok());
    let newest = names.filter(|n| n.starts_with("lumaport-") && n.ends_with(ending)).max()?;
    Some(me.with_file_name(newest))
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_newest_one_beside_this_program() {
        let dir = std::env::temp_dir().join(format!("lumacast-sister-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let me = dir.join("lumacast-2.AppImage");
        assert_eq!(super::beside(&me, ".AppImage"), None);
        for name in ["lumaport-1.AppImage", "lumaport-2.AppImage", "lumaport-3.exe", "lumacast-9.AppImage"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let found = super::beside(&me, ".AppImage");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, Some(dir.join("lumaport-2.AppImage")));
    }
}
