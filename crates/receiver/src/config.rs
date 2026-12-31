use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;
use wfd_core::{SinkConfig, VideoLimits};
use wifi_config::RadioSettings;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub receiver: Receiver,
    pub video: Video,
    pub audio: Audio,
    pub input: Input,
    pub network: Network,
    pub wifi: Wifi,
    pub ui: Ui,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    /// Start full screen (always full screen on Android TV).
    pub fullscreen: bool,
    /// Start with the device/session.
    pub start_on_boot: bool,
    /// Linux: the one-time password prompt for phone casting was already shown on its own.
    pub phones_asked: bool,
    /// Linux and Windows: while casting in a window, give the window the picture's shape
    /// (tall for an upright phone), and the old size back afterwards.
    pub fit_window: bool,
    /// Settings → Wi-Fi & LAN: the network adapter table is folded open.
    pub adapters_open: bool,
    /// How large the app's text is. Auto: medium on a PC, large on a TV.
    pub text_size: TextSize,
    /// Linux and Windows: write a log file for bug reports. Off by default.
    pub log: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextSize {
    #[default]
    Auto,
    Small,
    Medium,
    Large,
}

impl Default for Ui {
    fn default() -> Self {
        Self { fullscreen: false, start_on_boot: true, phones_asked: false, fit_window: true, adapters_open: false, text_size: TextSize::Auto, log: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Receiver {
    /// Name shown in the Windows "Cast" / Win+K list.
    pub name: String,
    /// No longer used: Windows always uses LumaCast's own receiver (windows_own.rs). Kept so
    /// settings files that still have it load; it isn't written any more.
    #[serde(skip_serializing)]
    pub windows_own: bool,
}

/// The name used before it included the computer's name.
const OLD_DEFAULT_NAME: &str = "LumaCast";

/// The app's earlier spelling, LunaCast. A receiver name saved by default under it
/// ("LunaCast" or "<computer name> LunaCast") is moved to the new default.
const EARLIER_SPELLING: &str = "LunaCast";

/// Whether `name` is a default name saved before: plain, or in an earlier spelling.
fn is_old_default(name: &str) -> bool {
    if name == OLD_DEFAULT_NAME || name == EARLIER_SPELLING {
        return true;
    }
    let renamed = name.strip_suffix(EARLIER_SPELLING).map(|host| format!("{host}{OLD_DEFAULT_NAME}"));
    renamed.is_some_and(|n| n == default_name())
}

/// "<computer name> LumaCast", so phones can tell several receivers apart. Plain "LumaCast"
/// where the system has no useful name (Android says "localhost").
pub fn default_name() -> String {
    let host = crate::discovery::host_name();
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return OLD_DEFAULT_NAME.into();
    }
    // Keep "LumaCast" whole within the 32 characters a name may have.
    let room = 32 - " LumaCast".len();
    let host: String = host.chars().take(room).collect();
    format!("{host} LumaCast")
}

impl Default for Receiver {
    fn default() -> Self {
        Self { name: default_name(), windows_own: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "1080p")]
    P1080,
}

/// How the picture fills the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Picture {
    /// Exactly as sent, black bars included.
    Whole,
    /// Leave out black bars the sender added, then show it as large as fits.
    #[default]
    Trim,
    /// Leave out black bars and fill the screen, cutting off the edges that don't fit.
    Fill,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    pub max_resolution: Resolution,
    pub picture: Picture,
    pub max_fps: u8,
    /// RTP jitter buffer in milliseconds; lower = less lag, higher = smoother on bad Wi-Fi.
    pub latency_ms: u32,
    pub sink: String,
    /// Full gst-launch pipeline override. `{port}` and `{latency}` are substituted.
    pub custom_pipeline: Option<String>,
    /// GStreamer launcher binary.
    pub launcher: String,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            max_resolution: Resolution::P1080,
            picture: Picture::Trim,
            max_fps: 60,
            latency_ms: 80,
            sink: "autovideosink".into(),
            custom_pipeline: None,
            launcher: "gst-launch-1.0".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    pub enabled: bool,
    pub sink: String,
}

impl Default for Audio {
    fn default() -> Self {
        Self { enabled: true, sink: "autoaudiosink".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    /// Offer keyboard/mouse control of the PC from the receiver (UIBC).
    pub uibc: bool,
}

impl Default for Input {
    fn default() -> Self {
        Self { uibc: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Network {
    /// Accept Miracast over Infrastructure (streams over the LAN, Wi-Fi stays connected).
    pub mice: bool,
    /// Publish `_display._tcp` over mDNS.
    pub mdns: bool,
    pub rtp_port: u16,
}

impl Default for Network {
    fn default() -> Self {
        Self { mice: true, mdns: true, rtp_port: 1028 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Wifi {
    /// Advertise over Wi-Fi P2P so Windows lists the receiver in Win+K
    /// (Linux: wpa_supplicant started with `-u`; Windows: the PC's Wi-Fi Direct; Android TV: the helper).
    pub p2p_advertise: bool,
    /// Wireless interface managed by wpa_supplicant, e.g. `wlan0`.
    pub interface: String,
    /// wpa_supplicant P2P device interface used by `wpa_cli`, e.g. `p2p-dev-wlan0`.
    pub p2p_interface: String,
    /// Start the advertising group on `[wifi.radio]`'s channel. Off = let wpa_supplicant
    /// choose, which follows the router's channel on single-channel adapters.
    pub pin_group_channel: bool,
    /// IPv4 address announced to Windows. Unset = the address of the default route.
    pub advertise_ip: Option<Ipv4Addr>,
    pub advertise_mode: AdvertiseMode,
    /// `listen` mode: be on the listen channel this long...
    pub listen_period_ms: u32,
    /// ...out of every this many milliseconds (the rest stays with the router).
    pub listen_interval_ms: u32,
    pub radio: RadioSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdvertiseMode {
    /// Answer P2P probe requests from the P2P device (no group, least impact on Wi-Fi).
    Listen,
    /// Also run an autonomous P2P group so the extension is in Beacons too.
    Group,
}

impl Default for Wifi {
    fn default() -> Self {
        Self {
            p2p_advertise: true,
            interface: "wlan0".into(),
            p2p_interface: "p2p-dev-wlan0".into(),
            pin_group_channel: false,
            advertise_ip: None,
            advertise_mode: AdvertiseMode::Listen,
            listen_period_ms: 500,
            listen_interval_ms: 2000,
            radio: RadioSettings::default(),
        }
    }
}

impl Config {
    pub fn sink_config(&self) -> SinkConfig {
        let (max_width, max_height) = match self.video.max_resolution {
            Resolution::P720 => (1280, 720),
            Resolution::P1080 => (1920, 1080),
        };
        SinkConfig {
            rtp_port: self.network.rtp_port,
            video: VideoLimits { max_width, max_height, max_fps: self.video.max_fps, allow_interlaced: false },
            audio: self.audio.enabled,
            aac: false,
            uibc: self.input.uibc,
        }
    }
}

#[cfg(not(windows))]
fn system_config_path() -> PathBuf {
    PathBuf::from("/etc/lumacast/lumacast.toml")
}

/// Windows: `%ProgramData%\Lumacast\lumacast.toml`.
#[cfg(windows)]
fn system_config_path() -> PathBuf {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Lumacast").join("lumacast.toml")
}

#[cfg(not(windows))]
fn user_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("lumacast").join("lumacast.toml"))
}

/// Windows: `%APPDATA%\Lumacast\lumacast.toml`.
#[cfg(windows)]
fn user_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).filter(|p| p.is_absolute())?;
    Some(base.join("Lumacast").join("lumacast.toml"))
}

/// The user's config if it exists, else the system config if it exists, else the
/// user path (which `write_default_if_missing` can create). Inside Flatpak
/// `XDG_CONFIG_HOME` is `~/.var/app/<app id>/config`.
pub fn default_path() -> PathBuf {
    let user = user_config_path();
    if let Some(p) = user.as_ref().filter(|p| p.exists()) {
        return p.clone();
    }
    let system = system_config_path();
    if system.exists() {
        return system;
    }
    user.unwrap_or(system)
}

/// Writes the default config on first run so users have a file to edit.
pub fn write_default_if_missing(path: &Path) {
    if path.exists() {
        return;
    }
    let result = (|| -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = format!(
            "# LumaCast configuration (created on first run)\n\n{}",
            toml::to_string_pretty(&Config::default())?
        );
        std::fs::write(path, text)?;
        Ok(())
    })();
    match result {
        Ok(()) => tracing::info!(path = %path.display(), "wrote default config"),
        Err(e) => warn!(path = %path.display(), error = %e, "could not write default config"),
    }
}

impl Config {
    /// Writes the config (used by the Settings screen).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = format!("# LumaCast configuration\n\n{}", toml::to_string_pretty(self)?);
        // Written beside it, then swapped in: a full disk or a power cut can't leave half a file.
        let new = path.with_extension("toml.new");
        std::fs::write(&new, text)
            .and_then(|()| std::fs::rename(&new, path))
            .with_context(|| format!("writing {}", path.display()))
    }
}

pub fn load(path: &Path) -> Result<Config> {
    if !path.exists() {
        warn!(path = %path.display(), "config file not found, using defaults");
        return Ok(Config::default());
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    // Settings files from before the computer's name was added: give them the new default.
    if is_old_default(&cfg.receiver.name) {
        cfg.receiver.name = default_name();
    }
    if let Err(e) = cfg.wifi.radio.validate() {
        warn!(error = %e, "invalid [wifi.radio] settings, using the default ones");
        cfg.wifi.radio = RadioSettings::default();
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name_has_the_computer_name() {
        let name = default_name();
        assert!(name.ends_with("LumaCast"), "{name}");
        assert!(name.chars().count() <= 32, "{name}");
    }

    #[test]
    fn names_saved_as_lunacast_get_the_new_default() {
        assert!(is_old_default("LunaCast"));
        assert!(is_old_default("LumaCast"));
        let earlier = default_name().replace("LumaCast", "LunaCast");
        assert!(is_old_default(&earlier), "{earlier}");
        assert!(!is_old_default("Living room"));
    }

    #[test]
    fn default_config_roundtrips_through_toml() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(text.contains("band = \"5ghz\""), "{text}");
        assert!(text.contains("generation = \"wifi6\""));
        assert!(text.contains("width = \"80mhz\""));
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.wifi.radio, RadioSettings::default());
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../config/lumacast.example.toml");
        let cfg: Config = toml::from_str(text).unwrap();
        cfg.wifi.radio.validate().unwrap();
    }
}
