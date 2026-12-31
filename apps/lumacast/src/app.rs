//! Connects the Slint window, the UI state and the receiver engine.
//!
//! The Slint event loop owns the UI thread. The engine runs on a small tokio
//! runtime and reports back through `slint::invoke_from_event_loop`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use lumacast_receiver::engine::StatusFn;
use lumacast_receiver::{config, discovery, Config, Engine, MediaBackend, Status};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};
use tracing::{info, warn};

use crate::trim::Trimmer;
use crate::state::{DeviceInfo, Effect, Key, Platform, ReadyFocus, Screen, UiState};
use crate::{AppWindow, OptionItem, SettingRow, StepItem};

/// Receives decoded RGBA frames from any thread.
pub type FrameSink = Arc<dyn Fn(SharedPixelBuffer<Rgba8Pixel>) + Send + Sync>;

thread_local! {
    static CONTROLLER: RefCell<Weak<Controller>> = RefCell::new(Weak::new());
}

fn with_controller(f: impl FnOnce(&Rc<Controller>)) {
    let controller = CONTROLLER.with(|c| c.borrow().upgrade());
    if let Some(c) = controller {
        f(&c);
    }
}

/// A picture is waiting for the window. The media thread then decodes the next H.264 frame
/// (it needs it for the frames after it) but skips turning it into a picture nobody would see.
static PICTURE_WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True when the window has taken the last picture and can show a new one.
pub fn window_wants_picture() -> bool {
    !PICTURE_WAITING.load(std::sync::atomic::Ordering::Relaxed)
}

/// A frame sink that hands frames to the UI thread.
pub fn frame_sink() -> FrameSink {
    // Only the newest picture waits for the window. One that arrives before the window took the
    // last replaces it, so a busy, hidden or slow window never lets pictures pile up in memory.
    let next: Arc<Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>>> = Arc::default();
    Arc::new(move |buffer| {
        if next.lock().unwrap().replace(buffer).is_none() {
            PICTURE_WAITING.store(true, std::sync::atomic::Ordering::Relaxed);
            let next = next.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let buffer = next.lock().unwrap().take();
                PICTURE_WAITING.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Some(buffer) = buffer {
                    with_controller(|c| c.show_frame(buffer));
                }
            });
        }
    })
}

/// "Wi-Fi" / "Ethernet" for the connection the receiver is on right now.
fn link_label() -> Option<String> {
    use lumacast_receiver::discovery::LinkKind;
    match discovery::link_kind()? {
        LinkKind::WiFi => Some("Wi-Fi".into()),
        LinkKind::Ethernet => Some("Ethernet".into()),
        LinkKind::Other => None,
    }
}

/// Reports Win+K visibility (from the Android discovery helper) to the UI, from any thread.
#[allow(dead_code)]
pub fn report_win_k(win_k: crate::state::WinK) {
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            {
                let mut s = c.state.borrow_mut();
                s.win_k = Some(win_k);
                s.device.address = discovery::default_route_ipv4().map(|ip| ip.to_string());
                s.device.link = link_label();
            }
            c.render();
        })
    });
}

/// Shows what the Wi-Fi adapter can do, from any thread.
#[allow(dead_code)]
pub fn report_wifi_hardware(hardware: lumacast_receiver::wifi_hardware::WifiHardware) {
    info!(?hardware, "Wi-Fi hardware");
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            let fx = c.state.borrow_mut().set_hardware(hardware);
            c.run_effects(fx);
            c.render();
        })
    });
}

/// Shows the Wi-Fi and LAN adapters, from any thread.
pub fn report_adapters(adapters: Vec<lumacast_receiver::adapters::Adapter>) {
    info!(?adapters, "network adapters");
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            c.state.borrow_mut().adapters = Some(adapters);
            c.render();
        })
    });
}

/// The Components list in the About box (src/components.rs), from any thread.
#[cfg(any(target_os = "linux", windows))]
pub fn show_components(items: Vec<crate::components::Item>) {
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            c.window.set_update_ready(items.iter().any(|i| !i.busy && !i.action.is_empty()));
            let model: Vec<crate::ComponentItem> = items
                .into_iter()
                .map(|i| crate::ComponentItem {
                    name: i.name.into(),
                    detail: i.detail.into(),
                    status: i.status.into(),
                    action: i.action.into(),
                    busy: i.busy,
                })
                .collect();
            c.window.set_components(ModelRc::new(VecModel::from(model)));
        })
    });
}

/// Android: the Wi-Fi driver, as told by the helper.
#[cfg(target_os = "android")]
pub fn report_wifi_driver(driver: String) {
    info!(%driver, "Wi-Fi driver");
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            c.state.borrow_mut().wifi_driver = Some(driver);
            c.render();
        })
    });
}

/// Android: a LAN interface's chip and driver, as told by the helper. Chip or driver may be empty.
#[cfg(target_os = "android")]
pub fn report_lan_chip(interface: String, chip: String, driver: String) {
    info!(%interface, %chip, %driver, "LAN chip");
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            let mut s = c.state.borrow_mut();
            s.lan_chips.retain(|(known, _, _)| *known != interface);
            s.lan_chips.push((interface, chip, driver));
            s.lan_chips.sort();
            drop(s);
            c.render();
        })
    });
}

