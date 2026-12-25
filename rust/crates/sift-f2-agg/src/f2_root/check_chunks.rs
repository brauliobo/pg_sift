//! Pure safe-Rust chunk verification logic (`src/col/f2/check_chunks.c`).

const CENC_INT_FOR: u16 = 2;
const CENC_INT_DELTA: u16 = 3;
const CENC_INT_CONST: u16 = 4;
const CENC_DICT_CODE: u16 = 5;
const CENC_STR_INLINE: u16 = 6;
const CENC_FLOAT_RAW: u16 = 7;
const CENC_LIST_LEN: u16 = 8;
const CENC_ALL_NULL: u16 = 9;
const CENC_BOOL_BITS: u16 = 10;
const CENC_NUM64: u16 = 11;
const CENC_NUM128: u16 = 12;
const CENC_UUID16: u16 = 13;
const CENC_INTERVAL16: u16 = 14;
const CENC_RLE: u16 = 15;
const CENC_ALP: u16 = 16;
const CENC_STR_VIEW: u16 = 18;
const CENC_FLOAT_BSS: u16 = 20;
const CENC_STR_FSST: u16 = 21;
const CENC_STR_BLOCK: u16 = 22;
const CENC_FIXED16: u16 = 23;
const CENC_KEY_PRESENT: u16 = 24;
const CENC_ALP_RD: u16 = 25;
const CENC_STR_PROMO: u16 = 26;

pub const VAL_NONE: u8 = 0;
pub const VAL_INT: u8 = 1;
pub const VAL_F8: u8 = 2;
pub const VAL_STR: u8 = 3;

const KP_ARRAY16: u16 = 1;
const KP_BITMAP: u16 = 3;

const ZONE_NONE: u32 = 1 << 0;
const ZONE_KEY_ALL_ABSENT: u32 = 1 << 1;
const ZONE_KEY_ALL_PRESENT: u32 = 1 << 2;
const ZONE_FLOAT: u32 = 1 << 5;
const ZONE_HAS_NAN: u32 = 1 << 6;
const ZONE_ALL_INT_EXACT: u32 = 1 << 24;

const ENC_KEY_ALL_PRESENT: u16 = 0x0800;
const ENC_KEY_ALL_ABSENT: u16 = 0x1000;

const F8_EXACT_INT: f64 = 9_007_199_254_740_992.0;

#[inline]
pub fn chunk_val_class(enc: u16) -> u8 {
    match enc {
        CENC_INT_FOR | CENC_INT_DELTA | CENC_INT_CONST | CENC_RLE | CENC_NUM64 | CENC_BOOL_BITS
        | CENC_LIST_LEN | CENC_KEY_PRESENT | CENC_ALL_NULL => VAL_INT,
        CENC_FLOAT_RAW | CENC_ALP | CENC_ALP_RD | CENC_FLOAT_BSS => VAL_F8,
        CENC_STR_INLINE | CENC_STR_BLOCK | CENC_STR_FSST | CENC_DICT_CODE | CENC_STR_VIEW
        | CENC_UUID16 | CENC_NUM128 | CENC_INTERVAL16 | CENC_FIXED16 | CENC_STR_PROMO => VAL_STR,
        _ => VAL_NONE,
    }
}

/// Verifies FSST checkpoints and total decoded string bytes.
/// Returns `Ok(())`, `Err((1, bad_k))` for checkpoint mismatch, or `Err((2, total_raw))` for raw byte mismatch.
pub fn check_fsst_integrity(
    nnonnull: usize,
    checkpoint_rows: usize,
    checkpoints: Option<&[u32]>,
    offs: &[u32],
    lens: &[u32],
    raw_bytes: u32,
) -> Result<(), (u8, u64)> {
    if let Some(cp) = checkpoints
        && checkpoint_rows > 0
    {
        let mut k = checkpoint_rows;
        while k < nnonnull {
            let idx = k / checkpoint_rows;
            if idx < cp.len() && k < offs.len() && cp[idx] != offs[k] {
                return Err((1, k as u64));
            }
            k += checkpoint_rows;
        }
    }
    let raw: u64 = lens.iter().take(nnonnull).map(|&l| u64::from(l)).sum();
    if raw != u64::from(raw_bytes) {
        return Err((2, raw));
    }
    Ok(())
}

