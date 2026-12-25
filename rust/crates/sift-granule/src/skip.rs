//! `SKP2` Skip Index wire types, hashes, `MinMaxZone`, verifier, and O(1)
//! granule pruner mirroring `src/col/skip/{skip.h,int.h,probe.c}`.

use sift_codec::{fib64, fmix64};
use sift_host::SiftError;
use sift_sketches::{
    SBBF_BLOCK_BYTES, SbbfView,
    sbbf::{hash_bytes as sbbf_hash_bytes, hash_i64 as sbbf_hash_i64},
};

use crate::filter::{ColOp, ColPred, ColStore, DictPredCache, PredVal};
pub use crate::skip_zone::{AuxBudget, MinMaxZone};
use crate::{corrupt, read_i64_le, read_u16_le, read_u32_le, read_u64_le, rup8};

pub const SKIP_MAGIC: u32 = 0x534B_5032; // "SKP2"
pub const SKIP_VERSION: u16 = 1;
pub const SKIP_NKINDS: usize = 5;

pub const SKIP_DECL_BLOOM: u8 = 1;
pub const SKIP_DECL_TRIGRAM: u8 = 2;
pub const SKIP_DESC_EXPLICIT: u8 = 1;

pub const SKIP_EXACT_MAX: usize = 16;
pub const SKIP_DICT_MAX: usize = 512;
pub const SKIP_SPAN: u64 = 64;
pub const SKIP_FILTER_MIN_ROWS: usize = 2048;
pub const SKIP_SATURATED_PCT: u64 = 85;
pub const SKIP_TRIGRAM_MAX_BLOCKS: u32 = 512;
pub const SKIP_TRIGRAM_SATURATE: usize = 16_384;
pub const SKIP_BLOOM_MAX_PROBES: usize = 256;

pub const SKIP_GRAN_PRESENT: u8 = 0;
pub const SKIP_GRAN_EMPTY: u8 = 1;
pub const SKIP_GRAN_NONE: u8 = 2;

pub const SKIP_EXACT_HASHES: u16 = 1;

const MAX_TRIGRAMS: usize = 32;

/// Skip index summary kind (`SiftSkipKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum SkipKind {
    DictBitset = 1,
    IntBitset64 = 2,
    ExactSet = 3,
    BloomSb = 4,
    TrigramSb = 5,
}

impl SkipKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::DictBitset),
            2 => Some(Self::IntBitset64),
            3 => Some(Self::ExactSet),
            4 => Some(Self::BloomSb),
            5 => Some(Self::TrigramSb),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_bloom(self) -> bool {
        matches!(self, Self::BloomSb | Self::TrigramSb)
    }
}

/// Granule pruning verdict (`SiftSkipVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SkipVerdict {
    Prune,
    MayMatch,
    AllMatch,
}

/// Exact 32-byte `SKP2` section header (`SiftSkipIndexHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SkipIndexHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentries: u32,
    pub ngranules: u32,
    pub reserved: [u32; 4],
}

impl SkipIndexHeader {
    pub const SIZE: usize = 32;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..4].copy_from_slice(&self.magic.to_le_bytes());
        b[4..6].copy_from_slice(&self.version.to_le_bytes());
        b[6..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8..12].copy_from_slice(&self.nentries.to_le_bytes());
        b[12..16].copy_from_slice(&self.ngranules.to_le_bytes());
        for (i, &r) in self.reserved.iter().enumerate() {
            let off = 16 + i * 4;
            b[off..off + 4].copy_from_slice(&r.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::SIZE {
            return Err(corrupt("skip index shorter than header"));
        }
        use sift_abi::bytes::{u16_at, u32_at};
        Ok(Self {
            magic: u32_at(buf, 0),
            version: u16_at(buf, 4),
            flags: u16_at(buf, 6),
            nentries: u32_at(buf, 8),
            ngranules: u32_at(buf, 12),
            reserved: [
                u32_at(buf, 16),
                u32_at(buf, 20),
                u32_at(buf, 24),
                u32_at(buf, 28),
            ],
        })
    }
}