/// Looks at the Wi-Fi and LAN hardware on a thread of its own and shows what it finds.
fn detect_hardware() {
    #[cfg(target_os = "android")]
    let detect = crate::android::detect_hardware;
    #[cfg(not(target_os = "android"))]
    let detect = || {
        report_adapters(lumacast_receiver::adapters::list());
        #[cfg(target_os = "linux")]
        let hardware = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(lumacast_receiver::wifi_hardware::detect()));
        #[cfg(not(target_os = "linux"))]
        let hardware = lumacast_receiver::wifi_hardware::detect();
        match hardware {
            Ok(hardware) => report_wifi_hardware(hardware),
            Err(e) => info!(error = format!("{e:#}"), "can't read the Wi-Fi hardware"),
        }
    };
    if let Err(e) = std::thread::Builder::new().name("hardware".into()).spawn(detect) {
        warn!(%e, "hardware thread");
    }
}

/// Windows: follows the PC's Wi-Fi Direct advertising and shows it as Win+K visibility.
#[cfg(windows)]
pub fn follow_p2p_state() {
    use crate::state::WinK;
    use lumacast_receiver::discovery::P2pState;
    discovery::on_p2p_state(|state| {
        let win_k = match state {
            P2pState::Off => WinK::Failed("Wi-Fi Direct advertising is switched off in the settings file".into()),
            P2pState::Starting => WinK::Starting,
            P2pState::Advertising => WinK::Visible,
            P2pState::Unsupported(why) => WinK::Unsupported(why),
            P2pState::Failed(why) => WinK::Failed(why),
            P2pState::NeedsPermission => WinK::Failed("Windows refused Wi-Fi Direct access".into()),
        };
        report_win_k(win_k);
    });
}

/// Linux: follows Wi-Fi Direct advertising and shows whether phones can cast.
#[cfg(target_os = "linux")]
pub fn follow_phone_state() {
    use crate::state::Phones;
    use lumacast_receiver::discovery::P2pState;
    discovery::on_p2p_state(|state| {
        let phones = match state {
            P2pState::Off => Phones::Off,
            P2pState::Starting => Phones::Starting,
            P2pState::Advertising => Phones::Ready,
            P2pState::NeedsPermission => Phones::NeedsSetup,
            P2pState::Unsupported(why) | P2pState::Failed(why) => Phones::Unavailable(why),
        };
        let _ = slint::invoke_from_event_loop(move || {
            with_controller(|c| {
                let fx = {
                    let mut s = c.state.borrow_mut();
                    // Keep "waiting for your password" until the prompt closes.
                    if s.phones != Some(Phones::SettingUp) {
                        s.phones = Some(phones);
                    }
                    s.first_phone_setup()
                };
                c.run_effects(fx);
                c.render();
            })
        });
    });
}

/// Starts casting from a phone that connected over Wi-Fi Direct, from any thread.
#[allow(dead_code)]
pub fn cast_from(source: lumacast_receiver::DirectSource) {
    let _ = slint::invoke_from_event_loop(move || {
        with_controller(|c| {
            if let Some(engine) = c.engine.borrow().as_ref() {
                engine.cast_from(source);
            }
        })
    });
}

/// Builds a media backend that draws into the window.
#[allow(dead_code)]
pub fn frame_backend<B: MediaBackend + 'static>(make: impl FnOnce(FrameSink) -> B) -> Arc<dyn MediaBackend> {
    Arc::new(make(frame_sink()))
}

fn status_fn() -> StatusFn {
    Arc::new(|status: Status| {
        let _ = slint::invoke_from_event_loop(move || with_controller(|c| c.on_status(status)));
    })
}

struct Controller {
    window: AppWindow,
    platform: Platform,
    state: RefCell<UiState>,
    rt: tokio::runtime::Runtime,
    engine: RefCell<Option<Engine>>,
    media: Arc<dyn MediaBackend>,
    config_path: PathBuf,
    overlay_timer: Timer,
    toast_timer: Timer,
    /// A picture that came before the cast was on screen.
    early: RefCell<Option<SharedPixelBuffer<Rgba8Pixel>>>,
    trimmer: RefCell<Trimmer>,
    /// Window size before it took the picture's shape, and the shape it has now.
    fitted: Cell<Option<(slint::LogicalSize, f32)>>,
    /// The part of the frame on screen, the frame's size and whether it fills the screen:
    /// maps the mouse to the picture for the casting PC.
    shown: Cell<Option<(crate::trim::Rect, (u32, u32), bool)>>,
    rows: Rc<VecModel<SettingRow>>,
    chips: Rc<VecModel<SharedString>>,
    steps: Rc<VecModel<StepItem>>,
    overview: Rc<VecModel<SharedString>>,
    ticks: Rc<VecModel<StepItem>>,
    hardware: Rc<VecModel<SettingRow>>,
    about: Rc<VecModel<SettingRow>>,
}

impl Controller {
    fn start_engine(&self) {
        let cfg = Arc::new(self.state.borrow().cfg.clone());
        let _guard = self.rt.enter();
        *self.engine.borrow_mut() = Some(Engine::start(cfg, self.media.clone(), status_fn()));
    }

