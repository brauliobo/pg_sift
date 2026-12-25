#![forbid(unsafe_code)]

//! Pure Format 1 wide-value decimal/w128 parsing, formatting, and canonical
//! byte-orderable numeric image codecs (`src/col/f1/wide.c` / `flip2_f1/wide.rs`).

const W128_MAXPOS: u128 = (1u128 << 127) - 1;
const W128_MAXNEG: u128 = 1u128 << 127;
const EXP_BIAS: i64 = 1 << 23;
const SIFT_NIMG_EXP_MAX: i64 = 131_072;
const SIFT_NIMG_EXP_MIN: i64 = -32_768;
const SIFT_NIMG_DSCALE_MAX: i32 = 16_383;

pub const SIFT_W128_OK: i32 = 0;
pub const SIFT_W128_ABOVE: i32 = 1;
pub const SIFT_W128_BELOW: i32 = -1;
pub const SIFT_W128_INEXACT: i32 = 2;
pub const SIFT_W128_BAD: i32 = 3;

pub const SIFT_NIMG_NINF: u8 = 0x10;
pub const SIFT_NIMG_NEG: u8 = 0x20;
pub const SIFT_NIMG_ZERO: u8 = 0x30;
pub const SIFT_NIMG_POS: u8 = 0x40;
pub const SIFT_NIMG_PINF: u8 = 0x50;
pub const SIFT_NIMG_NAN: u8 = 0x60;

#[inline]
fn mul10_add(u: &mut u128, d: u128) -> bool {
    if *u > (u128::MAX - d) / 10 {
        return true;
    }
    *u = *u * 10 + d;
    false
}

/// Parses decimal ASCII bytes `raw` scaled by `10^scale` into `i128` (`sift_col_decimal_to_w128`).
pub fn decimal_to_w128(raw: &[u8], scale: i32) -> Result<i128, i32> {
    let mut neg = false;
    let mut over = false;
    let mut inexact = false;
    let mut any = false;
    let mut dot = false;
    let mut u = 0u128;
    let mut frac = 0i32;
    let mut idx = 0usize;

    if let Some(&b) = raw.first()
        && (b == b'-' || b == b'+')
    {
        neg = b == b'-';
        idx = 1;
    }
    for &ch in &raw[idx..] {
        if ch == b'.' {
            if dot {
                return Err(SIFT_W128_BAD);
            }
            dot = true;
            continue;
        }
        if !ch.is_ascii_digit() {
            return Err(SIFT_W128_BAD);
        }
        any = true;
        let d = u128::from(ch - b'0');
        if dot && frac >= scale {
            if d != 0 {
                inexact = true;
            }
            continue;
        }
        if dot {
            frac += 1;
        }
        over = over || mul10_add(&mut u, d);
    }
    if !any {
        return Err(SIFT_W128_BAD);
    }
    if inexact {
        return Err(SIFT_W128_INEXACT);
    }
    while frac < scale && !over {
        over = mul10_add(&mut u, 0);
        frac += 1;
    }
    if over || u > if neg { W128_MAXNEG } else { W128_MAXPOS } {
        return Err(if neg {
            SIFT_W128_BELOW
        } else {
            SIFT_W128_ABOVE
        });
    }
    Ok(if neg {
        0u128.wrapping_sub(u) as i128
    } else {
        u as i128
    })
}