/// Exact 16-byte per-(column, kind) descriptor (`SiftSkipColDesc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SkipColDesc {
    pub col: u16,
    pub kind: u8,
    pub flags: u8,
    pub param: u16,
    pub pad: u16,
    pub meta_off: u32,
    pub data_off: u32,
}

impl SkipColDesc {
    pub const SIZE: usize = 16;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..2].copy_from_slice(&self.col.to_le_bytes());
        b[2] = self.kind;
        b[3] = self.flags;
        b[4..6].copy_from_slice(&self.param.to_le_bytes());
        b[6..8].copy_from_slice(&self.pad.to_le_bytes());
        b[8..12].copy_from_slice(&self.meta_off.to_le_bytes());
        b[12..16].copy_from_slice(&self.data_off.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::SIZE {
            return Err(corrupt("truncated SiftSkipColDesc"));
        }
        Ok(Self {
            col: read_u16_le(buf, 0)?,
            kind: buf[2],
            flags: buf[3],
            param: read_u16_le(buf, 4)?,
            pad: read_u16_le(buf, 6)?,
            meta_off: read_u32_le(buf, 8)?,
            data_off: read_u32_le(buf, 12)?,
        })
    }
}

/// Exact 16-byte `INT_BITSET64` payload (`SiftSkipIntBitset64`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SkipIntBitset64 {
    pub base: i64,
    pub bits: u64,
}

impl SkipIntBitset64 {
    pub const SIZE: usize = 16;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..8].copy_from_slice(&self.base.to_le_bytes());
        b[8..16].copy_from_slice(&self.bits.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::SIZE {
            return Err(corrupt("truncated SkipIntBitset64"));
        }
        Ok(Self {
            base: read_i64_le(buf, 0)?,
            bits: read_u64_le(buf, 8)?,
        })
    }
}

/* ===================== Exact Hash Parity (`src/col/skip/int.h`) ===================== */

/// Bit-0-set 64-bit integer skip hash (`sift_skip_hash_i64`).
#[inline]
pub const fn skip_hash_i64(v: i64) -> u64 {
    sbbf_hash_i64(v) | 1
}

/// Bit-0-set 64-bit byte-slice skip hash (`sift_skip_hash_bytes`).
#[inline]
pub fn skip_hash_bytes(bytes: &[u8]) -> u64 {
    sbbf_hash_bytes(bytes) | 1
}

#[inline]
const fn skip_fold(b: u8) -> u8 {
    if b >= b'A' && b <= b'Z' { b | 0x20 } else { b }
}

/// Packs 3 bytes with ASCII case folding (`sift_skip_trigram`).
#[inline]
pub const fn skip_trigram(p: [u8; 3]) -> u32 {
    ((skip_fold(p[0]) as u32) << 16) | ((skip_fold(p[1]) as u32) << 8) | (skip_fold(p[2]) as u32)
}

/// Bit-0-set 64-bit trigram hash (`sift_skip_hash_trigram`).
#[inline]
pub const fn skip_hash_trigram(t: u32) -> u64 {
    fmix64((t as u64).wrapping_add(fib64(1))) | 1
}

/// Whether two descriptors of the same `(col, kind)` can be joined (`sift_skip_param_joins`).
#[inline]
pub const fn skip_param_joins(kind: u8, a: u16, b: u16) -> bool {
    a == b || kind == SkipKind::BloomSb as u8 || kind == SkipKind::TrigramSb as u8
}

