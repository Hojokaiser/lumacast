//! LumaCast's parts, each updated from its own home: LumaCast itself from its GitHub releases,
//! Cisco's OpenH264 video decoder straight from Cisco. Shown in the About box (Components).
//!
//! * Which package this is (Flatpak, AppImage, Windows setup, portable, PortableApps.com,
//!   Store) decides how LumaCast updates itself.
//! * The plain Windows portable exe keeps everything in `LumaCast-Data` beside itself, like
//!   the PortableApps.com version keeps everything in its Data folder: nothing stays on the PC.
//! * OpenH264 updates come from ciscobinary.openh264.org over HTTPS and must match the SHA-256
//!   that Cisco publishes beside each file. Before LumaCast switches to a new one, a separate
//!   LumaCast process decodes a test picture with it, so a version that doesn't fit can't break
//!   video: the old one stays in use.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

const LUMACAST_RELEASES: &str = "https://api.github.com/repos/Hojokaiser/lumacast/releases/latest";
const CISCO_RELEASES: &str = "https://api.github.com/repos/cisco/openh264/releases/latest";
const CISCO_FILES: &str = "https://ciscobinary.openh264.org";
const WEBSITE: &str = "download";
/// Argument for a LumaCast started by an update: wait until the old one has closed.
pub const AFTER_UPDATE: &str = "--after-update";
/// Argument for the OpenH264 check: `lumacast --check-openh264 <library>`.
pub const CHECK_OPENH264: &str = "--check-openh264";

// ---------------------------------------------------------------- package

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Package {
    Flatpak,
    AppImage,
    /// Built from source or packed by someone else: updates come from there.
    Linux,
    Setup,
    Portable,
    PortableApps,
    Store,
}

impl Package {
    pub fn label(self) -> &'static str {
        match self {
            Package::Flatpak => "Linux (Flatpak)",
            Package::AppImage => "Linux (AppImage)",
            Package::Linux => "Linux",
            Package::Setup => "Windows (installed)",
            Package::Portable => "Windows (portable)",
            Package::PortableApps => "Windows (PortableApps.com)",
            Package::Store => "Windows (Store package)",
        }
    }
}

static PACKAGE: OnceLock<Package> = OnceLock::new();

pub fn package() -> Package {
    *PACKAGE.get_or_init(detect)
}

#[cfg(target_os = "linux")]
fn detect() -> Package {
    if std::env::var_os("FLATPAK_ID").is_some() {
        Package::Flatpak
    } else if std::env::var_os("APPIMAGE").is_some() {
        Package::AppImage
    } else {
        Package::Linux
    }
}

#[cfg(windows)]
fn detect() -> Package {
    let Ok(exe) = std::env::current_exe() else { return Package::Setup };
    let path = exe.to_string_lossy().to_ascii_lowercase();
    let name = exe.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    // PortableApps.com: <LumaCastPortable>\App\LumaCast\lumacast.exe beside App\AppInfo.
    let pa_info = exe.parent().and_then(Path::parent).map(|app| app.join("AppInfo").join("appinfo.ini"));
    if path.contains("\\windowsapps\\") {
        Package::Store
    } else if pa_info.is_some_and(|p| p.exists()) {
        Package::PortableApps
    } else if name.contains("portable") {
        Package::Portable
    } else {
        Package::Setup
    }
}

/// Called first thing. Windows portable exe: settings, log and OpenH264 go into `LumaCast-Data`
/// beside the exe (the PortableApps.com launcher does the same with its Data folder). Also
/// removes the copy that an update replaced.
pub fn prepare(args: &[String]) {
    if args.iter().any(|a| a == AFTER_UPDATE) {
        // The old LumaCast is closing; its network ports are free a moment later.
        std::thread::sleep(Duration::from_secs(3));
    }
    #[cfg(windows)]
    if package() == Package::Portable {
        if let Some(data) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("LumaCast-Data"))) {
            let (roaming, local) = (data.join("AppData"), data.join("LocalAppData"));
            let _ = std::fs::create_dir_all(&roaming);
            let _ = std::fs::create_dir_all(&local);
            std::env::set_var("APPDATA", roaming);
            std::env::set_var("LOCALAPPDATA", local);
        }
    }
    remove_replaced();
}

