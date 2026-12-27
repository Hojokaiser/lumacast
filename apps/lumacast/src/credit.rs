//! The sealed credit, credit/credit.txt: who made LumaCast, its page and the coffee link.
//!
//! Its first line is a seal (RSA-4096, PKCS #1 v1.5 with SHA-512) over all the rest, which only the
//! maker's private key can make; credit/credit.key is the public half. Both are built into the
//! program. A copy whose file was changed shows only "This copy was changed" (see app.rs). The app
//! takes the "Made with" words, the page and the coffee link from this file only.
//! Checked the same way on Linux, Windows and Android, without any system library.

use sha2::{Digest, Sha512};

const FILE: &[u8] = include_bytes!("../../../credit/credit.txt");
const KEY: &str = include_str!("../../../credit/credit.key");

/// Where a changed copy points to. The only address not taken from the file: that file can't be trusted then.
pub const CHANGED: &str = "This copy was changed";
pub const CHANGED_DETAIL: &str = "The file that says who made LumaCast is damaged or was changed, so this copy does not start.\n\nThe real LumaCast is free, for everyone:\nhojokaiser.github.io/lumacast";

/// What the credit says.
pub struct Credit {
    /// "Made with free open source app:" and the app's name.
    pub words: Vec<String>,
    pub maker: String,
    pub page: String,
    pub coffee: String,
}

/// Whether credit.txt is as its maker sealed it.
pub fn genuine() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| sealed(FILE, KEY))
}

/// The credit, if the file is genuine.
pub fn credit() -> Option<&'static Credit> {
    static CREDIT: std::sync::OnceLock<Option<Credit>> = std::sync::OnceLock::new();
    CREDIT.get_or_init(|| genuine().then(|| parse(body(FILE)?)).flatten()).as_ref()
}

/// The credit's page ("" for a changed copy).
pub fn page() -> &'static str {
    credit().map_or("", |c| c.page.as_str())
}

/// The coffee link ("" for a changed copy).
pub fn coffee() -> &'static str {
    credit().map_or("", |c| c.coffee.as_str())
}

fn body(file: &[u8]) -> Option<&[u8]> {
    let rest = file.strip_prefix(b"// ")?;
    (rest.len() > 1025 && rest[1024] == b'\n').then(|| &rest[1025..])
}

fn sealed(file: &[u8], key: &str) -> bool {
    let Some(rest) = file.strip_prefix(b"// ") else { return false };
    if rest.len() < 1026 || rest[1024] != b'\n' {
        return false;
    }
    let (Some(sign), Some(n)) = (unhex(&rest[..1024]), unhex(key.trim().as_bytes())) else { return false };
    if n.len() != 512 || n[511] & 1 == 0 {
        return false;
    }
    // What the seal must open to: 00 01 FF.. 00, then SHA-512's DigestInfo and the hash.
    let mut want = vec![0xff; 512];
    want[0] = 0;
    want[1] = 1;
    const INFO: [u8; 19] = [0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40];
    let at = 512 - 64 - INFO.len();
    want[at - 1] = 0;
    want[at..at + INFO.len()].copy_from_slice(&INFO);
    want[512 - 64..].copy_from_slice(&Sha512::digest(&rest[1025..]));
    rsa_open(&n, &sign).is_some_and(|got| got == want)
}

fn unhex(s: &[u8]) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    s.chunks(2).map(|p| Some(digit(p[0])? << 4 | digit(p[1])?)).collect()
}

// ---- RSA with exponent 65537: Montgomery multiplication on 32-bit limbs ----

const LIMBS: usize = 128; // 4096 bits

/// Big-endian bytes to little-endian limbs.
fn limbs(b: &[u8]) -> [u32; LIMBS] {
    let mut out = [0u32; LIMBS];
    for (i, chunk) in b.rchunks(4).enumerate() {
        out[i] = chunk.iter().fold(0, |a, &x| a << 8 | x as u32);
    }
    out
}

