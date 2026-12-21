//! Finds the black bars a sender puts around its picture, so the window can leave them out.
//!
//! A phone whose screen is taller or wider than the 16:9 stream fills the rest with black. The
//! bars are part of the video, so only the receiver can take them away again.

/// Part of a frame, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn whole(width: u32, height: u32) -> Self {
        Self { x: 0, y: 0, width, height }
    }
}

/// Brightest value (0-255, any channel) still counted as a black bar. Video black is 16.
const BLACK: u8 = 40;
/// A row or column is picture once this many of its sampled pixels are brighter.
const BRIGHT_SAMPLES: usize = 3;
/// Pixels skipped between samples along a row or column.
const STEP: usize = 4;

/// Where the picture is in an RGBA frame (`stride` bytes per row), or `None` if it is all black.
pub fn find_content(rgba: &[u8], width: u32, height: u32, stride: usize) -> Option<Rect> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() < stride * (h - 1) + w * 4 {
        return None;
    }
    let bright = |x: usize, y: usize| {
        let p = &rgba[y * stride + x * 4..y * stride + x * 4 + 3];
        p.iter().any(|&c| c > BLACK)
    };
    let row_has_picture = |y: usize| (0..w).step_by(STEP).filter(|&x| bright(x, y)).nth(BRIGHT_SAMPLES - 1).is_some();
    let col_has_picture =
        |x: usize, top: usize, bottom: usize| (top..bottom).step_by(STEP).filter(|&y| bright(x, y)).nth(BRIGHT_SAMPLES - 1).is_some();

    let top = (0..h).find(|&y| row_has_picture(y))?;
    let bottom = (top..h).rev().find(|&y| row_has_picture(y))? + 1;
    let left = (0..w).find(|&x| col_has_picture(x, top, bottom))?;
    let right = (left..w).rev().find(|&x| col_has_picture(x, top, bottom))? + 1;
    Some(Rect { x: left as u32, y: top as u32, width: (right - left) as u32, height: (bottom - top) as u32 })
}

/// Look at every this many frames.
const CHECK_EVERY: u32 = 10;
/// Trimming more needs the same answer this many checks in a row, so a dark scene isn't cut.
const CHECKS_TO_TRIM_MORE: u32 = 6;
/// Bars thinner than this share of the frame are kept: not worth a jump in size.
const MIN_BAR: f32 = 0.02;

/// Keeps the trimmed area steady from frame to frame.
#[derive(Debug, Default)]
pub struct Trimmer {
    frames: u32,
    shown: Option<Rect>,
    candidate: Option<(Rect, u32)>,
}

impl Trimmer {
    /// Forgets the last picture, for a new cast.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The part of this frame to show.
    pub fn update(&mut self, rgba: &[u8], width: u32, height: u32, stride: usize) -> Rect {
        let whole = Rect::whole(width, height);
        let shown = match self.shown {
            Some(r) if r.x + r.width <= width && r.y + r.height <= height => r,
            _ => {
                // First frame, or the stream changed size.
                self.frames = 0;
                self.candidate = None;
                whole
            }
        };
        self.shown = Some(shown);
        self.frames = self.frames.wrapping_add(1);
        if self.frames % CHECK_EVERY != 1 {
            return shown;
        }
        let Some(found) = find_content(rgba, width, height, stride).map(|r| snap(r, width, height)) else {
            return shown; // all black: a fade or a pause, keep what we had
        };
        if found == shown {
            self.candidate = None;
        } else if contains(&found, &shown) {
            // The picture got bigger (for example the phone was turned): show it at once.
            self.shown = Some(found);
            self.candidate = None;
        } else {
            let seen = match self.candidate {
                Some((r, n)) if r == found => n + 1,
                _ => 1,
            };
            if seen >= CHECKS_TO_TRIM_MORE {
                self.shown = Some(found);
                self.candidate = None;
            } else {
                self.candidate = Some((found, seen));
            }
        }
        self.shown.unwrap_or(whole)
    }
}

fn contains(outer: &Rect, inner: &Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.x + outer.width >= inner.x + inner.width
        && outer.y + outer.height >= inner.y + inner.height
}

/// Drops thin bars and rounds to even pixels, so small changes in the picture don't move it.
fn snap(r: Rect, width: u32, height: u32) -> Rect {
    let min_x = (width as f32 * MIN_BAR) as u32;
    let min_y = (height as f32 * MIN_BAR) as u32;
    let mut left = r.x & !1;
    let mut right = (r.x + r.width + 1).min(width) & !1;
    let mut top = r.y & !1;
    let mut bottom = (r.y + r.height + 1).min(height) & !1;
    if left < min_x {
        left = 0;
    }
    if width - right < min_x {
        right = width;
    }
    if top < min_y {
        top = 0;
    }
    if height - bottom < min_y {
        bottom = height;
    }
    Rect { x: left, y: top, width: right.saturating_sub(left).max(2), height: bottom.saturating_sub(top).max(2) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A black `w`x`h` frame with a grey picture in `pic`.
    fn frame(w: u32, h: u32, pic: Rect) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in pic.y..pic.y + pic.height {
            for x in pic.x..pic.x + pic.width {
                let i = ((y * w + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[120, 130, 140, 255]);
            }
        }
        px
    }

    #[test]
    fn finds_a_portrait_phone_in_a_wide_frame() {
        let pic = Rect { x: 710, y: 0, width: 500, height: 1080 };
        let px = frame(1920, 1080, pic);
        assert_eq!(find_content(&px, 1920, 1080, 1920 * 4), Some(pic));
    }

    #[test]
    fn all_black_is_none() {
        let px = vec![16u8; 64 * 36 * 4];
        assert_eq!(find_content(&px, 64, 36, 64 * 4), None);
    }

    #[test]
    fn trims_after_a_few_checks_and_widens_at_once() {
        let mut t = Trimmer::default();
        let whole = Rect::whole(1920, 1080);
        let narrow = Rect { x: 710, y: 0, width: 500, height: 1080 };
        let px = frame(1920, 1080, narrow);
        let mut shown = whole;
        let mut frames = 0;
        while shown == whole {
            shown = t.update(&px, 1920, 1080, 1920 * 4);
            frames += 1;
            assert!(frames < 100, "never trimmed");
        }
        assert_eq!(shown, narrow);
        assert!(frames > CHECK_EVERY, "trimmed on the first look");

        // Phone turned to landscape: the full frame is picture again, shown on the next check.
        let full = frame(1920, 1080, whole);
        let mut widened = false;
        for _ in 0..CHECK_EVERY {
            widened |= t.update(&full, 1920, 1080, 1920 * 4) == whole;
        }
        assert!(widened);
    }

    #[test]
    fn a_dark_moment_does_not_trim() {
        let mut t = Trimmer::default();
        let whole = Rect::whole(320, 180);
        let bright = frame(320, 180, whole);
        let dark = frame(320, 180, Rect { x: 100, y: 0, width: 120, height: 180 });
        for _ in 0..CHECK_EVERY * 2 {
            t.update(&bright, 320, 180, 320 * 4);
        }
        for _ in 0..CHECK_EVERY * 2 {
            assert_eq!(t.update(&dark, 320, 180, 320 * 4), whole);
        }
    }

    #[test]
    fn thin_bars_are_kept() {
        let r = snap(Rect { x: 10, y: 0, width: 1900, height: 1080 }, 1920, 1080);
        assert_eq!(r, Rect::whole(1920, 1080));
    }
}