/// The file in which an update notes the copy it replaced, for the new copy to remove.
fn replaced_note() -> Option<PathBuf> {
    Some(data_dir()?.join("replaced.txt"))
}

fn remove_replaced() {
    let Some(note) = replaced_note() else { return };
    let Ok(old) = std::fs::read_to_string(&note) else { return };
    let old = PathBuf::from(old.trim());
    let me = std::env::current_exe().ok();
    if !old.as_os_str().is_empty() && me.as_deref() != Some(old.as_path()) {
        match std::fs::remove_file(&old) {
            Ok(()) => info!(old = %old.display(), "removed the replaced LumaCast"),
            Err(e) => warn!(old = %old.display(), %e, "couldn't remove the replaced LumaCast"),
        }
    }
    let _ = std::fs::remove_file(note);
}

/// Where LumaCast keeps its own data: `%LOCALAPPDATA%\Lumacast` (Windows; the portable versions
/// point that into their own folder), `$XDG_DATA_HOME/lumacast` (Linux; in the Flatpak
/// `~/.var/app/<id>/data/lumacast`).
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).map(|b| b.join("Lumacast"));
    #[cfg(target_os = "linux")]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|b| b.join("lumacast"));
    base
}

// ---------------------------------------------------------------- Cisco OpenH264, LumaCast's own copy

pub fn openh264_dir() -> Option<PathBuf> {
    Some(data_dir()?.join("openh264"))
}

/// The OpenH264 that LumaCast fetched and checked itself, if any (named in `current`).
pub fn openh264_current() -> Option<PathBuf> {
    let dir = openh264_dir()?;
    let name = std::fs::read_to_string(dir.join("current")).ok()?;
    let path = dir.join(name.trim());
    path.is_file().then_some(path)
}

/// Removes OpenH264 files that the current one replaced (one in use stays until the next try).
fn tidy_openh264() {
    let (Some(dir), Some(current)) = (openh264_dir(), openh264_current()) else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let library = name.contains("openh264") && (name.ends_with(".dll") || name.contains(".so"));
        if library && path != current {
            let _ = std::fs::remove_file(&path);
        }
    }
}

// ---------------------------------------------------------------- what the About box shows

#[derive(Clone, Default)]
struct Part {
    installed: Option<String>,
    newest: Option<String>,
    /// What's going on, or what went wrong, in a few words.
    status: String,
    busy: bool,
}

#[derive(Default)]
struct Parts {
    lumacast: Part,
    openh264: Part,
    lumacast_release: Option<Release>,
    openh264_file: Option<String>,
    checked: Option<Instant>,
}

static PARTS: Mutex<Option<Parts>> = Mutex::new(None);

fn with_parts<T>(f: impl FnOnce(&mut Parts) -> T) -> T {
    let mut guard = PARTS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Parts::default))
}

/// One line of the Components list.
pub struct Item {
    pub name: String,
    pub detail: String,
    pub status: String,
    pub action: String,
    pub busy: bool,
}

fn newer(newest: &str, installed: &str) -> bool {
    let nums = |s: &str| s.trim_start_matches('v').split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    nums(newest) > nums(installed)
}

fn items(p: &Parts) -> Vec<Item> {
    let lumacast_action = match (&p.lumacast.installed, &p.lumacast.newest) {
        _ if p.lumacast.busy => "",
        (Some(i), Some(n)) if newer(n, i) => match package() {
            Package::Store | Package::Linux => "Open",
            _ => "Update",
        },
        _ => "",
    };
    let openh264_action = match (&p.openh264.installed, &p.openh264.newest) {
        _ if p.openh264.busy => "",
        (Some(i), Some(n)) if newer(n, i) => "Update",
        (None, Some(_)) => "Install",
        _ => "",
    };
    let version = |part: &Part| part.installed.clone().unwrap_or_else(|| "not installed".into());
    vec![
        Item {
            name: "LumaCast".into(),
            detail: format!("{} · from github.com/Hojokaiser/lumacast", version(&p.lumacast)),
            status: p.lumacast.status.clone(),
            action: lumacast_action.into(),
            busy: p.lumacast.busy,
        },
        Item {
            name: "Cisco OpenH264 (video)".into(),
            detail: format!("{} · from ciscobinary.openh264.org", version(&p.openh264)),
            status: p.openh264.status.clone(),
            action: openh264_action.into(),
            busy: p.openh264.busy,
        },
    ]
}

