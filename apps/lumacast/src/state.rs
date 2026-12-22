//! Platform-independent UI state: screens, remote-control focus, settings rows.
//!
//! Slint only draws what this module describes, so the logic is shared by the
//! Linux app and the Android TV app and can be tested without a display.

use lumacast_receiver::config::{AdvertiseMode, Picture, Resolution, TextSize};
use lumacast_receiver::{Config, Status};
use wfd_core::AudioCodec;
use wifi_config::{Band, Generation, RadioError, RadioSettings, Width};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    AndroidTv,
    Linux,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Ready,
    Connecting,
    Casting,
    Settings,
}

impl Screen {
    pub fn index(self) -> i32 {
        match self {
            Screen::Ready => 0,
            Screen::Connecting => 1,
            Screen::Casting => 2,
            Screen::Settings => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Back,
}

/// What the app must do after a key or click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// The config changed: save it.
    Save,
    /// Leaving Settings after changes: restart the engine with the new config.
    Restart,
    Disconnect,
    /// Start (or restart) the timer that hides the casting controls.
    ArmOverlayTimer,
    Toast(String),
    /// Move keyboard focus into the name field.
    EditName,
    /// Return keyboard focus to the remote-control handler.
    FocusMain,
    SetFullscreen(bool),
    /// Linux: run the one-time setup (admin password) so phones can cast.
    EnablePhoneCasting,
    /// Android: start the discovery helper through the device's own Wireless debugging.
    StartHelper,
    /// Look at the Wi-Fi and LAN adapters again (a cable may have been plugged in).
    DetectHardware,
}

/// What the remote focuses on the main page while the settings panel is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyFocus {
    /// The hardware bar at the top (Enter folds it open and closed).
    Hardware,
    /// The receiver's name (Enter renames it).
    Name,
    /// The tab that opens the settings panel.
    Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A section title in the settings panel.
    Heading,
    /// A large on/off button at the top of the panel (keyboard & mouse, sound).
    Quick,
    Choice,
    /// A choice drawn as a slider (text size).
    Slider,
    Stepper,
    Toggle,
    Text,
    Card,
    /// Network adapters, as options: name, details, and selected while connected.
    Devices,
    /// A table of ticks and crosses (Wi-Fi capability).
    Capability,
    Note,
    KeyValue,
}

impl RowKind {
    pub fn name(self) -> &'static str {
        match self {
            RowKind::Heading => "heading",
            RowKind::Quick => "quick",
            RowKind::Choice => "choice",
            RowKind::Slider => "slider",
            RowKind::Stepper => "stepper",
            RowKind::Toggle => "toggle",
            RowKind::Text => "text",
            RowKind::Card => "card",
            RowKind::Devices => "devices",
            RowKind::Capability => "caps",
            RowKind::Note => "note",
            RowKind::KeyValue => "kv",
        }
    }

    pub fn focusable(self) -> bool {
        matches!(self, RowKind::Quick | RowKind::Choice | RowKind::Slider | RowKind::Stepper | RowKind::Toggle | RowKind::Text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowId {
    Name,
    Fullscreen,
    TextSize,
    Band,
    Channel,
    Generation,
    Width,
    Mode,
    Resolution,
    Picture,
    /// Linux and Windows: the window takes the picture's shape while casting.
    FitWindow,
    OwnReceiver,
    /// Linux and Windows: the log file for bug reports.
    Log,
    Fps,
    Latency,
    Audio,
    Uibc,
    /// Linux: phones (and Win+K) find this PC over Wi-Fi Direct.
    Phones,
    /// Android: the same, through the discovery helper.
    Helper,
    /// The network adapter table; Enter or a click folds it open and closed.
    Adapters,
    Static,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opt {
    pub label: String,
    pub enabled: bool,
    pub selected: bool,
    /// Why the option is unavailable (shown on hover/focus).
    pub reason: String,
    /// Table rows (the adapter table): one text per column.
    pub cells: Vec<String>,
}

impl Row {
    /// Rows the keyboard and remote can reach.
    pub fn focusable(&self) -> bool {
        self.kind.focusable()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: RowId,
    pub kind: RowKind,
    pub label: String,
    pub hint: String,
    pub options: Vec<Opt>,
    pub value: String,
    pub tag: String,
    pub on: bool,
}

impl Row {
    fn new(id: RowId, kind: RowKind, label: impl Into<String>) -> Self {
        Self {
            id,
            kind,
            label: label.into(),
            hint: String::new(),
            options: Vec::new(),
            value: String::new(),
            tag: String::new(),
            on: false,
        }
    }
    fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = h.into();
        self
    }
    fn value(mut self, v: impl Into<String>) -> Self {
        self.value = v.into();
        self
    }
    fn tag(mut self, t: impl Into<String>) -> Self {
        self.tag = t.into();
        self
    }
    fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    fn options(mut self, o: Vec<Opt>) -> Self {
        self.options = o;
        self
    }
}

/// Facts about the device shown on screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub address: Option<String>,
    /// "Wi-Fi" or "Ethernet" (the connection that carries the default route).
    pub link: Option<String>,
    pub host: String,
    pub version: String,
}

/// Whether Windows can see this receiver in Win+K (Android TV: depends on the helper;
/// Windows: on the PC's Wi-Fi Direct advertising).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WinK {
    /// Wi-Fi Direct advertising is being set up.
    Starting,
    /// The helper isn't running (it has to be started once after each TV restart).
    HelperNotRunning,
    Visible,
    /// Android: the Wi-Fi driver accepts the extra Wi-Fi Direct data; the helper isn't running yet.
    DriverReady,
    /// The TV can't advertise (old Android version or Wi-Fi driver); the reason is shown.
    Unsupported(String),
    /// Android: the helper couldn't be started from the app; says what to do.
    NotStarted(String),
    Failed(String),
}

impl WinK {
    pub fn chip(&self) -> String {
        match self {
            WinK::Visible => "Visible in Win + K".into(),
            WinK::Starting => "Win + K: starting…".into(),
            WinK::HelperNotRunning => "Phones & Win + K: switch on in Settings".into(),
            WinK::DriverReady => "Wi-Fi driver OK · switch on in Settings".into(),
            WinK::Unsupported(_) => "Win + K: not supported here".into(),
            WinK::NotStarted(_) => "Phones & Win + K: see Settings".into(),
            WinK::Failed(_) => "Win + K: not visible".into(),
        }
    }
}

/// Linux: whether phones and Win+K can find this PC (Wi-Fi Direct through wpa_supplicant).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phones {
    Starting,
    Ready,
    /// Switched off in Settings.
    Off,
    /// The one-time setup hasn't been done on this PC.
    NeedsSetup,
    /// The admin password prompt is open.
    SettingUp,
    /// Wi-Fi Direct isn't available here; the reason is shown.
    Unavailable(String),
}

