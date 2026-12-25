#![forbid(unsafe_code)]

//! Format 1 global order blocks (`COGD` versions `1..=6`).
//!
//! Mirrors `src/col/f1/gorder/{gorder.h,gorder.c,seek.c,read.c,text.c}`:
//! - v1 (`SIFT_CGORD_VERSION = 1`): plain sorted `(key, addr)` chunks (1024 or fine 512 minor 30),
//!   ends-only minor 40 (`head`, `vtotal`), gap-packed addresses (`SIFT_CGORD_GAPS` minor 38).
//! - v2 (`SIFT_CGORD_VERSION_GROUP = 2`): grouped by `(group, key, addr)` with 24-byte
//!   `SiftCGOrdGrp` table, `SIFT_CGORD_GRP_PACKED` packed table, and `SIFT_CGORD_POS` chunks.
//! - v3 (`SIFT_CGORD_VERSION_TEXT = 3`): text rank order + front-coded 16-string blocks.
//! - v4 (`SIFT_CGORD_VERSION_COMPACT = 4`): compact quantized buckets (`SIFT_CGORD_COMPACT` minor 41).
//! - v5 (`SIFT_CGORD_VERSION_TEXTPERM = 5`): text rank permutation (bit-packed dict codes minor 42).
//! - ver 6 (`SIFT_CGORD_VERSION_GROUPQ = 6`): grouped + compact quantized chunks with anchors.
//! - Seekable 32-entry sub-blocks (`SIFT_CGORD_SEEK` minor 44) across any version.

use sift_abi::align::align8;
use sift_abi::varint::put_varint;
use sift_codec::kernels::bits_of;
use sift_codec::{CcChunk, CcKind, CcPolicy, encode_chunk};
use sift_host::{Host, SiftError};

use crate::enc::{SIFT_COL_DICT_MAX_ENTRY, get_bits_le, put_bits_le};
use crate::wire::{WireCursor, corrupt_data, sift_key_block, sift_key_make, sift_key_offset};

pub const SIFT_CGORD_MAGIC: u32 = 0x4447_4F43;
pub const SIFT_CGORD_VERSION: u32 = 1;
pub const SIFT_CGORD_VERSION_GROUP: u32 = 2;
pub const SIFT_CGORD_VERSION_TEXT: u32 = 3;
pub const SIFT_CGORD_VERSION_COMPACT: u32 = 4;
pub const SIFT_CGORD_VERSION_TEXTPERM: u32 = 5;
pub const SIFT_CGORD_VERSION_GROUPQ: u32 = 6;

pub const SIFT_CGORD_GAPS: u32 = 1;
pub const SIFT_CGORD_COMPACT: u32 = 2;
pub const SIFT_CGORD_TIES: u32 = 4;
pub const SIFT_CGORD_SEEK: u32 = 8;
pub const SIFT_CGORD_POS: u32 = 16;
pub const SIFT_CGORD_RUNS_SHIFT: u32 = 16;

pub const SIFT_CGORD_ROWS: u32 = 1024;
pub const SIFT_CGORD_ROWS_FINE: u32 = 512;
pub const SIFT_CGORD_SUB: usize = 32;
pub const SIFT_CGORD_SUBS: usize = (SIFT_CGORD_ROWS_FINE as usize) / SIFT_CGORD_SUB;
pub const SIFT_CGORD_STR_BLK: usize = 16;
pub const SIFT_CGORD_HDR: usize = 32;
pub const SIFT_CGORD_DIRENT: usize = 24;
pub const SIFT_CGORD_GRPENT: usize = 24;
pub const SIFT_CGORD_GRP_PACKED: u32 = 1u32 << 16;
pub const SIFT_CGORD_ENDS: u32 = 4096;

#[inline]
pub const fn cgord_anchors(pad: u32) -> u32 {
    (pad >> SIFT_CGORD_RUNS_SHIFT) & 0xFF
}

