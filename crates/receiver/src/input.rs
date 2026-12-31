//! Keyboard and mouse from the receiver to the casting PC (UIBC).
//!
//! The app reports what the user does in LumaCast's window ([`send`]); the engine, while a UIBC
//! connection is open, turns it into UIBC packets for that source ([`Encoder`]). The pointer
//! travels as Generic absolute positions (so it lands where the user points, also in a window);
//! keys and the other mouse buttons travel as HID reports when the source accepts them,
//! otherwise as Generic events.

use std::sync::Mutex;

use tokio::sync::mpsc::Sender;
use uibc::{GenericEvent, HidType, HidUsage, KeyboardState};

/// Something the user did in LumaCast's window while it shows a cast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    /// A key, as a USB HID usage (keyboard page 0x07, 0xE0–0xE7 are modifiers), with the ASCII
    /// code it types when there is one (for sources that only take Generic keys).
    Key { usage: u8, ascii: Option<u8>, down: bool },
    /// Pointer position as a share of the picture (0..1 from the left/top).
    Move { x: f32, y: f32 },
    Button { button: MouseButton, down: bool, x: f32, y: f32 },
    /// Wheel notches; positive scrolls up.
    Wheel(i8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Input waiting for a source that takes it slowly.
pub(crate) const QUEUE: usize = 256;

static SINK: Mutex<Option<Sender<InputEvent>>> = Mutex::new(None);

/// Sends input to the casting PC; false when no PC accepts it (no cast, or control is off).
pub fn send(event: InputEvent) -> bool {
    SINK.lock().unwrap().as_ref().is_some_and(|tx| {
        // When the source falls behind, skip pointer moves (the next one replaces them) but keep
        // room for keys and buttons: a lost release would leave a key held down over there.
        if matches!(event, InputEvent::Move { .. }) && tx.capacity() < QUEUE / 2 {
            return !tx.is_closed();
        }
        tx.try_send(event).is_ok()
    })
}

/// Whether a casting PC takes keyboard and mouse input right now.
pub fn active() -> bool {
    SINK.lock().unwrap().as_ref().is_some_and(|tx| !tx.is_closed())
}

pub(crate) fn set_sink(tx: Option<Sender<InputEvent>>) {
    *SINK.lock().unwrap() = tx;
}

/// Turns input events into UIBC packets for one source.
pub struct Encoder {
    hidc: bool,
    generic: bool,
    /// Stream resolution, for Generic pointer coordinates.
    stream: (u16, u16),
    keyboard: KeyboardState,
    buttons: u8,
    last: (u16, u16),
}

impl Encoder {
    pub fn new(generic: bool, hidc: bool, stream: (u16, u16)) -> Self {
        Self { hidc, generic, stream, keyboard: KeyboardState::default(), buttons: 0, last: (0, 0) }
    }

    /// Packets to send once, before any input: the HID report descriptors.
    pub fn start(&self) -> Vec<Vec<u8>> {
        if !self.hidc {
            return Vec::new();
        }
        vec![
            uibc::encode_hidc(HidType::Keyboard, HidUsage::ReportDescriptor, uibc::KEYBOARD_REPORT_DESCRIPTOR, None),
            uibc::encode_hidc(HidType::Mouse, HidUsage::ReportDescriptor, uibc::MOUSE_REPORT_DESCRIPTOR, None),
        ]
    }

    fn point(&mut self, x: f32, y: f32) -> (u16, u16) {
        let scale = |v: f32, size: u16| ((v.clamp(0.0, 1.0) * f32::from(size)) as u16).min(size.saturating_sub(1));
        self.last = (scale(x, self.stream.0), scale(y, self.stream.1));
        self.last
    }

    fn generic(&self, event: GenericEvent) -> Vec<u8> {
        uibc::encode_generic(&event, None)
    }

    fn mouse_report(&self, wheel: i8) -> Vec<u8> {
        uibc::encode_hidc(HidType::Mouse, HidUsage::Report, &uibc::mouse_report(self.buttons, 0, 0, wheel), None)
    }

    pub fn encode(&mut self, event: InputEvent) -> Vec<Vec<u8>> {
        match event {
            InputEvent::Key { usage, ascii, down } => {
                if self.hidc {
                    if down {
                        self.keyboard.press(usage);
                    } else {
                        self.keyboard.release(usage);
                    }
                    vec![uibc::encode_hidc(HidType::Keyboard, HidUsage::Report, &self.keyboard.report(), None)]
                } else if let (true, Some(code)) = (self.generic, ascii) {
                    let code = u16::from(code);
                    vec![self.generic(if down { GenericEvent::KeyDown { code } } else { GenericEvent::KeyUp { code } })]
                } else {
                    Vec::new()
                }
            }
            InputEvent::Move { x, y } => {
                let (x, y) = self.point(x, y);
                if self.generic { vec![self.generic(GenericEvent::PointerMove { x, y })] } else { Vec::new() }
            }
            InputEvent::Button { button, down, x, y } => {
                let (x, y) = self.point(x, y);
                if button == MouseButton::Left && self.generic {
                    // Generic pointers press where they are, so the click lands on the right spot.
                    return vec![self.generic(if down { GenericEvent::PointerDown { x, y } } else { GenericEvent::PointerUp { x, y } })];
                }
                if !self.hidc {
                    return Vec::new();
                }
                let bit = match button {
                    MouseButton::Left => uibc::buttons::LEFT,
                    MouseButton::Right => uibc::buttons::RIGHT,
                    MouseButton::Middle => uibc::buttons::MIDDLE,
                };
                if down {
                    self.buttons |= bit;
                } else {
                    self.buttons &= !bit;
                }
                // Move there first (Generic), then press without moving (HID), so the menu
                // opens where the user clicked.
                let mut out = Vec::new();
                if self.generic {
                    out.push(self.generic(GenericEvent::PointerMove { x, y }));
                }
                out.push(self.mouse_report(0));
                out
            }
            InputEvent::Wheel(notches) => {
                if self.hidc {
                    vec![self.mouse_report(notches)]
                } else if self.generic {
                    vec![self.generic(GenericEvent::VerticalScroll(i16::from(notches)))]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

/// USB HID keyboard usage for a character or a named key as LumaCast's window reports it
/// (Slint's key text: a character, or a private-use code point for special keys), and the
/// ASCII code it types. Letters are case-free: Shift travels as its own key.
pub fn key_usage(text: &str) -> Option<(u8, Option<u8>)> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let ascii = |b: u8| Some(b);
    Some(match c {
        'a'..='z' => (0x04 + (c as u8 - b'a'), ascii(c as u8)),
        'A'..='Z' => (0x04 + (c as u8 - b'A'), ascii(c as u8)),
        '1'..='9' => (0x1E + (c as u8 - b'1'), ascii(c as u8)),
        '0' => (0x27, ascii(b'0')),
        '!' => (0x1E, ascii(b'!')),
        '@' => (0x1F, ascii(b'@')),
        '#' => (0x20, ascii(b'#')),
        '$' => (0x21, ascii(b'$')),
        '%' => (0x22, ascii(b'%')),
        '^' => (0x23, ascii(b'^')),
        '&' => (0x24, ascii(b'&')),
        '*' => (0x25, ascii(b'*')),
        '(' => (0x26, ascii(b'(')),
        ')' => (0x27, ascii(b')')),
        '\n' | '\r' => (0x28, ascii(0x0D)),
        '\u{1b}' => (0x29, ascii(0x1B)),
        '\u{8}' => (0x2A, ascii(0x08)),
        '\t' => (0x2B, ascii(0x09)),
        ' ' => (0x2C, ascii(b' ')),
        '-' | '_' => (0x2D, ascii(c as u8)),
        '=' | '+' => (0x2E, ascii(c as u8)),
        '[' | '{' => (0x2F, ascii(c as u8)),
        ']' | '}' => (0x30, ascii(c as u8)),
        '\\' | '|' => (0x31, ascii(c as u8)),
        ';' | ':' => (0x33, ascii(c as u8)),
        '\'' | '"' => (0x34, ascii(c as u8)),
        '`' | '~' => (0x35, ascii(c as u8)),
        ',' | '<' => (0x36, ascii(c as u8)),
        '.' | '>' => (0x37, ascii(c as u8)),
        '/' | '?' => (0x38, ascii(c as u8)),
        '\u{7f}' => (0x4C, ascii(0x7F)), // Delete
        // Slint's special keys (i_slint_common::key_codes).
        '\u{10}' => (0xE1, None), // Shift
        '\u{11}' => (0xE0, None), // Control
        '\u{12}' => (0xE2, None), // Alt
        '\u{13}' => (0xE6, None), // AltGr
        '\u{14}' => (0x39, None), // CapsLock
        '\u{15}' => (0xE5, None), // ShiftR
        '\u{16}' => (0xE4, None), // ControlR
        '\u{17}' => (0xE3, None), // Meta (Windows key)
        '\u{18}' => (0xE7, None), // MetaR
        '\u{F700}' => (0x52, None), // Up
        '\u{F701}' => (0x51, None), // Down
        '\u{F702}' => (0x50, None), // Left
        '\u{F703}' => (0x4F, None), // Right
        '\u{F704}'..='\u{F70F}' => (0x3A + (c as u32 - 0xF704) as u8, None), // F1–F12
        '\u{F727}' => (0x49, None), // Insert
        '\u{F729}' => (0x4A, None), // Home
        '\u{F72B}' => (0x4D, None), // End
        '\u{F72C}' => (0x4B, None), // Page Up
        '\u{F72D}' => (0x4E, None), // Page Down
        '\u{F731}' => (0x46, None), // Print Screen (Slint's SysReq)
        '\u{F72F}' => (0x47, None), // Scroll Lock
        '\u{F730}' => (0x48, None), // Pause
        '\u{F735}' => (0x65, None), // Menu
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_become_hid_usages() {
        assert_eq!(key_usage("a"), Some((0x04, Some(b'a'))));
        assert_eq!(key_usage("Z"), Some((0x1D, Some(b'Z'))));
        assert_eq!(key_usage("0"), Some((0x27, Some(b'0'))));
        assert_eq!(key_usage("\n"), Some((0x28, Some(0x0D))));
        assert_eq!(key_usage("\u{10}"), Some((0xE1, None)), "Shift");
        assert_eq!(key_usage("\u{F704}"), Some((0x3A, None)), "F1");
        assert_eq!(key_usage("\u{F70F}"), Some((0x45, None)), "F12");
        assert_eq!(key_usage("ab"), None);
    }

    #[test]
    fn hid_sources_get_descriptors_then_reports() {
        let mut enc = Encoder::new(true, true, (1920, 1080));
        assert_eq!(enc.start().len(), 2);
        let down = enc.encode(InputEvent::Key { usage: 0x04, ascii: Some(b'a'), down: true });
        assert_eq!(down.len(), 1);
        assert_eq!(down[0][1], 1, "HIDC category");
        assert_eq!(&down[0][down[0].len() - 8..], &[0, 0, 0x04, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn generic_only_sources_get_ascii_keys_and_absolute_pointer() {
        let mut enc = Encoder::new(true, false, (1920, 1080));
        assert!(enc.start().is_empty());
        let key = enc.encode(InputEvent::Key { usage: 0x04, ascii: Some(b'a'), down: true });
        assert_eq!(key, vec![uibc::encode_generic(&GenericEvent::KeyDown { code: 0x61 }, None)]);
        assert!(enc.encode(InputEvent::Key { usage: 0xE1, ascii: None, down: true }).is_empty(), "Shift has no ASCII");
        let click = enc.encode(InputEvent::Button { button: MouseButton::Left, down: true, x: 0.5, y: 1.0 });
        assert_eq!(click, vec![uibc::encode_generic(&GenericEvent::PointerDown { x: 960, y: 1079 }, None)]);
        assert!(enc.encode(InputEvent::Button { button: MouseButton::Right, down: true, x: 0.5, y: 0.5 }).is_empty());
    }

    #[test]
    fn right_click_moves_then_presses() {
        let mut enc = Encoder::new(true, true, (1280, 720));
        let out = enc.encode(InputEvent::Button { button: MouseButton::Right, down: true, x: 0.25, y: 0.5 });
        assert_eq!(out[0], uibc::encode_generic(&GenericEvent::PointerMove { x: 320, y: 360 }, None));
        assert_eq!(&out[1][out[1].len() - 4..], &[uibc::buttons::RIGHT, 0, 0, 0]);
        let wheel = enc.encode(InputEvent::Wheel(-1));
        assert_eq!(&wheel[0][wheel[0].len() - 4..], &[uibc::buttons::RIGHT, 0, 0, 0xFF]);
    }
}
