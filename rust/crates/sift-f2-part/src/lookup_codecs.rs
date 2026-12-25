//! Safe Rust wire codecs for `src/col/f2/lookup/{raw_cube.c, deps_write.c}`:
//! - Sorted lookup dictionary serialization & validation (`sift_lookup_dict_{write,decode}`)
//! - `SEC_LOOKUP_RAW_CUBE` header & embedded dictionary validation (`sift_lookup_raw_decode`)
//! - Copied raw-cube cell dimension reordering (`order_copied_dims`)
//! - `SEC_LOOKUP_DEPS` string-pool serialization, varint ref encoding, and slot offset relocation.

use crate::le;
use crate::lookup::{
    SIFT_PGRP_HDR_BYTES, SIFT_PGRP_KEYS_OFF, SIFT_PGRP_MASK_OFF, SIFT_PREAGG_MAX_DIMS, group_dims,
};
use crate::lookup_deps_writer::DepsSlot;

pub const SIFT_LOOKUP_RAW_MAGIC: u32 = 0x4357_4152;
pub const SIFT_LOOKUP_RAW_VERSION: u16 = 1;
const RAW_HDR_BYTES: usize = 40;

pub const SIFT_LDEP_CODEC_FIXED64: u16 = 1;
pub const SIFT_LDEP_SLOT_BYPASS: u32 = 1;

use sift_abi::bytes::{u16_at as u16_le, u32_at as u32_le};

/// Sorts `(bytes, orig_code)` bytewise, encodes `n + offs[0..=n] + bytes`, and returns
/// `(encoded_dict_bytes, rank_by_orig_code)` (`sift_lookup_dict_write` in `raw_cube.c`).
pub fn lookup_dict_write_wire(entries: &[(&[u8], u32)]) -> (Vec<u8>, Vec<u32>) {
    let n = entries.len();
    let mut sorted: Vec<(&[u8], u32)> = entries.to_vec();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut rank = vec![0u32; n];
    let total_str: usize = sorted.iter().map(|(s, _)| s.len()).sum();
    let mut out = Vec::with_capacity((n + 2) * 4 + total_str);
    out.extend_from_slice(&(n as u32).to_le_bytes());
    let mut off = 0u32;
    out.extend_from_slice(&off.to_le_bytes());
    for (i, &(s, code)) in sorted.iter().enumerate() {
        off = off.wrapping_add(s.len() as u32);
        if (code as usize) < rank.len() {
            rank[code as usize] = i as u32;
        }
        out.extend_from_slice(&off.to_le_bytes());
    }
    for &(s, _) in &sorted {
        out.extend_from_slice(s);
    }
    (out, rank)
}

/// Validates a serialized lookup dictionary (`sift_lookup_dict_decode` in `raw_cube.c`).
/// Returns `Some((n, offs_byte_offset, strs_byte_offset))` on success.
pub fn lookup_dict_decode_validate(data: &[u8], check_sorted: bool) -> Option<(u32, usize, usize)> {
    if data.len() < 8 {
        return None;
    }
    let n = u32_le(data, 0);
    let head = (u64::from(n) + 2) * 4;
    if head > data.len() as u64 {
        return None;
    }
    let head_u = head as usize;
    let total_str = (data.len() - head_u) as u32;
    let off_at = |i: u32| u32_le(data, 4 + (i as usize) * 4);
    if off_at(0) != 0 || off_at(n) != total_str {
        return None;
    }
    let strs = &data[head_u..];
    for i in 0..n {
        let a = off_at(i);
        let b = off_at(i + 1);
        if b < a || b > total_str {
            return None;
        }
        if check_sorted && i > 0 {
            let prev = &strs[(off_at(i - 1) as usize)..(a as usize)];
            let cur = &strs[(a as usize)..(b as usize)];
            if prev >= cur {
                return None;
            }
        }
    }
    Some((n, 4, head_u))
}

/// Validation errors for `SEC_LOOKUP_RAW_CUBE` (`sift_lookup_raw_decode`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RawCubeDecodeErr {
    Truncated,
    InvalidHeader,
    PreaggOutOfBounds,
    InvalidDict,
}

/// Validated dictionary metadata extracted from `SEC_LOOKUP_RAW_CUBE`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedRawDict {
    pub n: u32,
    pub off_pos: usize,
    pub bytes_pos: usize,
}

/// Validated `SEC_LOOKUP_RAW_CUBE` layout (`sift_lookup_raw_decode`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DecodedRawCube {
    pub n_raw: u16,
    pub dicts: [DecodedRawDict; 2],
}