#[inline]
pub const fn cgord_offset_bits(pad: u32) -> u32 {
    let ob = (pad >> 8) & 0x0F;
    if ob == 0 { 9 } else { ob }
}

/// Encodes heap address (`blk << 16 | off`, off < 512) into compact `blk << ob | off`.
#[inline]
pub const fn addr_to_code(addr: u64, ob: u32) -> u64 {
    ((sift_key_block(addr) as u64) << ob) | (sift_key_offset(addr) as u64)
}

/// Inverse of [`addr_to_code`].
#[inline]
pub const fn code_to_addr(code: u64, ob: u32) -> u64 {
    let off = (code & ((1u64 << ob) - 1)) as u16;
    let blk = (code >> ob) as u32;
    sift_key_make(blk, off)
}

pub(crate) fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Parsed 32-byte `COGD` block header (`SiftCGOrdHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CogdHeader {
    pub version: u32,
    pub entries: u32,
    pub values: u32,
    pub chunks: u32,
    pub crows: u32,
    pub word6: u32,
    pub word7: u32,
}

impl CogdHeader {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&SIFT_CGORD_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.entries.to_le_bytes());
        out.extend_from_slice(&self.values.to_le_bytes());
        out.extend_from_slice(&self.chunks.to_le_bytes());
        out.extend_from_slice(&self.crows.to_le_bytes());
        out.extend_from_slice(&self.word6.to_le_bytes());
        out.extend_from_slice(&self.word7.to_le_bytes());
    }

    pub fn decode(data: &[u8]) -> Result<Self, SiftError> {
        if data.len() < SIFT_CGORD_HDR || !data.len().is_multiple_of(8) {
            return Err(corrupt_data("COGD block too short or unaligned"));
        }
        let mut c = WireCursor::new(data);
        let magic = c.read_u32()?;
        let version = c.read_u32()?;
        let entries = c.read_u32()?;
        let values = c.read_u32()?;
        let chunks = c.read_u32()?;
        let crows = c.read_u32()?;
        let word6 = c.read_u32()?;
        let word7 = c.read_u32()?;
        if magic != SIFT_CGORD_MAGIC {
            return Err(corrupt_data(format!(
                "invalid COGD magic 0x{magic:08x} (expected 0x{SIFT_CGORD_MAGIC:08x})"
            )));
        }
        if !(SIFT_CGORD_VERSION..=SIFT_CGORD_VERSION_GROUPQ).contains(&version) {
            return Err(corrupt_data(format!("unknown COGD version {version}")));
        }
        if values > entries
            || (crows != SIFT_CGORD_ROWS && crows != SIFT_CGORD_ROWS_FINE)
            || chunks != entries.div_ceil(crows)
        {
            return Err(corrupt_data(format!(
                "corrupt COGD header counts (entries={entries}, values={values}, chunks={chunks}, crows={crows})"
            )));
        }
        let dir_end = SIFT_CGORD_HDR + (chunks as usize) * SIFT_CGORD_DIRENT;
        if dir_end > data.len() {
            return Err(corrupt_data("COGD directory exceeds block length"));
        }
        Ok(Self {
            version,
            entries,
            values,
            chunks,
            crows,
            word6,
            word7,
        })
    }

    #[inline]
    pub const fn chunk_rows(&self, c: u32) -> u32 {
        if c + 1 < self.chunks {
            self.crows
        } else {
            self.entries - c * self.crows
        }
    }

    #[inline]
    pub const fn is_ends_only(&self) -> bool {
        self.version == SIFT_CGORD_VERSION && self.word7 != 0
    }

    #[inline]
    pub const fn is_grouped(&self) -> bool {
        self.version == SIFT_CGORD_VERSION_GROUP || self.version == SIFT_CGORD_VERSION_GROUPQ
    }

    #[inline]
    pub const fn group_col(&self) -> Option<u32> {
        if self.is_grouped() {
            let g = self.word7 & 0xFFFF;
            if g > 0 { Some(g - 1) } else { None }
        } else {
            None
        }
    }

    #[inline]
    pub const fn grp_packed(&self) -> bool {
        self.is_grouped() && (self.word7 & SIFT_CGORD_GRP_PACKED) != 0
    }
}

/// 24-byte directory entry per `COGD` chunk (`SiftCGOrdDir`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CogdDirEntry {
    pub first: i64,
    pub off: u32,
    pub klen: u32,
    pub alen: u32,
    pub pad: u32,
}

impl CogdDirEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.first.to_le_bytes());
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.klen.to_le_bytes());
        out.extend_from_slice(&self.alen.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>, block_len: usize) -> Result<Self, SiftError> {
        let first = c.read_i64()?;
        let off = c.read_u32()?;
        let klen = c.read_u32()?;
        let alen = c.read_u32()?;
        let pad = c.read_u32()?;
        let kpad = align8(klen as usize);
        let apad = align8(alen as usize);
        let end = (off as usize)
            .checked_add(kpad)
            .and_then(|v| v.checked_add(apad))
            .ok_or_else(|| corrupt_data("COGD dirent offset overflow"))?;
        if (off as usize) < SIFT_CGORD_HDR || off % 8 != 0 || end > block_len {
            return Err(corrupt_data(format!(
                "COGD dirent off={off} klen={klen} alen={alen} outside block len={block_len}"
            )));
        }
        Ok(Self {
            first,
            off,
            klen,
            alen,
            pad,
        })
    }
}

/// 24-byte group table entry for `COGD` ver 2 / ver 6 (`SiftCGOrdGrp`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CogdGroupEntry {
    pub group: i64,
    pub vstart: u32,
    pub vcount: u32,
    pub nstart: u32,
    pub ncount: u32,
}

impl CogdGroupEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.group.to_le_bytes());
        out.extend_from_slice(&self.vstart.to_le_bytes());
        out.extend_from_slice(&self.vcount.to_le_bytes());
        out.extend_from_slice(&self.nstart.to_le_bytes());
        out.extend_from_slice(&self.ncount.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            group: c.read_i64()?,
            vstart: c.read_u32()?,
            vcount: c.read_u32()?,
            nstart: c.read_u32()?,
            ncount: c.read_u32()?,
        })
    }
}

pub use crate::gorder_seek::*;

// ============================================================================
// High-level COGD Block Builder & Reader (ver 1..6)
// ============================================================================

/// Options for building a `COGD` global-order block.
#[derive(Clone, Debug)]
pub struct CogdBuildOpts {
    pub version: u32,
    pub chunk_rows: u32,
    pub seekable: bool,
    pub ends_head: u32,
    pub ends_vtotal: u32,
    pub group_col: Option<u32>,
    pub pack_groups: bool,
    pub collid: u32,
    pub quant_buckets: u32,
    pub policy: CcPolicy,
}

impl Default for CogdBuildOpts {
    fn default() -> Self {
        Self {
            version: SIFT_CGORD_VERSION,
            chunk_rows: SIFT_CGORD_ROWS_FINE,
            seekable: true,
            ends_head: 0,
            ends_vtotal: 0,
            group_col: None,
            pack_groups: false,
            collid: 0,
            quant_buckets: 0,
            policy: CcPolicy::default(),
        }
    }
}

/// Optional version-specific trailer carried at the end of a `COGD` block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CogdTrailer {
    None,
    /// ver 2 / ver 6 group directory.
    Groups(Vec<CogdGroupEntry>),
    /// v3 front-coded text strings in rank order.
    TextStrings(Vec<Vec<u8>>),
    /// v5 dictionary code permutation in rank order (`bits`, `codes`).
    TextPerm {
        bits: u32,
        codes: Vec<u32>,
    },
}

/// Full parsed `COGD` block (`ver 1..=6`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CogdBlock {
    pub header: CogdHeader,
    pub dir: Vec<CogdDirEntry>,
    pub raw: Vec<u8>,
    pub trailer: CogdTrailer,
}

/// Builds a `COGD` block (`ver 1..=6`) from sorted `(keys, addrs)` entries (`nvals` value entries
/// followed by `keys.len() - nvals` NULL entries with key `0`).
pub fn build_cogd_block<H: Host>(
    host: &H,
    keys: &[i64],
    addrs: &[u64],
    nvals: u32,
    opts: &CogdBuildOpts,
    trailer: &CogdTrailer,
) -> Result<Vec<u8>, SiftError> {
    if keys.len() != addrs.len() || (nvals as usize) > keys.len() {
        return Err(SiftError::InvalidParam {
            msg: "COGD keys/addrs length or nvals mismatch".to_owned(),
        });
    }
    let crows = opts.chunk_rows;
    if crows != SIFT_CGORD_ROWS && crows != SIFT_CGORD_ROWS_FINE {
        return Err(SiftError::InvalidParam {
            msg: format!("COGD chunk_rows must be 512 or 1024, got {crows}"),
        });
    }
    let entries = keys.len() as u32;
    let chunks = entries.div_ceil(crows);
    let dir_bytes = (chunks as usize) * SIFT_CGORD_DIRENT;
    let body_start = SIFT_CGORD_HDR + dir_bytes;

    let mut dir_entries = Vec::with_capacity(chunks as usize);
    let mut body = Vec::new();
    for c in 0..chunks {
        let lo = (c * crows) as usize;
        let hi = (lo + crows as usize).min(keys.len());
        let ck = &keys[lo..hi];
        let ca = &addrs[lo..hi];
        let off = (body_start + body.len()) as u32;
        let is_null_only = lo >= nvals as usize;

        let (kb, ab, pad) =
            if opts.seekable && !is_null_only && ck.len() <= SIFT_CGORD_ROWS_FINE as usize {
                encode_seekable_chunk(ck, ca)?
            } else if matches!(
                opts.version,
                SIFT_CGORD_VERSION_COMPACT | SIFT_CGORD_VERSION_GROUPQ
            ) && !is_null_only
            {
                encode_compact_chunk(host, ck, ca, opts.policy)?
            } else {
                let kb = if is_null_only {
                    Vec::new()
                } else {
                    let mut v = Vec::new();
                    let _ = encode_chunk(&mut v, CcKind::Int, ck, None, &opts.policy, host)?;
                    v
                };
                let max_off = ca.iter().copied().map(sift_key_offset).max().unwrap_or(0);
                let ob = bits_of(u64::from(max_off)).clamp(1, 15);
                let acodes: Vec<i64> = ca.iter().map(|&a| addr_to_code(a, ob) as i64).collect();
                let mut ab = Vec::new();
                let _ = encode_chunk(&mut ab, CcKind::Int, &acodes, None, &opts.policy, host)?;
                (kb, ab, ob << 8)
            };

        let klen = kb.len() as u32;
        let alen = ab.len() as u32;
        body.extend_from_slice(&kb);
        body.resize(align8(body.len()), 0);
        body.extend_from_slice(&ab);
        body.resize(align8(body.len()), 0);
        dir_entries.push(CogdDirEntry {
            first: if is_null_only { 0 } else { ck[0] },
            off,
            klen,
            alen,
            pad,
        });
    }

    let mut trailer_bytes = Vec::new();
    let (word6, word7) = match (opts.version, trailer) {
        (SIFT_CGORD_VERSION, _) => (opts.ends_head, opts.ends_vtotal),
        (SIFT_CGORD_VERSION_COMPACT, _) => (opts.quant_buckets, 0),
        (SIFT_CGORD_VERSION_GROUP | SIFT_CGORD_VERSION_GROUPQ, CogdTrailer::Groups(grps)) => {
            let gcol_w = opts.group_col.map_or(0, |c| c + 1);
            if opts.pack_groups && !grps.is_empty() && grps.iter().all(|g| g.ncount == 0) {
                let flags = encode_packed_groups(grps, &mut trailer_bytes);
                (grps.len() as u32, gcol_w | flags)
            } else {
                for g in grps {
                    g.encode(&mut trailer_bytes);
                }
                (grps.len() as u32, gcol_w)
            }
        }
        (SIFT_CGORD_VERSION_TEXT, CogdTrailer::TextStrings(strings)) => {
            encode_front_coded_strings(strings, &mut trailer_bytes)?;
            (opts.collid, trailer_bytes.len() as u32)
        }
        (SIFT_CGORD_VERSION_TEXTPERM, CogdTrailer::TextPerm { bits, codes }) => {
            encode_text_perm(*bits, codes, &mut trailer_bytes);
            (opts.collid, trailer_bytes.len() as u32)
        }
        _ => (0, 0),
    };
    trailer_bytes.resize(align8(trailer_bytes.len()), 0);

    let header = CogdHeader {
        version: opts.version,
        entries,
        values: nvals,
        chunks,
        crows,
        word6,
        word7,
    };
    let mut out = Vec::with_capacity(body_start + body.len() + trailer_bytes.len());
    header.encode(&mut out);
    for d in &dir_entries {
        d.encode(&mut out);
    }
    out.extend_from_slice(&body);
    out.extend_from_slice(&trailer_bytes);
    out.resize(align8(out.len()), 0);
    Ok(out)
}

fn encode_compact_chunk<H: Host>(
    host: &H,
    keys: &[i64],
    addrs: &[u64],
    policy: CcPolicy,
) -> Result<(Vec<u8>, Vec<u8>, u32), SiftError> {
    let min_k = keys[0];
    let max_k = *keys.last().unwrap_or(&min_k);
    let span = (max_k as u64).wrapping_sub(min_k as u64);
    let sh = bits_of(span).saturating_sub(8);
    let mut buckets = Vec::with_capacity(keys.len());
    for &k in keys {
        buckets.push((((k as u64).wrapping_sub(min_k as u64)) >> sh) as i64);
    }
    let mut kb = Vec::with_capacity(8);
    kb.push(sh as u8);
    kb.extend_from_slice(&[0u8; 7]);
    let _ = encode_chunk(&mut kb, CcKind::Int, &buckets, None, &policy, host)?;

    let max_off = addrs.iter().map(|&a| sift_key_offset(a)).max().unwrap_or(0);
    let ob = bits_of(u64::from(max_off)).clamp(1, 15);
    let acodes: Vec<i64> = addrs.iter().map(|&a| addr_to_code(a, ob) as i64).collect();
    let mut ab = Vec::new();
    encode_chunk(&mut ab, CcKind::Int, &acodes, None, &policy, host)?;
    Ok((kb, ab, SIFT_CGORD_COMPACT | (ob << 8)))
}

fn encode_packed_groups(grps: &[CogdGroupEntry], out: &mut Vec<u8>) -> u32 {
    let first = grps[0].group;
    let max_g = grps
        .iter()
        .map(|g| (g.group as u64).wrapping_sub(first as u64))
        .max()
        .unwrap_or(0);
    let max_s = grps
        .iter()
        .map(|g| u64::from(g.vstart + g.vcount))
        .max()
        .unwrap_or(0);
    let gbits = bits_of(max_g).clamp(1, 32);
    let sbits = bits_of(max_s).clamp(1, 32);
    out.extend_from_slice(&first.to_le_bytes());
    let stride = (gbits + sbits) as usize;
    let total_bits = (grps.len() + 1) * stride;
    let p0 = out.len();
    out.resize(p0 + total_bits.div_ceil(8), 0);
    for (i, g) in grps.iter().enumerate() {
        let gd = (g.group as u64).wrapping_sub(first as u64);
        put_bits_le(&mut out[p0..], i * stride, gd, gbits as usize);
        put_bits_le(
            &mut out[p0..],
            i * stride + gbits as usize,
            u64::from(g.vstart),
            sbits as usize,
        );
    }
    let last_end = grps.last().map_or(0, |g| g.vstart + g.vcount);
    put_bits_le(
        &mut out[p0..],
        grps.len() * stride + gbits as usize,
        u64::from(last_end),
        sbits as usize,
    );
    SIFT_CGORD_GRP_PACKED | (gbits << 17) | (sbits << 23)
}

fn decode_packed_groups(data: &[u8], hdr: &CogdHeader) -> Result<Vec<CogdGroupEntry>, SiftError> {
    let ng = hdr.word6 as usize;
    if ng == 0 {
        return Ok(Vec::new());
    }
    let gbits = ((hdr.word7 >> 17) & 0x3F) as usize;
    let sbits = ((hdr.word7 >> 23) & 0x3F) as usize;
    if gbits == 0 || gbits > 32 || sbits == 0 || sbits > 32 || data.len() < 8 {
        return Err(corrupt_data("COGD packed group bits invalid"));
    }
    let first = i64::from_le_bytes(data[0..8].try_into().unwrap_or([0u8; 8]));
    let stride = gbits + sbits;
    let need = 8 + ((ng + 1) * stride).div_ceil(8);
    if data.len() < need {
        return Err(corrupt_data("COGD packed group table truncated"));
    }
    let body = &data[8..];
    let mut out = Vec::with_capacity(ng);
    for i in 0..ng {
        let gd = get_bits_le(body, i * stride, gbits);
        let vstart = get_bits_le(body, i * stride + gbits, sbits) as u32;
        let next_start = get_bits_le(body, (i + 1) * stride + gbits, sbits) as u32;
        if next_start < vstart {
            return Err(corrupt_data("COGD packed group starts not monotonic"));
        }
        out.push(CogdGroupEntry {
            group: first.wrapping_add(gd as i64),
            vstart,
            vcount: next_start - vstart,
            nstart: hdr.values,
            ncount: 0,
        });
    }
    Ok(out)
}

fn encode_front_coded_strings(strings: &[Vec<u8>], out: &mut Vec<u8>) -> Result<(), SiftError> {
    let nstr = strings.len();
    let nblk = nstr.div_ceil(SIFT_CGORD_STR_BLK);
    let sec0 = out.len();
    out.extend_from_slice(&(nstr as u32).to_le_bytes());
    out.extend_from_slice(&(SIFT_CGORD_STR_BLK as u32).to_le_bytes());
    out.extend_from_slice(&(nblk as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let tab_pos = out.len();
    out.resize(tab_pos + (nblk + 1) * 4, 0);
    let mut offs = vec![0u32; nblk + 1];

    for (b, off_slot) in offs.iter_mut().enumerate().take(nblk) {
        *off_slot = (out.len() - sec0) as u32;
        let lo = b * SIFT_CGORD_STR_BLK;
        let hi = (lo + SIFT_CGORD_STR_BLK).min(nstr);
        let mut prev: &[u8] = &[];
        for s in &strings[lo..hi] {
            if s.len() > SIFT_COL_DICT_MAX_ENTRY {
                return Err(SiftError::InvalidParam {
                    msg: "COGD text string exceeds 255 bytes".to_owned(),
                });
            }
            let shared = prev
                .iter()
                .zip(s.iter())
                .take_while(|(a, b)| a == b)
                .count();
            put_varint(out, shared as u64);
            put_varint(out, (s.len() - shared) as u64);
            out.extend_from_slice(&s[shared..]);
            prev = s;
        }
    }
    offs[nblk] = (out.len() - sec0) as u32;
    for (i, &o) in offs.iter().enumerate() {
        out[tab_pos + i * 4..tab_pos + i * 4 + 4].copy_from_slice(&o.to_le_bytes());
    }
    Ok(())
}

fn decode_front_coded_strings(data: &[u8]) -> Result<Vec<Vec<u8>>, SiftError> {
    if data.len() < 16 {
        return Err(corrupt_data("COGD v3 text section truncated"));
    }
    let mut c = WireCursor::new(data);
    let nstr = c.read_u32()? as usize;
    let blk_sz = c.read_u32()? as usize;
    let nblk = c.read_u32()? as usize;
    let _pad = c.read_u32()?;
    if blk_sz != SIFT_CGORD_STR_BLK || nblk != nstr.div_ceil(SIFT_CGORD_STR_BLK) {
        return Err(corrupt_data("COGD v3 text section header mismatch"));
    }
    let mut offs = Vec::with_capacity(nblk + 1);
    for _ in 0..=nblk {
        offs.push(c.read_u32()? as usize);
    }
    let mut out = Vec::with_capacity(nstr);
    for b in 0..nblk {
        if offs[b + 1] < offs[b] || offs[b + 1] > data.len() {
            return Err(corrupt_data("COGD v3 text block offset invalid"));
        }
        let mut bc = WireCursor::new(&data[offs[b]..offs[b + 1]]);
        let cnt = SIFT_CGORD_STR_BLK.min(nstr - b * SIFT_CGORD_STR_BLK);
        let mut prev = Vec::new();
        for _ in 0..cnt {
            let shared = bc.read_varint_u64()? as usize;
            let own = bc.read_varint_u64()? as usize;
            if shared > prev.len() || shared + own > SIFT_COL_DICT_MAX_ENTRY {
                return Err(corrupt_data("COGD v3 front-coded string prefix invalid"));
            }
            let suffix = bc.read_bytes(own)?;
            let mut cur = Vec::with_capacity(shared + own);
            cur.extend_from_slice(&prev[..shared]);
            cur.extend_from_slice(suffix);
            prev = cur.clone();
            out.push(cur);
        }
    }
    Ok(out)
}

fn encode_text_perm(bits: u32, codes: &[u32], out: &mut Vec<u8>) {
    out.extend_from_slice(&(codes.len() as u32).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let p0 = out.len();
    let nbytes = align8((codes.len() * bits as usize).div_ceil(8));
    out.resize(p0 + nbytes, 0);
    for (i, &code) in codes.iter().enumerate() {
        put_bits_le(
            &mut out[p0..],
            i * bits as usize,
            u64::from(code),
            bits as usize,
        );
    }
}

fn decode_text_perm(data: &[u8]) -> Result<(u32, Vec<u32>), SiftError> {
    if data.len() < 16 {
        return Err(corrupt_data("COGD v5 textperm header truncated"));
    }
    let mut c = WireCursor::new(data);
    let nstr = c.read_u32()? as usize;
    let bits = c.read_u32()?;
    let _z1 = c.read_u32()?;
    let _z2 = c.read_u32()?;
    if bits == 0 || bits > 32 {
        return Err(corrupt_data(format!(
            "COGD v5 textperm invalid bits={bits}"
        )));
    }
    let need = (nstr * bits as usize).div_ceil(8);
    let body = c.read_bytes(need)?;
    let mut codes = Vec::with_capacity(nstr);
    for i in 0..nstr {
        codes.push(get_bits_le(body, i * bits as usize, bits as usize) as u32);
    }
    Ok((bits, codes))
}

impl CogdBlock {
    /// Parses and validates a complete `COGD` ver 1–6 block.
    pub fn parse(data: &[u8]) -> Result<Self, SiftError> {
        let header = CogdHeader::decode(data)?;
        let mut dc = WireCursor::new(&data[SIFT_CGORD_HDR..]);
        let mut dir = Vec::with_capacity(header.chunks as usize);
        let mut gat = SIFT_CGORD_HDR + (header.chunks as usize) * SIFT_CGORD_DIRENT;
        for _ in 0..header.chunks {
            let ent = CogdDirEntry::decode(&mut dc, data.len())?;
            let end = ent.off as usize + align8(ent.klen as usize) + align8(ent.alen as usize);
            gat = gat.max(end);
            dir.push(ent);
        }
        let trailer_slice = data.get(gat..).unwrap_or(&[]);
        let trailer = match header.version {
            SIFT_CGORD_VERSION_GROUP | SIFT_CGORD_VERSION_GROUPQ => {
                if header.grp_packed() {
                    CogdTrailer::Groups(decode_packed_groups(trailer_slice, &header)?)
                } else {
                    let ng = header.word6 as usize;
                    if trailer_slice.len() < ng * SIFT_CGORD_GRPENT {
                        return Err(corrupt_data("COGD group table truncated"));
                    }
                    let mut gc = WireCursor::new(trailer_slice);
                    let mut grps = Vec::with_capacity(ng);
                    for _ in 0..ng {
                        grps.push(CogdGroupEntry::decode(&mut gc)?);
                    }
                    CogdTrailer::Groups(grps)
                }
            }
            SIFT_CGORD_VERSION_TEXT => {
                let slen = header.word7 as usize;
                let sslice = trailer_slice
                    .get(..slen)
                    .ok_or_else(|| corrupt_data("COGD v3 text section out of bounds"))?;
                CogdTrailer::TextStrings(decode_front_coded_strings(sslice)?)
            }
            SIFT_CGORD_VERSION_TEXTPERM => {
                let slen = header.word7 as usize;
                let sslice = trailer_slice
                    .get(..slen)
                    .ok_or_else(|| corrupt_data("COGD v5 textperm section out of bounds"))?;
                let (bits, codes) = decode_text_perm(sslice)?;
                CogdTrailer::TextPerm { bits, codes }
            }
            _ => CogdTrailer::None,
        };
        Ok(Self {
            header,
            dir,
            raw: data.to_vec(),
            trailer,
        })
    }

    /// Decodes chunk `chunk_idx` into `(keys, addrs)` (for compact chunks, `keys` are bucket lower bounds).
    pub fn decode_chunk<H: Host>(
        &self,
        host: &H,
        chunk_idx: u32,
    ) -> Result<(Vec<i64>, Vec<u64>), SiftError> {
        let d = self
            .dir
            .get(chunk_idx as usize)
            .ok_or_else(|| corrupt_data("COGD chunk index out of range"))?;
        let m = self.header.chunk_rows(chunk_idx) as usize;
        let k_start = d.off as usize;
        let kb = &self.raw[k_start..k_start + d.klen as usize];
        let a_start = k_start + align8(d.klen as usize);
        let ab = &self.raw[a_start..a_start + d.alen as usize];

        if (d.pad & SIFT_CGORD_SEEK) != 0 {
            return decode_seekable_chunk(kb, ab, d.pad, m, d.first);
        }
        if (d.pad & SIFT_CGORD_COMPACT) != 0 {
            if kb.len() < 8 {
                return Err(corrupt_data("COGD compact chunk header truncated"));
            }
            let sh = u32::from(kb[0]);
            let cc = CcChunk::open_rows(&kb[8..], false, m as u32, host)?;
            let mut buckets = vec![0i64; m];
            cc.decode(&mut buckets)?;
            let keys: Vec<i64> = buckets
                .into_iter()
                .map(|b| (d.first as u64).wrapping_add((b as u64) << sh) as i64)
                .collect();
            let acc = CcChunk::open_rows(ab, false, m as u32, host)?;
            let mut acodes = vec![0i64; m];
            acc.decode(&mut acodes)?;
            let ob = cgord_offset_bits(d.pad);
            let addrs = acodes
                .into_iter()
                .map(|c| code_to_addr(c as u64, ob))
                .collect();
            return Ok((keys, addrs));
        }

        let keys = if d.klen == 0 {
            vec![0i64; m]
        } else {
            let cc = CcChunk::open_rows(kb, false, m as u32, host)?;
            let mut kv = vec![0i64; m];
            cc.decode(&mut kv)?;
            kv
        };
        let acc = CcChunk::open_rows(ab, false, m as u32, host)?;
        let mut acodes = vec![0i64; m];
        acc.decode(&mut acodes)?;
        let ob = cgord_offset_bits(d.pad);
        let addrs = acodes
            .into_iter()
            .map(|c| code_to_addr(c as u64, ob))
            .collect();
        Ok((keys, addrs))
    }
}
