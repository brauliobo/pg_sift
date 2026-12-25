//! Fixed-width inline key packing (`PackSpec`, up to 12 bytes into `InlineKey16`)
//! and canonical wide-key encoding/decoding for arbitrary multi-column keys.
//!
//! Mirrors `src/agg/group/fast.h` and `src/agg/group/fast.c`.

use sift_abi::bytes::i32_at;
use sift_abi::bytes::i64_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::SiftError;
use sift_ht::{InlineKey16, canon_f64_bits, hash_bytes, hash1};
use sift_vec::{ColData, ColVec, Interval16, Num256, PgDatum, STRVIEW_INLINE_MAX, Uuid16, VecTag};

use crate::spec::{GroupVal, KeySpec};

/// Maximum total packed byte width fitting in `InlineKey16` alongside null bits (`SIFT_PACK_MAX_BYTES`).
pub const PACK_MAX_BYTES: usize = 12;
/// Maximum number of keys in a single `PackSpec` (`SIFT_PACK_MAX_KEYS`).
pub const PACK_MAX_KEYS: usize = 12;

/// Inline fixed-width integer key packer (`SiftPackSpec`).
///
/// Packs up to 12 fixed-width integer/bool/date/timestamp columns totaling `<= 12` bytes
/// into the low 96 bits of `InlineKey16` (`words[0]` = bytes `0..8`, low 32 bits of
/// `words[1]` = bytes `8..12`), and stores the null bitmask in the upper 32 bits of `words[1]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackSpec {
    pub nk: usize,
    pub widths: [u8; PACK_MAX_KEYS],
    pub signed: [bool; PACK_MAX_KEYS],
    pub byte_off: [u8; PACK_MAX_KEYS],
    pub total_bytes: u8,
}

impl PackSpec {
    /// Attempts to plan an inline packing layout for `keys`.
    /// Returns `None` if any key is non-fixed-width or total width exceeds 12 bytes.
    pub fn plan(keys: &[KeySpec]) -> Option<Self> {
        if keys.is_empty() || keys.len() > PACK_MAX_KEYS {
            return None;
        }
        let mut widths = [0u8; PACK_MAX_KEYS];
        let mut signed = [false; PACK_MAX_KEYS];
        let mut byte_off = [0u8; PACK_MAX_KEYS];
        let mut off = 0usize;

        for (i, k) in keys.iter().enumerate() {
            if !matches!(
                k.tag,
                VecTag::Bool | VecTag::I32 | VecTag::I64 | VecTag::Num64
            ) {
                return None;
            }
            if !matches!(k.width, 1 | 2 | 4 | 8) {
                return None;
            }
            if off + usize::from(k.width) > PACK_MAX_BYTES {
                return None;
            }
            widths[i] = k.width;
            signed[i] = k.signed;
            byte_off[i] = off as u8;
            off += usize::from(k.width);
        }

        Some(Self {
            nk: keys.len(),
            widths,
            signed,
            byte_off,
            total_bytes: off as u8,
        })
    }

    /// Computes the hash of a packed `InlineKey16` (`sift_pack_hash`).
    #[inline]
    pub fn hash_key(k: InlineKey16) -> u64 {
        hash1(k.words[0] ^ hash1(k.words[1]))
    }

    fn pack_with(&self, mut fetch: impl FnMut(usize) -> Option<i64>) -> (u64, InlineKey16) {
        let mut raw = [0u8; 16];
        let mut nulls = 0u32;
        for i in 0..self.nk {
            match fetch(i) {
                None => nulls |= 1u32 << i,
                Some(v) => {
                    let off = usize::from(self.byte_off[i]);
                    let w = usize::from(self.widths[i]);
                    let b = v.to_le_bytes();
                    raw[off..off + w].copy_from_slice(&b[..w]);
                }
            }
        }
        raw[12..16].copy_from_slice(&nulls.to_le_bytes());
        let key = InlineKey16::from_le_bytes(raw);
        (Self::hash_key(key), key)
    }

    /// Packs a slice of optional `i64` values into `(hash, InlineKey16)` (`sift_pack_key`).
    pub fn pack_values(&self, vals: &[Option<i64>]) -> (u64, InlineKey16) {
        self.pack_with(|i| vals[i])
    }

