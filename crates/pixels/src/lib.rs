//! The per-frame pixel work. It lives in its own crate so the release build can optimise it
//! for speed (opt-level 3) while the rest of the app is optimised for size.

/// One row of BT.601 limited-range I420 to RGBA bytes: `ys` holds the row's luma, `us` and
/// `vs` its (half-width) chroma, `out` 4 bytes per pixel.
pub fn i420_row_to_rgba(ys: &[u8], us: &[u8], vs: &[u8], out: &mut [u8]) {
    let n = ys.len().min(out.len() / 4);
    // Two pixels side by side share one colour sample: its terms are worked out once per pair.
    for ((pair, px), (&u, &v)) in ys[..n].chunks(2).zip(out[..n * 4].chunks_mut(8)).zip(us.iter().zip(vs)) {
        let (d, e) = (u as i32 - 128, v as i32 - 128);
        let (r, g, b) = (409 * e + 128, 128 - 100 * d - 208 * e, 516 * d + 128);
        for (&y, p) in pair.iter().zip(px.chunks_exact_mut(4)) {
            let c = (y as i32 - 16) * 298;
            p[0] = ((c + r) >> 8).clamp(0, 255) as u8;
            p[1] = ((c + g) >> 8).clamp(0, 255) as u8;
            p[2] = ((c + b) >> 8).clamp(0, 255) as u8;
            p[3] = 255;
        }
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

    #[test]
    fn same_as_one_pixel_at_a_time_and_odd_widths() {
        fn one(y: u8, u: u8, v: u8) -> [u8; 4] {
            let (c, d, e) = ((y as i32 - 16) * 298, u as i32 - 128, v as i32 - 128);
            let f = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
            [f(c + 409 * e), f(c - 100 * d - 208 * e), f(c + 516 * d), 255]
        }
        let ys: Vec<u8> = (0..7).map(|i| 16 + i * 35).collect();
        let (us, vs) = ([16u8, 90, 200, 240], [240u8, 128, 30, 60]);
        let mut out = [0u8; 28];
        super::i420_row_to_rgba(&ys, &us, &vs, &mut out);
        for x in 0..7 {
            assert_eq!(out[x * 4..x * 4 + 4], one(ys[x], us[x / 2], vs[x / 2]), "pixel {x}");
        }
    }
}