    fn restart_engine(&self) {
        info!("applying new settings");
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.apply(Arc::new(self.state.borrow().cfg.clone()));
        }
    }

    fn on_status(self: &Rc<Self>, status: Status) {
        if matches!(status, Status::Ready { .. }) {
            self.state.borrow_mut().device.link = link_label();
        }
        let fx = self.state.borrow_mut().apply_status(status);
        if self.state.borrow().screen != Screen::Casting {
            self.window.set_frame(Image::default());
            self.window.set_control_active(false);
            self.shown.set(None);
            self.trimmer.borrow_mut().reset();
            self.unfit_window();
        }
        self.run_effects(fx);
        self.render();
        if let Some(picture) = self.early.take() {
            if self.state.borrow().screen == Screen::Casting {
                self.show_frame(picture);
            }
        }
    }

    /// Sends a mouse event to the casting PC, at the point of the picture under the mouse.
    fn send_pointer(&self, kind: i32, button: i32, x: f32, y: f32, area: (f32, f32)) {
        use lumacast_receiver::input::{send, InputEvent, MouseButton};
        let Some((shown, (fw, fh), fill)) = self.shown.get() else { return };
        let Some((px, py)) = picture_point((x, y), area, shown, fill) else { return };
        let (x, y) = (px / fw.max(1) as f32, py / fh.max(1) as f32);
        let button = match button {
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            _ => MouseButton::Left,
        };
        send(match kind {
            1 => InputEvent::Button { button, down: true, x, y },
            2 => InputEvent::Button { button, down: false, x, y },
            _ => InputEvent::Move { x, y },
        });
    }

    fn show_frame(&self, buffer: SharedPixelBuffer<Rgba8Pixel>) {
        use lumacast_receiver::config::Picture;
        let (screen, picture) = {
            let s = self.state.borrow();
            (s.screen, s.cfg.video.picture)
        };
        if screen != Screen::Casting {
            // The first picture can overtake the news that the cast has started.
            if screen == Screen::Connecting {
                *self.early.borrow_mut() = Some(buffer);
            }
            return;
        }
        let (width, height) = (buffer.width(), buffer.height());
        let shown = match picture {
            Picture::Whole => crate::trim::Rect::whole(width, height),
            Picture::Trim | Picture::Fill => {
                self.trimmer.borrow_mut().update(buffer.as_bytes(), width, height, width as usize * 4)
            }
        };
        let w = &self.window;
        w.set_frame_clip_x(shown.x as i32);
        w.set_frame_clip_y(shown.y as i32);
        w.set_frame_clip_width(shown.width as i32);
        w.set_frame_clip_height(shown.height as i32);
        w.set_frame_fill(picture == Picture::Fill);
        w.set_frame(Image::from_rgba8(buffer));
        self.shown.set(Some((shown, (width, height), picture == Picture::Fill)));
        w.set_control_active(lumacast_receiver::input::active());
        if picture != Picture::Fill {
            self.fit_window(shown.width as f32 / shown.height.max(1) as f32);
        }
    }

    /// Gives the window the picture's shape at its current height, so no black is left over.
    fn fit_window(&self, aspect: f32) {
        let on = self.platform != Platform::AndroidTv && self.state.borrow().cfg.ui.fit_window;
        if !on {
            self.unfit_window();
            return;
        }
        let window = self.window.window();
        if window.is_fullscreen() || window.is_maximized() {
            return;
        }
        let scale = window.scale_factor();
        let now = window.size().to_logical(scale);
        let original = match self.fitted.get() {
            Some((original, shape)) if (shape - aspect).abs() < 0.02 => {
                // Already this shape; follow the user if they changed the height.
                let want = now.height * aspect;
                if (now.width - want).abs() <= 2.0 {
                    return;
                }
                original
            }
            Some((original, _)) => original,
            None => now,
        };
        let height = now.height.max(160.0);
        let size = slint::LogicalSize::new((height * aspect).round().max(160.0), height);
        tracing::debug!(width = size.width, height = size.height, "window takes the picture's shape");
        window.set_size(size);
        self.fitted.set(Some((original, aspect)));
    }

    /// Puts the window back to its size from before the cast.
    fn unfit_window(&self) {
        if let Some((original, _)) = self.fitted.take() {
            let window = self.window.window();
            if !window.is_fullscreen() {
                window.set_size(original);
            }
        }
    }

    fn apply(self: &Rc<Self>, f: impl FnOnce(&mut UiState) -> Vec<Effect>) {
        let fx = {
            let mut state = self.state.borrow_mut();
            f(&mut state)
        };
        self.run_effects(fx);
        self.render();
    }

    fn key(self: &Rc<Self>, name: &str) {
        let key = match name {
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "enter" => Key::Enter,
            "back" => Key::Back,
            "fullscreen" if self.platform != Platform::AndroidTv => {
                let on = {
                    let mut s = self.state.borrow_mut();
                    s.cfg.ui.fullscreen = !s.cfg.ui.fullscreen;
                    s.cfg.ui.fullscreen
                };
                self.run_effects(vec![Effect::Save, Effect::SetFullscreen(on)]);
                return;
            }
            // While casting, any key brings the controls back.
            "any" => {
                let hidden = {
                    let s = self.state.borrow();
                    s.screen == Screen::Casting && !s.overlay
                };
                if !hidden {
                    return;
                }
                Key::Up
            }
            _ => return,
        };
        self.apply(|s| s.key(key));
    }

    fn run_effects(self: &Rc<Self>, fx: Vec<Effect>) {
        for effect in fx {
            match effect {
                Effect::Save => {
                    let cfg = self.state.borrow().cfg.clone();
                    #[cfg(not(target_os = "android"))]
                    crate::logging::set(cfg.ui.log);
                    if let Err(e) = cfg.save(&self.config_path) {
                        warn!(error = format!("{e:#}"), "couldn't save settings");
                    }
                }
                Effect::Restart => self.restart_engine(),
                Effect::Disconnect => {
                    if let Some(engine) = self.engine.borrow().as_ref() {
                        engine.disconnect();
                    }
                }
                Effect::ArmOverlayTimer => {
                    let weak = Rc::downgrade(self);
                    self.overlay_timer.start(TimerMode::SingleShot, Duration::from_secs(4), move || {
                        if let Some(c) = weak.upgrade() {
                            c.state.borrow_mut().hide_overlay();
                            c.render();
                        }
                    });
                }
                Effect::Toast(text) => {
                    self.window.set_toast(text.into());
                    self.make_room_for_controls();
                    let weak = Rc::downgrade(self);
                    self.toast_timer.start(TimerMode::SingleShot, Duration::from_millis(2500), move || {
                        if let Some(c) = weak.upgrade() {
                            c.window.set_toast(SharedString::new());
                            c.make_room_for_controls();
                        }
                    });
                }
                // The name field focuses itself when `editing-name` turns on.
                Effect::EditName => {}
                Effect::FocusMain => self.window.invoke_focus_main(),
                Effect::SetFullscreen(on) => self.window.window().set_fullscreen(on),
                Effect::EnablePhoneCasting => self.enable_phone_casting(),
                #[cfg(target_os = "android")]
                Effect::StartHelper => crate::android::start_helper(true),
                #[cfg(not(target_os = "android"))]
                Effect::StartHelper => {}
                Effect::DetectHardware => detect_hardware(),
                #[cfg(target_os = "linux")]
                Effect::OpenSister => drop(std::thread::spawn(crate::sister::open)),
                #[cfg(not(target_os = "linux"))]
                Effect::OpenSister => {}
            }
        }
    }

    /// Linux: asks for the admin password once (on a thread), then restarts the engine.
    fn enable_phone_casting(self: &Rc<Self>) {
        #[cfg(target_os = "linux")]
        std::thread::spawn(|| {
            let result = lumacast_receiver::linux_setup::set_phone_casting(true);
            let _ = slint::invoke_from_event_loop(move || {
                with_controller(|c| {
                    use crate::state::Phones;
                    let toast = match &result {
                        Ok(()) => {
                            info!("phone casting enabled");
                            c.state.borrow_mut().phones = Some(Phones::Starting);
                            c.restart_engine();
                            "Phones can now cast to this PC".to_string()
                        }
                        Err(e) => {
                            warn!(error = format!("{e:#}"), "phone casting setup failed");
                            c.state.borrow_mut().phones = Some(Phones::NeedsSetup);
                            format!("Not set up: {e:#}")
                        }
                    };
                    c.run_effects(vec![Effect::Toast(toast)]);
                    c.render();
                })
            });
        });
    }

    /// Android: the picture lies over this window, so it moves aside for the controls.
    fn make_room_for_controls(&self) {
        #[cfg(target_os = "android")]
        {
            let s = self.state.borrow();
            let casting = s.screen == Screen::Casting;
            crate::android::video_insets(casting && s.overlay, casting && !self.window.get_toast().is_empty());
        }
    }

    fn render(&self) {
        self.make_room_for_controls();
        let s = self.state.borrow();
        let w = &self.window;
        w.set_screen(s.screen.index());

        // Ready
        w.set_receiver_name(s.cfg.receiver.name.as_str().into());
        let (status, is_error) = s.status_line();
        w.set_status_text(status.as_str().into());
        w.set_status_error(is_error);
        sync(&self.chips, s.ready_chips().into_iter().map(SharedString::from).collect());
        w.set_corner_text(s.device.version.as_str().into());
        w.set_error_text(s.last_error.clone().unwrap_or_default().into());

        w.set_windows_finds_it(s.wifi_direct_works());
        w.set_has_sister(s.has_sister());
        w.set_keyboard_mouse_on(s.keyboard_mouse_on());

        // Connecting
        let source = if s.screen == Screen::Casting { &s.cast_source } else { &s.connecting.source };
        w.set_source_name(source.as_str().into());
        // "12345678" reads better as "1234 5678".
        let pin = s.connecting.pin.as_deref().unwrap_or_default();
        let spaced = if pin.len() == 8 { format!("{} {}", &pin[..4], &pin[4..]) } else { pin.to_owned() };
        w.set_pin(spaced.into());
        let labels = [
            format!("Found {}", s.connecting.source),
            "Agreeing on picture and sound".to_owned(),
            "Starting the stream".to_owned(),
        ];
        sync(
            &self.steps,
            labels
                .into_iter()
                .enumerate()
                .map(|(i, label)| StepItem {
                    label: label.into(),
                    state: match (i as u8).cmp(&s.connecting.step) {
                        std::cmp::Ordering::Less => 2,
                        std::cmp::Ordering::Equal => 1,
                        std::cmp::Ordering::Greater => 0,
                    },
                })
                .collect(),
        );

        // Casting
        w.set_overlay(s.overlay);
        w.set_cast_focus(s.cast_button as i32);
        w.set_cast_stats(s.cast_stats.as_str().into());
        w.set_uibc_on(s.cfg.input.uibc);
        // Text grows with the window, as a share of its size, up to a cap in pixels.
        let (share, cap) = match s.text_size() {
            lumacast_receiver::config::TextSize::Small => (0.75, 13.0),
            lumacast_receiver::config::TextSize::Large => (1.0, 40.0),
            _ => (0.85, 16.0),
        };
        w.set_text_share(share);
        w.set_text_cap(cap);

        // Settings panel, hardware bar, About
        w.set_ready_focus(match s.ready_focus {
            ReadyFocus::Hardware => 0,
            ReadyFocus::Name => 1,
            ReadyFocus::Panel => 2,
            ReadyFocus::Sister => 3,
        });
        w.set_sound_on(s.cfg.audio.enabled);
        w.set_hardware_open(s.cfg.ui.adapters_open);
        w.set_about_open(s.about_open);
        w.set_can_fullscreen(s.platform != Platform::AndroidTv);
        sync(&self.overview, s.overview().into_iter().map(SharedString::from).collect());
        sync(
            &self.ticks,
            s.hardware_ticks()
                .into_iter()
                .map(|(label, known)| StepItem {
                    label: label.into(),
                    state: match known {
                        Some(true) => 2,
                        Some(false) => 0,
                        None => 1,
                    },
                })
                .collect(),
        );
        sync(&self.hardware, s.hardware_rows().into_iter().map(|r| setting_row(r, false, 0)).collect());
        sync(&self.about, s.about_rows().into_iter().map(|r| setting_row(r, false, 0)).collect());
        let all = s.rows();
        let rows = all
            .into_iter()
            .enumerate()
            .map(|(i, r)| setting_row(r, s.screen == Screen::Settings && i == s.row, 0))
            .collect();
        sync(&self.rows, rows);
        w.set_editing_name(s.editing_name);
    }
}

