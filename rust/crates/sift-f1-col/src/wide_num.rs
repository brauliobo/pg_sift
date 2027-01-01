#![forbid(unsafe_code)]

//! Pure Format 1 wide-value numeric encoding, hashing, and zone/verdict helpers
//! (`src/col/f1/src_wide.c`, `src/col/f1/widescan.c`).

use crate::wide_codec::{NumImgDigits, numimg_digits};
use sift_abi::hash::{SIFT_FIB64, SIFT_FOLD64, SIFT_XXP64_2, SIFT_XXP64_3};

const POW10_PAD: [u32; 4] = [1, 10, 100, 1000];
use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT};
use sift_abi::pg::VARHDRSZ;
const VARHDR_BYTES: usize = VARHDRSZ as usize;

/// Maximum digits accepted by the short numeric format fast-path.
const IMG_DIGITS_MAX: usize = 64;

/// Writes a 4-byte PostgreSQL varlena header (`SET_VARSIZE_4B`) into `out[0..4]`.
#[inline]
pub(crate) fn write_pg_varsize_4b(out: &mut [u8], len: u32) {
    #[cfg(target_endian = "little")]
    let hdr = len << 2;
    #[cfg(target_endian = "big")]
    let hdr = len & 0x3FFF_FFFF;
    out[0..4].copy_from_slice(&hdr.to_ne_bytes());
}

/// 3-word wide-value dictionary key hash matching `src/col/f1/src_wide.c:key_hash`.
#[inline]
pub const fn wide_key_hash(k: [u64; 3]) -> u32 {
    let h = k[0].wrapping_mul(SIFT_FIB64) ^ k[1].wrapping_mul(SIFT_XXP64_2) ^ k[2].wrapping_mul(SIFT_XXP64_3);
    let folded = (h ^ (h >> 31)).wrapping_mul(SIFT_FOLD64);
    (folded >> 32) as u32
}

/// Joins two signed 64-bit lanes into a 128-bit signed integer matching `sift_col_wide_join`.
#[inline]
pub const fn wide_join(hi: i64, lo: i64) -> i128 {
    ((hi as i128) << 64) | (((lo as u64) ^ (1u64 << 63)) as i128)
}

/// Compares two wide-int lane pairs `(a0, a1)` and `(b0, b1)` matching `sift_col_wide_cmp`.
#[inline]
pub const fn wide_cmp(a0: i64, a1: i64, b0: i64, b1: i64) -> i32 {
    if a0 < b0 {
        -1
    } else if a0 > b0 {
        1
    } else if a1 < b1 {
        -1
    } else if a1 > b1 {
        1
    } else {
        0
    }
}

/// Encodes a NaN `numeric` varlena into `out` and returns its byte length (6).
#[inline]
pub fn encode_nan_numeric(out: &mut [u8]) -> u32 {
    let len = (VARHDR_BYTES + 2) as u32;
    write_pg_varsize_4b(out, len);
    out[VARHDR_BYTES..VARHDR_BYTES + 2].copy_from_slice(&0xC000u16.to_ne_bytes());
    len
}

/// Encodes `v / 10^scale` in PostgreSQL's short numeric format.
/// Returns 0 when the value requires the long format (`numeric_in` fallback).
pub fn encode_w128_numeric(v: i128, scale: i32, out: &mut [u8]) -> u32 {
    if !(0..=63).contains(&scale) {
        return 0;
    }
    let mut u = v.unsigned_abs();
    let frac = (scale + 3) / 4;
    let pad = (frac * 4 - scale) as usize;
    let mul = u128::from(POW10_PAD[pad]);
    if u > u128::MAX / mul {
        return 0;
    }
    u *= mul;
    let mut dig = [0u16; 16];
    let mut n: usize = 0;
    loop {
        dig[n] = (u % 10000) as u16;
        n += 1;
        u /= 10000;
        if u == 0 {
            break;
        }
    }
    let frac_u = frac as usize;
    if n < frac_u {
        dig[n..frac_u].fill(0);
        n = frac_u;
    }
    let mut top = n;
    while top > 0 && dig[top - 1] == 0 {
        top -= 1;
    }
    let lo = dig[..top].iter().take_while(|&&d| d == 0).count();
    let weight = if top == lo { 0i32 } else { (top as i32) - 1 - frac };
    if !(-64..=63).contains(&weight) {
        return 0;
    }
    let sign_bit: u16 = if v < 0 && top > lo { 0x2000 } else { 0 };
    let w_sign: u16 = if weight < 0 { 0x0040 } else { 0 };
    let hdr = 0x8000u16 | sign_bit | ((scale as u16) << 7) | w_sign | ((weight as u16) & 0x003F);
    let ndigs = top - lo;
    let total = VARHDR_BYTES + 2 + ndigs * 2;
    write_pg_varsize_4b(out, total as u32);
    out[VARHDR_BYTES..VARHDR_BYTES + 2].copy_from_slice(&hdr.to_ne_bytes());
    let mut o = VARHDR_BYTES + 2;
    let mut idx = top;
    while idx > lo {
        idx -= 1;
        out[o..o + 2].copy_from_slice(&dig[idx].to_ne_bytes());
        o += 2;
    }
    total as u32
}