/// Verifies `SIFT_CENC_LIST_LEN` body header and block element offsets.
/// Returns `0` ok, `1` body too short, `2` mismatch.
pub fn check_list_len_body(
    nrows: u32,
    body: &[u8],
    layout_nelems: u32,
    max_gran_rows: u32,
    block_elem_off: &[u32],
) -> u8 {
    let nb = (nrows as usize).div_ceil(64) + 1;
    if body.len() < 8 + nb * 4 {
        return 1;
    }
    let h0 = u32::from_ne_bytes([body[0], body[1], body[2], body[3]]);
    let h1 = u32::from_ne_bytes([body[4], body[5], body[6], body[7]]);
    if h0 != nrows
        || h1 != layout_nelems
        || layout_nelems > max_gran_rows
        || block_elem_off.len() < nb
    {
        return 2;
    }
    for (i, &want) in block_elem_off.iter().take(nb).enumerate() {
        let base = 8 + i * 4;
        let got = u32::from_ne_bytes([body[base], body[base + 1], body[base + 2], body[base + 3]]);
        if got != want {
            return 2;
        }
    }
    0
}

/// Verifies `SiftKeyPresentHdr` row count and bitmap trailing bits.
/// Returns `Ok(())`, `Err((1, 0))` for trailing bit past `nrows`, or `Err((2, counted))` for count mismatch.
pub fn check_key_present_rows(
    nrows: u32,
    mode: u16,
    count: u16,
    npresent: u32,
    bitmap: &[u8],
) -> Result<(), (u8, u32)> {
    let n = if mode == KP_BITMAP {
        let nbytes = (nrows as usize).div_ceil(8);
        let mut total = 0u32;
        for &b in bitmap.iter().take(nbytes) {
            total += b.count_ones();
        }
        let rem = nrows & 7;
        if rem != 0 {
            let last = (nrows / 8) as usize;
            if last < bitmap.len() && (bitmap[last] >> rem) != 0 {
                return Err((1, 0));
            }
        }
        total
    } else if mode == KP_ARRAY16 {
        u32::from(count)
    } else {
        nrows.wrapping_sub(u32::from(count))
    };
    if n != npresent {
        return Err((2, n));
    }
    Ok(())
}

/// Verifies integer zone bounds against decoded non-null values.
pub fn check_int_zone_values(z_flags: u32, z_min: i64, z_max: i64, vals: &[i64]) -> bool {
    if vals.is_empty() {
        return (z_flags & ZONE_NONE) != 0;
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for &v in vals {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    (z_flags & ZONE_NONE) == 0 && z_min == lo && z_max == hi
}

#[inline]
fn f8_exact_int(v: f64) -> bool {
    v > -F8_EXACT_INT && v < F8_EXACT_INT && v == ((v as i64) as f64)
}

/// Verifies float8 zone bounds and exact-int/NaN flags against decoded non-null values.
pub fn check_f8_zone_values(z_flags: u32, z_fmin: f64, z_fmax: f64, vals: &[f64]) -> bool {
    let mut lo = 0.0_f64;
    let mut hi = 0.0_f64;
    let mut any = false;
    let mut nan = false;
    let mut exact = true;
    for &v in vals {
        nan |= v.is_nan();
        exact &= f8_exact_int(v);
        if v.is_nan() {
            continue;
        }
        if any {
            lo = lo.min(v);
            hi = hi.max(v);
        } else {
            lo = v;
            hi = v;
            any = true;
        }
    }
    let nn_nonempty = !vals.is_empty();
    !(nn_nonempty != ((z_flags & ZONE_FLOAT) != 0)
        || any == ((z_flags & ZONE_NONE) != 0)
        || nan != ((z_flags & ZONE_HAS_NAN) != 0)
        || (any && (z_fmin != lo || z_fmax != hi))
        || ((z_flags & ZONE_ALL_INT_EXACT) != 0 && !exact))
}

/// Verifies zone null count and key-presence flags against chunk header.
/// Returns `0` ok, `1` null count mismatch, `2` key presence mismatch.
#[inline]
pub fn check_zone_header_meta(
    z_nnull: u32,
    z_flags: u32,
    enc: u16,
    nrows: u32,
    nnonnull: u32,
) -> u8 {
    if z_nnull != nrows.wrapping_sub(nnonnull) {
        return 1;
    }
    if ((z_flags & ZONE_KEY_ALL_ABSENT) != 0) != ((enc & ENC_KEY_ALL_ABSENT) != 0)
        || ((z_flags & ZONE_KEY_ALL_PRESENT) != 0) != ((enc & ENC_KEY_ALL_PRESENT) != 0)
    {
        return 2;
    }
    0
}