fn less(a: &[u32; LIMBS], b: &[u32; LIMBS]) -> bool {
    for i in (0..LIMBS).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

fn sub(a: &mut [u32; LIMBS], b: &[u32; LIMBS]) {
    let mut borrow = 0i64;
    for i in 0..LIMBS {
        let d = a[i] as i64 - b[i] as i64 - borrow;
        borrow = (d < 0) as i64;
        a[i] = d as u32;
    }
}

/// a * b / R mod n (R = 2^4096).
fn mont(a: &[u32; LIMBS], b: &[u32; LIMBS], n: &[u32; LIMBS], inv: u32) -> [u32; LIMBS] {
    let mut t = [0u32; LIMBS + 2];
    for &bi in b.iter() {
        let mut c = 0u64;
        for j in 0..LIMBS {
            let s = t[j] as u64 + a[j] as u64 * bi as u64 + c;
            t[j] = s as u32;
            c = s >> 32;
        }
        let s = t[LIMBS] as u64 + c;
        t[LIMBS] = s as u32;
        t[LIMBS + 1] = (s >> 32) as u32;
        let m = t[0].wrapping_mul(inv);
        let mut c = (t[0] as u64 + m as u64 * n[0] as u64) >> 32;
        for j in 1..LIMBS {
            let s = t[j] as u64 + m as u64 * n[j] as u64 + c;
            t[j - 1] = s as u32;
            c = s >> 32;
        }
        let s = t[LIMBS] as u64 + c;
        t[LIMBS - 1] = s as u32;
        t[LIMBS] = t[LIMBS + 1] + (s >> 32) as u32;
    }
    let mut out = [0u32; LIMBS];
    out.copy_from_slice(&t[..LIMBS]);
    if t[LIMBS] != 0 || !less(&out, n) {
        sub(&mut out, n);
    }
    out
}

/// sign^65537 mod n, as 512 big-endian bytes; None if the seal isn't below n.
fn rsa_open(n_bytes: &[u8], sign: &[u8]) -> Option<Vec<u8>> {
    if sign.len() != 512 {
        return None;
    }
    let n = limbs(n_bytes);
    let s = limbs(sign);
    if !less(&s, &n) {
        return None;
    }
    // inv = -1/n mod 2^32 (Newton's method; n is odd).
    let mut x = 1u32;
    for _ in 0..5 {
        x = x.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(x)));
    }
    let inv = x.wrapping_neg();
    // R^2 mod n, by doubling 1 for 2 * 4096 times.
    let mut r2 = [0u32; LIMBS];
    r2[0] = 1;
    for _ in 0..2 * 32 * LIMBS {
        let top = r2[LIMBS - 1] >> 31;
        for i in (1..LIMBS).rev() {
            r2[i] = r2[i] << 1 | r2[i - 1] >> 31;
        }
        r2[0] <<= 1;
        if top == 1 || !less(&r2, &n) {
            sub(&mut r2, &n);
        }
    }
    let base = mont(&s, &r2, &n, inv);
    let mut y = base;
    for _ in 0..16 {
        y = mont(&y, &y, &n, inv);
    }
    y = mont(&y, &base, &n, inv);
    let mut one = [0u32; LIMBS];
    one[0] = 1;
    let y = mont(&y, &one, &n, inv);
    Some(y.iter().rev().flat_map(|l| l.to_be_bytes()).collect())
}

// ---- The credit's JSON: a few strings and one list of strings ----

fn parse(json: &[u8]) -> Option<Credit> {
    let json = std::str::from_utf8(json).ok()?;
    let text = |key: &str| strings_after(json, key).into_iter().next();
    Some(Credit {
        words: strings_after(json, "words"),
        maker: text("maker")?,
        page: text("page")?,
        coffee: text("coffee")?,
    })
}