/// Parses `:bloom` / `:trigram` suffix from a DDL item (`sift_skip_decl_take`).
pub fn skip_decl_take(spec: &str) -> (u8, &str) {
    let trimmed = spec.trim_start();
    let mut flag = 0u8;
    let rest = if let Some(after_colon) = trimmed.strip_prefix(':') {
        let s = after_colon.trim_start();
        if let Some(tail) = s.strip_prefix("bloom")
            && (tail.is_empty() || tail.starts_with(',') || tail.starts_with(char::is_whitespace))
        {
            flag = SKIP_DECL_BLOOM;
            tail
        } else if let Some(tail) = s.strip_prefix("trigram")
            && (tail.is_empty() || tail.starts_with(',') || tail.starts_with(char::is_whitespace))
        {
            flag = SKIP_DECL_TRIGRAM;
            tail
        } else {
            s
        }
    } else {
        trimmed
    };
    let next = rest.find(',').map_or("", |i| &rest[i..]);
    (flag, next)
}

/* ===================== SKP2 Verifier & O(1) Pruner (`probe.c`) ===================== */

/// Validated zero-copy `SKP2` skip-index reader (`SiftSkipReader`).
#[derive(Clone, Debug)]
pub struct SkipIndexReader<'a> {
    bytes: &'a [u8],
    hdr: SkipIndexHeader,
    pub(crate) descs: Vec<SkipColDesc>,
}

impl<'a> SkipIndexReader<'a> {
    /// Opens and validates the `SKP2` header and column descriptor table (`sift_skip_open`).
    pub fn open(bytes: &'a [u8], ncols: usize, ngranules: u32) -> Result<Self, SiftError> {
        let hdr = SkipIndexHeader::from_bytes(bytes)?;
        let hdr_end = SkipIndexHeader::SIZE
            .checked_add((hdr.nentries as usize).saturating_mul(SkipColDesc::SIZE))
            .ok_or_else(|| corrupt("skip index descriptor table overflow"))?;
        if hdr.magic != SKIP_MAGIC
            || hdr.version != SKIP_VERSION
            || hdr.ngranules != ngranules
            || bytes.len() < hdr_end
        {
            return Err(corrupt("skip index header does not match part granules"));
        }
        let mut descs = Vec::with_capacity(hdr.nentries as usize);
        let meta_min = rup8((ngranules as usize + 1) * 4 + (ngranules as usize));
        for i in 0..(hdr.nentries as usize) {
            let off = SkipIndexHeader::SIZE + i * SkipColDesc::SIZE;
            let d = SkipColDesc::from_bytes(&bytes[off..off + SkipColDesc::SIZE])?;
            if usize::from(d.col) >= ncols
                || SkipKind::from_u8(d.kind).is_none()
                || (d.meta_off as usize) < hdr_end
                || (d.meta_off as usize)
                    .checked_add(meta_min)
                    .is_none_or(|end| end > d.data_off as usize)
                || (d.data_off as usize) > bytes.len()
            {
                return Err(corrupt("skip index descriptor out of bounds"));
            }
            descs.push(d);
        }
        Ok(Self { bytes, hdr, descs })
    }

    #[inline]
    pub const fn header(&self) -> SkipIndexHeader {
        self.hdr
    }

    #[inline]
    pub fn descriptors(&self) -> &[SkipColDesc] {
        &self.descs
    }

    pub fn find_entry(&self, col: usize, kind: SkipKind) -> Option<usize> {
        self.descs
            .iter()
            .position(|d| usize::from(d.col) == col && d.kind == kind as u8)
    }

    pub(crate) fn granule_flag(&self, e: usize, g: usize) -> Result<u8, SiftError> {
        let ng = self.hdr.ngranules as usize;
        if g >= ng {
            return Err(corrupt("granule index out of range in skip index"));
        }
        let d = self.descs[e];
        let flag_off = (d.meta_off as usize) + (ng + 1) * 4 + g;
        self.bytes
            .get(flag_off)
            .copied()
            .ok_or_else(|| corrupt("skip granule flag out of bounds"))
    }

