//! The per-frame pixel work. It lives in its own crate so the release build can optimise it
//! for speed (opt-level 3) while the rest of the app is optimised for size.

/// One row of BT.601 limited-range I420 to RGBA bytes: `ys` holds the row's luma, `us` and
/// `vs` its (half-width) chroma, `out` 4 bytes per pixel.
pub fn i420_row_to_rgba(ys: &[u8], us: &[u8], vs: &[u8], out: &mut [u8]) {
    let n = ys.len().min(out.len() / 4).min(2 * us.len().min(vs.len()));
    #[cfg(target_arch = "x86_64")]
    let done = sse2(&ys[..n], us, vs, &mut out[..n * 4]);
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    scalar(&ys[done..n], &us[done / 2..], &vs[done / 2..], &mut out[done * 4..n * 4]);
}

/// 16 pixels at a time with SSE2, which every 64-bit PC has. The same sums as [`scalar`], to the
/// last bit. Returns how many pixels it did; the rest of the row is left to [`scalar`].
#[cfg(target_arch = "x86_64")]
fn sse2(ys: &[u8], us: &[u8], vs: &[u8], out: &mut [u8]) -> usize {
    use std::arch::x86_64::*;
    let blocks = (ys.len() / 16).min(us.len() / 8).min(vs.len() / 8).min(out.len() / 64);
    // SAFETY: SSE2 is part of x86-64. Block `i` reads 16 bytes of `ys`, 8 of `us` and `vs`, and
    // writes 64 of `out`; `blocks` was limited so all of them exist.
    unsafe {
        let zero = _mm_setzero_si128();
        let half = _mm_set1_epi32(128);
        // Two 16-bit factors for each pair of values that `_mm_madd_epi16` multiplies and adds.
        let factors = |a: i16, b: i16| _mm_set_epi16(b, a, b, a, b, a, b, a);
        let (r_ce, b_cd) = (factors(298, 409), factors(298, 516));
        let (g_cd, g_e1) = (factors(298, -100), factors(-208, 128));
        let one = _mm_set1_epi16(1);
        // Eight pixels: luma `c`, chroma `d` and `e` (already doubled) to 16-bit R, G, B.
        let eight = |c: __m128i, d: __m128i, e: __m128i| {
            let (ce0, ce1) = (_mm_unpacklo_epi16(c, e), _mm_unpackhi_epi16(c, e));
            let (cd0, cd1) = (_mm_unpacklo_epi16(c, d), _mm_unpackhi_epi16(c, d));
            let (e0, e1) = (_mm_unpacklo_epi16(e, one), _mm_unpackhi_epi16(e, one));
            let sum = |v: __m128i, f: __m128i| _mm_srai_epi32::<8>(_mm_add_epi32(_mm_madd_epi16(v, f), half));
            let green = |cd: __m128i, e: __m128i| {
                _mm_srai_epi32::<8>(_mm_add_epi32(_mm_madd_epi16(cd, g_cd), _mm_madd_epi16(e, g_e1)))
            };
            (
                _mm_packs_epi32(sum(ce0, r_ce), sum(ce1, r_ce)),
                _mm_packs_epi32(green(cd0, e0), green(cd1, e1)),
                _mm_packs_epi32(sum(cd0, b_cd), sum(cd1, b_cd)),
            )
        };
        for i in 0..blocks {
            let y = _mm_loadu_si128(ys.as_ptr().add(i * 16).cast());
            let chroma = |p: &[u8]| {
                _mm_sub_epi16(_mm_unpacklo_epi8(_mm_loadl_epi64(p.as_ptr().add(i * 8).cast()), zero), _mm_set1_epi16(128))
            };
            let (d, e) = (chroma(us), chroma(vs));
            let sixteen = _mm_set1_epi16(16);
            let c0 = _mm_sub_epi16(_mm_unpacklo_epi8(y, zero), sixteen);
            let c1 = _mm_sub_epi16(_mm_unpackhi_epi8(y, zero), sixteen);
            let (r0, g0, b0) = eight(c0, _mm_unpacklo_epi16(d, d), _mm_unpacklo_epi16(e, e));
            let (r1, g1, b1) = eight(c1, _mm_unpackhi_epi16(d, d), _mm_unpackhi_epi16(e, e));
            let (r, g, b) = (_mm_packus_epi16(r0, r1), _mm_packus_epi16(g0, g1), _mm_packus_epi16(b0, b1));
            let opaque = _mm_set1_epi8(-1);
            let (rg0, rg1) = (_mm_unpacklo_epi8(r, g), _mm_unpackhi_epi8(r, g));
            let (ba0, ba1) = (_mm_unpacklo_epi8(b, opaque), _mm_unpackhi_epi8(b, opaque));
            let to = out.as_mut_ptr().add(i * 64).cast::<__m128i>();
            _mm_storeu_si128(to, _mm_unpacklo_epi16(rg0, ba0));
            _mm_storeu_si128(to.add(1), _mm_unpackhi_epi16(rg0, ba0));
            _mm_storeu_si128(to.add(2), _mm_unpacklo_epi16(rg1, ba1));
            _mm_storeu_si128(to.add(3), _mm_unpackhi_epi16(rg1, ba1));
        }
    }
    blocks * 16
}

fn scalar(ys: &[u8], us: &[u8], vs: &[u8], out: &mut [u8]) {
    let n = ys.len();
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
    /// Every brightness with every pair of colour values: all 16.7 million combinations.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn fast_and_plain_conversion_are_identical() {
        let ys: Vec<u8> = (0..512u32).map(|i| (i / 2) as u8).collect();
        let (mut fast, mut plain) = (vec![0u8; 2048], vec![0u8; 2048]);
        for u in 0..=255u8 {
            for v in 0..=255u8 {
                let (us, vs) = ([u; 256], [v; 256]);
                assert_eq!(super::sse2(&ys, &us, &vs, &mut fast), 512);
                super::scalar(&ys, &us, &vs, &mut plain);
                assert!(fast == plain, "u {u} v {v}");
            }
        }
        // Neighbours with different values land in their own pixels.
        let mixed = |k: u32, n: u32| (0..n).map(|i| (i * k + 7) as u8).collect::<Vec<u8>>();
        let (ys, us, vs) = (mixed(37, 512), mixed(91, 256), mixed(53, 256));
        super::sse2(&ys, &us, &vs, &mut fast);
        super::scalar(&ys, &us, &vs, &mut plain);
        assert_eq!(fast, plain);
    }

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