/// The string value of `"key"`, or every string of the list it holds.
fn strings_after(json: &str, key: &str) -> Vec<String> {
    let Some(at) = json.find(&format!("\"{key}\"")) else { return Vec::new() };
    let mut chars = json[at + key.len() + 2..].chars().skip_while(|c| c.is_whitespace() || *c == ':').peekable();
    let list = chars.peek() == Some(&'[');
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    while let Some(c) = chars.next() {
        match (&mut current, c) {
            (None, '"') => current = Some(String::new()),
            (None, ']') => break,
            (None, _) if !list && c != '[' => break,
            (None, _) => {}
            (Some(s), '\\') => match chars.next() {
                Some('n') => s.push('\n'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    s.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                }
                Some(other) => s.push(other),
                None => break,
            },
            (Some(_), '"') => {
                out.extend(current.take());
                if !list {
                    break;
                }
            }
            (Some(s), _) => s.push(c),
        }
    }
    out
}

// ---- QR code (bytes, error correction M, versions 1 to 10) ----

/// Rows of dark modules, or None if the text is too long.
pub fn qr(text: &str) -> Option<Vec<Vec<bool>>> {
    const ECC: [usize; 10] = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
    const BLOCKS: [usize; 10] = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5];
    const RAW: [usize; 10] = [26, 44, 70, 100, 134, 172, 196, 242, 292, 346];
    const ALIGN: [&[usize]; 10] = [&[], &[6, 18], &[6, 22], &[6, 26], &[6, 30], &[6, 34], &[6, 22, 38], &[6, 24, 42], &[6, 26, 46], &[6, 28, 50]];
    let data = text.as_bytes();
    let wide = !text.is_ascii();
    let v = (1..=10).find(|&v| {
        let room = RAW[v - 1] - ECC[v - 1] * BLOCKS[v - 1];
        data.len() * 8 + if wide { 16 } else { 4 } + if v < 10 { 8 } else { 16 } <= room * 8
    })?;
    let room = RAW[v - 1] - ECC[v - 1] * BLOCKS[v - 1];
    let mut bits: Vec<u8> = Vec::new();
    let put = |bits: &mut Vec<u8>, x: usize, n: usize| (0..n).rev().for_each(|i| bits.push((x >> i & 1) as u8));
    if wide {
        put(&mut bits, 7, 4);
        put(&mut bits, 26, 8);
    }
    put(&mut bits, 4, 4);
    put(&mut bits, data.len(), if v < 10 { 8 } else { 16 });
    data.iter().for_each(|&b| put(&mut bits, b as usize, 8));
    let end = 4.min(room * 8 - bits.len());
    put(&mut bits, 0, end);
    while bits.len() % 8 != 0 {
        bits.push(0);
    }
    let mut pad = 236;
    while bits.len() < room * 8 {
        put(&mut bits, pad, 8);
        pad ^= 236 ^ 17;
    }
    let bytes: Vec<u8> = bits.chunks(8).map(|c| c.iter().fold(0, |a, &b| a << 1 | b)).collect();

    fn mul(a: u8, b: u8) -> u8 {
        let mut r: u32 = 0;
        for i in (0..8).rev() {
            r = (r << 1) ^ ((r >> 7) * 0x11D);
            r ^= ((b >> i) & 1) as u32 * a as u32;
        }
        r as u8
    }
    let n = ECC[v - 1];
    let nb = BLOCKS[v - 1];
    let mut gen = vec![0u8; n];
    gen[n - 1] = 1;
    let mut root = 1u8;
    for _ in 0..n {
        for j in 0..n {
            gen[j] = mul(gen[j], root);
            if j + 1 < n {
                gen[j] ^= gen[j + 1];
            }
        }
        root = mul(root, 2);
    }
    let short = nb - RAW[v - 1] % nb;
    let len = RAW[v - 1] / nb - n;
    let mut blocks = Vec::new();
    let mut at = 0;
    for i in 0..nb {
        let d = &bytes[at..at + len + usize::from(i >= short)];
        at += d.len();
        let mut rem = vec![0u8; n];
        for &b in d {
            let f = b ^ rem.remove(0);
            rem.push(0);
            for (q, &g) in gen.iter().enumerate() {
                rem[q] ^= mul(g, f);
            }
        }
        blocks.push((d.to_vec(), rem));
    }
    let mut out = Vec::new();
    for i in 0..=len {
        blocks.iter().filter(|b| i < b.0.len()).for_each(|b| out.push(b.0[i]));
    }
    for i in 0..n {
        blocks.iter().for_each(|b| out.push(b.1[i]));
    }

    let s = v * 4 + 17;
    let mut m = vec![vec![false; s]; s];
    let mut fixed = vec![vec![false; s]; s];
    let mut set = |m: &mut Vec<Vec<bool>>, x: isize, y: isize, on: bool| {
        if x >= 0 && y >= 0 && (x as usize) < s && (y as usize) < s {
            m[y as usize][x as usize] = on;
            fixed[y as usize][x as usize] = true;
        }
    };
    for i in 0..s as isize {
        set(&mut m, 6, i, i % 2 == 0);
        set(&mut m, i, 6, i % 2 == 0);
    }
    let si = s as isize;
    for (cx, cy) in [(3, 3), (si - 4, 3), (3, si - 4)] {
        for y in -4..=4isize {
            for x in -4..=4isize {
                let r = x.abs().max(y.abs());
                set(&mut m, cx + x, cy + y, r != 2 && r != 4);
            }
        }
    }
    let a = ALIGN[v - 1];
    for (ia, &x) in a.iter().enumerate() {
        for (ib, &y) in a.iter().enumerate() {
            let last = a.len().wrapping_sub(1);
            if (ia == 0 && ib == 0) || (ia == 0 && ib == last) || (ia == last && ib == 0) {
                continue;
            }
            for q in -2..=2isize {
                for p in -2..=2isize {
                    set(&mut m, x as isize + p, y as isize + q, p.abs().max(q.abs()) != 1);
                }
            }
        }
    }
    let format = |m: &mut Vec<Vec<bool>>, set: &mut dyn FnMut(&mut Vec<Vec<bool>>, isize, isize, bool), mask: u32| {
        let d = mask; // error correction M is 00
        let mut r = d;
        for _ in 0..10 {
            r = (r << 1) ^ ((r >> 9) * 0x537);
        }
        let b = ((d << 10) | r) ^ 0x5412;
        let bit = |i: u32| b >> i & 1 == 1;
        for i in 0..=5 {
            set(m, 8, i as isize, bit(i));
        }
        set(m, 8, 7, bit(6));
        set(m, 8, 8, bit(7));
        set(m, 7, 8, bit(8));
        for i in 9..15 {
            set(m, 14 - i as isize, 8, bit(i));
        }
        for i in 0..8 {
            set(m, si - 1 - i as isize, 8, bit(i));
        }
        for i in 8..15 {
            set(m, 8, si - 15 + i as isize, bit(i));
        }
        set(m, 8, si - 8, true);
    };
    format(&mut m, &mut set, 0);
    if v >= 7 {
        let mut r = v as u32;
        for _ in 0..12 {
            r = (r << 1) ^ ((r >> 11) * 0x1F25);
        }
        let vb = (v as u32) << 12 | r;
        for i in 0..18 {
            let (x, y) = (si - 11 + (i % 3) as isize, (i / 3) as isize);
            set(&mut m, x, y, vb >> i & 1 == 1);
            set(&mut m, y, x, vb >> i & 1 == 1);
        }
    }
    drop(set);
    let mut k = 0;
    let mut right = s as isize - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for w in 0..s {
            for j in 0..2 {
                let x = (right - j) as usize;
                let y = if (right + 1) & 2 == 0 { s - 1 - w } else { w };
                if !fixed[y][x] && k < out.len() * 8 {
                    m[y][x] = out[k >> 3] >> (7 - (k & 7)) & 1 == 1;
                    k += 1;
                }
            }
        }
        right -= 2;
    }
    let mask = |q: usize, x: usize, y: usize| -> bool {
        match q {
            0 => (x + y) % 2 == 0,
            1 => y % 2 == 0,
            2 => x % 3 == 0,
            3 => (x + y) % 3 == 0,
            4 => (x / 3 + y / 2) % 2 == 0,
            5 => x * y % 2 + x * y % 3 == 0,
            6 => (x * y % 2 + x * y % 3) % 2 == 0,
            _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
        }
    };
    let flip = |m: &mut Vec<Vec<bool>>, q: usize| {
        for y in 0..s {
            for x in 0..s {
                if !fixed[y][x] && mask(q, x, y) {
                    m[y][x] = !m[y][x];
                }
            }
        }
    };
    let penalty = |m: &Vec<Vec<bool>>| -> usize {
        let mut p = 0;
        for t in 0..2 {
            for y in 0..s {
                let line: Vec<bool> = (0..s).map(|x| if t == 1 { m[x][y] } else { m[y][x] }).collect();
                let mut run = 1;
                for x in 1..=s {
                    if x < s && line[x] == line[x - 1] {
                        run += 1;
                    } else {
                        if run >= 5 {
                            p += run - 2;
                        }
                        run = 1;
                    }
                }
                const A: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
                for x in 0..s.saturating_sub(10) {
                    let z = &line[x..x + 11];
                    if z == A || z.iter().rev().eq(A.iter()) {
                        p += 40;
                    }
                }
            }
        }
        let mut dark = 0;
        for y in 0..s {
            for x in 0..s {
                dark += m[y][x] as usize;
                if x > 0 && y > 0 && m[y][x] == m[y - 1][x] && m[y][x] == m[y][x - 1] && m[y][x] == m[y - 1][x - 1] {
                    p += 3;
                }
            }
        }
        p + (dark * 20).abs_diff(s * s * 10) / (s * s) * 10
    };
    // The format bits are fixed modules: write them through a setter that leaves `fixed` alone.
    let mut put_format = |m: &mut Vec<Vec<bool>>, x: isize, y: isize, on: bool| m[y as usize][x as usize] = on;
    let (mut best, mut low) = (0, usize::MAX);
    for q in 0..8 {
        flip(&mut m, q);
        format(&mut m, &mut put_format, q as u32);
        let c = penalty(&m);
        if c < low {
            low = c;
            best = q;
        }
        flip(&mut m, q);
    }
    flip(&mut m, best);
    format(&mut m, &mut put_format, best as u32);
    Some(m)
}