fn setting_row(r: crate::state::Row, focused: bool, edge: i32) -> SettingRow {
    // A drop-down shows the chosen option.
    let value = match r.kind {
        crate::state::RowKind::Choice if r.value.is_empty() => r.options.iter().find(|o| o.selected).map(|o| o.label.clone()).unwrap_or_default(),
        _ => r.value.clone(),
    };
    SettingRow {
        reason: r.options.iter().find(|o| !o.enabled).map(|o| o.reason.as_str()).unwrap_or_default().into(),
        kind: r.kind.name().into(),
        label: r.label.into(),
        hint: r.hint.into(),
        options: ModelRc::new(VecModel::from(
            r.options
                .into_iter()
                .map(|o| OptionItem {
                    label: o.label.into(),
                    enabled: o.enabled,
                    selected: o.selected,
                    reason: o.reason.into(),
                    cells: Rc::new(slint::VecModel::from(o.cells.into_iter().map(Into::into).collect::<Vec<slint::SharedString>>())).into(),
                })
                .collect::<Vec<_>>(),
        )),
        value: value.into(),
        tag: r.tag.into(),
        on: r.on,
        focused,
        edge,
    }
}

/// Updates a model in place so existing UI items (and their focus) are kept.
fn sync<T: Clone + 'static>(model: &VecModel<T>, items: Vec<T>) {
    if model.row_count() != items.len() {
        model.set_vec(items);
        return;
    }
    for (i, item) in items.into_iter().enumerate() {
        model.set_row_data(i, item);
    }
}