    /// Packs one row across `key_cols` (ordered by `set_keys`) into `(hash, InlineKey16)`.
    pub fn pack_row(&self, key_cols: &[&ColVec<'_>], row: usize) -> (u64, InlineKey16) {
        self.pack_with(|i| key_cols[i].int_at(row))
    }

    /// Batch-packs rows `sel[0..n]` into `hashes` and `keys` (`sift_pack_batch`).
    pub fn pack_batch(
        &self,
        key_cols: &[&ColVec<'_>],
        sel: &[u16],
        hashes: &mut [u64],
        keys: &mut [InlineKey16],
    ) {
        for (i, &r) in sel.iter().enumerate() {
            let (h, k) = self.pack_row(key_cols, usize::from(r));
            hashes[i] = h;
            keys[i] = k;
        }
    }

    /// Unpacks key `i` from a packed `InlineKey16`, returning `None` if SQL NULL (`sift_pack_get`).
    pub fn unpack_key(&self, key: InlineKey16, i: usize) -> Option<i64> {
        let raw = key.to_le_bytes();
        let nulls = u32_at(&raw, 12);
        if ((nulls >> i) & 1) != 0 {
            return None;
        }
        let off = usize::from(self.byte_off[i]);
        let w = usize::from(self.widths[i]);
        let s = self.signed[i];
        let val = match w {
            1 => {
                if s {
                    i64::from(raw[off] as i8)
                } else {
                    i64::from(raw[off])
                }
            }
            2 => {
                let b = [raw[off], raw[off + 1]];
                if s {
                    i64::from(i16::from_le_bytes(b))
                } else {
                    i64::from(u16::from_le_bytes(b))
                }
            }
            4 => {
                let b = [raw[off], raw[off + 1], raw[off + 2], raw[off + 3]];
                if s {
                    i64::from(i32::from_le_bytes(b))
                } else {
                    i64::from(u32::from_le_bytes(b))
                }
            }
            _ => i64_at(&raw, off),
        };
        Some(val)
    }

    /// Unpacks key `i` directly into a typed [`GroupVal`].
    pub fn unpack_val(&self, key: InlineKey16, i: usize, spec: &KeySpec) -> GroupVal {
        match self.unpack_key(key, i) {
            None => GroupVal::Null,
            Some(v) => match spec.tag {
                VecTag::Bool => GroupVal::Bool(v != 0),
                VecTag::I32 => GroupVal::I32(v as i32),
                _ => GroupVal::I64(v),
            },
        }
    }
}

/// Encodes one row of arbitrary `key_cols` into a canonical wide-key byte buffer + null bitmap.
///
/// Canonicalization guarantees PostgreSQL equality semantics:
/// - `f64`: `-0.0 == +0.0`, all `NaN`s equal via `canon_f64_bits`.
/// - `Str` / `Dict32`: `len: u32 LE` + UTF-8 bytes.
/// - `NULL`: bit `i` set in `nulls`, 0 payload bytes written.
pub fn encode_wide_key_row(
    key_cols: &[&ColVec<'_>],
    key_specs: &[&KeySpec],
    row: usize,
    dst: &mut Vec<u8>,
) -> (u64, u64) {
    dst.clear();
    let mut nulls = 0u64;
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];

    for (i, (col, spec)) in key_cols.iter().zip(key_specs.iter()).enumerate() {
        if col.nan_at(row) {
            dst.push(2); // explicit NaN tag for scaled numerics
            continue;
        }
        if !col.valid_at(row) {
            nulls |= 1u64 << i;
            continue;
        }
        match spec.tag {
            VecTag::Bool => dst.push(u8::from(col.int_at(row).unwrap_or(0) != 0)),
            VecTag::I32 => {
                dst.extend_from_slice(&(col.int_at(row).unwrap_or(0) as i32).to_le_bytes())
            }
            VecTag::I64 | VecTag::Num64 => {
                dst.push(1);
                dst.extend_from_slice(&col.int_at(row).unwrap_or(0).to_le_bytes());
            }
            VecTag::F64 => {
                let bits = canon_f64_bits(col.f64_at(row).unwrap_or(0.0));
                dst.extend_from_slice(&bits.to_le_bytes());
            }
            VecTag::Num128 => {
                dst.push(1);
                dst.extend_from_slice(&col.i128_at(row).unwrap_or(0).to_le_bytes());
            }
            VecTag::Num256 => {
                dst.push(1);
                if let ColData::Num256 { vals, .. } = col.data {
                    for limb in vals[row].0 {
                        dst.extend_from_slice(&limb.to_le_bytes());
                    }
                }
            }
            VecTag::Str | VecTag::Dict32 => {
                let s = col.str_at(row, &mut tmp).unwrap_or(&[]);
                dst.extend_from_slice(&(s.len() as u32).to_le_bytes());
                dst.extend_from_slice(s);
            }
            VecTag::Uuid => {
                if let ColData::Uuid(v) = col.data {
                    dst.extend_from_slice(&v[row].to_bytes());
                }
            }
            VecTag::Interval => {
                if let ColData::Interval(v) = col.data {
                    dst.extend_from_slice(&v[row].time.to_le_bytes());
                    dst.extend_from_slice(&v[row].day.to_le_bytes());
                    dst.extend_from_slice(&v[row].month.to_le_bytes());
                }
            }
            VecTag::Datum => {
                if let ColData::Datum { vals, .. } = col.data {
                    dst.extend_from_slice(&(vals[row].0 as u64).to_le_bytes());
                }
            }
            VecTag::Const => {}
        }
    }

    let hash = hash_bytes(dst) ^ hash1(nulls.wrapping_add(0x9E37_79B9_7F4A_7C15));
    (hash, nulls)
}

/// Encodes already-decoded `GroupVal` keys into canonical wide-key bytes + null bitmap
/// (used during `GROUPING SETS` rollup).
pub fn encode_wide_key_vals(
    vals: &[&GroupVal],
    key_specs: &[&KeySpec],
    dst: &mut Vec<u8>,
) -> (u64, u64) {
    dst.clear();
    let mut nulls = 0u64;
    for (i, (val, spec)) in vals.iter().zip(key_specs.iter()).enumerate() {
        match val {
            GroupVal::Null => {
                nulls |= 1u64 << i;
            }
            GroupVal::Nan => {
                dst.push(2);
            }
            GroupVal::Bool(b) => dst.push(u8::from(*b)),
            GroupVal::I32(x) => dst.extend_from_slice(&x.to_le_bytes()),
            GroupVal::I64(x) => {
                if matches!(spec.tag, VecTag::I32) {
                    dst.extend_from_slice(&(*x as i32).to_le_bytes());
                } else {
                    dst.push(1);
                    dst.extend_from_slice(&x.to_le_bytes());
                }
            }
            GroupVal::F64(x) => dst.extend_from_slice(&canon_f64_bits(*x).to_le_bytes()),
            GroupVal::I128 { val: x, .. } => {
                dst.push(1);
                dst.extend_from_slice(&x.to_le_bytes());
            }
            GroupVal::Num256 { val: x, .. } => {
                dst.push(1);
                for limb in x.0 {
                    dst.extend_from_slice(&limb.to_le_bytes());
                }
            }
            GroupVal::Bytes(b) => {
                dst.extend_from_slice(&(b.len() as u32).to_le_bytes());
                dst.extend_from_slice(b);
            }
            GroupVal::Uuid(u) => dst.extend_from_slice(&u.to_bytes()),
            GroupVal::Interval(iv) => {
                dst.extend_from_slice(&iv.time.to_le_bytes());
                dst.extend_from_slice(&iv.day.to_le_bytes());
                dst.extend_from_slice(&iv.month.to_le_bytes());
            }
            GroupVal::Datum(d) => dst.extend_from_slice(&(d.0 as u64).to_le_bytes()),
        }
    }
    let hash = hash_bytes(dst) ^ hash1(nulls.wrapping_add(0x9E37_79B9_7F4A_7C15));
    (hash, nulls)
}

/// Decodes canonical wide-key bytes + null bitmap back into typed [`GroupVal`]s.
pub fn decode_wide_key(
    bytes: &[u8],
    nulls: u64,
    key_specs: &[&KeySpec],
) -> Result<Vec<GroupVal>, SiftError> {
    let mut out = Vec::with_capacity(key_specs.len());
    let mut pos = 0usize;

    for (i, spec) in key_specs.iter().enumerate() {
        if ((nulls >> i) & 1) != 0 {
            out.push(GroupVal::Null);
            continue;
        }
        let val = match spec.tag {
            VecTag::Bool => {
                let b = read_slice(bytes, &mut pos, 1)?[0];
                GroupVal::Bool(b != 0)
            }
            VecTag::I32 => {
                let s = read_slice(bytes, &mut pos, 4)?;
                GroupVal::I32(i32_at(s, 0))
            }
            VecTag::I64 | VecTag::Num64 => {
                let tag = read_slice(bytes, &mut pos, 1)?[0];
                if tag == 2 {
                    GroupVal::Nan
                } else {
                    let s = read_slice(bytes, &mut pos, 8)?;
                    GroupVal::I64(i64_at(s, 0))
                }
            }
            VecTag::F64 => {
                let s = read_slice(bytes, &mut pos, 8)?;
                let bits = u64_at(s, 0);
                GroupVal::F64(f64::from_bits(bits))
            }
            VecTag::Num128 => {
                let tag = read_slice(bytes, &mut pos, 1)?[0];
                if tag == 2 {
                    GroupVal::Nan
                } else {
                    let s = read_slice(bytes, &mut pos, 16)?;
                    let mut arr = [0u8; 16];
                    arr.copy_from_slice(s);
                    GroupVal::I128 {
                        val: i128::from_le_bytes(arr),
                        scale: 0,
                    }
                }
            }
            VecTag::Num256 => {
                let tag = read_slice(bytes, &mut pos, 1)?[0];
                if tag == 2 {
                    GroupVal::Nan
                } else {
                    let s = read_slice(bytes, &mut pos, 32)?;
                    let limbs: [u64; 4] = core::array::from_fn(|k| {
                        let c = &s[k * 8..(k + 1) * 8];
                        u64_at(c, 0)
                    });
                    GroupVal::Num256 {
                        val: Num256(limbs),
                        scale: 0,
                    }
                }
            }
            VecTag::Str | VecTag::Dict32 => {
                let ls = read_slice(bytes, &mut pos, 4)?;
                let len = u32_at(ls, 0) as usize;
                let data = read_slice(bytes, &mut pos, len)?;
                GroupVal::Bytes(data.to_vec())
            }
            VecTag::Uuid => {
                let s = read_slice(bytes, &mut pos, 16)?;
                let mut arr = [0u8; 16];
                arr.copy_from_slice(s);
                GroupVal::Uuid(Uuid16::from_bytes(arr))
            }
            VecTag::Interval => {
                let s = read_slice(bytes, &mut pos, 16)?;
                let time = i64_at(s, 0);
                let day = i32_at(s, 8);
                let month = i32_at(s, 12);
                GroupVal::Interval(Interval16 { time, day, month })
            }
            VecTag::Datum => {
                let s = read_slice(bytes, &mut pos, 8)?;
                let v = u64_at(s, 0);
                GroupVal::Datum(PgDatum(v as usize))
            }
            VecTag::Const => GroupVal::Null,
        };
        out.push(val);
    }

    Ok(out)
}

fn read_slice<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], SiftError> {
    let start = *pos;
    if bytes.len().saturating_sub(start) < len {
        return Err(SiftError::CorruptData {
            msg: "truncated wide key payload".to_owned(),
            detail: format!("need {} bytes at {start}, have {}", len, bytes.len()),
        });
    }
    *pos = start + len;
    Ok(&bytes[start..start + len])
}

/// Plans fixed-width inline key packing (`sift_pack_plan`), writing `shift[i]` offsets.
/// Returns `true` when all `nk` keys (`2..=PACK_MAX_KEYS`) fit in `<= PACK_MAX_BYTES`.
#[must_use]
pub fn inline_pack_plan(widths: &[u8], shifts_out: &mut [u8]) -> bool {
    let nk = widths.len();
    if !(2..=PACK_MAX_KEYS).contains(&nk) {
        return false;
    }
    let mut at = 0usize;
    for (i, &w) in widths.iter().enumerate() {
        if !matches!(w, 1 | 2 | 4 | 8) {
            return false;
        }
        shifts_out[i] = (at * 8) as u8;
        at += usize::from(w);
    }
    at <= PACK_MAX_BYTES
}

/// Packs one tuple of integer keys into a 16-byte inline key (`[u64; 2]`) and returns `(u64s, hash)`.
#[must_use]
pub fn inline_pack_key(widths: &[u8], shifts: &[u8], vals: &[i64], nulls: u64) -> ([u64; 2], u64) {
    let mut v = 0u128;
    for i in 0..vals.len() {
        if ((nulls >> i) & 1) == 0 {
            let w = widths[i];
            let m = if w == 8 {
                u64::MAX
            } else {
                (1u64 << (u32::from(w) * 8)) - 1
            };
            v |= u128::from((vals[i] as u64) & m) << u32::from(shifts[i]);
        }
    }
    let u64s = [v as u64, u64::from((v >> 64) as u32) | (nulls << 32)];
    let h = sift_ht::hash::hash1(u64s[0] ^ sift_ht::hash::hash1(u64s[1]));
    (u64s, h)
}

/// Extracts key `idx` from a packed 16-byte inline key; returns `None` if NULL.
#[inline]
#[must_use]
pub const fn inline_pack_get(
    width: u8,
    shift: u8,
    signed: bool,
    u64s: [u64; 2],
    idx: usize,
) -> Option<i64> {
    if ((u64s[1] >> (32 + idx)) & 1) != 0 {
        return None;
    }
    let v = ((u64s[1] as u32 as u128) << 64) | (u64s[0] as u128);
    let bits = (width as u32) * 8;
    let mut u = (v >> (shift as u32)) as u64;
    if bits < 64 {
        let mask = (1u64 << bits) - 1;
        u &= mask;
        if signed && ((u >> (bits - 1)) & 1) != 0 {
            u |= !mask;
        }
    }
    Some(u as i64)
}
