//! UIBC: the receiver sends keyboard and mouse input back to the source over TCP.
//!
//! Two input categories exist:
//! * **Generic**: absolute pointer (left button only), key down/up, scroll.
//!   Coordinates are in the negotiated stream resolution.
//! * **HIDC**: raw USB HID reports. This gives a full keyboard and mouse
//!   (right/middle button, wheel, modifiers), so it is preferred when the source accepts it.
//!
//! Every packet starts with a 4-byte header:
//! `V(2) T(1) reserved(5) | reserved(4) category(4) | length(16, whole packet)`,
//! followed by an optional 16-bit timestamp when `T` is set.

pub const UIBC_VERSION: u8 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InputCategory {
    Generic = 0,
    Hidc = 1,
}

fn frame(category: InputCategory, timestamp: Option<u16>, body: &[u8]) -> Vec<u8> {
    let ts_len = if timestamp.is_some() { 2 } else { 0 };
    let total = 4 + ts_len + body.len();
    let total = u16::try_from(total).expect("UIBC packet larger than 64 KiB");
    let mut out = Vec::with_capacity(total as usize);
    out.push((UIBC_VERSION << 6) | (u8::from(timestamp.is_some()) << 5));
    out.push(category as u8);
    out.extend_from_slice(&total.to_be_bytes());
    if let Some(ts) = timestamp {
        out.extend_from_slice(&ts.to_be_bytes());
    }
    out.extend_from_slice(body);
    out
}

// ---------------------------------------------------------------- Generic

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenericEvent {
    PointerDown { x: u16, y: u16 },
    PointerUp { x: u16, y: u16 },
    PointerMove { x: u16, y: u16 },
    KeyDown { code: u16 },
    KeyUp { code: u16 },
    /// VERIFY: scroll amount encoding (signed units) against the WFD spec, table 4-16.
    VerticalScroll(i16),
    HorizontalScroll(i16),
}

impl GenericEvent {
    fn ie_id(&self) -> u8 {
        match self {
            Self::PointerDown { .. } => 0,
            Self::PointerUp { .. } => 1,
            Self::PointerMove { .. } => 2,
            Self::KeyDown { .. } => 3,
            Self::KeyUp { .. } => 4,
            Self::VerticalScroll(_) => 6,
            Self::HorizontalScroll(_) => 7,
        }
    }

    fn describe(&self) -> Vec<u8> {
        match *self {
            Self::PointerDown { x, y } | Self::PointerUp { x, y } | Self::PointerMove { x, y } => {
                // one pointer, pointer id 0
                let mut d = vec![1, 0];
                d.extend_from_slice(&x.to_be_bytes());
                d.extend_from_slice(&y.to_be_bytes());
                d
            }
            Self::KeyDown { code } | Self::KeyUp { code } => {
                let mut d = vec![0];
                d.extend_from_slice(&code.to_be_bytes());
                d.extend_from_slice(&0u16.to_be_bytes());
                d
            }
            Self::VerticalScroll(amount) | Self::HorizontalScroll(amount) => amount.to_be_bytes().to_vec(),
        }
    }
}

pub fn encode_generic(event: &GenericEvent, timestamp: Option<u16>) -> Vec<u8> {
    let describe = event.describe();
    let mut body = vec![event.ie_id()];
    body.extend_from_slice(&(describe.len() as u16).to_be_bytes());
    body.extend_from_slice(&describe);
    frame(InputCategory::Generic, timestamp, &body)
}

/// Maps a point on the receiver's screen to the negotiated stream resolution.
pub fn to_stream_coords(x: u32, y: u32, screen: (u32, u32), stream: (u32, u32)) -> (u16, u16) {
    let scale = |v: u32, from: u32, to: u32| -> u16 {
        if from == 0 || to == 0 {
            return 0;
        }
        let scaled = u64::from(v.min(from - 1)) * u64::from(to) / u64::from(from);
        scaled.min(u64::from(to - 1)).min(u64::from(u16::MAX)) as u16
    };
    (scale(x, screen.0, stream.0), scale(y, screen.1, stream.1))
}

// ---------------------------------------------------------------- HIDC