    pub(crate) fn granule_payload(&self, e: usize, g: usize) -> Result<&'a [u8], SiftError> {
        let ng = self.hdr.ngranules as usize;
        if g >= ng {
            return Err(corrupt("granule index out of range in skip index"));
        }
        let d = self.descs[e];
        let o_off = (d.meta_off as usize) + g * 4;
        let from = read_u32_le(self.bytes, o_off)? as usize;
        let to = read_u32_le(self.bytes, o_off + 4)? as usize;
        let start = (d.data_off as usize)
            .checked_add(from)
            .ok_or_else(|| corrupt("skip payload offset overflow"))?;
        let end = (d.data_off as usize)
            .checked_add(to)
            .ok_or_else(|| corrupt("skip payload end overflow"))?;
        if to < from || end > self.bytes.len() {
            return Err(corrupt("skip payload lies outside section"));
        }
        Ok(&self.bytes[start..end])
    }

    /// O(1) granule probe returning `(SkipVerdict, Option<SkipKind>)` (`sift_skip_probe_kind`).
    pub fn probe_kind(
        &self,
        q: &SkipQuery<'_>,
        g: usize,
        no_nulls: bool,
    ) -> Result<(SkipVerdict, Option<SkipKind>), SiftError> {
        let mut out = SkipVerdict::MayMatch;
        for k in 1..=SKIP_NKINDS {
            let Some(ei) = q.ent[k] else {
                continue;
            };
            let d = self.descs[ei];
            let kind = SkipKind::from_u8(d.kind).ok_or_else(|| corrupt("invalid skip kind"))?;
            let fl = self.granule_flag(ei, g)?;
            if fl == SKIP_GRAN_EMPTY {
                return Ok((SkipVerdict::Prune, Some(kind)));
            }
            if fl != SKIP_GRAN_PRESENT {
                continue;
            }
            let pay = self.granule_payload(ei, g)?;
            let v = judge(q, d, pay, no_nulls);
            if v == SkipVerdict::Prune {
                return Ok((SkipVerdict::Prune, Some(kind)));
            }
            if v == SkipVerdict::AllMatch {
                out = SkipVerdict::AllMatch;
            }
        }
        Ok((out, None))
    }

    /// O(1) granule probe returning [`SkipVerdict`] (`sift_skip_probe`).
    pub fn probe(
        &self,
        q: &SkipQuery<'_>,
        g: usize,
        no_nulls: bool,
    ) -> Result<SkipVerdict, SiftError> {
        Ok(self.probe_kind(q, g, no_nulls)?.0)
    }
}

/// Validates every header, descriptor, per-granule offset/flag, and payload bound
/// (`sift_skip_check`).
pub fn verify_skip_index(bytes: &[u8], ncols: usize, ngranules: u32) -> Result<(), SiftError> {
    let r = SkipIndexReader::open(bytes, ncols, ngranules)?;
    let ng = ngranules as usize;
    for (ei, d) in r.descs.iter().enumerate() {
        let off0 = read_u32_le(bytes, d.meta_off as usize)?;
        if off0 != 0 {
            return Err(corrupt(format!(
                "skip entry {ei} has non-zero initial offset {off0}"
            )));
        }
        let mut prev = 0u32;
        for g in 0..ng {
            let from = read_u32_le(bytes, (d.meta_off as usize) + g * 4)?;
            let to = read_u32_le(bytes, (d.meta_off as usize) + (g + 1) * 4)?;
            let fl = r.granule_flag(ei, g)?;
            if fl != SKIP_GRAN_PRESENT && fl != SKIP_GRAN_EMPTY && fl != SKIP_GRAN_NONE {
                return Err(corrupt(format!(
                    "skip entry {ei} has invalid flag {fl} at granule {g}"
                )));
            }
            if to < from || from != prev {
                return Err(corrupt(format!(
                    "skip entry {ei} has descending offsets at granule {g}"
                )));
            }
            if fl == SKIP_GRAN_PRESENT && to == from {
                return Err(corrupt(format!(
                    "skip entry {ei} has empty payload for present granule {g}"
                )));
            }
            if fl != SKIP_GRAN_PRESENT && to != from {
                return Err(corrupt(format!(
                    "skip entry {ei} has payload bytes for absent granule {g}"
                )));
            }
            prev = to;
        }
        if (d.data_off as usize) + (prev as usize) > bytes.len() {
            return Err(corrupt(format!(
                "skip entry {ei} payload extends past section end"
            )));
        }
    }
    Ok(())
}