/// Formats `val / 10^scale` as NUL-terminated ASCII decimal into `dst` (at least 48 bytes),
/// returning length excluding NUL (`sift_col_w128_to_decimal`).
pub fn w128_to_decimal(val: i128, scale: i32, dst: &mut [u8]) -> usize {
    let neg = val < 0;
    let mut u = if neg {
        0u128.wrapping_sub(val as u128)
    } else {
        val as u128
    };
    let mut digits = [0u8; 48];
    let mut nd = 0usize;
    loop {
        digits[nd] = b'0' + (u % 10) as u8;
        nd += 1;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    while (nd as i32) <= scale {
        digits[nd] = b'0';
        nd += 1;
    }
    let mut len = 0usize;
    if neg {
        dst[len] = b'-';
        len += 1;
    }
    for i in (0..nd).rev() {
        dst[len] = digits[i];
        len += 1;
        if (i as i32) == scale && scale > 0 {
            dst[len] = b'.';
            len += 1;
        }
    }
    dst[len] = 0;
    len
}

/// Encodes PostgreSQL `numeric_out` ASCII bytes into a canonical byte-orderable numeric image.
/// Returns `Some((image_bytes, dscale))` or `None` on invalid input.
#[must_use]
pub fn numimg_from_text(raw: &[u8]) -> Option<(Vec<u8>, i32)> {
    if raw == b"NaN" {
        return Some((vec![SIFT_NIMG_NAN], 0));
    }
    if raw == b"Infinity" {
        return Some((vec![SIFT_NIMG_PINF], 0));
    }
    if raw == b"-Infinity" {
        return Some((vec![SIFT_NIMG_NINF], 0));
    }
    let neg = raw.first() == Some(&b'-');
    let mut pos = usize::from(neg);
    let ip_start = pos;
    while pos < raw.len() && raw[pos].is_ascii_digit() {
        pos += 1;
    }
    let ni = pos - ip_start;
    let fp_start;
    let mut nf = 0usize;
    if pos < raw.len() && raw[pos] == b'.' {
        pos += 1;
        fp_start = pos;
        while pos < raw.len() && raw[pos].is_ascii_digit() {
            pos += 1;
            nf += 1;
        }
        if nf == 0 {
            return None;
        }
    } else {
        fp_start = pos;
    }
    if ni == 0 || pos != raw.len() || nf > (SIFT_NIMG_DSCALE_MAX as usize) {
        return None;
    }
    let dscale = nf as i32;
    let ip = &raw[ip_start..ip_start + ni];
    let fp = &raw[fp_start..fp_start + nf];
    let total = ni + nf;
    let dig = |i: usize| -> u8 { if i < ni { ip[i] } else { fp[i - ni] } };

    let mut lead = 0usize;
    while lead < total && dig(lead) == b'0' {
        lead += 1;
    }
    if lead == total {
        return Some((vec![SIFT_NIMG_ZERO], dscale));
    }
    let mut last = total - 1;
    while dig(last) == b'0' {
        last -= 1;
    }
    let nd = last - lead + 1;
    let exp10 = (ni as i64) - (lead as i64);
    if !(SIFT_NIMG_EXP_MIN..=SIFT_NIMG_EXP_MAX).contains(&exp10) {
        return None;
    }
    let inv = if neg { 0xFFu8 } else { 0u8 };
    let biased = (exp10 + EXP_BIAS) as u32;
    let mut dst = Vec::with_capacity(1 + 3 + nd.div_ceil(2) + usize::from(neg));
    dst.push(if neg { SIFT_NIMG_NEG } else { SIFT_NIMG_POS });
    dst.push(((biased >> 16) as u8) ^ inv);
    dst.push(((biased >> 8) as u8) ^ inv);
    dst.push((biased as u8) ^ inv);
    let mut i = 0usize;
    while i < nd {
        let d0 = u32::from(dig(lead + i) - b'0');
        let d1 = if i + 1 < nd {
            u32::from(dig(lead + i + 1) - b'0')
        } else {
            0
        };
        dst.push(((d0 * 10 + d1 + 1) as u8) ^ inv);
        i += 2;
    }
    if neg {
        dst.push(0xFF);
    }
    Some((dst, dscale))
}

#[derive(Copy, Clone, Debug, Default)]
struct ImgInfo {
    kind: u8,
    exp10: i32,
    nd: u32,
    inv: u8,
}

fn img_parse(img: &[u8]) -> Option<ImgInfo> {
    if img.is_empty() {
        return None;
    }
    let kind = img[0];
    match kind {
        SIFT_NIMG_NINF | SIFT_NIMG_ZERO | SIFT_NIMG_PINF | SIFT_NIMG_NAN => {
            return (img.len() == 1).then_some(ImgInfo {
                kind,
                ..ImgInfo::default()
            });
        }
        SIFT_NIMG_NEG | SIFT_NIMG_POS => {}
        _ => return None,
    }
    let inv = if kind == SIFT_NIMG_NEG { 0xFFu8 } else { 0u8 };
    let mut end = img.len();
    if end < 5 || (kind == SIFT_NIMG_NEG && img[end - 1] != 0xFF) {
        return None;
    }
    if kind == SIFT_NIMG_NEG {
        end -= 1;
    }
    if end < 5 {
        return None;
    }
    let exp_u =
        (u32::from(img[1] ^ inv) << 16) | (u32::from(img[2] ^ inv) << 8) | u32::from(img[3] ^ inv);
    let exp10 = (exp_u as i64) - EXP_BIAS;
    if !(SIFT_NIMG_EXP_MIN..=SIFT_NIMG_EXP_MAX).contains(&exp10) {
        return None;
    }
    let np = (end - 4) as u32;
    for &b in &img[4..end] {
        let pair = b ^ inv;
        if !(1..=100).contains(&pair) {
            return None;
        }
    }
    if ((img[4] ^ inv) - 1) < 10 {
        return None;
    }
    let last = (img[end - 1] ^ inv) - 1;
    if last == 0 {
        return None;
    }
    let nd = 2 * np - u32::from(last.is_multiple_of(10));
    Some(ImgInfo {
        kind,
        exp10: exp10 as i32,
        nd,
        inv,
    })
}

#[inline]
fn img_digit(img: &[u8], info: &ImgInfo, i: i64) -> u8 {
    if i < 0 || i >= i64::from(info.nd) {
        return b'0';
    }
    let pair = (img[4 + (i as usize) / 2] ^ info.inv) - 1;
    b'0' + if i % 2 == 0 { pair / 10 } else { pair % 10 }
}

/// Validates whether `img` is a canonical numeric image (`sift_col_numimg_valid`).
#[must_use]
pub fn numimg_valid(img: &[u8]) -> bool {
    img_parse(img).is_some()
}

/// Formats canonical numeric image `img` with `dscale` fraction digits into NUL-terminated `dst`.
/// Returns byte length excluding NUL, or `0` on error / insufficient capacity.
#[must_use]
pub fn numimg_to_text(img: &[u8], dscale: i32, dst: &mut [u8]) -> u32 {
    if !(0..=SIFT_NIMG_DSCALE_MAX).contains(&dscale) {
        return 0;
    }
    let Some(info) = img_parse(img) else {
        return 0;
    };
    let special: Option<&[u8]> = match info.kind {
        SIFT_NIMG_NAN => Some(b"NaN\0"),
        SIFT_NIMG_PINF => Some(b"Infinity\0"),
        SIFT_NIMG_NINF => Some(b"-Infinity\0"),
        _ => None,
    };
    if let Some(lit) = special {
        return if dst.len() >= lit.len() {
            dst[..lit.len()].copy_from_slice(lit);
            (lit.len() - 1) as u32
        } else {
            0
        };
    }
    let int_digits: u64 = if info.kind != SIFT_NIMG_ZERO && info.exp10 > 0 {
        info.exp10 as u64
    } else {
        1
    };
    let frac_bytes: u64 = if dscale > 0 { 1 + dscale as u64 } else { 0 };
    let need = u64::from(info.kind == SIFT_NIMG_NEG) + int_digits + frac_bytes + 1;
    if need > dst.len() as u64 {
        return 0;
    }
    let mut n = 0usize;
    if info.kind == SIFT_NIMG_NEG {
        dst[n] = b'-';
        n += 1;
    }
    if info.kind == SIFT_NIMG_ZERO || info.exp10 <= 0 {
        dst[n] = b'0';
        n += 1;
    } else {
        for i in 0..info.exp10 {
            dst[n] = img_digit(img, &info, i64::from(i));
            n += 1;
        }
    }
    if dscale > 0 {
        dst[n] = b'.';
        n += 1;
        for f in 0..dscale {
            dst[n] = if info.kind == SIFT_NIMG_ZERO {
                b'0'
            } else {
                img_digit(img, &info, i64::from(info.exp10) + i64::from(f))
            };
            n += 1;
        }
    }
    dst[n] = 0;
    n as u32
}

/// Decoded digit classification for [`numimg_digits`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NumImgDigits {
    InvalidOrSpecial,
    Zero,
    Finite { neg: bool, exp10: i32, nd: u32 },
}

/// Extracts decimal digits (`0..=9`) of a finite numeric image into `dig_out`.
#[must_use]
pub fn numimg_digits(img: &[u8], dig_out: &mut [u8]) -> NumImgDigits {
    if img.is_empty() {
        return NumImgDigits::InvalidOrSpecial;
    }
    if img[0] == SIFT_NIMG_ZERO {
        return if img.len() == 1 {
            NumImgDigits::Zero
        } else {
            NumImgDigits::InvalidOrSpecial
        };
    }
    let Some(info) = img_parse(img) else {
        return NumImgDigits::InvalidOrSpecial;
    };
    let end = img.len() - usize::from(info.kind == SIFT_NIMG_NEG);
    let np = (end - 4) as u32;
    if (2 * np as usize) > dig_out.len() {
        return NumImgDigits::InvalidOrSpecial;
    }
    for k in 0..(np as usize) {
        let pair = (img[4 + k] ^ info.inv) - 1;
        dig_out[2 * k] = pair / 10;
        dig_out[2 * k + 1] = pair % 10;
    }
    NumImgDigits::Finite {
        neg: info.kind == SIFT_NIMG_NEG,
        exp10: info.exp10,
        nd: info.nd,
    }
}