/// Validates `SEC_LOOKUP_RAW_CUBE` header, preagg bounds, and embedded raw dictionaries.
pub fn lookup_raw_decode_validate(sec: &[u8]) -> Result<DecodedRawCube, RawCubeDecodeErr> {
    if sec.len() < RAW_HDR_BYTES {
        return Err(RawCubeDecodeErr::Truncated);
    }
    let magic = u32_le(sec, 0);
    let version = u16_le(sec, 4);
    let flags = u16_le(sec, 6);
    let n_raw = u16_le(sec, 14);
    let dict_off = [u32_le(sec, 16), u32_le(sec, 20)];
    let dict_len = [u32_le(sec, 24), u32_le(sec, 28)];
    let preagg_off = u32_le(sec, 32);
    let preagg_len = u32_le(sec, 36);

    if magic != SIFT_LOOKUP_RAW_MAGIC
        || version != SIFT_LOOKUP_RAW_VERSION
        || flags != 0
        || !(1..=2).contains(&n_raw)
    {
        return Err(RawCubeDecodeErr::InvalidHeader);
    }
    let len_u64 = sec.len() as u64;
    let poff = u64::from(preagg_off);
    let plen = u64::from(preagg_len);
    if (preagg_off as usize) < RAW_HDR_BYTES
        || !preagg_off.is_multiple_of(8)
        || poff > len_u64
        || plen > len_u64 - poff
        || poff + plen != len_u64
    {
        return Err(RawCubeDecodeErr::PreaggOutOfBounds);
    }
    let mut end = RAW_HDR_BYTES as u64;
    let mut dicts = [DecodedRawDict::default(); 2];
    for i in 0..usize::from(n_raw) {
        let doff = u64::from(dict_off[i]);
        let dlen = u64::from(dict_len[i]);
        if doff < end || !dict_off[i].is_multiple_of(4) || doff > poff || dlen > poff - doff {
            return Err(RawCubeDecodeErr::InvalidDict);
        }
        let slice = &sec[(doff as usize)..((doff + dlen) as usize)];
        let Some((n, off_rel, str_rel)) = lookup_dict_decode_validate(slice, false) else {
            return Err(RawCubeDecodeErr::InvalidDict);
        };
        dicts[i] = DecodedRawDict {
            n,
            off_pos: (doff as usize) + off_rel,
            bytes_pos: (doff as usize) + str_rel,
        };
        end = doff + dlen;
    }
    Ok(DecodedRawCube { n_raw, dicts })
}

/// Reorders dimension keys and null-mask bits inside `SiftPreaggGroupHdr` cells
/// (`order_copied_dims` in `raw_cube.c`).
pub fn order_copied_dims_cells(
    cells: &mut [u8],
    first: u32,
    last: u32,
    csize: usize,
    ndims: u8,
    dim_from: &[i8; SIFT_PREAGG_MAX_DIMS],
) {
    if csize < SIFT_PGRP_HDR_BYTES {
        return;
    }
    let nd = usize::from(ndims).min(SIFT_PREAGG_MAX_DIMS);
    for cell in cells
        .chunks_exact_mut(csize)
        .take(last as usize)
        .skip(first as usize)
    {
        let (old_mask, old_keys) = group_dims(cell);
        let mut new_mask = 0u16;
        for (d, &from) in dim_from.iter().enumerate().take(nd) {
            let from = (from as usize) & 15;
            le::put_i64_at(cell, SIFT_PGRP_KEYS_OFF + d * 8, old_keys[from]);
            new_mask |= ((old_mask >> from) & 1) << d;
        }
        le::put_u16_at(cell, SIFT_PGRP_MASK_OFF, new_mask);
    }
}

// ---------------------------------------------------------------------------
// `SEC_LOOKUP_DEPS` string-pool & slot finalization (`deps_write.c`)
// ---------------------------------------------------------------------------

/// Encodes an unsigned LEB128 varint into `out`.
#[inline]
pub fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Encodes a zigzag-encoded signed varint into `out`.
#[inline]
pub fn put_svarint(out: &mut Vec<u8>, v: i64) {
    let zz = ((v as u64) << 1) ^ ((v >> 63) as u64);
    put_uvarint(out, zz);
}

/// Encodes one pooled lookup-deps ref (`(fk_delta, codes[0..4])`) into `out`.
pub fn encode_pooled_deps_ref(out: &mut Vec<u8>, fk_delta: i64, codes: [u32; 4]) {
    put_svarint(out, fk_delta);
    for c in codes {
        put_uvarint(out, u64::from(c));
    }
}

/// Serializes the 4-byte-aligned part-level string pool and 16-byte `SiftLookupDepsPoolTrailer`
/// (`sift_deps_writer_finish` in `deps_write.c`).
pub fn serialize_deps_string_pool(strings: &[&[u8]], cur_section_off: u64) -> Vec<u8> {
    let pad4 = ((4 - (cur_section_off & 3)) & 3) as usize;
    let pool_off = cur_section_off + (pad4 as u64);
    let nstrings = strings.len() as u32;
    let total_str: usize = strings.iter().map(|s| s.len()).sum();
    let pool_len = 4u64 + (u64::from(nstrings) + 1) * 4 + (total_str as u64);
    let mut out = Vec::with_capacity(pad4 + (pool_len as usize) + 16);
    out.resize(pad4, 0);
    out.extend_from_slice(&nstrings.to_le_bytes());
    let mut str_off = 0u32;
    out.extend_from_slice(&str_off.to_le_bytes());
    for s in strings {
        str_off = str_off.wrapping_add(s.len() as u32);
        out.extend_from_slice(&str_off.to_le_bytes());
    }
    for s in strings {
        out.extend_from_slice(s);
    }
    out.extend_from_slice(&pool_off.to_le_bytes());
    out.extend_from_slice(&pool_len.to_le_bytes());
    out
}

/// Relocates granule slot offsets by `dir_end` and marks empty slots `SIFT_LDEP_SLOT_BYPASS`.
pub fn finalize_deps_slot_offsets(slots: &mut [DepsSlot], dir_end: u32) {
    for s in slots {
        if s.flags == 0 {
            s.flags = SIFT_LDEP_SLOT_BYPASS;
            continue;
        }
        if s.fk_codec == SIFT_LDEP_CODEC_FIXED64 && s.nfks > 0 {
            s.fk_off = s.fk_off.wrapping_add(dir_end);
        }
        if s.map_codec == SIFT_LDEP_CODEC_FIXED64 && s.nmaps > 0 {
            s.map_off = s.map_off.wrapping_add(dir_end);
        }
        if s.refs_len > 0 {
            s.refs_off = s.refs_off.wrapping_add(dir_end);
        }
    }
}
