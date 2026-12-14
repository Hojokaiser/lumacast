//! H.264 video format negotiation (`wfd_video_formats`, Wi-Fi Display R1 tables).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoMode {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub interlaced: bool,
}

const fn p(width: u16, height: u16, fps: u8) -> VideoMode {
    VideoMode { width, height, fps, interlaced: false }
}

const fn i(width: u16, height: u16, fps: u8) -> VideoMode {
    VideoMode { width, height, fps, interlaced: true }
}

/// CEA resolution/refresh-rate table; the index is the bit position.
pub const CEA_MODES: [VideoMode; 17] = [
    p(640, 480, 60), p(720, 480, 60), i(720, 480, 60), p(720, 576, 50), i(720, 576, 50),
    p(1280, 720, 30), p(1280, 720, 60), p(1920, 1080, 30), p(1920, 1080, 60), i(1920, 1080, 60),
    p(1280, 720, 25), p(1280, 720, 50), p(1920, 1080, 25), p(1920, 1080, 50), i(1920, 1080, 50),
    p(1280, 720, 24), p(1920, 1080, 24),
];

/// VESA table; the index is the bit position.
pub const VESA_MODES: [VideoMode; 30] = [
    p(800, 600, 30), p(800, 600, 60), p(1024, 768, 30), p(1024, 768, 60), p(1152, 864, 30),
    p(1152, 864, 60), p(1280, 768, 30), p(1280, 768, 60), p(1280, 800, 30), p(1280, 800, 60),
    p(1360, 768, 30), p(1360, 768, 60), p(1366, 768, 30), p(1366, 768, 60), p(1280, 1024, 30),
    p(1280, 1024, 60), p(1400, 1050, 30), p(1400, 1050, 60), p(1440, 900, 30), p(1440, 900, 60),
    p(1600, 900, 30), p(1600, 900, 60), p(1600, 1200, 30), p(1600, 1200, 60), p(1680, 1024, 30),
    p(1680, 1024, 60), p(1680, 1050, 30), p(1680, 1050, 60), p(1920, 1200, 30), p(1920, 1200, 60),
];

/// Handheld table; the index is the bit position.
pub const HH_MODES: [VideoMode; 12] = [
    p(800, 480, 30), p(800, 480, 60), p(854, 480, 30), p(854, 480, 60), p(864, 480, 30),
    p(864, 480, 60), p(640, 360, 30), p(640, 360, 60), p(960, 540, 30), p(960, 540, 60),
    p(848, 480, 30), p(848, 480, 60),
];

/// What the receiver is willing to decode and display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoLimits {
    pub max_width: u16,
    pub max_height: u16,
    pub max_fps: u8,
    pub allow_interlaced: bool,
}

impl Default for VideoLimits {
    fn default() -> Self {
        Self { max_width: 1920, max_height: 1080, max_fps: 60, allow_interlaced: false }
    }
}

impl VideoLimits {
    fn allows(&self, m: &VideoMode) -> bool {
        m.width <= self.max_width
            && m.height <= self.max_height
            && m.fps <= self.max_fps
            && (self.allow_interlaced || !m.interlaced)
    }
}

fn mask(table: &[VideoMode], limits: &VideoLimits) -> u32 {
    table
        .iter()
        .enumerate()
        .filter(|(_, m)| limits.allows(m))
        .fold(0, |acc, (bit, _)| acc | (1 << bit))
}

/// The `wfd_video_formats` value the sink offers in its M3 reply.
///
/// Offers Constrained Baseline and Constrained High profile up to level 4.2,
/// with the largest allowed CEA mode as the native resolution.
pub fn sink_video_formats(limits: &VideoLimits) -> String {
    let cea = mask(&CEA_MODES, limits);
    let vesa = mask(&VESA_MODES, limits);
    let hh = mask(&HH_MODES, limits);
    let native_index = CEA_MODES
        .iter()
        .enumerate()
        .filter(|(_, m)| limits.allows(m))
        .max_by_key(|(_, m)| (u32::from(m.width) * u32::from(m.height), m.fps))
        .map_or(0, |(idx, _)| idx);
    // native: bits 7:3 = table index, bits 2:0 = table (0 = CEA)
    let native = (native_index as u8) << 3;
    format!("{native:02x} 00 03 10 {cea:08x} {vesa:08x} {hh:08x} 00 0000 0000 00 none none")
}

/// Decodes the single mode the source selected in M4.
pub fn parse_selected_format(value: &str) -> Option<VideoMode> {
    let fields: Vec<&str> = value.split(',').next()?.split_whitespace().collect();
    if fields.len() < 7 {
        return None;
    }
    let tables: [(&[VideoMode], usize); 3] = [(&CEA_MODES, 4), (&VESA_MODES, 5), (&HH_MODES, 6)];
    for (table, field) in tables {
        let bits = u32::from_str_radix(fields[field], 16).ok()?;
        if bits != 0 {
            return table.get(bits.trailing_zeros() as usize).copied();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_offer_is_progressive_up_to_1080p60() {
        let offer = sink_video_formats(&VideoLimits::default());
        assert!(offer.starts_with("40 00 03 10 0001bdeb "), "{offer}");
        assert!(offer.ends_with(" none none"));
    }

    #[test]
    fn limits_restrict_cea_mask() {
        let limits = VideoLimits { max_width: 1280, max_height: 720, max_fps: 60, allow_interlaced: false };
        let offer = sink_video_formats(&limits);
        // 720p60 is CEA index 6 -> native 0x30
        assert!(offer.starts_with("30 00 03 10 00008c6b "), "{offer}");
    }

    #[test]
    fn parses_selected_mode() {
        let m = parse_selected_format("00 00 02 10 00000080 00000000 00000000 00 0000 0000 00 none none").unwrap();
        assert_eq!(m, p(1920, 1080, 30));
        let v = parse_selected_format("00 00 01 01 00000000 00002000 00000000 00 0000 0000 00 none none").unwrap();
        assert_eq!(v, p(1366, 768, 60));
    }
}