/// Runs the app until the window closes.
pub fn run(platform: Platform, config_path: PathBuf, media: Arc<dyn MediaBackend>) -> Result<()> {
    // The credit must be as its maker sealed it; a changed copy only says so.
    let Some(credit) = crate::credit::credit() else {
        warn!("the credit file was changed: not starting");
        eprintln!("LumaCast: {}. {}", crate::credit::CHANGED, crate::credit::CHANGED_DETAIL.replace('\n', " "));
        let window = AppWindow::new()?;
        window.set_changed_copy(crate::credit::CHANGED.into());
        window.set_changed_detail(crate::credit::CHANGED_DETAIL.into());
        window.run()?;
        return Ok(());
    };
    config::write_default_if_missing(&config_path);
    let cfg = config::load(&config_path).unwrap_or_else(|e| {
        warn!(error = format!("{e:#}"), "using default settings");
        Config::default()
    });
    info!(config = %config_path.display(), ?platform, "starting LumaCast");
    let fullscreen = platform == Platform::AndroidTv || cfg.ui.fullscreen;
    let device = DeviceInfo {
        address: discovery::default_route_ipv4().map(|ip| ip.to_string()),
        link: link_label(),
        host: discovery::advertised_host(&cfg),
        version: lumacast_receiver::VERSION.trim().into(),
    };

    let window = AppWindow::new()?;
    let rows = Rc::new(VecModel::default());
    let chips = Rc::new(VecModel::default());
    let steps = Rc::new(VecModel::default());
    let overview = Rc::new(VecModel::default());
    let ticks = Rc::new(VecModel::default());
    let hardware = Rc::new(VecModel::default());
    let about = Rc::new(VecModel::default());
    window.set_overview(ModelRc::from(overview.clone()));
    window.set_ticks(ModelRc::from(ticks.clone()));
    window.set_hardware(ModelRc::from(hardware.clone()));
    window.set_about(ModelRc::from(about.clone()));
    window.set_rows(ModelRc::from(rows.clone()));
    window.set_chips(ModelRc::from(chips.clone()));
    window.set_steps(ModelRc::from(steps.clone()));
    window.set_qr(crate::credit::qr_image(&format!("{}#coffee", credit.page)));
    window.set_credit_words(ModelRc::new(VecModel::from(credit.words.iter().map(|w| w.into()).collect::<Vec<slint::SharedString>>())));
    window.set_credit_maker(credit.maker.as_str().into());
    window.set_credit_page(credit.page.trim_start_matches("https://").trim_end_matches('/').into());

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let controller = Rc::new(Controller {
        window: window.clone_strong(),
        platform,
        state: RefCell::new(UiState::new(platform, cfg, device)),
        rt,
        engine: RefCell::default(),
        media,
        config_path,
        overlay_timer: Timer::default(),
        toast_timer: Timer::default(),
        early: RefCell::default(),
        trimmer: RefCell::default(),
        fitted: Cell::new(None),
        shown: Cell::new(None),
        rows,
        chips,
        steps,
        overview,
        ticks,
        hardware,
        about,
    });
    CONTROLLER.with(|c| *c.borrow_mut() = Rc::downgrade(&controller));
    wire(&window, &controller);

    controller.render();
    controller.start_engine();
    detect_hardware();
    window.show()?;
    if fullscreen {
        window.window().set_fullscreen(true);
    }
    // Look for newer parts shortly after starting, then once a day. Nothing pops up: when a part
    // has an update, a small dot appears on the info icon next to the version.
    #[cfg(any(target_os = "linux", windows))]
    let _updates = {
        Timer::single_shot(Duration::from_secs(20), crate::components::check);
        let daily = Timer::default();
        daily.start(TimerMode::Repeated, Duration::from_secs(24 * 60 * 60), crate::components::check);
        daily
    };
    // The address on the page follows the PC from one network to another.
    let network = Timer::default();
    network.start(TimerMode::Repeated, Duration::from_secs(10), || {
        with_controller(|c| {
            let address = discovery::default_route_ipv4().map(|ip| ip.to_string());
            if c.state.borrow().screen != Screen::Casting && c.state.borrow().device.address != address {
                {
                    let mut s = c.state.borrow_mut();
                    s.device.address = address;
                    s.device.link = link_label();
                }
                c.render();
            }
        })
    });
    #[cfg(feature = "screenshots")]
    if let Some(dir) = std::env::var_os("LUMACAST_SCREENSHOTS") {
        tour::start(controller.clone(), PathBuf::from(dir));
    } else if let Some(dir) = std::env::var_os("LUMACAST_SNAPSHOTS_LIVE") {
        tour::start_live(controller.clone(), PathBuf::from(dir), 13);
    }
    slint::run_event_loop()?;
    window.hide()?;

    // Stop receiving and withdraw the announcement. If something (say a sound server that doesn't
    // answer) still holds on after a few seconds, leave anyway: a closed window must mean a
    // closed LumaCast, with nothing left running in the background.
    let engine = controller.engine.borrow_mut().take();
    if let Some(engine) = engine {
        let stopped = controller.rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), engine.stop()).await });
        if stopped.is_err() {
            warn!("still stopping after 3 s: leaving anyway");
            std::process::exit(0);
        }
    }
    Ok(())
}