/// The QR code as a picture: dark modules on white, with a quiet border of 2 modules.
pub fn qr_image(text: &str) -> slint::Image {
    let Some(m) = qr(text) else { return slint::Image::default() };
    let size = m.len() + 4;
    let mut pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size as u32, size as u32);
    for (i, px) in pixels.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % size, i / size);
        let dark = x >= 2 && y >= 2 && x < size - 2 && y < size - 2 && m[y - 2][x - 2];
        *px = if dark { slint::Rgba8Pixel::new(0x0e, 0x11, 0x16, 255) } else { slint::Rgba8Pixel::new(255, 255, 255, 255) };
    }
    slint::Image::from_rgba8(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_credit_is_sealed() {
        assert!(genuine());
        let c = credit().unwrap();
        assert_eq!(c.words, ["Made with free open source app:", "LumaCast"]);
        assert_eq!(c.maker, "Hojokaiser");
        assert!(c.page.starts_with("https://"));
        assert!(c.coffee.starts_with("https://"));
    }

    #[test]
    fn one_changed_letter_breaks_the_seal() {
        let mut file = FILE.to_vec();
        let at = file.len() - 20;
        file[at] ^= 1;
        assert!(!sealed(&file, KEY));
        let mut seal = FILE.to_vec();
        seal[10] = if seal[10] == b'a' { b'b' } else { b'a' };
        assert!(!sealed(&seal, KEY));
        assert!(!sealed(b"", KEY));
        assert!(!sealed(&FILE[1025..], KEY));
    }

    #[test]
    fn qr_codes_have_the_right_size() {
        assert_eq!(qr("https://hojokaiser.github.io/lumacast/#coffee").unwrap().len(), 33);
        assert_eq!(qr("hello").unwrap().len(), 21);
        assert!(qr(&"x".repeat(400)).is_none());
    }
}