fn show() {
    let items = with_parts(|p| items(p));
    crate::app::show_components(items);
}

fn set(which: usize, f: impl FnOnce(&mut Part)) {
    with_parts(|p| f(if which == 0 { &mut p.lumacast } else { &mut p.openh264 }));
    show();
}

/// The About box opened, or the start-up and daily check: show the parts, and look for newer
/// versions (at most every 10 min).
pub fn check() {
    let due = with_parts(|p| {
        p.lumacast.installed = Some(lumacast_receiver::VERSION.trim().to_string());
        let due = p.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) && !p.lumacast.busy && !p.openh264.busy;
        if due {
            p.checked = Some(Instant::now());
            p.lumacast.status = "Looking for updates…".into();
            p.openh264.status = "Looking for updates…".into();
        }
        due
    });
    show();
    if !due {
        return;
    }
    spawn("components", || {
        tidy_openh264();
        let installed = crate::openh264::library_version();
        set(1, |p| p.installed = installed);
        match lumacast_release() {
            Ok(release) => with_parts(|p| {
                let up_to_date = p.lumacast.installed.as_deref().is_some_and(|i| !newer(&release.version, i));
                p.lumacast.status = if up_to_date { "Up to date".into() } else { format!("{} is available", release.version) };
                p.lumacast.newest = Some(release.version.clone());
                p.lumacast_release = Some(release);
            }),
            Err(e) => with_parts(|p| p.lumacast.status = short_error("Couldn't check", &e)),
        }
        show();
        match openh264_release() {
            Ok((version, file)) => with_parts(|p| {
                let up_to_date = p.openh264.installed.as_deref().is_some_and(|i| !newer(&version, i));
                p.openh264.status = if up_to_date { "Up to date".into() } else { format!("{version} is available") };
                p.openh264.newest = Some(version);
                p.openh264_file = Some(file);
            }),
            Err(e) => with_parts(|p| p.openh264.status = short_error("Couldn't check", &e)),
        }
        show();
    });
}

/// The Update (or Install, Open) button of line `which`.
pub fn clicked(which: usize) {
    if which == 0 {
        let Some(release) = with_parts(|p| p.lumacast_release.clone()) else { return };
        if matches!(package(), Package::Store | Package::Linux) {
            spawn("website", || crate::website::open(WEBSITE));
            return;
        }
        set(0, |p| {
            p.busy = true;
            p.status = format!("Downloading {}…", release.version);
        });
        spawn("update", move || match update_lumacast(&release) {
            Ok(()) => {
                set(0, |p| p.status = format!("Starting {}…", release.version));
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
            }
            Err(e) => {
                warn!(error = format!("{e:#}"), "LumaCast update failed");
                set(0, |p| {
                    p.busy = false;
                    p.status = short_error("Update failed", &e);
                });
            }
        });
    } else {
        let Some((version, file)) = with_parts(|p| p.openh264.newest.clone().zip(p.openh264_file.clone())) else { return };
        set(1, |p| {
            p.busy = true;
            p.status = format!("Downloading {version} from Cisco…");
        });
        spawn("openh264", move || match install_openh264(&file) {
            Ok(()) => {
                tidy_openh264();
                set(1, |p| {
                    p.busy = false;
                    p.installed = Some(version.clone());
                    p.status = "Installed: used from the next cast".into();
                });
            }
            Err(e) => {
                warn!(error = format!("{e:#}"), "OpenH264 update failed");
                set(1, |p| {
                    p.busy = false;
                    p.status = short_error("Update failed", &e);
                });
            }
        });
    }
}

fn short_error(what: &str, e: &anyhow::Error) -> String {
    format!("{what}: {e}")
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        warn!(%e, "components thread");
    }
}

// ---------------------------------------------------------------- the newest versions