/// Developer tool: drives every screen with example data and saves PNG snapshots.
#[cfg(feature = "screenshots")]
mod tour {
    use super::*;
    use lumacast_receiver::CastInfo;
    use std::cell::Cell;

    type Step = (&'static str, Box<dyn Fn(&Rc<Controller>)>);

    fn steps() -> Vec<Step> {
        vec![
            ("1-ready", Box::new(|c| {
                // Example name and documentation address (RFC 5737), so screenshots show no real ones.
                c.state.borrow_mut().cfg.receiver.name = "LumaCast".into();
                c.state.borrow_mut().phones = Some(crate::state::Phones::Ready);
                c.on_status(Status::Ready { name: String::new(), address: Some("192.0.2.10".into()), last_error: None })
            })),
            ("2-rename-hover", Box::new(|c| c.apply(|s| s.start_rename()))),
            ("3-panel", Box::new(|c| {
                c.apply(|s| s.cancel_rename());
                c.apply(|s| s.open_settings());
                c.key("down");
                c.key("down");
            })),
            ("3b-panel-end", Box::new(|c| (0..14).for_each(|_| c.key("down")))),
            ("4-hardware-open", Box::new(|c| {
                c.apply(|s| s.close_settings());
                use lumacast_receiver::adapters::{Adapter, AdapterKind::*};
                let adapter = |kind, name: &str, interface: &str, driver: &str, mbps: Option<u64>, max_mbps| Adapter {
                    kind,
                    name: name.into(),
                    interface: interface.into(),
                    driver: Some(driver.into()),
                    connected: mbps.is_some(),
                    mbps: mbps.filter(|_| kind == Lan),
                    max_mbps,
                    address: mbps.map(|_| [192, 168, 1, 20].into()),
                };
                c.state.borrow_mut().adapters = Some(vec![
                    adapter(WiFi, "Intel Wi-Fi 7 BE200", "wlan0", "iwlwifi", Some(1), None),
                    adapter(Lan, "Intel Ethernet Controller I226-V", "enp3s0", "igc", Some(2500), Some(2500)),
                ]);
                c.state.borrow_mut().hardware = Some(lumacast_receiver::wifi_hardware::WifiHardware {
                    ghz5: Some(true),
                    ghz6: Some(true),
                    wifi_direct: Some(true),
                    generation: Some(7),
                });
                c.apply(|s| s.toggle_hardware());
            })),
            ("5-hardware-folded", Box::new(|c| c.apply(|s| s.toggle_hardware()))),
            ("6-about", Box::new(|c| {
                c.apply(|s| {
                    s.set_about(true);
                    vec![]
                })
            })),
            ("7-connecting", Box::new(|c| {
                c.apply(|s| {
                    s.set_about(false);
                    vec![]
                });
                c.on_status(Status::Connecting { source: "DESKTOP-7Q2".into(), step: 1 })
            })),
            ("7b-pin", Box::new(|c| c.on_status(Status::ShowPin { source: "Galaxy A24".into(), pin: "40318585".into() }))),
            ("8-casting", Box::new(|c| {
                c.on_status(Status::Casting(CastInfo {
                    source: "DESKTOP-7Q2".into(),
                    video: Some(wfd_core::video::CEA_MODES[8]),
                    audio: Some(wfd_core::AudioCodec::Aac),
                    uibc: true,
                }));
                c.show_frame(test_pattern(1920, 1080));
            })),
        ]
    }

    /// A stand-in for the PC's picture.
    fn test_pattern(w: u32, h: u32) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
        for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let in_window = (x > 200 && x < 1100 && y > 150 && y < 750) || (x > 900 && x < 1700 && y > 350 && y < 850);
            *px = if in_window {
                Rgba8Pixel { r: 244, g: 246, b: 250, a: 255 }
            } else if y > h - 80 {
                Rgba8Pixel { r: 22, g: 28, b: 42, a: 255 }
            } else {
                Rgba8Pixel { r: (30 + x * 40 / w) as u8, g: (50 + y * 50 / h) as u8, b: (110 + x * 60 / w) as u8, a: 255 }
            };
        }
        buf
    }

    pub fn start(controller: Rc<Controller>, dir: PathBuf) {
        let _ = std::fs::create_dir_all(&dir);
        let steps = steps();
        let index = Rc::new(Cell::new(0usize));
        let timer = Rc::new(Timer::default());
        let keep = timer.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(900), move || {
            let i = index.get();
            if i > 0 {
                let name = steps[i - 1].0;
                match controller.window.window().take_snapshot() {
                    Ok(shot) => save_png(&dir.join(format!("{name}.png")), &shot),
                    Err(e) => warn!(%e, "snapshot failed"),
                }
            }
            if i == steps.len() {
                let _ = &keep;
                let _ = slint::quit_event_loop();
                return;
            }
            (steps[i].1)(&controller);
            index.set(i + 1);
        });
        std::mem::forget(timer);
    }

    /// Snapshots whatever is on screen every 2 s (for testing with a real stream), then quits.
    pub fn start_live(controller: Rc<Controller>, dir: PathBuf, shots: usize) {
        let _ = std::fs::create_dir_all(&dir);
        let taken = Rc::new(Cell::new(0usize));
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
            let n = taken.get() + 1;
            taken.set(n);
            if let Ok(shot) = controller.window.window().take_snapshot() {
                save_png(&dir.join(format!("live-{n:02}.png")), &shot);
            }
            if n >= shots {
                let _ = slint::quit_event_loop();
            }
        });
        std::mem::forget(timer);
    }

    fn save_png(path: &std::path::Path, shot: &SharedPixelBuffer<Rgba8Pixel>) {
        let file = match std::fs::File::create(path) {
            Ok(f) => f,
            Err(e) => return warn!(%e, "can't write {}", path.display()),
        };
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), shot.width(), shot.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        match enc.write_header().and_then(|mut w| w.write_image_data(shot.as_bytes())) {
            Ok(()) => info!(path = %path.display(), "saved screenshot"),
            Err(e) => warn!(%e, "PNG encoding failed"),
        }
    }
}