impl Phones {
    pub fn chip(&self) -> String {
        match self {
            Phones::Ready => "Phones & Win + K can cast".into(),
            Phones::Starting | Phones::SettingUp => "Phones & Win + K: starting…".into(),
            Phones::Off => "Phones & Win + K: off".into(),
            Phones::NeedsSetup => "Phones & Win + K: switch on once in the settings panel".into(),
            Phones::Unavailable(_) => "Phones & Win + K: not available".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectingView {
    pub source: String,
    pub step: u8,
    /// Shown large while the sender waits for it to be typed in.
    pub pin: Option<String>,
}

pub struct UiState {
    pub platform: Platform,
    pub cfg: Config,
    pub device: DeviceInfo,
    pub screen: Screen,
    pub status: Status,
    pub last_error: Option<String>,
    pub connecting: ConnectingView,
    pub cast_stats: String,
    pub cast_source: String,
    /// Android TV only: Win+K visibility reported by the discovery helper.
    pub win_k: Option<WinK>,
    /// Linux only: whether phones can cast to this PC.
    pub phones: Option<Phones>,
    /// What the Wi-Fi adapter can do, once known.
    pub hardware: Option<WifiHardware>,
    /// Wi-Fi and LAN adapters, once known.
    pub adapters: Option<Vec<Adapter>>,
    /// Android: driver and firmware of the Wi-Fi chip, told by the helper.
    pub wifi_driver: Option<String>,
    /// Android: LAN interfaces with chip and driver, told by the helper. Chip or driver may be empty.
    pub lan_chips: Vec<(String, String, String)>,
    // Settings panel (Screen::Settings: the panel is open beside the main page)
    pub row: usize,
    pub ready_focus: ReadyFocus,
    pub about_open: bool,
    pub editing_name: bool,
    pub dirty: bool,
    // Casting
    pub overlay: bool,
    pub cast_button: usize,
}

const BANDS: [Band; 3] = [Band::Ghz2_4, Band::Ghz5, Band::Ghz6];
const GENERATIONS: [Generation; 4] = [Generation::Wifi4, Generation::Wifi5, Generation::Wifi6, Generation::Wifi7];
const WIDTHS: [Width; 5] = [Width::Mhz20, Width::Mhz40, Width::Mhz80, Width::Mhz160, Width::Mhz320];
const MODES: [AdvertiseMode; 2] = [AdvertiseMode::Listen, AdvertiseMode::Group];
const RESOLUTIONS: [Resolution; 2] = [Resolution::P720, Resolution::P1080];
const FPS: [u8; 2] = [30, 60];
const PICTURES: [Picture; 3] = [Picture::Whole, Picture::Trim, Picture::Fill];
const TEXT_SIZES: [TextSize; 3] = [TextSize::Small, TextSize::Medium, TextSize::Large];

fn band_label(b: Band) -> &'static str {
    match b {
        Band::Ghz2_4 => "2.4 GHz",
        Band::Ghz5 => "5 GHz",
        Band::Ghz6 => "6 GHz",
    }
}

fn gen_number(g: Generation) -> u8 {
    match g {
        Generation::Wifi4 => 4,
        Generation::Wifi5 => 5,
        Generation::Wifi6 => 6,
        Generation::Wifi7 => 7,
    }
}

/// Channels the group owner may start on (DFS channels excluded).
pub fn usable_channels(band: Band) -> Vec<u16> {
    wifi_config::channels(band).into_iter().filter(|c| !wifi_config::is_dfs(band, *c)).collect()
}

/// Why `generation` can't be used on `band`, if it can't.
fn generation_problem(radio: &RadioSettings, generation: Generation) -> Option<String> {
    let candidate = RadioSettings { generation, width: Width::Mhz20, channel: None, ..radio.clone() };
    match candidate.validate() {
        Err(RadioError::GenerationBand { .. }) => Some(match radio.band {
            Band::Ghz2_4 => "Wi-Fi 5 runs on 5 GHz only".into(),
            _ => format!("{} needs Wi-Fi 6 or newer", band_label(radio.band)),
        }),
        _ => None,
    }
}

/// Why `width` can't be used with the current band and generation, if it can't.
fn width_problem(radio: &RadioSettings, width: Width) -> Option<String> {
    let candidate = RadioSettings { width, channel: None, ..radio.clone() };
    match candidate.validate() {
        Err(RadioError::WidthBand { width, band }) => Some(format!("{width} MHz isn't available on {}", band_label(band))),
        Err(RadioError::WidthGeneration { width, required }) => Some(format!("{width} MHz needs {required} or newer")),
        _ => None,
    }
}

/// After a band or generation change, moves dependent settings to valid values.
pub fn fix_radio(radio: &mut RadioSettings) {
    if generation_problem(radio, radio.generation).is_some() {
        radio.generation = GENERATIONS
            .iter()
            .copied()
            .filter(|g| generation_problem(radio, *g).is_none())
            .find(|g| *g >= radio.generation)
            .or_else(|| GENERATIONS.iter().copied().filter(|g| generation_problem(radio, *g).is_none()).last())
            .unwrap_or(Generation::Wifi6);
    }
    if width_problem(radio, radio.width).is_some() {
        radio.width = WIDTHS.iter().rev().copied().find(|w| width_problem(radio, *w).is_none()).unwrap_or(Width::Mhz20);
    }
    if let Some(ch) = radio.channel {
        if !usable_channels(radio.band).contains(&ch) {
            radio.channel = None;
        }
    }
}

fn cycle<T: Copy + PartialEq>(values: &[T], current: T, dir: i32, allowed: impl Fn(T) -> bool) -> Option<T> {
    let pos = values.iter().position(|v| *v == current)? as i32;
    let mut i = pos + dir;
    while i >= 0 && (i as usize) < values.len() {
        let v = values[i as usize];
        if allowed(v) {
            return Some(v);
        }
        i += dir;
    }
    None
}

use lumacast_receiver::adapters::{Adapter, AdapterKind};
use lumacast_receiver::wifi_hardware::WifiHardware;

impl UiState {
    pub fn new(platform: Platform, cfg: Config, device: DeviceInfo) -> Self {
        Self {
            platform,
            cfg,
            device,
            screen: Screen::Ready,
            status: Status::Starting,
            last_error: None,
            connecting: ConnectingView { source: String::new(), step: 0, pin: None },
            cast_stats: String::new(),
            cast_source: String::new(),
            win_k: match platform {
                Platform::AndroidTv => Some(WinK::HelperNotRunning),
                Platform::Windows => Some(WinK::Starting),
                Platform::Linux => None,
            },
            phones: (platform == Platform::Linux).then_some(Phones::Starting),
            hardware: None,
            adapters: None,
            wifi_driver: None,
            lan_chips: Vec::new(),
            row: 0,
            ready_focus: ReadyFocus::Panel,
            about_open: false,
            editing_name: false,
            dirty: false,
            overlay: true,
            cast_button: 1,
        }
    }

    fn device_word(&self) -> &'static str {
        match self.platform {
            Platform::AndroidTv => "TV",
            Platform::Linux => "computer",
            Platform::Windows => "PC",
        }
    }

    // ------------------------------------------------------------ status

    pub fn apply_status(&mut self, status: Status) -> Vec<Effect> {
        let mut fx = Vec::new();
        match &status {
            Status::Starting => {}
            Status::Ready { address, last_error, .. } => {
                self.device.address = address.clone();
                self.last_error = last_error.clone();
                if matches!(self.screen, Screen::Connecting | Screen::Casting) {
                    self.screen = Screen::Ready;
                    // Settings changed before a cast started apply now.
                    if std::mem::take(&mut self.dirty) {
                        fx.push(Effect::Restart);
                    }
                }
            }
            Status::Connecting { source, step } => {
                self.connecting = ConnectingView { source: source.clone(), step: *step, pin: None };
                if self.editing_name {
                    self.editing_name = false;
                    fx.push(Effect::FocusMain);
                }
                self.about_open = false;
                self.screen = Screen::Connecting;
                self.last_error = None;
            }
            Status::ShowPin { source, pin } => {
                self.connecting = ConnectingView { source: source.clone(), step: 0, pin: Some(pin.clone()) };
                if self.editing_name {
                    self.editing_name = false;
                    fx.push(Effect::FocusMain);
                }
                self.about_open = false;
                // The PIN must be seen even when the settings are open.
                self.screen = Screen::Connecting;
                self.last_error = None;
            }
            Status::Casting(info) => {
                self.cast_source = info.source.clone();
                let video = info
                    .video
                    .map(|v| format!("{}×{} · {} fps", v.width, v.height, v.fps))
                    .unwrap_or_else(|| "video".into());
                let audio = match info.audio {
                    Some(AudioCodec::Aac) => "AAC",
                    Some(AudioCodec::Lpcm) => "LPCM",
                    Some(AudioCodec::Ac3) => "AC-3",
                    None => "no sound",
                };
                self.cast_stats = format!("{video} · H.264 · {audio} · {} ms", self.cfg.video.latency_ms);
                #[cfg(target_os = "linux")]
                if let Some(link) = lumacast_receiver::wifi_link::p2p_links().ok().and_then(|l| l.into_iter().next()) {
                    tracing::info!(%link, "Wi-Fi Direct link");
                    self.cast_stats.push_str(&format!(" · {} MHz wide", link.width_mhz));
                }
                self.screen = Screen::Casting;
                self.overlay = true;
                self.cast_button = 1;
                fx.push(Effect::ArmOverlayTimer);
            }
            Status::Failed(e) => {
                self.last_error = Some(e.clone());
                if self.screen != Screen::Settings {
                    self.screen = Screen::Ready;
                }
            }
        }
        self.status = status;
        fx
    }

    // ------------------------------------------------------------ keys

    pub fn key(&mut self, key: Key) -> Vec<Effect> {
        if self.about_open {
            self.about_open = false;
            return vec![];
        }
        if self.editing_name {
            // Only Back/Up/Down reach us while typing (the text field takes the rest).
            self.editing_name = false;
            return vec![Effect::FocusMain];
        }
        match self.screen {
            Screen::Ready => self.ready_key(key),
            Screen::Connecting => match key {
                Key::Enter | Key::Back => vec![Effect::Disconnect],
                _ => vec![],
            },
            Screen::Casting => self.casting_key(key),
            Screen::Settings => self.settings_key(key),
        }
    }

    /// The main page with the panel closed: up and down move between the hardware bar, the
    /// name and the panel's tab; Enter uses the focused one, right opens the panel.
    fn ready_key(&mut self, key: Key) -> Vec<Effect> {
        use ReadyFocus::*;
        match key {
            Key::Up => {
                self.ready_focus = match self.ready_focus {
                    Panel => Name,
                    _ => Hardware,
                };
                vec![]
            }
            Key::Down => {
                self.ready_focus = match self.ready_focus {
                    Hardware => Name,
                    _ => Panel,
                };
                vec![]
            }
            Key::Right => self.open_settings(),
            Key::Back if self.cfg.ui.adapters_open => self.toggle_hardware(),
            Key::Enter => match self.ready_focus {
                Hardware => self.toggle_hardware(),
                Name => self.start_rename(),
                Panel => self.open_settings(),
            },
            _ => vec![],
        }
    }

    /// Opens the settings panel beside the main page, on its first row.
    pub fn open_settings(&mut self) -> Vec<Effect> {
        self.screen = Screen::Settings;
        self.ready_focus = ReadyFocus::Panel;
        self.row = self.focusable_rows().first().copied().unwrap_or(0);
        vec![Effect::DetectHardware]
    }

    /// Closes the panel; changed settings restart the receiver now.
    pub fn close_settings(&mut self) -> Vec<Effect> {
        if self.screen == Screen::Settings {
            self.screen = Screen::Ready;
        }
        if std::mem::take(&mut self.dirty) {
            vec![Effect::Restart]
        } else {
            vec![]
        }
    }

    /// Folds the hardware bar at the top open or closed, and remembers it.
    pub fn toggle_hardware(&mut self) -> Vec<Effect> {
        self.cfg.ui.adapters_open = !self.cfg.ui.adapters_open;
        let mut fx = vec![Effect::Save];
        if self.cfg.ui.adapters_open {
            fx.push(Effect::DetectHardware);
        }
        fx
    }

    /// The name on the main page becomes editable (the pencil, a click on the name, or Enter).
    pub fn start_rename(&mut self) -> Vec<Effect> {
        if matches!(self.screen, Screen::Connecting | Screen::Casting) {
            return vec![];
        }
        self.editing_name = true;
        self.ready_focus = ReadyFocus::Name;
        vec![Effect::EditName]
    }

    pub fn cancel_rename(&mut self) -> Vec<Effect> {
        self.editing_name = false;
        vec![Effect::FocusMain]
    }

    pub fn set_about(&mut self, open: bool) {
        self.about_open = open;
    }

    fn casting_key(&mut self, key: Key) -> Vec<Effect> {
        if !self.overlay {
            self.overlay = true;
            return vec![Effect::ArmOverlayTimer];
        }
        match key {
            Key::Left => self.cast_button = 0,
            Key::Right => self.cast_button = 1,
            Key::Back => {
                self.overlay = false;
                return vec![];
            }
            Key::Enter => {
                return if self.cast_button == 1 {
                    vec![Effect::Disconnect]
                } else {
                    self.cfg.input.uibc = !self.cfg.input.uibc;
                    let msg = if self.cfg.input.uibc {
                        "Keyboard and mouse control turns on from the next connection"
                    } else {
                        "Keyboard and mouse control turns off from the next connection"
                    };
                    vec![Effect::Save, Effect::Toast(msg.into()), Effect::ArmOverlayTimer]
                };
            }
            _ => {}
        }
        vec![Effect::ArmOverlayTimer]
    }

    pub fn hide_overlay(&mut self) {
        if self.screen == Screen::Casting {
            self.overlay = false;
        }
    }

    fn focusable_rows(&self) -> Vec<usize> {
        self.rows().iter().enumerate().filter(|(_, r)| r.focusable()).map(|(i, _)| i).collect()
    }

    /// The open panel: up and down move between rows, left and right change the focused row,
    /// Enter switches or moves on, Back closes the panel.
    fn settings_key(&mut self, key: Key) -> Vec<Effect> {
        if key == Key::Back {
            return self.close_settings();
        }
        let rows = self.rows();
        let focusable = self.focusable_rows();
        let pos = match focusable.iter().position(|r| *r == self.row) {
            Some(p) => p,
            None => {
                self.row = focusable.first().copied().unwrap_or(0);
                return vec![];
            }
        };
        let row = rows[self.row].clone();
        match key {
            Key::Up => {
                if pos > 0 {
                    self.row = focusable[pos - 1];
                }
                vec![]
            }
            Key::Down => {
                if pos + 1 < focusable.len() {
                    self.row = focusable[pos + 1];
                }
                vec![]
            }
            Key::Left | Key::Right => {
                let dir = if key == Key::Left { -1 } else { 1 };
                match row.kind {
                    RowKind::Choice | RowKind::Slider | RowKind::Stepper => {
                        if self.change(row.id, dir) {
                            self.changed()
                        } else {
                            vec![]
                        }
                    }
                    RowKind::Toggle | RowKind::Quick if (dir < 0) == row.on => self.toggle_row(row.id),
                    _ => vec![],
                }
            }
            Key::Enter => match row.kind {
                RowKind::Toggle | RowKind::Quick => self.toggle_row(row.id),
                RowKind::Choice | RowKind::Slider | RowKind::Stepper => {
                    if self.change(row.id, 1) {
                        self.changed()
                    } else {
                        vec![]
                    }
                }
                _ => vec![],
            },
            Key::Back => vec![],
        }
    }

    fn changed(&mut self) -> Vec<Effect> {
        let id = self.rows().get(self.row).map(|r| r.id).unwrap_or(RowId::Static);
        // The text size shows at once and needs no restart.
        if id != RowId::TextSize {
            self.dirty = true;
        }
        vec![Effect::Save]
    }

    /// The text size in use: Auto is medium on a PC and large on a TV, read from across the room.
    pub fn text_size(&self) -> TextSize {
        match (self.cfg.ui.text_size, self.platform) {
            (TextSize::Auto, Platform::AndroidTv) => TextSize::Large,
            (TextSize::Auto, _) => TextSize::Medium,
            (size, _) => size,
        }
    }

    // ------------------------------------------------------------ clicks

    pub fn click_row(&mut self, index: usize) -> Vec<Effect> {
        let rows = self.rows();
        let Some(row) = rows.get(index) else { return vec![] };
        if !row.focusable() {
            return vec![];
        }
        self.row = index;
        match row.kind {
            RowKind::Toggle | RowKind::Quick => self.toggle_row(row.id),
            _ => vec![],
        }
    }

    pub fn click_option(&mut self, index: usize, option: usize) -> Vec<Effect> {
        let rows = self.rows();
        let Some(row) = rows.get(index) else { return vec![] };
        if row.options.get(option).map_or(true, |o| !o.enabled) {
            return vec![];
        }
        self.row = index;
        self.set_option(row.id, option);
        self.changed()
    }

    pub fn click_step(&mut self, index: usize, dir: i32) -> Vec<Effect> {
        let rows = self.rows();
        let Some(row) = rows.get(index) else { return vec![] };
        self.row = index;
        if self.change(row.id, dir) {
            self.changed()
        } else {
            vec![]
        }
    }

    pub fn click_cast_button(&mut self, button: usize) -> Vec<Effect> {
        self.cast_button = button.min(1);
        self.overlay = true;
        self.casting_key(Key::Enter)
    }

    pub fn name_entered(&mut self, text: &str) -> Vec<Effect> {
        self.editing_name = false;
        let name: String = text.trim().chars().take(32).collect();
        let mut fx = vec![Effect::FocusMain];
        if !name.is_empty() && name != self.cfg.receiver.name {
            self.cfg.receiver.name = name;
            fx.push(Effect::Save);
            // With the panel closed nothing else is pending: the new name applies at once.
            if self.screen == Screen::Settings {
                self.dirty = true;
            } else {
                fx.push(Effect::Restart);
            }
        }
        fx
    }

    // ------------------------------------------------------------ edits

    /// Moves a choice/stepper row by `dir`; false if it was already at the end.
    fn change(&mut self, id: RowId, dir: i32) -> bool {
        let radio = self.cfg.wifi.radio.clone();
        match id {
            RowId::Band => match cycle(&BANDS, radio.band, dir, |b| self.band_problem(b).is_none()) {
                Some(b) => {
                    self.cfg.wifi.radio.band = b;
                    fix_radio(&mut self.cfg.wifi.radio);
                    self.limit_radio();
                    true
                }
                None => false,
            },
            RowId::Generation => match cycle(&GENERATIONS, radio.generation, dir, |g| self.generation_limit(g).is_none() && generation_problem(&radio, g).is_none()) {
                Some(g) => {
                    self.cfg.wifi.radio.generation = g;
                    fix_radio(&mut self.cfg.wifi.radio);
                    true
                }
                None => false,
            },
            RowId::Width => match cycle(&WIDTHS, radio.width, dir, |w| width_problem(&radio, w).is_none()) {
                Some(w) => {
                    self.cfg.wifi.radio.width = w;
                    true
                }
                None => false,
            },
            RowId::Channel => {
                // Wraps around: Automatic, then every usable channel.
                let mut list: Vec<Option<u16>> = vec![None];
                list.extend(usable_channels(radio.band).into_iter().map(Some));
                let pos = list.iter().position(|c| *c == radio.channel).unwrap_or(0) as i32;
                let len = list.len() as i32;
                self.cfg.wifi.radio.channel = list[((pos + dir).rem_euclid(len)) as usize];
                true
            }
            RowId::Mode => match cycle(&MODES, self.cfg.wifi.advertise_mode, dir, |_| true) {
                Some(m) => {
                    self.cfg.wifi.advertise_mode = m;
                    true
                }
                None => false,
            },
            RowId::Resolution => match cycle(&RESOLUTIONS, self.cfg.video.max_resolution, dir, |_| true) {
                Some(r) => {
                    self.cfg.video.max_resolution = r;
                    true
                }
                None => false,
            },
            RowId::TextSize => match cycle(&TEXT_SIZES, self.text_size(), dir, |_| true) {
                Some(t) => {
                    self.cfg.ui.text_size = t;
                    true
                }
                None => false,
            },
            RowId::Picture => match cycle(&PICTURES, self.cfg.video.picture, dir, |_| true) {
                Some(p) => {
                    self.cfg.video.picture = p;
                    true
                }
                None => false,
            },
            RowId::Fps => match cycle(&FPS, self.cfg.video.max_fps, dir, |_| true) {
                Some(f) => {
                    self.cfg.video.max_fps = f;
                    true
                }
                None => false,
            },
            RowId::Latency => {
                let next = (self.cfg.video.latency_ms as i32 + dir * 20).clamp(40, 300) as u32;
                let moved = next != self.cfg.video.latency_ms;
                self.cfg.video.latency_ms = next;
                moved
            }
            _ => false,
        }
    }

    fn set_option(&mut self, id: RowId, option: usize) {
        match id {
            RowId::Band => {
                self.cfg.wifi.radio.band = BANDS[option.min(2)];
                fix_radio(&mut self.cfg.wifi.radio);
                self.limit_radio();
            }
            RowId::Generation => {
                self.cfg.wifi.radio.generation = GENERATIONS[option.min(3)];
                fix_radio(&mut self.cfg.wifi.radio);
            }
            RowId::Width => self.cfg.wifi.radio.width = WIDTHS[option.min(4)],
            RowId::Mode => self.cfg.wifi.advertise_mode = MODES[option.min(1)],
            RowId::Resolution => self.cfg.video.max_resolution = RESOLUTIONS[option.min(1)],
            RowId::Picture => self.cfg.video.picture = PICTURES[option.min(2)],
            RowId::TextSize => self.cfg.ui.text_size = TEXT_SIZES[option.min(2)],
            RowId::Fps => self.cfg.video.max_fps = FPS[option.min(1)],
            _ => {}
        }
    }

    fn toggle_row(&mut self, id: RowId) -> Vec<Effect> {
        if id == RowId::Helper {
            return self.start_helper();
        }
        if id == RowId::Phones {
            return self.toggle_phones();
        }
        self.toggle(id);
        self.changed()
    }

    /// Off/on is a setting (applied when Settings closes); the first time on a PC it
    /// needs the one-time setup instead.
    /// Linux, first start: run the one-time setup without making the user look for it.
    /// Asks on its own only once; afterwards the Settings switch does it.
    pub fn first_phone_setup(&mut self) -> Vec<Effect> {
        if self.phones != Some(Phones::NeedsSetup) || self.cfg.ui.phones_asked {
            return vec![];
        }
        self.cfg.ui.phones_asked = true;
        let mut fx = vec![Effect::Save];
        fx.extend(self.toggle_phones());
        fx
    }

    fn toggle_phones(&mut self) -> Vec<Effect> {
        match self.phones {
            Some(Phones::NeedsSetup) => {
                self.phones = Some(Phones::SettingUp);
                vec![Effect::EnablePhoneCasting]
            }
            Some(Phones::SettingUp) | None => vec![],
            Some(_) => {
                let on = !self.cfg.wifi.p2p_advertise;
                self.cfg.wifi.p2p_advertise = on;
                self.phones = Some(if on { Phones::Starting } else { Phones::Off });
                self.changed()
            }
        }
    }

    fn start_helper(&mut self) -> Vec<Effect> {
        match self.win_k {
            // Running, starting, or impossible: nothing to start.
            Some(WinK::Visible | WinK::Starting | WinK::Unsupported(_)) | None => vec![],
            Some(_) => {
                self.win_k = Some(WinK::Starting);
                vec![Effect::StartHelper]
            }
        }
    }

    fn toggle(&mut self, id: RowId) {
        match id {
            RowId::Audio => self.cfg.audio.enabled = !self.cfg.audio.enabled,
            RowId::Uibc => self.cfg.input.uibc = !self.cfg.input.uibc,
            RowId::Fullscreen => self.cfg.ui.fullscreen = !self.cfg.ui.fullscreen,
            RowId::FitWindow => self.cfg.ui.fit_window = !self.cfg.ui.fit_window,
            RowId::OwnReceiver => self.cfg.receiver.windows_own = !self.cfg.receiver.windows_own,
            RowId::Log => self.cfg.ui.log = !self.cfg.ui.log,
            _ => {}
        }
    }

    // ------------------------------------------------------------ rows

    /// The settings panel, top to bottom: the two quick switches, then Network, Picture and
    /// Display. Everything the app lets you set is here, except the name (on the main page)
    /// and full screen (its own button).
    pub fn rows(&self) -> Vec<Row> {
        let cfg = &self.cfg;
        let radio = &cfg.wifi.radio;
        let mut rows = vec![
            Row::new(RowId::Uibc, RowKind::Quick, "Keyboard & mouse").hint("From the next connection").on(cfg.input.uibc),
            Row::new(RowId::Audio, RowKind::Quick, "Sound").on(cfg.audio.enabled),
            Row::new(RowId::Static, RowKind::Heading, "Network"),
        ];
        if self.platform == Platform::Windows {
            rows.push(
                Row::new(RowId::OwnReceiver, RowKind::Toggle, "LumaCast's own receiver")
                    .hint("Experimental. Off: Windows' receiver")
                    .on(cfg.receiver.windows_own),
            );
        }
        if let Some(phones) = &self.phones {
            let hint = match phones {
                Phones::Ready => "Phones and Windows PCs list this PC",
                Phones::Starting | Phones::SettingUp => "Starting…",
                Phones::Off => "Off",
                Phones::NeedsSetup => "Asks for your password once",
                Phones::Unavailable(_) => "Not available on this PC",
            };
            rows.push(
                Row::new(RowId::Phones, RowKind::Toggle, "Phones & Win + K")
                    .hint(hint)
                    .on(matches!(phones, Phones::Ready | Phones::Starting)),
            );
        }
        if let (Platform::AndroidTv, Some(win_k)) = (self.platform, &self.win_k) {
            let hint = match win_k {
                WinK::Visible => "Phones and Windows PCs can find this device",
                WinK::Starting => "Starting…",
                WinK::Unsupported(_) => "Not available on this device",
                _ => "Needs Wireless debugging",
            };
            rows.push(
                Row::new(RowId::Helper, RowKind::Toggle, "Phones & Win + K")
                    .hint(hint)
                    .on(matches!(win_k, WinK::Visible | WinK::Starting)),
            );
        }
        // Only when something needs doing: what Wi-Fi Direct is waiting for.
        if let Some(card) = self.win_k_card().filter(|_| self.win_k != Some(WinK::Visible)).or_else(|| self.phones_card()) {
            rows.push(Row::new(RowId::Static, RowKind::Note, card.label).value(card.value));
        }
        if self.platform == Platform::Linux {
            let channel_value = match radio.channel {
                Some(c) => c.to_string(),
                None => "Automatic".into(),
            };
            let channel_tag = match radio.channel {
                Some(c) => format!("{} MHz", wifi_config::freq_mhz(radio.band, c).unwrap_or_default()),
                None => format!("uses {}", wifi_config::default_channel(radio.band)),
            };
            rows.extend([
                Row::new(RowId::Mode, RowKind::Choice, "Be visible by").options(vec![
                    opt("Answering searches", cfg.wifi.advertise_mode == AdvertiseMode::Listen, None),
                    opt("Always broadcasting", cfg.wifi.advertise_mode == AdvertiseMode::Group, None),
                ]),
                Row::new(RowId::Band, RowKind::Choice, "Band").options(
                    BANDS.iter().map(|b| opt(band_label(*b), *b == radio.band, self.band_problem(*b))).collect(),
                ),
                Row::new(RowId::Channel, RowKind::Stepper, "Channel").value(channel_value).tag(channel_tag),
                Row::new(RowId::Width, RowKind::Choice, "Channel width").hint("Win + K; phones get 20 MHz").options(
                    WIDTHS.iter().map(|w| opt(&format!("{} MHz", w.mhz()), *w == radio.width, width_problem(radio, *w))).collect(),
                ),
                Row::new(RowId::Generation, RowKind::Choice, "Wi-Fi generation").options(
                    GENERATIONS
                        .iter()
                        .map(|g| opt(&format!("Wi-Fi {}", gen_number(*g)), *g == radio.generation, self.generation_limit(*g).or_else(|| generation_problem(radio, *g))))
                        .collect(),
                ),
                Row::new(RowId::Static, RowKind::KeyValue, "Wi-Fi Direct now")
                    .value(p2p_link_now().unwrap_or_else(|| "no phone connected".into())),
            ]);
        } else {
            // Windows and Android TV form Wi-Fi Direct links themselves: apps can't choose
            // the band, channel, generation or width, so don't offer choices that do nothing.
            let manager = if self.platform == Platform::Windows { "Windows" } else { "Android TV" };
            rows.push(Row::new(RowId::Static, RowKind::Note, "").value(format!(
                "{manager} chooses Wi-Fi Direct's band, channel, generation and width itself. For the best picture, cast over your network (LAN)."
            )));
        }
        let latency_tag = match cfg.video.latency_ms {
            0..=60 => "lowest lag",
            200.. => "smoothest",
            _ => "balanced",
        };
        rows.extend([
            Row::new(RowId::Static, RowKind::Heading, "Picture"),
            Row::new(RowId::Picture, RowKind::Choice, "Picture")
                .hint(match cfg.video.picture {
                    Picture::Whole => "Black bars included",
                    Picture::Trim => "No black bars, whole picture",
                    Picture::Fill => "No black bars, edges cut off",
                })
                .options(vec![
                    opt("As sent", cfg.video.picture == Picture::Whole, None),
                    opt("No bars", cfg.video.picture == Picture::Trim, None),
                    opt("Fill", cfg.video.picture == Picture::Fill, None),
                ]),
            Row::new(RowId::Resolution, RowKind::Choice, "Resolution").options(vec![
                opt("720p", cfg.video.max_resolution == Resolution::P720, None),
                opt("1080p", cfg.video.max_resolution == Resolution::P1080, None),
            ]),
            Row::new(RowId::Fps, RowKind::Choice, "Frame rate")
                .options(FPS.iter().map(|f| opt(&format!("{f} fps"), *f == cfg.video.max_fps, None)).collect()),
            Row::new(RowId::Latency, RowKind::Stepper, "Delay").value(format!("{} ms", cfg.video.latency_ms)).tag(latency_tag),
        ]);
        if self.platform != Platform::AndroidTv {
            rows.push(Row::new(RowId::FitWindow, RowKind::Toggle, "Window fits picture").hint("Tall for an upright phone").on(cfg.ui.fit_window));
        }
        let size = self.text_size();
        rows.extend([
            Row::new(RowId::Static, RowKind::Heading, "Display"),
            Row::new(RowId::TextSize, RowKind::Slider, "Text size").options(
                [("Small", TextSize::Small), ("Medium", TextSize::Medium), ("Large", TextSize::Large)]
                    .iter()
                    .map(|(label, t)| opt(label, *t == size, None))
                    .collect(),
            ),
        ]);
        #[cfg(not(target_os = "android"))]
        if self.platform != Platform::AndroidTv {
            let hint = if cfg.ui.log { crate::logging::path_label() } else { "For bug reports".into() };
            rows.push(Row::new(RowId::Log, RowKind::Toggle, "Log file").hint(hint).on(cfg.ui.log));
        }
        rows
    }

    /// The hardware bar folded open: every network adapter, then what the Wi-Fi chip can do.
    pub fn hardware_rows(&self) -> Vec<Row> {
        vec![self.adapters_card(), self.wifi_capability_card()]
    }

    /// The folded hardware bar: a tick or cross for what matters to casting.
    /// None: not known yet.
    pub fn hardware_ticks(&self) -> Vec<(String, Option<bool>)> {
        let mut ticks = Vec::new();
        match self.hardware {
            Some(hw) => {
                ticks.push(("Wi-Fi Direct".into(), hw.wifi_direct));
                ticks.push(("5 GHz".into(), hw.ghz5));
                ticks.push(("6 GHz".into(), hw.ghz6));
                if let Some(g) = hw.generation {
                    ticks.push((format!("Wi-Fi {g}"), Some(true)));
                }
            }
            None if self.adapters.as_ref().is_some_and(|a| !a.iter().any(|a| a.kind == AdapterKind::WiFi)) => {
                ticks.push(("Wi-Fi".into(), Some(false)));
            }
            None => ticks.push(("Checking Wi-Fi…".into(), None)),
        }
        let lan: Vec<&Adapter> = self.adapters.iter().flatten().filter(|a| a.kind == AdapterKind::Lan).collect();
        let fastest = lan.iter().filter(|a| a.connected).filter_map(|a| a.mbps.or(a.max_mbps)).max();
        match (lan.is_empty(), lan.iter().any(|a| a.connected), fastest) {
            _ if self.adapters.is_none() => {}
            (true, _, _) => ticks.push(("LAN".into(), Some(false))),
            (false, true, Some(mbps)) => ticks.push((format!("LAN {}", speed(mbps)), Some(true))),
            (false, true, None) => ticks.push(("LAN".into(), Some(true))),
            (false, false, _) => ticks.push(("LAN not connected".into(), None)),
        }
        ticks
    }

    /// The thin strip shown while the panel is closed: the current settings, one short item each.
    pub fn overview(&self) -> Vec<String> {
        let cfg = &self.cfg;
        let mut items = Vec::new();
        if self.platform == Platform::Linux {
            let radio = &cfg.wifi.radio;
            items.push(band_label(radio.band).to_string());
            items.push(radio.channel.map_or("ch auto".to_string(), |c| format!("ch {c}")));
            items.push(format!("{} MHz", radio.width.mhz()));
            items.push(format!("Wi-Fi {}", gen_number(radio.generation)));
        }
        items.push(
            match cfg.video.picture {
                Picture::Whole => "As sent",
                Picture::Trim => "No bars",
                Picture::Fill => "Fill",
            }
            .into(),
        );
        items.push(
            match cfg.video.max_resolution {
                Resolution::P720 => "720p",
                Resolution::P1080 => "1080p",
            }
            .into(),
        );
        items.push(format!("{} fps", cfg.video.max_fps));
        items.push(format!("{} ms", cfg.video.latency_ms));
        items
    }

    /// The About box (the version number at the bottom left): versions, codecs and credits.
    pub fn about_rows(&self) -> Vec<Row> {
                let mut rows = vec![
                Row::new(RowId::Static, RowKind::KeyValue, "Address")
                    .value(self.device.address.clone().unwrap_or_else(|| "not connected".into())),
                Row::new(RowId::Static, RowKind::KeyValue, "Host name").value(&self.device.host),
                Row::new(RowId::Static, RowKind::KeyValue, "Cast mode").value("Over your network (MICE), Wi-Fi Direct fallback"),
                Row::new(RowId::Static, RowKind::KeyValue, "Video").value(match self.platform {
                    Platform::AndroidTv => "H.264 up to 1080p60 (Android's decoder)",
                    Platform::Windows if cfg_own(self) => "H.264 up to 1080p60, decoded by Cisco's OpenH264",
                    Platform::Windows => "H.264, decoded by Windows (licensed by Microsoft)",
                    Platform::Linux => "H.264 up to 1080p60, decoded by Cisco's OpenH264",
                }),
                Row::new(RowId::Static, RowKind::KeyValue, "Sound").value(match self.platform {
                    Platform::Windows if !cfg_own(self) => "Decoded by Windows (licensed by Microsoft)",
                    _ => "LPCM or AAC-LC, 48 kHz stereo (royalty-free)",
                }),
                Row::new(RowId::Static, RowKind::KeyValue, "App").value(match self.platform {
                    Platform::AndroidTv => "Android TV app",
                    Platform::Linux if std::env::var_os("APPIMAGE").is_some() => "Linux (AppImage)",
                    Platform::Linux => "Linux (Flatpak)",
                    Platform::Windows => "Windows app",
                }),
                ];
                if self.platform == Platform::Linux || cfg_own(self) {
                    // Required credit for Cisco's binary (packaging/openh264).
                    rows.push(Row::new(RowId::Static, RowKind::Note, "").value("OpenH264 Video Codec provided by Cisco Systems, Inc."));
                }
                rows.push(Row::new(RowId::Static, RowKind::Note, "").value(match self.platform {
                    Platform::Windows if cfg_own(self) => "Own receiver: the method was found by castaway (MIT). Also uses Symphonia (AAC-LC, MPL-2.0), Slint and the Inter font (OFL). Free and open source.",
                    Platform::Windows => "Uses Windows' own Miracast receiver, Slint and the Inter font (OFL). Free and open source.",
                    _ => "Also uses Symphonia (AAC-LC, MPL-2.0), Slint and the Inter font (OFL). Free and open source.",
                }));
                rows
    }

    // ------------------------------------------------------------ ready screen

    /// Small notes under the instructions: only what needs attention (Wi-Fi Direct still starting,
    /// switched off or failing), then keyboard and mouse. Working Wi-Fi Direct shows as the
    /// Win + K and phone lines instead, so it isn't repeated here.
    pub fn ready_chips(&self) -> Vec<String> {
        let mut chips = Vec::new();
        match (&self.win_k, &self.phones) {
            (Some(WinK::Visible), _) | (None, Some(Phones::Ready)) | (None, None) => {}
            (Some(w), _) => chips.push(w.chip()),
            (None, Some(p)) => chips.push(p.chip()),
        }
        chips
    }

    /// Whether this device's keyboard and mouse may control the casting PC.
    pub fn keyboard_mouse_on(&self) -> bool {
        self.cfg.input.uibc && self.platform != Platform::AndroidTv
    }

    /// Whether phones and Win + K can find this device over Wi-Fi Direct (or are about to).
    /// False hides those instructions on the home screen.
    pub fn wifi_direct_works(&self) -> bool {
        if self.hardware.is_some_and(|h| h.wifi_direct == Some(false)) {
            return false;
        }
        match (&self.win_k, &self.phones) {
            (Some(w), _) => matches!(w, WinK::Visible | WinK::Starting),
            (None, Some(p)) => matches!(p, Phones::Ready | Phones::Starting),
            (None, None) => true,
        }
    }

    /// Android TV and Windows: whether, and how, this receiver appears in Win+K.
    fn win_k_card(&self) -> Option<Row> {
        let windows = self.platform == Platform::Windows;
        let device = self.device_word();
        let text = match self.win_k.as_ref()? {
            WinK::Visible => format!("Windows PCs nearby list this {device} in Win + K. Casting then runs over your network (Wi-Fi or Ethernet), so the PC stays on its Wi-Fi."),
            WinK::Starting if !windows => "Follow the steps on screen. If Android asks for a pairing code, open Wireless debugging > Pair device with pairing code and type the code into LumaCast's notification.".into(),
            WinK::NotStarted(why) => format!("{why} Then switch on Phones & Win + K again."),
            WinK::Starting => format!("Setting up Wi-Fi Direct so Windows PCs nearby can find this {device}."),
            WinK::HelperNotRunning | WinK::DriverReady => format!(
                "{}Turn on Developer options and Wireless debugging on this device, then switch on Phones & Win + K above. Do it again after each restart; the pairing code is only needed the first time. Keep Wi-Fi switched on. With a PC, start-helper.cmd {} does the same.",
                if self.win_k == Some(WinK::DriverReady) { "This device's Wi-Fi driver supports this. " } else { "" },
                self.device.address.as_deref().unwrap_or("<TV address>")
            ),
            WinK::Unsupported(why) if windows => format!("This PC can't appear in Win + K: {why}. GNOME Network Displays can still cast to it over your network."),
            WinK::Unsupported(why) => format!("Phones and Win + K can't find this TV: {why}. Linux PCs can still cast to it over your network with GNOME Network Displays."),
            WinK::Failed(why) if windows => format!("Windows PCs can't see this PC in Win + K yet: {why}. Keep Wi-Fi switched on, even on Ethernet: Windows finds receivers by Wi-Fi."),
            WinK::Failed(why) => format!("The helper is running but Windows can't see this TV yet: {why}. Check that Wi-Fi is switched on."),
        };
        Some(Row::new(RowId::Static, RowKind::Card, "Visible in Win + K").value(text))
    }

    /// Why this device's adapter can't use `band`, if it can't.
    fn band_problem(&self, band: Band) -> Option<String> {
        let supported = match band {
            Band::Ghz2_4 => None,
            Band::Ghz5 => self.hardware?.ghz5,
            Band::Ghz6 => self.hardware?.ghz6,
        };
        (supported == Some(false)).then(|| format!("This device's Wi-Fi has no {}", band_label(band)))
    }

    /// Why this device's adapter can't use `generation`, if it can't.
    fn generation_limit(&self, generation: Generation) -> Option<String> {
        let newest = self.hardware?.generation?;
        (gen_number(generation) > newest).then(|| format!("This device's Wi-Fi goes up to Wi-Fi {newest}"))
    }

    /// Stores what the adapter can do and moves saved settings it can't use to ones it can.
    pub fn set_hardware(&mut self, hardware: WifiHardware) -> Vec<Effect> {
        self.hardware = Some(hardware);
        if !self.limit_radio() {
            return vec![];
        }
        // Only the Linux receiver sets up Wi-Fi Direct from these settings.
        match self.platform {
            Platform::Linux => vec![Effect::Save, Effect::Restart],
            _ => vec![Effect::Save],
        }
    }

    /// True if something had to change.
    fn limit_radio(&mut self) -> bool {
        let before = self.cfg.wifi.radio.clone();
        if self.band_problem(before.band).is_some() {
            let band = BANDS.iter().rev().copied().find(|b| self.band_problem(*b).is_none()).unwrap_or(Band::Ghz2_4);
            self.cfg.wifi.radio.band = band;
            self.cfg.wifi.radio.channel = None;
        }
        let radio = self.cfg.wifi.radio.clone();
        if self.generation_limit(radio.generation).is_some() {
            let best = GENERATIONS
                .iter()
                .rev()
                .copied()
                .find(|g| self.generation_limit(*g).is_none() && generation_problem(&radio, *g).is_none());
            if let Some(best) = best {
                self.cfg.wifi.radio.generation = best;
            }
        }
        fix_radio(&mut self.cfg.wifi.radio);
        // Changing the band can raise the generation again (Wi-Fi 5 isn't on 2.4 GHz).
        if self.generation_limit(self.cfg.wifi.radio.generation).is_some() {
            self.cfg.wifi.radio.generation = Generation::Wifi4;
            fix_radio(&mut self.cfg.wifi.radio);
        }
        self.cfg.wifi.radio != before
    }

    /// Every network adapter in one table (Type, Name, Status, Speed now, Max speed, Driver).
    fn adapters_card(&self) -> Row {
        let wifi: Vec<Adapter> = self.adapters.iter().flatten().filter(|a| a.kind == AdapterKind::WiFi).cloned().collect();
        let mut lan: Vec<Adapter> = self.adapters.iter().flatten().filter(|a| a.kind == AdapterKind::Lan).cloned().collect();
        for (interface, chip, driver) in &self.lan_chips {
            let at = lan.iter().position(|a| a.interface == *interface).unwrap_or_else(|| {
                // Android shows apps only the LAN adapters that have an address.
                lan.push(Adapter {
                    kind: AdapterKind::Lan,
                    name: "Ethernet".into(),
                    interface: interface.clone(),
                    driver: None,
                    connected: false,
                    mbps: None,
                    max_mbps: None,
                    address: None,
                });
                lan.len() - 1
            });
            if !chip.is_empty() {
                lan[at].name = chip.clone();
            }
            if !driver.is_empty() {
                lan[at].driver = Some(driver.clone());
            }
        }
        let generation = self.hardware.and_then(|h| h.generation);
        let mut rows: Vec<Opt> =
            wifi.iter().map(|a| device(a, self.wifi_driver.as_deref(), wifi_max_mbps(generation, &a.name))).collect();
        rows.extend(lan.iter().map(|a| device(a, None, None)));
        let mut lines = Vec::new();
        if self.adapters.is_none() && rows.is_empty() {
            lines.push("Checking…".to_string());
        } else {
            if wifi.is_empty() {
                lines.push("No Wi-Fi adapter found. Phones and Win + K need one to find this device.".into());
            }
            if lan.is_empty() {
                lines.push("No LAN adapter found.".into());
            }
        }
        if !rows.is_empty() {
            // The first row holds the column titles.
            let header = Opt { cells: ADAPTER_COLUMNS.iter().map(|c| c.to_string()).collect(), ..Opt::default() };
            rows.insert(0, header);
        }
        Row::new(RowId::Adapters, RowKind::Devices, "Network adapters").options(rows).value(lines.join("\n")).on(true)
    }

    /// What the Wi-Fi chip can do, as ticks: generations, bands and Wi-Fi Direct.
    fn wifi_capability_card(&self) -> Row {
        let Some(hw) = self.hardware else {
            return Row::new(RowId::Static, RowKind::Capability, "Wi-Fi capability").value("Checking…");
        };
        let mark = |known: Option<bool>| match known {
            Some(true) => "#yes".to_string(),
            Some(false) => "#no".to_string(),
            None => "?".to_string(),
        };
        let chip = self.adapters.iter().flatten().find(|a| a.kind == AdapterKind::WiFi).map_or("Wi-Fi".to_string(), |a| a.name.clone());
        let mut cells = vec![chip];
        cells.extend((4..=7).map(|g| mark(hw.generation.map(|newest| g <= newest))));
        cells.extend([mark(hw.ghz5), mark(hw.ghz6), mark(hw.wifi_direct)]);
        let header = Opt { cells: CAPABILITY_COLUMNS.iter().map(|c| c.to_string()).collect(), ..Opt::default() };
        let row = Opt { cells, selected: true, ..Opt::default() };
        let note = if hw.wifi_direct == Some(false) { "Phones and Win + K need Wi-Fi Direct to find this device." } else { "" };
        Row::new(RowId::Static, RowKind::Capability, "Wi-Fi capability").options(vec![header, row]).value(note)
    }

    /// Linux: what phone casting needs, when it isn't simply working.
    fn phones_card(&self) -> Option<Row> {
        let text = match self.phones.as_ref()? {
            Phones::Ready | Phones::Starting | Phones::Off => return None,
            Phones::NeedsSetup => "To let phones and Windows PCs (Win + K) find this PC, turn on \"Phones & Win + K\". LumaCast asks for your password once to allow Wi-Fi Direct for your user, then it just works. Linux PCs on your network (GNOME Network Displays) can cast without this.".into(),
            Phones::SettingUp => "Waiting for your password…".into(),
            Phones::Unavailable(why) => format!("Phones and Win + K can't find this PC: {why}. Linux PCs on your network can still cast to it."),
        };
        Some(Row::new(RowId::Static, RowKind::Card, "Phones and Win + K").value(text))
    }

    /// "Ready to receive on Wi-Fi · 192.168.1.20": the state and the network in one line.
    pub fn status_line(&self) -> (String, bool) {
        match &self.status {
            Status::Starting => ("Starting…".into(), false),
            Status::Failed(_) => ("Not available".into(), true),
            _ => (
                match (&self.device.address, &self.device.link) {
                    (Some(a), Some(link)) => format!("Ready to receive on {link} · {a}"),
                    (Some(a), None) => format!("Ready to receive · {a}"),
                    (None, _) => "Ready, but not on a network".into(),
                },
                false,
            ),
        }
    }
}

/// One adapter in a hardware card: "connected, 1 Gbit/s · 192.168.1.20 · up to 2.5 Gbit/s · enp3s0 · driver igc"
/// Mbit/s as people say it: "2.5 Gbit/s", "100 Mbit/s".
fn speed(mbps: u64) -> String {
    match mbps {
        1000.. => format!("{} Gbit/s", (mbps / 100) as f64 / 10.0),
        _ => format!("{mbps} Mbit/s"),
    }
}

/// Column titles of the adapter table.
pub const ADAPTER_COLUMNS: [&str; 6] = ["Type", "Name", "Status", "Speed now", "Max speed", "Driver"];

/// Column titles of the Wi-Fi capability table. "#yes" and "#no" cells draw a tick or a cross.
pub const CAPABILITY_COLUMNS: [&str; 8] = ["Adapter", "Wi-Fi 4", "Wi-Fi 5", "Wi-Fi 6", "Wi-Fi 7", "5 GHz", "6 GHz", "Wi-Fi Direct"];

/// One adapter as a table row: Type, Name (with its system name), Status (with its address),
/// Speed now, Max speed, Driver. "—" where there's nothing to show.
fn device(adapter: &Adapter, driver: Option<&str>, wifi_max: Option<u64>) -> Opt {
    let dash = || "—".to_string();
    let kind = match adapter.kind {
        AdapterKind::WiFi => "Wi-Fi",
        AdapterKind::Lan => "LAN",
    };
    let name = if adapter.interface.is_empty() { adapter.name.clone() } else { format!("{}\n{}", adapter.name, adapter.interface) };
    let status = match (adapter.connected, adapter.address) {
        (false, _) => "not connected".to_string(),
        (true, None) => "connected".to_string(),
        (true, Some(ip)) => format!("connected\n{ip}"),
    };
    let now = adapter.mbps.filter(|_| adapter.connected).map_or_else(dash, speed);
    let max = match (adapter.max_mbps, adapter.kind) {
        (Some(m), _) => speed(m),
        (None, AdapterKind::WiFi) => wifi_max.map_or_else(dash, |m| format!("≈ {}", speed(m))),
        (None, AdapterKind::Lan) => dash(),
    };
    let driver = adapter.driver.as_deref().or(driver).map_or_else(dash, str::to_string);
    Opt {
        label: adapter.name.clone(),
        enabled: false,
        selected: adapter.connected,
        reason: String::new(),
        cells: vec![kind.into(), name, status, now, max, driver],
    }
}

/// Fastest Wi-Fi link a typical two-antenna PC adapter of this generation reaches, at the
/// widest channel its name mentions ("BE200 320MHz", "MT7925 ... 160MHz"), else the widest
/// the generation allows. An estimate, so the table marks it with "≈".
fn wifi_max_mbps(generation: Option<u8>, chip: &str) -> Option<u64> {
    let named_width = chip
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|w| w.strip_suffix("MHz").and_then(|n| n.parse::<u32>().ok()));
    // 2 streams at the fastest rate: Mbit/s per 20 MHz of channel.
    let (per_20mhz, widest) = match generation? {
        7.. => (360.4, 320),
        6 => (300.2, 160),
        5 => (216.7, 160),
        _ => (75.0, 40),
    };
    let width = named_width.filter(|w| (20..=widest).contains(w)).unwrap_or(widest);
    Some((per_20mhz * f64::from(width / 20)) as u64)
}