/// Precompiled per-predicate skip-index query (`SiftSkipQuery`).
#[derive(Clone, Debug)]
pub struct SkipQuery<'a> {
    pred: &'a ColPred,
    is_int: bool,
    ent: [Option<usize>; SKIP_NKINDS + 1],
    hashes: Vec<u64>,
    ivals: Vec<i64>,
    trigrams: Vec<u64>,
    dict: Option<&'a DictPredCache>,
}

fn extract_trigram_windows(s: &[u8], ascii_only: bool) -> Vec<u64> {
    let mut out = Vec::new();
    for win in s.windows(3) {
        if out.len() >= MAX_TRIGRAMS {
            break;
        }
        if ascii_only && ((win[0] | win[1] | win[2]) & 0x80) != 0 {
            continue;
        }
        let h = skip_hash_trigram(skip_trigram([win[0], win[1], win[2]]));
        if !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

impl<'a> SkipQuery<'a> {
    /// Compiles a predicate against `reader` (`sift_skip_query`).
    pub fn prepare(
        reader: &SkipIndexReader<'_>,
        store: ColStore,
        pred: &'a ColPred,
        dict: Option<&'a DictPredCache>,
    ) -> Option<Self> {
        if matches!(pred.op, ColOp::IsNull | ColOp::IsNotNull | ColOp::KeyExists) {
            return None;
        }
        let point = matches!(pred.op, ColOp::Eq | ColOp::In);
        let mut ent = [None; SKIP_NKINDS + 1];
        let mut hashes = Vec::new();
        let mut ivals = Vec::new();
        let mut trigrams = Vec::new();
        let mut used_dict = None;
        let is_int = store == ColStore::Int;

        if is_int {
            if !matches!(
                pred.op,
                ColOp::Eq
                    | ColOp::Ne
                    | ColOp::Lt
                    | ColOp::Le
                    | ColOp::Gt
                    | ColOp::Ge
                    | ColOp::In
                    | ColOp::NotIn
            ) {
                return None;
            }
            ent[SkipKind::IntBitset64 as usize] =
                reader.find_entry(pred.col, SkipKind::IntBitset64);
            ent[SkipKind::ExactSet as usize] = reader.find_entry(pred.col, SkipKind::ExactSet);
            if matches!(pred.op, ColOp::In | ColOp::NotIn)
                && (ent[SkipKind::IntBitset64 as usize].is_some()
                    || ent[SkipKind::ExactSet as usize].is_some())
            {
                ivals = pred.vals.iter().filter_map(PredVal::as_i64).collect();
                ivals.sort_unstable();
                ivals.dedup();
            }
            if point && pred.vals.len() <= SKIP_BLOOM_MAX_PROBES {
                ent[SkipKind::BloomSb as usize] = reader.find_entry(pred.col, SkipKind::BloomSb);
                if ent[SkipKind::BloomSb as usize].is_some() {
                    for v in &pred.vals {
                        if let Some(i) = v.as_i64() {
                            hashes.push(skip_hash_i64(i));
                        }
                    }
                }
            }
        } else if store == ColStore::Str {
            if let Some(dc) = dict {
                ent[SkipKind::DictBitset as usize] =
                    reader.find_entry(pred.col, SkipKind::DictBitset);
                if ent[SkipKind::DictBitset as usize].is_some() {
                    used_dict = Some(dc);
                }
            }
            if point {
                ent[SkipKind::ExactSet as usize] = reader.find_entry(pred.col, SkipKind::ExactSet);
                if pred.vals.len() <= SKIP_BLOOM_MAX_PROBES {
                    ent[SkipKind::BloomSb as usize] =
                        reader.find_entry(pred.col, SkipKind::BloomSb);
                }
                for v in &pred.vals {
                    if let Some(b) = v.as_bytes() {
                        hashes.push(skip_hash_bytes(b));
                    }
                }
            }
            if matches!(
                pred.op,
                ColOp::Eq | ColOp::Prefix | ColOp::Suffix | ColOp::Contains | ColOp::IContains
            ) && let Some(ei) = reader.find_entry(pred.col, SkipKind::TrigramSb)
                && let Some(b) = pred.vals.first().and_then(PredVal::as_bytes)
            {
                let tris = extract_trigram_windows(b, pred.op == ColOp::IContains);
                if !tris.is_empty() {
                    ent[SkipKind::TrigramSb as usize] = Some(ei);
                    trigrams = tris;
                }
            }
        }
        hashes.sort_unstable();
        hashes.dedup();
        if ent[1..].iter().all(Option::is_none) {
            return None;
        }
        Some(Self {
            pred,
            is_int,
            ent,
            hashes,
            ivals,
            trigrams,
            dict: used_dict,
        })
    }
}

fn bitset_hold(q: &SkipQuery<'_>, base: i64) -> u64 {
    let p = q.pred;
    let c = p.vals.first().and_then(PredVal::as_i64).unwrap_or(0);
    match p.op {
        ColOp::Eq | ColOp::Ne => {
            let d = (c as u64).wrapping_sub(base as u64);
            let hit = if d < SKIP_SPAN { 1u64 << d } else { 0 };
            if p.op == ColOp::Eq { hit } else { !hit }
        }
        ColOp::Lt | ColOp::Ge | ColOp::Le | ColOp::Gt => {
            let incl = u64::from(matches!(p.op, ColOp::Le | ColOp::Gt));
            let hit = if c < base {
                0u64
            } else {
                let d = (c as u64).wrapping_sub(base as u64);
                let n = if d >= SKIP_SPAN { SKIP_SPAN } else { d + incl };
                if n >= SKIP_SPAN {
                    u64::MAX
                } else {
                    (1u64 << n) - 1
                }
            };
            if matches!(p.op, ColOp::Lt | ColOp::Le) {
                hit
            } else {
                !hit
            }
        }
        _ => {
            let mut hit = 0u64;
            let mut lo = q.ivals.partition_point(|&v| v < base);
            while lo < q.ivals.len() {
                let d = (q.ivals[lo] as u64).wrapping_sub(base as u64);
                if d >= SKIP_SPAN {
                    break;
                }
                hit |= 1u64 << d;
                lo += 1;
            }
            if p.op == ColOp::In { hit } else { !hit }
        }
    }
}

fn int_holds(q: &SkipQuery<'_>, v: i64) -> bool {
    let p = q.pred;
    let c = p.vals.first().and_then(PredVal::as_i64).unwrap_or(0);
    match p.op {
        ColOp::Eq => v == c,
        ColOp::Ne => v != c,
        ColOp::Lt => v < c,
        ColOp::Le => v <= c,
        ColOp::Gt => v > c,
        ColOp::Ge => v >= c,
        ColOp::In => q.ivals.binary_search(&v).is_ok(),
        ColOp::NotIn => q.ivals.binary_search(&v).is_err(),
        _ => true,
    }
}

/// Binary-searches `nd` little-endian `u64` hashes stored contiguously in `sorted`.
pub fn hash_in_sorted_bytes(sorted: &[u8], nd: usize, target: u64) -> bool {
    let mut lo = 0usize;
    let mut hi = nd;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = mid * 8;
        let v = u64::from_le_bytes([
            sorted[off],
            sorted[off + 1],
            sorted[off + 2],
            sorted[off + 3],
            sorted[off + 4],
            sorted[off + 5],
            sorted[off + 6],
            sorted[off + 7],
        ]);
        match v.cmp(&target) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
        }
    }
    false
}