fn wire(window: &AppWindow, controller: &Rc<Controller>) {
    let weak = Rc::downgrade(controller);
    let on = move |f: Box<dyn Fn(&Rc<Controller>)>| {
        let weak = weak.clone();
        move || {
            if let Some(c) = weak.upgrade() {
                f(&c);
            }
        }
    };
    let weak = Rc::downgrade(controller);
    let with = move || weak.upgrade();

    window.on_key({
        let with = with.clone();
        move |k| {
            if let Some(c) = with() {
                c.key(&k);
            }
        }
    });
    window.on_open_sister(on(Box::new(|c| c.apply(|_| vec![Effect::OpenSister]))));
    #[cfg(any(target_os = "linux", windows))]
    window.on_open_website(|section| drop(std::thread::spawn(move || crate::website::open(&section))));
    window.on_open_settings(on(Box::new(|c| c.apply(|s| s.open_settings()))));
    window.on_cancel_clicked(on(Box::new(|c| c.apply(|_| vec![Effect::Disconnect]))));
    window.on_screen_clicked(on(Box::new(|c| c.key("any"))));
    window.on_input_key(|text, down| {
        if let Some((usage, ascii)) = lumacast_receiver::input::key_usage(&text) {
            lumacast_receiver::input::send(lumacast_receiver::input::InputEvent::Key { usage, ascii, down });
        }
    });
    window.on_input_wheel(|notches| {
        lumacast_receiver::input::send(lumacast_receiver::input::InputEvent::Wheel(notches.clamp(-1, 1) as i8));
    });
    window.on_input_pointer({
        let with = with.clone();
        move |kind, button, x, y, w, h| {
            if let Some(c) = with() {
                c.send_pointer(kind, button, x, y, (w, h));
            }
        }
    });
    window.on_cast_button({
        let with = with.clone();
        move |b| {
            if let Some(c) = with() {
                c.apply(|s| s.click_cast_button(b.max(0) as usize));
            }
        }
    });
    window.on_close_settings(on(Box::new(|c| c.apply(|s| s.close_settings()))));
    window.on_rename(on(Box::new(|c| c.apply(|s| s.start_rename()))));
    window.on_toggle_hardware(on(Box::new(|c| c.apply(|s| s.toggle_hardware()))));
    window.on_show_about({
        let with = with.clone();
        move |open| {
            if let Some(c) = with() {
                c.apply(|s| {
                    s.set_about(open);
                    vec![]
                });
            }
            #[cfg(any(target_os = "linux", windows))]
            if open {
                crate::components::check();
            }
        }
    });
    #[cfg(any(target_os = "linux", windows))]
    window.on_component_clicked(|i| crate::components::clicked(i.max(0) as usize));
    window.on_row_clicked({
        let with = with.clone();
        move |i| {
            if let Some(c) = with() {
                c.apply(|s| s.click_row(i.max(0) as usize));
            }
        }
    });
    window.on_option_clicked({
        let with = with.clone();
        move |i, j| {
            if let Some(c) = with() {
                c.apply(|s| s.click_option(i.max(0) as usize, j.max(0) as usize));
            }
        }
    });
    window.on_step_clicked({
        let with = with.clone();
        move |i, d| {
            if let Some(c) = with() {
                c.apply(|s| s.click_step(i.max(0) as usize, d.signum()));
            }
        }
    });
    window.on_name_accepted(move |text| {
        if let Some(c) = with() {
            c.apply(|s| s.name_entered(&text));
        }
    });
}