fn opt(label: &str, selected: bool, problem: Option<String>) -> Opt {
    Opt { label: label.into(), enabled: problem.is_none(), selected, reason: problem.unwrap_or_default(), cells: Vec::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumacast_receiver::CastInfo;

    fn state() -> UiState {
        UiState::new(Platform::Linux, Config::default(), DeviceInfo { host: "tv".into(), version: "0.1.0".into(), ..Default::default() })
    }

    fn row_index(s: &UiState, id: RowId) -> usize {
        s.rows().iter().position(|r| r.id == id).unwrap()
    }

    #[test]
    fn ready_enter_opens_the_panel_and_back_closes_it() {
        let mut s = state();
        assert_eq!(s.ready_focus, ReadyFocus::Panel);
        s.key(Key::Enter);
        assert_eq!(s.screen, Screen::Settings);
        assert_eq!(s.rows()[s.row].id, RowId::Uibc, "the first row has the focus");
        assert_eq!(s.key(Key::Back), vec![]);
        assert_eq!(s.screen, Screen::Ready);
    }

    #[test]
    fn remote_reaches_hardware_name_and_panel() {
        let mut s = state();
        s.key(Key::Up);
        assert_eq!(s.ready_focus, ReadyFocus::Name);
        assert_eq!(s.key(Key::Enter), vec![Effect::EditName]);
        assert!(s.editing_name);
        assert_eq!(s.key(Key::Back), vec![Effect::FocusMain], "Esc cancels renaming");
        assert!(!s.editing_name);
        s.key(Key::Up);
        assert_eq!(s.ready_focus, ReadyFocus::Hardware);
        assert_eq!(s.key(Key::Enter), vec![Effect::Save, Effect::DetectHardware]);
        assert!(s.cfg.ui.adapters_open);
        assert_eq!(s.key(Key::Back), vec![Effect::Save], "Back folds it again");
        s.key(Key::Down);
        s.key(Key::Down);
        assert_eq!(s.ready_focus, ReadyFocus::Panel);
        s.key(Key::Right);
        assert_eq!(s.screen, Screen::Settings);
    }

    #[test]
    fn band_change_fixes_generation_and_width_and_marks_dirty() {
        let mut s = state();
        s.open_settings();
        s.row = row_index(&s, RowId::Band); // 5 GHz
        let fx = s.key(Key::Left); // -> 2.4 GHz
        assert_eq!(fx, vec![Effect::Save]);
        let radio = &s.cfg.wifi.radio;
        assert_eq!(radio.band, Band::Ghz2_4);
        assert_eq!(radio.width, Width::Mhz40, "80 MHz isn't allowed on 2.4 GHz");
        assert_eq!(radio.channel, None, "channel 36 isn't a 2.4 GHz channel");
        assert!(radio.validate().is_ok());
        // Closing the panel after a change restarts the engine.
        assert_eq!(s.key(Key::Back), vec![Effect::Restart]);
    }

    #[test]
    fn disabled_options_are_skipped_and_explained() {
        let mut s = state();
        s.cfg.wifi.radio.band = Band::Ghz2_4;
        fix_radio(&mut s.cfg.wifi.radio);
        let gens = &s.rows()[row_index(&s, RowId::Generation)];
        assert!(!gens.options[1].enabled);
        assert_eq!(gens.options[1].reason, "Wi-Fi 5 runs on 5 GHz only");
        s.cfg.wifi.radio.generation = Generation::Wifi4;
        s.screen = Screen::Settings;
        s.row = row_index(&s, RowId::Generation);
        s.key(Key::Right);
        assert_eq!(s.cfg.wifi.radio.generation, Generation::Wifi6, "Wi-Fi 5 is skipped");
    }

    #[test]
    fn channel_stepper_skips_dfs_and_wraps() {
        let mut s = state();
        s.screen = Screen::Settings;
        s.row = row_index(&s, RowId::Channel);
        s.cfg.wifi.radio.channel = Some(48);
        s.key(Key::Right);
        assert_eq!(s.cfg.wifi.radio.channel, Some(149), "52-144 are DFS");
        s.cfg.wifi.radio.channel = None;
        s.key(Key::Left);
        assert_eq!(s.cfg.wifi.radio.channel, Some(177), "wraps from Automatic to the last channel");
    }

    #[test]
    fn left_and_right_stop_at_the_ends() {
        let mut s = state();
        s.open_settings();
        s.row = row_index(&s, RowId::Resolution); // 1080p selected
        s.key(Key::Left); // -> 720p
        assert_eq!(s.cfg.video.max_resolution, Resolution::P720);
        assert!(s.key(Key::Left).is_empty(), "already the first");
        assert_eq!(s.screen, Screen::Settings);
    }

    #[test]
    fn name_editing() {
        let mut s = state();
        assert_eq!(s.start_rename(), vec![Effect::EditName]);
        assert_eq!(s.name_entered("  Bedroom TV  "), vec![Effect::FocusMain, Effect::Save, Effect::Restart]);
        assert_eq!(s.cfg.receiver.name, "Bedroom TV");
        assert!(!s.dirty, "with the panel closed the new name applies at once");
        s.open_settings();
        s.start_rename();
        assert_eq!(s.name_entered("Den"), vec![Effect::FocusMain, Effect::Save]);
        assert!(s.dirty, "with the panel open it applies when the panel closes");
    }

    #[test]
    fn overview_and_ticks() {
        let mut s = state();
        assert_eq!(s.overview(), ["5 GHz", "ch auto", "80 MHz", "Wi-Fi 6", "No bars", "1080p", "60 fps", "80 ms"]);
        assert_eq!(s.hardware_ticks(), [("Checking Wi-Fi…".to_string(), None)]);
        s.hardware = Some(WifiHardware { ghz5: Some(true), ghz6: Some(false), wifi_direct: Some(true), generation: Some(6) });
        s.adapters = Some(vec![]);
        let ticks: Vec<_> = s.hardware_ticks().into_iter().map(|(l, k)| format!("{l}:{k:?}")).collect();
        assert_eq!(ticks, ["Wi-Fi Direct:Some(true)", "5 GHz:Some(true)", "6 GHz:Some(false)", "Wi-Fi 6:Some(true)", "LAN:Some(false)"]);
        let tv = UiState::new(Platform::AndroidTv, Config::default(), DeviceInfo::default());
        assert_eq!(tv.overview().len(), 4, "Android TV has no Wi-Fi Direct settings");
    }

    #[test]
    fn status_drives_screens() {
        let mut s = state();
        s.apply_status(Status::Connecting { source: "DESKTOP-7Q2".into(), step: 1 });
        assert_eq!(s.screen, Screen::Connecting);
        let fx = s.apply_status(Status::Casting(CastInfo {
            source: "DESKTOP-7Q2".into(),
            video: Some(wfd_core::video::CEA_MODES[8]),
            audio: Some(AudioCodec::Aac),
            uibc: false,
        }));
        assert_eq!(fx, vec![Effect::ArmOverlayTimer]);
        assert_eq!(s.cast_stats, "1920×1080 · 60 fps · H.264 · AAC · 80 ms");
        s.hide_overlay();
        assert_eq!(s.key(Key::Down), vec![Effect::ArmOverlayTimer], "any key shows the controls");
        assert!(s.overlay);
        assert_eq!(s.key(Key::Enter), vec![Effect::Disconnect]);
        s.apply_status(Status::Ready { name: "x".into(), address: Some("10.0.0.2".into()), last_error: None });
        assert_eq!(s.screen, Screen::Ready);
        assert_eq!(s.status_line().0, "Ready to receive · 10.0.0.2");
    }

    #[test]
    fn android_shows_win_k_state_and_link() {
        let mut s = UiState::new(
            Platform::AndroidTv,
            Config::default(),
            DeviceInfo { address: Some("192.168.1.60".into()), link: Some("Ethernet".into()), ..Default::default() },
        );
        s.apply_status(Status::Ready { name: "x".into(), address: Some("192.168.1.60".into()), last_error: None });
        assert_eq!(s.status_line().0, "Ready to receive on Ethernet · 192.168.1.60");
        assert_eq!(s.ready_chips(), ["Phones & Win + K: switch on in Settings"]);
        assert!(!s.keyboard_mouse_on(), "Android TV doesn't send input");
        assert!(!s.wifi_direct_works(), "no Win + K or phone instructions yet");
        assert!(s.rows().iter().any(|r| r.label == "Visible in Win + K" && r.value.contains("start-helper.cmd 192.168.1.60")));
        assert_eq!(s.about_rows()[0].value, "192.168.1.60");
        s.win_k = Some(WinK::DriverReady);
        assert!(s.ready_chips().iter().any(|c| c.contains("driver OK")));
        assert!(s.win_k_card().unwrap().value.contains("driver supports this"));
        s.win_k = Some(WinK::Visible);
        assert!(s.ready_chips().is_empty(), "working Wi-Fi Direct isn't repeated as a chip");
        assert!(s.wifi_direct_works());
        s.hardware = Some(WifiHardware { ghz5: None, ghz6: None, wifi_direct: Some(false), generation: None });
        assert!(!s.wifi_direct_works(), "no Wi-Fi Direct: no Win + K or phone instructions");
        // Linux has no helper: its chip shows the radio settings instead.
        assert!(state().win_k.is_none());
    }

    #[test]
    fn android_switch_starts_the_helper_once() {
        let mut s = UiState::new(Platform::AndroidTv, Config::default(), DeviceInfo::default());
        s.open_settings();
        let row = s.rows().iter().position(|r| r.id == RowId::Helper).expect("helper row on Android");
        assert_eq!(s.click_row(row), vec![Effect::StartHelper]);
        assert_eq!(s.win_k, Some(WinK::Starting));
        assert!(s.click_row(row).is_empty(), "already starting");
        s.win_k = Some(WinK::NotStarted("Turn on Wireless debugging.".into()));
        assert!(s.win_k_card().unwrap().value.contains("switch on Phones"));
        assert_eq!(s.click_row(row), vec![Effect::StartHelper]);
        s.win_k = Some(WinK::Unsupported("old".into()));
        assert!(s.click_row(row).is_empty());
        assert!(state().rows().iter().all(|r| r.id != RowId::Helper));
    }

    #[test]
    fn missing_bands_are_greyed_out() {
        let mut s = state();
        let band = |s: &UiState| s.rows().into_iter().find(|r| r.id == RowId::Band).unwrap().options;
        assert!(band(&s).iter().all(|o| o.enabled), "nothing is hidden before the hardware is known");
        s.hardware = Some(WifiHardware { ghz5: Some(false), ghz6: None, wifi_direct: Some(false), generation: None });
        assert_eq!(band(&s).iter().map(|o| o.enabled).collect::<Vec<_>>(), [true, false, true]);
        assert!(band(&s)[1].reason.contains("no 5 GHz"));
        let row = row_index(&s, RowId::Band);
        assert!(s.click_option(row, 1).is_empty());
        let card = s.hardware_rows().into_iter().find(|r| r.label == "Wi-Fi capability").unwrap();
        // Adapter, Wi-Fi 4–7, 5 GHz, 6 GHz, Wi-Fi Direct.
        assert_eq!(card.options[1].cells[1..], ["?", "?", "?", "?", "#no", "?", "#no"]);
        assert!(card.value.contains("need Wi-Fi Direct"));
    }

    #[test]
    fn saved_settings_are_limited_to_the_hardware() {
        let mut s = state();
        s.cfg.wifi.radio = RadioSettings { band: Band::Ghz6, channel: Some(37), generation: Generation::Wifi7, width: Width::Mhz320, ..RadioSettings::default() };
        let old = WifiHardware { ghz5: Some(false), ghz6: Some(false), wifi_direct: Some(true), generation: Some(4) };
        assert_eq!(s.set_hardware(old), vec![Effect::Save, Effect::Restart]);
        let radio = s.cfg.wifi.radio.clone();
        assert_eq!((radio.band, radio.channel, radio.generation), (Band::Ghz2_4, None, Generation::Wifi4));
        assert!(radio.validate().is_ok());
        let generations = s.rows().into_iter().find(|r| r.id == RowId::Generation).unwrap().options;
        assert_eq!(generations.iter().map(|o| o.enabled).collect::<Vec<_>>(), [true, false, false, false]);

        // A Wi-Fi 5 adapter on 2.4 GHz can only use Wi-Fi 4 there.
        s.cfg.wifi.radio = RadioSettings { band: Band::Ghz2_4, channel: None, generation: Generation::Wifi6, width: Width::Mhz20, ..RadioSettings::default() };
        s.set_hardware(WifiHardware { ghz5: Some(true), ghz6: Some(false), wifi_direct: None, generation: Some(5) });
        assert_eq!(s.cfg.wifi.radio.generation, Generation::Wifi4);
        s.cfg.wifi.radio = RadioSettings { band: Band::Ghz5, channel: None, generation: Generation::Wifi5, width: Width::Mhz80, ..RadioSettings::default() };
        s.set_option(RowId::Band, 0);
        assert_eq!((s.cfg.wifi.radio.band, s.cfg.wifi.radio.generation), (Band::Ghz2_4, Generation::Wifi4));

        let mut s = state();
        let new = WifiHardware { ghz5: Some(true), ghz6: Some(true), wifi_direct: Some(true), generation: Some(7) };
        assert!(s.set_hardware(new).is_empty(), "nothing to limit");
    }

    #[test]
    fn adapters_are_listed() {
        let mut s = state();
        let table = |s: &UiState| {
            let row = s.hardware_rows().into_iter().find(|r| r.label == "Network adapters").unwrap();
            let lines = row.options.into_iter().map(|o| o.cells.join(" | "));
            lines.chain((!row.value.is_empty()).then_some(row.value)).collect::<Vec<_>>()
        };
        assert_eq!(table(&s), ["Checking…"]);
        let band = row_index(&s, RowId::Band);
        let adapter = |kind, name: &str, interface: &str, connected, mbps| Adapter {
            kind,
            name: name.into(),
            interface: interface.into(),
            driver: None,
            connected,
            mbps,
            max_mbps: None,
            address: None,
        };
        let mut lan = adapter(AdapterKind::Lan, "Intel I225-V", "enp3s0", true, Some(2500));
        lan.driver = Some("igc".into());
        lan.max_mbps = Some(2500);
        lan.address = Some("192.168.1.20".parse().unwrap());
        s.adapters = Some(vec![
            adapter(AdapterKind::WiFi, "Intel BE200 320MHz", "wlan0", true, Some(2401)),
            lan,
            adapter(AdapterKind::Lan, "ASIX", "enp4s0", false, None),
        ]);
        s.wifi_driver = Some("iwlwifi".into());
        s.hardware = Some(WifiHardware { ghz5: Some(true), ghz6: Some(true), wifi_direct: Some(true), generation: Some(7) });
        assert_eq!(row_index(&s, RowId::Band), band, "finding the hardware doesn't move the selected row");
        assert_eq!(
            table(&s),
            [
                "Type | Name | Status | Speed now | Max speed | Driver",
                "Wi-Fi | Intel BE200 320MHz\nwlan0 | connected | 2.4 Gbit/s | ≈ 5.7 Gbit/s | iwlwifi",
                "LAN | Intel I225-V\nenp3s0 | connected\n192.168.1.20 | 2.5 Gbit/s | 2.5 Gbit/s | igc",
                "LAN | ASIX\nenp4s0 | not connected | — | — | —",
            ]
        );
        let caps = s.hardware_rows().into_iter().find(|r| r.label == "Wi-Fi capability").unwrap();
        assert_eq!(caps.options[1].cells.join(" | "), "Intel BE200 320MHz | #yes | #yes | #yes | #yes | #yes | #yes | #yes");

        assert!(!Config::default().ui.adapters_open, "the hardware bar starts folded");
        assert_eq!(wifi_max_mbps(Some(7), "MEDIATEK MT7925 802.11be 160MHz 2x2"), Some(2883));
        s.adapters = Some(vec![]);
        s.hardware = None;
        assert_eq!(table(&s)[0], "No Wi-Fi adapter found. Phones and Win + K need one to find this device.\nNo LAN adapter found.");

        // Android: the app knows only "Ethernet" until the helper names the chips.
        s.adapters = Some(vec![adapter(AdapterKind::Lan, "Ethernet", "eth0", true, None)]);
        s.lan_chips = vec![
            ("eth0".into(), String::new(), "stmmaceth".into()),
            ("eth1".into(), "Realtek USB 10/100/1000 LAN".into(), "r8152".into()),
        ];
        assert_eq!(
            &table(&s)[1..3],
            ["LAN | Ethernet\neth0 | connected | — | — | stmmaceth", "LAN | Realtek USB 10/100/1000 LAN\neth1 | not connected | — | — | r8152"]
        );
    }

    #[test]
    fn text_size_shows_at_once_without_restart() {
        let mut s = state();
        assert_eq!(s.text_size(), TextSize::Medium, "a PC starts at medium");
        let tv = UiState::new(Platform::AndroidTv, Config::default(), DeviceInfo::default());
        assert_eq!(tv.text_size(), TextSize::Large, "a TV is read from across the room");
        s.open_settings();
        let row = row_index(&s, RowId::TextSize);
        assert_eq!(s.rows()[row].kind, RowKind::Slider);
        assert_eq!(s.click_option(row, 0), vec![Effect::Save]);
        assert_eq!(s.cfg.ui.text_size, TextSize::Small);
        assert!(!s.dirty, "no restart for the text size");
        assert_eq!(s.close_settings(), vec![]);
    }

    #[test]
    fn full_screen_is_a_button_not_a_row() {
        let s = state();
        assert!(s.rows().iter().all(|r| r.id != RowId::Fullscreen && r.id != RowId::Name));
    }

    #[test]
    fn windows_follows_wifi_direct_advertising() {
        let mut s = UiState::new(
            Platform::Windows,
            Config::default(),
            DeviceInfo { address: Some("192.168.1.70".into()), link: Some("Wi-Fi".into()), ..Default::default() },
        );
        assert_eq!(s.ready_chips()[0], "Win + K: starting…");
        assert!(s.rows().iter().any(|r| r.id == RowId::OwnReceiver));
        s.win_k = Some(WinK::Failed("Wi-Fi is switched off".into()));
        assert_eq!(s.ready_chips()[0], "Win + K: not visible");
        let card = s.rows().into_iter().find(|r| r.label == "Visible in Win + K").unwrap();
        assert!(card.value.contains("this PC") && !card.value.contains("helper"));
        assert!(s.rows().iter().any(|r| r.value.starts_with("Windows chooses Wi-Fi Direct's band")));
        assert!(!s.rows().iter().any(|r| r.id == RowId::Width), "no choices that do nothing");
    }

    #[test]
    fn linux_first_start_asks_once() {
        let mut s = UiState::new(Platform::Linux, Config::default(), DeviceInfo::default());
        assert!(s.first_phone_setup().is_empty(), "nothing to set up yet");
        s.phones = Some(Phones::NeedsSetup);
        assert_eq!(s.first_phone_setup(), vec![Effect::Save, Effect::EnablePhoneCasting]);
        s.phones = Some(Phones::NeedsSetup);
        assert!(s.first_phone_setup().is_empty(), "a cancelled prompt isn't repeated");
    }

    #[test]
    fn linux_phones_toggle_sets_up_once_then_switches() {
        let mut s = state();
        s.phones = Some(Phones::NeedsSetup);
        s.open_settings();
        let row = s.rows().iter().position(|r| r.id == RowId::Phones).expect("phones row on Linux");
        s.row = row;
        assert_eq!(s.key(Key::Enter), vec![Effect::EnablePhoneCasting]);
        assert_eq!(s.phones, Some(Phones::SettingUp));
        assert_eq!(s.key(Key::Enter), vec![], "no second prompt while one is open");

        s.phones = Some(Phones::Ready);
        assert_eq!(s.key(Key::Enter), vec![Effect::Save]);
        assert!(!s.cfg.wifi.p2p_advertise);
        assert_eq!(s.phones, Some(Phones::Off));
    }
}

/// Windows with LumaCast's own receiver switched on (experimental).
fn cfg_own(state: &UiState) -> bool {
    state.platform == Platform::Windows && state.cfg.receiver.windows_own
}

/// The Wi-Fi Direct link as the driver reports it ("5 GHz, 5745 MHz, 20 MHz wide").
#[cfg(target_os = "linux")]
fn p2p_link_now() -> Option<String> {
    lumacast_receiver::wifi_link::p2p_links().ok()?.into_iter().next().map(|l| l.to_string())
}

#[cfg(not(target_os = "linux"))]
fn p2p_link_now() -> Option<String> {
    None
}
