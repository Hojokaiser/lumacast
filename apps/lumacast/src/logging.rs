//! The log file, switched in Settings → Display → Log file. Off (the default): nothing is
//! written. On: a fresh log at [`path`] each run (on Linux also on the terminal), for bug
//! reports. Switching takes effect at once, without a restart.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{fmt, reload, Registry};

static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
/// The file was already started this run: switching on again adds to it.
static STARTED: AtomicBool = AtomicBool::new(false);
static FILTER: OnceLock<reload::Handle<Targets, Registry>> = OnceLock::new();

/// Writes each log line to the file, and on Linux also to the terminal.
struct Writer;

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(file) = FILE.lock().unwrap().as_mut() {
            file.write_all(buf)?;
        }
        #[cfg(target_os = "linux")]
        let _ = std::io::stderr().write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match FILE.lock().unwrap().as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

/// Starts logging, on or off as the settings say.
pub fn init(on: bool) {
    let (filter, handle) = reload::Layer::new(Targets::new());
    let lines = fmt::layer().with_ansi(false).with_writer(|| Writer);
    if tracing_subscriber::registry().with(filter).with(lines).try_init().is_ok() {
        let _ = FILTER.set(handle);
    }
    set(on);
}

/// Switches the log file on or off.
pub fn set(on: bool) {
    {
        let mut file = FILE.lock().unwrap();
        match (on, file.is_some()) {
            (true, false) => *file = open(),
            (false, true) => *file = None,
            _ => {}
        }
    }
    let targets = if on {
        Targets::new().with_default(LevelFilter::INFO).with_target("lumacast_receiver", LevelFilter::DEBUG)
    } else {
        Targets::new()
    };
    if let Some(handle) = FILTER.get() {
        let _ = handle.reload(targets);
    }
}

fn open() -> Option<std::fs::File> {
    let path = path()?;
    std::fs::create_dir_all(path.parent()?).ok()?;
    // Fresh each run; switched off and on again in the same run, it carries on.
    let fresh = !STARTED.swap(true, Ordering::SeqCst);
    std::fs::OpenOptions::new().create(true).write(true).append(!fresh).truncate(fresh).open(path).ok()
}

/// Linux: `$XDG_CACHE_HOME/lumacast/lumacast.log` (Flatpak:
/// `~/.var/app/io.github.lumacast.Lumacast/cache/lumacast/lumacast.log`).
/// Windows: `%LOCALAPPDATA%\Lumacast\lumacast.log`.
pub fn path() -> Option<PathBuf> {
    #[cfg(windows)]
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Lumacast");
    #[cfg(not(windows))]
    let dir = match std::env::var_os("XDG_CACHE_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".cache"),
    }
    .join("lumacast");
    Some(dir.join("lumacast.log"))
}

/// Where the log goes, as the settings show it (`~` for the home folder).
pub fn path_label() -> String {
    let Some(path) = path() else { return String::new() };
    let text = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && text.starts_with(&home) => format!("~{}", &text[home.len()..]),
        _ => text,
    }
}