pub const INPUT_PATH_USB: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HidType {
    Keyboard = 0,
    Mouse = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HidUsage {
    Report = 0,
    ReportDescriptor = 1,
}

pub fn encode_hidc(hid: HidType, usage: HidUsage, data: &[u8], timestamp: Option<u16>) -> Vec<u8> {
    let mut body = vec![INPUT_PATH_USB, hid as u8, usage as u8];
    body.extend_from_slice(&(data.len() as u16).to_be_bytes());
    body.extend_from_slice(data);
    frame(InputCategory::Hidc, timestamp, &body)
}

/// Standard USB boot-protocol keyboard (8-byte reports).
pub const KEYBOARD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0,
];

/// 3-button relative mouse with wheel (4-byte reports).
pub const MOUSE_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03,
    0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81, 0x03,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x03,
    0x81, 0x06, 0xC0, 0xC0,
];

/// Tracks pressed keys and builds boot-protocol keyboard reports.
/// Keys are USB HID usage IDs (keyboard page 0x07); 0xE0–0xE7 are modifiers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyboardState {
    modifiers: u8,
    keys: Vec<u8>,
}

impl KeyboardState {
    pub fn press(&mut self, usage: u8) {
        if (0xE0..=0xE7).contains(&usage) {
            self.modifiers |= 1 << (usage - 0xE0);
        } else if !self.keys.contains(&usage) {
            self.keys.push(usage);
        }
    }

    pub fn release(&mut self, usage: u8) {
        if (0xE0..=0xE7).contains(&usage) {
            self.modifiers &= !(1 << (usage - 0xE0));
        } else {
            self.keys.retain(|k| *k != usage);
        }
    }

    pub fn report(&self) -> [u8; 8] {
        let mut r = [0u8; 8];
        r[0] = self.modifiers;
        if self.keys.len() > 6 {
            // Rollover error: report ErrorRollOver in every slot.
            r[2..].fill(0x01);
        } else {
            r[2..2 + self.keys.len()].copy_from_slice(&self.keys);
        }
        r
    }
}

pub mod buttons {
    pub const LEFT: u8 = 0b001;
    pub const RIGHT: u8 = 0b010;
    pub const MIDDLE: u8 = 0b100;
}

pub fn mouse_report(buttons: u8, dx: i8, dy: i8, wheel: i8) -> [u8; 4] {
    [buttons & 0b111, dx as u8, dy as u8, wheel as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_pointer_move_layout() {
        let p = encode_generic(&GenericEvent::PointerMove { x: 100, y: 200 }, None);
        assert_eq!(p, [0x00, 0x00, 0x00, 0x0D, 0x02, 0x00, 0x06, 0x01, 0x00, 0x00, 0x64, 0x00, 0xC8]);
    }

    #[test]
    fn timestamp_sets_flag_and_length() {
        let p = encode_generic(&GenericEvent::KeyDown { code: 0x41 }, Some(0x1234));
        assert_eq!(p[0], 0x20);
        assert_eq!(u16::from_be_bytes([p[2], p[3]]) as usize, p.len());
        assert_eq!(&p[4..6], &[0x12, 0x34]);
    }

    #[test]
    fn hidc_mouse_report() {
        let p = encode_hidc(HidType::Mouse, HidUsage::Report, &mouse_report(buttons::RIGHT, -1, 2, 0), None);
        assert_eq!(p[1], InputCategory::Hidc as u8);
        assert_eq!(&p[4..9], &[INPUT_PATH_USB, 1, 0, 0x00, 0x04]);
        assert_eq!(&p[9..], &[0x02, 0xFF, 0x02, 0x00]);
    }

    #[test]
    fn keyboard_modifiers_and_keys() {
        let mut kb = KeyboardState::default();
        kb.press(0xE1); // left shift
        kb.press(0x04); // A
        assert_eq!(kb.report(), [0x02, 0, 0x04, 0, 0, 0, 0, 0]);
        kb.release(0xE1);
        kb.release(0x04);
        assert_eq!(kb.report(), [0; 8]);
    }

    #[test]
    fn scales_coordinates() {
        assert_eq!(to_stream_coords(3839, 2159, (3840, 2160), (1920, 1080)), (1919, 1079));
        assert_eq!(to_stream_coords(0, 0, (3840, 2160), (1920, 1080)), (0, 0));
    }
}