#[derive(Clone)]
struct Release {
    version: String,
    files: Vec<String>,
}

impl Release {
    fn file(&self, matches: impl Fn(&str) -> bool) -> Option<&str> {
        self.files.iter().map(String::as_str).find(|url| url.rsplit('/').next().is_some_and(&matches))
    }
}

/// The values of every `"key": "value"` in a JSON text (enough for GitHub's release replies).
fn json_strings(json: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find(&needle) {
        rest = &rest[at + needle.len()..];
        let Some(value) = rest.trim_start().strip_prefix(':').map(str::trim_start).and_then(|v| v.strip_prefix('"')) else { continue };
        let mut text = String::new();
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => text.push('\n'),
                    Some('r') => text.push('\r'),
                    Some('t') => text.push('\t'),
                    Some(other) => text.push(other),
                    None => break,
                },
                c => text.push(c),
            }
        }
        out.push(text);
    }
    out
}

fn lumacast_release() -> Result<Release> {
    let json = String::from_utf8_lossy(&get(LUMACAST_RELEASES)?).to_string();
    let tag = json_strings(&json, "tag_name").into_iter().next().ok_or_else(|| anyhow!("no release found"))?;
    Ok(Release { version: tag.trim_start_matches('v').to_string(), files: json_strings(&json, "browser_download_url") })
}

/// Cisco's newest version and its file for this system, as named in Cisco's release notes.
fn openh264_release() -> Result<(String, String)> {
    let json = String::from_utf8_lossy(&get(CISCO_RELEASES)?).to_string();
    let tag = json_strings(&json, "tag_name").into_iter().next().ok_or_else(|| anyhow!("no release found"))?;
    let version = tag.trim_start_matches('v').to_string();
    let notes = json_strings(&json, "body").into_iter().next().unwrap_or_default();
    #[cfg(windows)]
    let prefix = format!("openh264-{version}-win64.dll");
    #[cfg(target_os = "linux")]
    let prefix = format!("libopenh264-{version}-linux64.");
    let at = notes.find(&prefix).ok_or_else(|| anyhow!("Cisco lists no file for this system"))?;
    let name: String = notes[at..].chars().take_while(|c| !c.is_whitespace()).collect();
    let file = name.strip_suffix(".bz2").unwrap_or(&name).to_string();
    Ok((version, file))
}

// ---------------------------------------------------------------- installing OpenH264 from Cisco

fn install_openh264(file: &str) -> Result<()> {
    if file.contains('/') || file.contains('\\') || file.contains("..") {
        bail!("unexpected file name from Cisco");
    }
    let sums = String::from_utf8_lossy(&get(&format!("{CISCO_FILES}/{file}.signed.sha256.txt"))?).to_string();
    let wanted = sums
        .lines()
        .find_map(|l| l.contains(file).then(|| l.rsplit('=').next().unwrap_or("").trim().to_ascii_lowercase()))
        .filter(|s| s.len() == 64)
        .ok_or_else(|| anyhow!("Cisco publishes no SHA-256 for this file"))?;
    let compressed = get(&format!("{CISCO_FILES}/{file}.bz2"))?;
    let mut library = Vec::new();
    std::io::Read::read_to_end(&mut bzip2_rs::DecoderReader::new(compressed.as_slice()), &mut library).context("unpacking")?;
    let sum = Sha256::digest(&library).iter().map(|b| format!("{b:02x}")).collect::<String>();
    if sum != wanted {
        bail!("the download doesn't match Cisco's checksum");
    }
    let dir = openh264_dir().ok_or_else(|| anyhow!("no folder for it"))?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(file);
    let part = dir.join(format!("{file}.download"));
    std::fs::write(&part, &library)?;
    std::fs::rename(&part, &path)?;
    // Decode a test picture with it in a separate LumaCast, so a library that doesn't fit this
    // LumaCast can't crash the running one.
    let me = self_command().context("finding LumaCast")?;
    let ok = Command::new(&me.0)
        .args(&me.1)
        .arg(CHECK_OPENH264)
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::fs::remove_file(&path);
        bail!("this version doesn't work with this LumaCast yet");
    }
    std::fs::write(dir.join("current"), file)?;
    let _ = std::fs::write(
        dir.join("NOTICE.txt"),
        "OpenH264 Video Codec provided by Cisco Systems, Inc.\nhttps://www.openh264.org/BINARY_LICENSE.txt\n",
    );
    info!(file, "Cisco's OpenH264 updated");
    Ok(())
}