/// Encodes a numeric image into PostgreSQL's short numeric format.
/// Returns 0 when the long format fallback is required.
pub fn encode_image_numeric(img: &[u8], dscale: i32, out: &mut [u8]) -> u32 {
    if !(0..=63).contains(&dscale) {
        return 0;
    }
    let mut digits = [0; IMG_DIGITS_MAX];
    let (neg, exp10, dig) = match numimg_digits(img, &mut digits) {
        NumImgDigits::InvalidOrSpecial => return 0,
        NumImgDigits::Zero => {
            let total = (VARHDR_BYTES + 2) as u32;
            write_pg_varsize_4b(out, total);
            let hdr = 0x8000u16 | ((dscale as u16) << 7);
            out[VARHDR_BYTES..VARHDR_BYTES + 2].copy_from_slice(&hdr.to_ne_bytes());
            return total;
        }
        NumImgDigits::Finite { neg, exp10, nd } => (neg, exp10, &digits[..nd as usize]),
    };
    let p = exp10 - 1;
    let weight = if p >= 0 { p / 4 } else { -((-p + 3) / 4) };
    let top = 4 * weight + 3;
    let last = p - (dig.len() as i32) + 1;
    if last < -dscale || !(-64..=63).contains(&weight) {
        return 0;
    }
    let mut ng = ((top - last) / 4 + 1) as usize;
    let mut grp = [0u16; IMG_DIGITS_MAX / 4 + 4];
    for (k, &d) in dig.iter().enumerate() {
        let at = (top - (p - (k as i32))) as usize;
        grp[at / 4] = grp[at / 4].wrapping_add(u16::from(d) * (POW10_PAD[3 - (at % 4)] as u16));
    }
    while ng > 0 && grp[ng - 1] == 0 {
        ng -= 1;
    }
    let sign_bit: u16 = if neg { 0x2000 } else { 0 };
    let w_sign: u16 = if weight < 0 { 0x0040 } else { 0 };
    let hdr = 0x8000u16 | sign_bit | ((dscale as u16) << 7) | w_sign | ((weight as u16) & 0x003F);
    let total = VARHDR_BYTES + 2 + ng * 2;
    write_pg_varsize_4b(out, total as u32);
    out[VARHDR_BYTES..VARHDR_BYTES + 2].copy_from_slice(&hdr.to_ne_bytes());
    let mut o = VARHDR_BYTES + 2;
    for &g in &grp[..ng] {
        out[o..o + 2].copy_from_slice(&g.to_ne_bytes());
        o += 2;
    }
    total as u32
}

/// Per-lane zone bounds for 128-bit wide-integer pruning.
#[derive(Copy, Clone, Debug)]
pub struct WideZone {
    pub min: i64,
    pub max: i64,
    pub nvals: u32,
    pub nnull: u32,
    pub flags: u32,
}

/// Wide-integer zone pruning check matching `src/col/f1/widescan.c:zone_keeps`.
pub const fn wide_zone_keeps(z0: WideZone, z1: WideZone, op: i32, val_hi: i64, val_lo: i64) -> bool {
    const SIFT_COLZ_OVERFLOW: u32 = 8;

    if ((z0.flags | z1.flags) & SIFT_COLZ_OVERFLOW) != 0 {
        return true;
    }
    if z0.nnull == z0.nvals {
        return false;
    }
    let hi_cmp = wide_cmp(z0.max, z1.max, val_hi, val_lo);
    let lo_cmp = wide_cmp(z0.min, z1.min, val_hi, val_lo);
    match op as u32 {
        SIFT_COL_CMP_GE => hi_cmp >= 0,
        SIFT_COL_CMP_GT => hi_cmp > 0,
        SIFT_COL_CMP_LE => lo_cmp <= 0,
        SIFT_COL_CMP_LT => lo_cmp < 0,
        SIFT_COL_CMP_EQ => {
            hi_cmp >= 0 && lo_cmp <= 0 && z0.min <= val_hi && val_hi <= z0.max && z1.min <= val_lo && val_lo <= z1.max
        }
        _ => true,
    }
}
