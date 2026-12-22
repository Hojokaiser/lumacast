//! The per-frame pixel work. It lives in its own crate so the release build can optimise it
//! for speed (opt-level 3) while the rest of the app is optimised for size.

/// One row of BT.601 limited-range I420 to RGBA bytes: `ys` holds the row's luma, `us` and
/// `vs` its (half-width) chroma, `out` 4 bytes per pixel.
pub fn i420_row_to_rgba(ys: &[u8], us: &[u8], vs: &[u8], out: &mut [u8]) {
    for (x, px) in out.chunks_exact_mut(4).enumerate().take(ys.len()) {
        let c = (ys[x] as i32 - 16) * 298;
        let d = us[x / 2] as i32 - 128;
        let e = vs[x / 2] as i32 - 128;
        px[0] = ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
        px[1] = ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
        px[2] = ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
        px[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn white_and_black() {
        let mut out = [0u8; 8];
        super::i420_row_to_rgba(&[235, 16], &[128], &[128], &mut out);
        assert_eq!(out, [255, 255, 255, 255, 0, 0, 0, 255]);
    }
}