/// How to start this LumaCast again: the AppImage through its own starter, else the program.
fn self_command() -> Result<(PathBuf, Vec<String>)> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Ok((PathBuf::from(appimage), vec![]));
    }
    Ok((std::env::current_exe()?, vec![]))
}

// ---------------------------------------------------------------- updating LumaCast itself

fn update_lumacast(release: &Release) -> Result<()> {
    let pick = |suffix: &str| release.file(|name| name.ends_with(suffix)).map(str::to_string);
    let missing = || anyhow!("the release has no file for this version");
    match package() {
        Package::Setup => {
            let url = pick("-windows-setup.exe").ok_or_else(missing)?;
            let path = std::env::temp_dir().join(format!("lumacast-setup-{}.exe", release.version));
            download_to(&url, &path)?;
            start(Command::new(&path))
        }
        Package::PortableApps => {
            let url = pick("_English.paf.exe").ok_or_else(missing)?;
            let path = std::env::temp_dir().join(url.rsplit('/').next().unwrap_or("LumaCastPortable.paf.exe"));
            download_to(&url, &path)?;
            start(Command::new(&path))
        }
        Package::Portable => {
            let url = pick("-windows-portable.exe").ok_or_else(missing)?;
            let me = std::env::current_exe()?;
            let path = me.with_file_name(url.rsplit('/').next().unwrap_or("lumacast-portable.exe"));
            download_to(&url, &path)?;
            note_replaced(&me);
            let mut cmd = Command::new(&path);
            cmd.arg(AFTER_UPDATE);
            start(cmd)
        }
        Package::AppImage => {
            let url = pick("-linux.AppImage").ok_or_else(missing)?;
            let me = PathBuf::from(std::env::var_os("APPIMAGE").ok_or_else(|| anyhow!("not started as AppImage"))?);
            let path = me.with_file_name(url.rsplit('/').next().unwrap_or("lumacast.AppImage"));
            download_to(&url, &path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            }
            if path != me {
                // The running AppImage is mounted already; its file can go now.
                let _ = std::fs::remove_file(&me);
            }
            let mut cmd = host_command(&path);
            cmd.arg(AFTER_UPDATE);
            start(cmd)
        }
        Package::Flatpak => {
            let url = release.file(|n| n.starts_with("3-") && n.ends_with(".flatpak")).map(str::to_string).ok_or_else(missing)?;
            let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).ok_or_else(|| anyhow!("no cache folder"))?;
            let path = cache.join(url.rsplit('/').next().unwrap_or("lumacast.flatpak"));
            download_to(&url, &path)?;
            let installed = host_command("flatpak")
                .args(["install", "--user", "--noninteractive", "--reinstall", "-y"])
                .arg(&path)
                .stdin(Stdio::null())
                .status();
            let _ = std::fs::remove_file(&path);
            if !installed.is_ok_and(|s| s.success()) {
                bail!("Flatpak couldn't install it");
            }
            let id = std::env::var("FLATPAK_ID").unwrap_or_else(|_| "io.github.lumacast.Lumacast".into());
            let mut cmd = host_command("flatpak");
            cmd.args(["run", &id, AFTER_UPDATE]);
            start(cmd)
        }
        Package::Store | Package::Linux => bail!("update this LumaCast where it came from"),
    }
}

fn note_replaced(old: &Path) {
    if let Some(note) = replaced_note() {
        if let Some(dir) = note.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(note, old.to_string_lossy().as_bytes());
    }
}

/// A program of the PC itself (outside the Flatpak's sandbox and the AppImage's settings).
#[cfg(target_os = "linux")]
fn host_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    crate::sister::host(program)
}

#[cfg(windows)]
fn host_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    Command::new(program)
}

/// Starts it and leaves it running on its own.
fn start(mut cmd: Command) -> Result<()> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let child = cmd.spawn().context("starting it")?;
    drop(child);
    Ok(())
}