fn verdict_of(any: bool, all: bool, no_nulls: bool) -> SkipVerdict {
    if !any {
        SkipVerdict::Prune
    } else if all && no_nulls {
        SkipVerdict::AllMatch
    } else {
        SkipVerdict::MayMatch
    }
}

fn judge(q: &SkipQuery<'_>, d: SkipColDesc, pay: &[u8], no_nulls: bool) -> SkipVerdict {
    match SkipKind::from_u8(d.kind) {
        Some(SkipKind::IntBitset64) => {
            let Ok(bs) = SkipIntBitset64::from_bytes(pay) else {
                return SkipVerdict::MayMatch;
            };
            if pay.len() != SkipIntBitset64::SIZE {
                return SkipVerdict::MayMatch;
            }
            let hold = bitset_hold(q, bs.base);
            verdict_of((bs.bits & hold) != 0, (bs.bits & !hold) == 0, no_nulls)
        }
        Some(SkipKind::ExactSet) => {
            if pay.len() < 8 {
                return SkipVerdict::MayMatch;
            }
            let Ok(nd) = read_u32_le(pay, 0) else {
                return SkipVerdict::MayMatch;
            };
            let nd = nd as usize;
            if pay.len() != 8 + nd * 8 {
                return SkipVerdict::MayMatch;
            }
            if q.is_int {
                let mut any = false;
                let mut all = true;
                for i in 0..nd {
                    let Ok(v) = read_i64_le(pay, 8 + i * 8) else {
                        return SkipVerdict::MayMatch;
                    };
                    let yes = int_holds(q, v);
                    any |= yes;
                    all &= yes;
                }
                return verdict_of(any, all, no_nulls);
            }
            if q.hashes.len() > nd {
                for i in 0..nd {
                    let Ok(gh) = read_u64_le(pay, 8 + i * 8) else {
                        return SkipVerdict::MayMatch;
                    };
                    if q.hashes.binary_search(&gh).is_ok() {
                        return SkipVerdict::MayMatch;
                    }
                }
                return SkipVerdict::Prune;
            }
            for &h in &q.hashes {
                if hash_in_sorted_bytes(&pay[8..], nd, h) {
                    return SkipVerdict::MayMatch;
                }
            }
            SkipVerdict::Prune
        }
        Some(SkipKind::DictBitset) => {
            let nw = usize::from(d.param);
            let Some(dc) = q.dict else {
                return SkipVerdict::MayMatch;
            };
            if pay.len() != nw * 8 {
                return SkipVerdict::MayMatch;
            }
            let mut any = 0u64;
            let mut rest = 0u64;
            for i in 0..nw {
                let Ok(w) = read_u64_le(pay, i * 8) else {
                    return SkipVerdict::MayMatch;
                };
                if i < dc.bits.len() {
                    let yes = dc.bits[i];
                    let maybe = dc.maybe_bits.as_ref().map_or(0, |mb| mb[i]);
                    any |= w & (yes | maybe);
                    rest |= w & !yes;
                } else {
                    rest |= w;
                }
            }
            if any == 0 {
                SkipVerdict::Prune
            } else if rest == 0 && no_nulls {
                SkipVerdict::AllMatch
            } else {
                SkipVerdict::MayMatch
            }
        }
        Some(kind @ (SkipKind::BloomSb | SkipKind::TrigramSb)) => {
            if pay.is_empty() || !pay.len().is_multiple_of(SBBF_BLOCK_BYTES) {
                return SkipVerdict::MayMatch;
            }
            match SbbfView::from_bytes(pay) {
                Ok(view) => {
                    let hit = if kind == SkipKind::BloomSb {
                        view.probe_any(&q.hashes)
                    } else {
                        view.probe_all(&q.trigrams)
                    };
                    if hit {
                        SkipVerdict::MayMatch
                    } else {
                        SkipVerdict::Prune
                    }
                }
                Err(_) => SkipVerdict::MayMatch,
            }
        }
        None => SkipVerdict::MayMatch,
    }
}