/// Where a point of the casting screen falls on the frame, in frame pixels: the shown part of
/// the frame is scaled to fit the screen (or to fill it, cut at the edges) and centred.
fn picture_point(
    (x, y): (f32, f32),
    (w, h): (f32, f32),
    shown: crate::trim::Rect,
    fill: bool,
) -> Option<(f32, f32)> {
    if w <= 0.0 || h <= 0.0 || shown.width == 0 || shown.height == 0 {
        return None;
    }
    let (sw, sh) = (shown.width as f32, shown.height as f32);
    let scale = if fill { (w / sw).max(h / sh) } else { (w / sw).min(h / sh) };
    let (left, top) = ((w - sw * scale) / 2.0, (h - sh * scale) / 2.0);
    let fx = ((x - left) / scale).clamp(0.0, sw - 1.0);
    let fy = ((y - top) / scale).clamp(0.0, sh - 1.0);
    Some((shown.x as f32 + fx, shown.y as f32 + fy))
}

#[cfg(test)]
mod pointer_tests {
    use super::picture_point;
    use crate::trim::Rect;

    #[test]
    fn mouse_lands_on_the_picture() {
        let whole = Rect { x: 0, y: 0, width: 1920, height: 1080 };
        // A 16:9 picture in a 4:3 window has bars at the top and bottom.
        assert_eq!(picture_point((400.0, 300.0), (800.0, 600.0), whole, false), Some((960.0, 540.0)));
        assert_eq!(picture_point((0.0, 75.0), (800.0, 600.0), whole, false), Some((0.0, 0.0)));
        // A phone picture with its black bars trimmed away.
        let phone = Rect { x: 656, y: 0, width: 608, height: 1080 };
        assert_eq!(picture_point((0.0, 0.0), (608.0, 1080.0), phone, false), Some((656.0, 0.0)));
    }
}