fn download_to(url: &str, path: &Path) -> Result<()> {
    let data = get(url)?;
    let part = path.with_extension("download");
    std::fs::write(&part, &data).with_context(|| format!("writing {}", part.display()))?;
    std::fs::rename(&part, path)?;
    info!(url, path = %path.display(), bytes = data.len(), "downloaded");
    Ok(())
}

// ---------------------------------------------------------------- HTTPS

/// Linux: the system's curl (or wget). In the Flatpak, the runtime's own curl.
#[cfg(target_os = "linux")]
fn get(url: &str) -> Result<Vec<u8>> {
    let tool = |program: &str, args: &[&str]| -> Option<std::process::Output> {
        let mut cmd = Command::new(program);
        for name in ["LD_LIBRARY_PATH", "APPDIR", "APPIMAGE", "ARGV0"] {
            cmd.env_remove(name);
        }
        cmd.args(args).arg(url).stdin(Stdio::null()).output().ok()
    };
    let output = tool("curl", &["-fsSL", "--proto", "=https", "--max-time", "600", "-A", "LumaCast"])
        .or_else(|| tool("wget", &["-q", "-T", "600", "-U", "LumaCast", "-O", "-"]))
        .ok_or_else(|| anyhow!("needs curl or wget"))?;
    if !output.status.success() {
        bail!("no answer from {}", host_of(url));
    }
    Ok(output.stdout)
}

/// Windows: WinHTTP, Windows' own HTTPS (with the PC's proxy settings).
#[cfg(windows)]
fn get(url: &str) -> Result<Vec<u8>> {
    use std::ffi::c_void;
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle WinHTTP gave us, closed once.
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }
    let rest = url.strip_prefix("https://").ok_or_else(|| anyhow!("only HTTPS"))?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    // SAFETY: plain WinHTTP calls on handles that stay open for the whole request.
    unsafe {
        let session = Handle(WinHttpOpen(w!("LumaCast"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            bail!("Windows' HTTPS didn't start");
        }
        let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        let connect = Handle(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if connect.0.is_null() {
            bail!("no connection to {host}");
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            &HSTRING::from(path.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            bail!("no request to {host}");
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).with_context(|| format!("no answer from {host}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).with_context(|| format!("no answer from {host}"))?;
        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )?;
        if status != 200 {
            bail!("{host} answered {status}");
        }
        let mut body = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buf[..read as usize]);
        }
        Ok(body)
    }
}

#[cfg(target_os = "linux")]
fn host_of(url: &str) -> &str {
    url.trim_start_matches("https://").split('/').next().unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_github_release_replies() {
        let json = r#"{"tag_name": "v2026.12.26.22.40", "assets": [
            {"browser_download_url": "https://github.com/x/releases/download/v1/lumacast-1-windows-setup.exe"},
            {"browser_download_url":"https://github.com/x/releases/download/v1/3-lumacast-1.flatpak"}],
            "body": "a\r\nhttps://ciscobinary.openh264.org/libopenh264-2.7.0-linux64.8.so.bz2\r\nb \"q\""}"#;
        assert_eq!(json_strings(json, "tag_name"), ["v2026.12.26.22.40"]);
        let files = json_strings(json, "browser_download_url");
        assert_eq!(files.len(), 2);
        let release = Release { version: "1".into(), files };
        assert!(release.file(|n| n.ends_with("-windows-setup.exe")).is_some());
        assert!(release.file(|n| n.starts_with("3-") && n.ends_with(".flatpak")).is_some());
        assert!(release.file(|n| n.ends_with(".msix")).is_none());
        assert!(json_strings(json, "body")[0].contains("libopenh264-2.7.0-linux64.8.so.bz2\r\nb \"q\""));
    }

    #[test]
    fn compares_versions_by_number() {
        assert!(newer("2.7.0", "2.5.1"));
        assert!(newer("v2.10.0", "2.9.9"));
        assert!(!newer("2.5.1", "2.5.1"));
        assert!(newer("2026.12.27.08.00", "2026.12.26.22.40"));
        assert!(!newer("2026.12.26.22.40", "2026.12.27.08.00"));
    }
}
