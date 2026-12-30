//! Pure-Rust Format 1 chunk zone computation, bit-packed FOR/PACK codec
//! encoding, and bitmap/tag serialization (`#![forbid(unsafe_code)]`).

use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLTAG_JNULL};
use sift_codec::f8_from_key;

pub const COLENC_CONST: u8 = 0;
pub const COLENC_FOR: u8 = 1;
pub const COLENC_PACK: u8 = 2;

pub const COLZ_CONST: u32 = 1 << 0;
pub const COLZ_NOSUM: u32 = 1 << 1;
pub const COLZ_NAN: u32 = 1 << 2;
pub const COLZ_OVERFLOW: u32 = 1 << 3;
pub const COLZ_INLINE: u32 = 1 << 4;
pub const COLZ_JNULL: u32 = 1 << 5;

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ChunkZoneSummary {
    pub nvals: u32,
    pub nnull: u32,
    pub flags: u32,
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub set: [u64; 4],
}

#[inline]
pub fn pad_vec(out: &mut Vec<u8>, align: usize) {
    let rem = out.len() % align;
    if rem != 0 {
        out.resize(out.len() + (align - rem), 0);
    }
}

#[inline]
pub const fn words_of(n: u32) -> usize {
    (n as usize).div_ceil(64)
}

#[inline]
pub const fn zone_jnull(kmask: u32) -> u32 {
    if ((kmask >> SIFT_COLTAG_JNULL) & 1) != 0 {
        COLZ_JNULL
    } else {
        0
    }
}

#[inline]
fn bit_is_set(words: Option<&[u64]>, idx: usize) -> bool {
    match words {
        Some(w) => ((w[idx >> 6] >> (idx & 63)) & 1) != 0,
        None => false,
    }
}

pub fn zone_keys_slice(
    key: &[i64],
    nulls: Option<&[u64]>,
    ovf: Option<&[u64]>,
    n: u32,
    store: u8,
) -> ChunkZoneSummary {
    let mut z = ChunkZoneSummary {
        nvals: n,
        ..ChunkZoneSummary::default()
    };
    let mut mn = i64::MAX;
    let mut mx = i64::MIN;
    let (mut carry, mut sum, mut nnull) = (0i64, 0u64, 0u32);
    for (i, &k) in key.iter().take(n as usize).enumerate() {
        if bit_is_set(nulls, i) {
            nnull += 1;
            continue;
        }
        mn = mn.min(k);
        mx = mx.max(k);
        if store == SIFT_COLS_INT || store == SIFT_COLS_VAR {
            let before = sum;
            sum = sum.wrapping_add(k as u64);
            carry += i64::from(sum < before) - i64::from(k < 0);
        } else if store == SIFT_COLS_STR {
            let b = (k & 255) as usize;
            z.set[b >> 6] |= 1u64 << (k & 63);
        } else {
            let d = f8_from_key(k);
            z.sum_f += d;
            if d.is_nan() {
                z.flags |= COLZ_NAN;
            }
        }
    }
    z.nnull = nnull;
    if nnull < n {
        z.min = mn;
        z.max = mx;
        if mn == mx {
            z.flags |= COLZ_CONST;
        }
    }
    let nosum = !((carry == 0 && (sum as i64) >= 0) || (carry == -1 && (sum as i64) < 0));
    z.sum_i = if nosum { 0 } else { sum as i64 };
    if nosum {
        z.flags |= COLZ_NOSUM;
    }
    if let Some(os) = ovf {
        if os.iter().any(|&w| w != 0) {
            z.flags |= COLZ_OVERFLOW;
        }
    }
    z
}

pub fn istr_zone_slice(
    nulls: Option<&[u64]>,
    ovf: Option<&[u64]>,
    n: u32,
    off: &[u32],
    bytes: &[u8],
    str_prefix: impl Fn(&[u8]) -> i64,
) -> ChunkZoneSummary {
    let mut z = ChunkZoneSummary {
        nvals: n,
        flags: COLZ_INLINE,
        set: [u64::MAX; 4],
        ..ChunkZoneSummary::default()
    };
    let mut mn = i64::MAX;
    let mut mx = i64::MIN;
    for i in 0..(n as usize) {
        if bit_is_set(nulls, i) {
            z.nnull += 1;
            continue;
        }
        let s0 = off[i] as usize;
        let s1 = off[i + 1] as usize;
        let k = str_prefix(&bytes[s0..s1]);
        mn = mn.min(k);
        mx = mx.max(k);
    }
    if z.nnull < n {
        z.min = mn;
        z.max = mx;
    }
    if let Some(os) = ovf {
        if os.iter().any(|&w| w != 0) {
            z.flags |= COLZ_OVERFLOW;
        }
    }
    z
}

pub fn put_codec_payload(out: &mut Vec<u8>, enc: u8, bits: u8, u: &[u64], n: u32) {
    if enc == COLENC_FOR {
        for &val in &u[..n as usize] {
            match bits {
                8 => out.push(val as u8),
                16 => out.extend_from_slice(&(val as u16).to_le_bytes()),
                32 => out.extend_from_slice(&(val as u32).to_le_bytes()),
                _ => out.extend_from_slice(&val.to_le_bytes()),
            }
        }
    } else {
        let total_slots = words_of(n) * 64;
        let (b, mut s) = (u32::from(bits), 0usize);
        while s < total_slots {
            let (mut acc, mut nb) = (0u64, 0u32);
            for j in 0..64usize {
                let i = s + j;
                let val = if i < (n as usize) { u[i] } else { 0 };
                acc |= val << nb;
                nb += b;
                if nb >= 32 {
                    out.extend_from_slice(&(acc as u32).to_le_bytes());
                    acc >>= 32;
                    nb -= 32;
                }
            }
            s += 64;
        }
    }
}

pub fn put_bitmap_slice(out: &mut Vec<u8>, bits: Option<&[u64]>, n: u32) {
    let nw = words_of(n);
    for w in 0..nw {
        let mut x = bits.map_or(0, |b| b[w]);
        if w == (n / 64) as usize {
            x &= (1u64 << (n % 64)) - 1;
        }
        out.extend_from_slice(&x.to_le_bytes());
    }
}

pub fn put_tags_slice(
    out: &mut Vec<u8>,
    ovf: Option<&[u64]>,
    otag: Option<&[u8]>,
    tags_len: usize,
) {
    let at = out.len();
    out.resize(at + tags_len, 0);
    let (Some(ovf), Some(otag)) = (ovf, otag) else {
        return;
    };
    let mut k = 0usize;
    for (w, &word) in ovf.iter().enumerate() {
        let mut m = word;
        while m != 0 {
            let tz = m.trailing_zeros() as usize;
            let tag = otag[w * 64 + tz];
            out[at + k / 2] |= tag << ((k % 2) * 4);
            k += 1;
            m &= m - 1;
        }
    }
}
