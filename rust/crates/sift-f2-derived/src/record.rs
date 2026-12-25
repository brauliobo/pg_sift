//! Wire-exact `PartDesc` (312 B), `DerivedRecord` (384 B), payload slice
//! manipulation, repack evaluation, and `Arc`-backed `DerivedCubeBinding`
//! eliminating `borrowed: bool` UAFs (Blueprint Section 3.1).

use core::cmp::Ordering;
use std::sync::Arc;

use sift_f2_preagg::{PartDict, PreaggPartReader};
use sift_f2_wire::caps::{
    SIFT_DERIVED_CONTRIB_NODE, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS,
    SIFT_DERIVED_PAYLOAD_SLICE, SiftDerivedLinkEntry, SiftDerivedLinkMode,
};
use sift_f2_wire::epoch_wire::{
    DerivedCompactPart, LOOKUP_CERT_BYTES, SIFT_DERIVED_RECORD_WIRE_SIZE, SIFT_PART_DESC_WIRE_SIZE,
    SiftConnStamp,
};
use sift_host::SiftError;

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub const INVALID_FULL_XID: u64 = 0;

pub use sift_abi::format::SIFT_BOUND_BYTES;
pub const SIFT_MANIFEST_TIME_COLS: usize = 2;

pub const SIFT_PART_DESC_KNOWN_SECTIONS: u32 = 1u32 << 0;
pub const SIFT_PART_DESC_VARIANT_EXC: u32 = 1u32 << 1;
pub const SIFT_PART_DESC_EXACT_MASK: u32 = 1u32 << 2;
pub const SIFT_PART_DESC_MEMBER_BLOOM: u32 = 1u32 << 3;
pub const SIFT_PART_DESC_DV_META: u32 = 1u32 << 4;
pub const SIFT_PART_DESC_DV_TAIL_KNOWN: u32 = 1u32 << 5;
pub const SIFT_PART_DESC_HAS_DELTA_TAIL: u32 = 1u32 << 6;

pub const SIFT_DERIVED_PART_ID: u32 = 1;
pub const SIFT_DERIVED_CONTRIB_GEN_BASE: u64 = 1u64 << 62;
pub const SIFT_DERIVED_GLOBAL_GEN: u64 = u64::MAX;
pub const SIFT_SCOPE_STAGING_SRC_GEN: u64 = SIFT_DERIVED_GLOBAL_GEN - 1;
pub const SIFT_LOOKUP_ROUTE_SRC_GEN: u64 = SIFT_DERIVED_GLOBAL_GEN - 2;
pub const SIFT_LOOKUP_ROUTE_MAX_LEAVES: u64 = 64;
pub const SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN: u64 =
    SIFT_LOOKUP_ROUTE_SRC_GEN - SIFT_LOOKUP_ROUTE_MAX_LEAVES + 1;

pub const SIFT_PREAGG_DEAD_PCT: u64 = 15;
pub const SIFT_DERIVED_MAX_PAYLOAD_LEVELS: usize = 64;

#[inline]
pub const fn is_lookup_route_gen(generation: u64) -> bool {
    generation >= SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN && generation <= SIFT_LOOKUP_ROUTE_SRC_GEN
}

#[inline]
pub const fn is_synthetic_gen(generation: u64) -> bool {
    generation >= SIFT_DERIVED_CONTRIB_GEN_BASE
}

#[inline]
pub const fn is_contrib_node(r: &DerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0
}

pub(crate) use sift_abi::bytes::{i64_at, put_u32_at, put_u64_at, u32_at, u64_at};

/// 312-byte part descriptor mirroring `SiftPartDesc` in `src/core/f2/manifest/manifest.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PartDesc {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub time_min: [i64; SIFT_MANIFEST_TIME_COLS],
    pub time_max: [i64; SIFT_MANIFEST_TIME_COLS],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub dv_time_min: i64,
    pub dv_time_max: i64,
    pub variant_exact_mask: u64,
    pub member_min: i64,
    pub member_max: i64,
    pub member_bloom: [u64; 4],
}

const _: () = assert!(core::mem::size_of::<PartDesc>() == SIFT_PART_DESC_WIRE_SIZE);

impl Default for PartDesc {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl PartDesc {
    pub const WIRE_SIZE: usize = SIFT_PART_DESC_WIRE_SIZE;

    pub const fn zeroed() -> Self {
        Self {
            part_gen: 0,
            level: 0,
            ext_flags: 0,
            flags: 0,
            header_blk: 0,
            dv_blk: 0,
            dv_nblocks: 0,
            dv_gen: 0,
            min_xid: 0,
            max_xid: 0,
            dv_max_xid: 0,
            nrows: 0,
            ndead: 0,
            nbytes: 0,
            key_lo: [0; SIFT_BOUND_BYTES],
            key_hi: [0; SIFT_BOUND_BYTES],
            time_min: [0; SIFT_MANIFEST_TIME_COLS],
            time_max: [0; SIFT_MANIFEST_TIME_COLS],
            tid_min: 0,
            tid_max: 0,
            col_delta_blk: 0,
            col_delta_nblocks: 0,
            col_delta_gen: 0,
            ngranules: 0,
            section_flags: 0,
            dv_nrows: 0,
            dv_time_min: 0,
            dv_time_max: 0,
            variant_exact_mask: 0,
            member_min: 0,
            member_max: 0,
            member_bloom: [0; 4],
        }
    }

    /// Constructs a standard compact-eligible derived payload `PartDesc`
    /// matching the defaults expected by V4 leaf normalization (`ledger_dir_v4.c`).
    pub const fn new_derived_payload(
        part_gen: u64,
        header_blk: u32,
        nrows: u64,
        nbytes: u64,
        ngranules: u32,
    ) -> Self {
        let mut p = Self::zeroed();
        p.part_gen = part_gen;
        p.header_blk = header_blk;
        p.dv_blk = INVALID_BLOCK_NUMBER;
        p.col_delta_blk = INVALID_BLOCK_NUMBER;
        p.dv_max_xid = INVALID_FULL_XID;
        p.tid_min = u64::MAX;
        p.nrows = nrows;
        p.nbytes = nbytes;
        p.ngranules = ngranules;
        p
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        *self == Self::zeroed()
    }

    /// Returns true if the part's TID envelope provably excludes `[lo, hi]`.
    #[inline]
    pub const fn tid_excludes(&self, lo: u64, hi: u64) -> bool {
        self.tid_max != 0 && (self.tid_max < lo || self.tid_min > hi)
    }

    /// Converts a compact V4 descriptor back into a full 312-byte `PartDesc`
    /// matching `v4_decode_slice()` in `src/col/f2/derived/ledger_dir_v4.c`.
    pub const fn from_compact(derived_gen: u64, nrows_lo: u32, cp: DerivedCompactPart) -> Self {
        let mut out = Self::zeroed();
        out.part_gen = derived_gen;
        out.level = cp.level;
        out.ext_flags = cp.ext_flags;
        out.flags = cp.flags;
        out.header_blk = cp.header_blk;
        out.dv_blk = INVALID_BLOCK_NUMBER;
        out.col_delta_blk = INVALID_BLOCK_NUMBER;
        out.dv_max_xid = INVALID_FULL_XID;
        out.tid_min = u64::MAX;
        out.nrows = nrows_lo as u64;
        out.nbytes = cp.nbytes as u64;
        out.ngranules = cp.ngranules as u32;
        out.section_flags = cp.section_flags as u32;
        if (out.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0
            && (out.section_flags & SIFT_PART_DESC_VARIANT_EXC) == 0
        {
            out.variant_exact_mask = u64::MAX;
        }
        out
    }

    /// Attempts lossless compression to a 16-byte `DerivedCompactPart`
    /// matching `v4_part_to_compact()` in `src/col/f2/derived/ledger_dir_v4_write.c`.
    pub fn to_compact(&self, derived_gen: u64) -> Option<DerivedCompactPart> {
        if self.nrows > u64::from(u32::MAX)
            || self.nbytes > u64::from(u32::MAX)
            || self.ngranules > u32::from(u16::MAX)
            || self.section_flags > u32::from(u16::MAX)
            || self.part_gen != derived_gen
        {
            return None;
        }
        let cand = DerivedCompactPart {
            header_blk: self.header_blk,
            nbytes: self.nbytes as u32,
            ngranules: self.ngranules as u16,
            section_flags: self.section_flags as u16,
            flags: self.flags,
            level: self.level,
            ext_flags: self.ext_flags,
        };
        let recon = Self::from_compact(derived_gen, self.nrows as u32, cand);
        if recon == *self { Some(cand) } else { None }
    }
}

crate::wire_io::impl_le_codec!(PartDesc, PartDesc::WIRE_SIZE, {
    part_gen,
    level,
    ext_flags,
    flags,
    header_blk,
    dv_blk,
    dv_nblocks,
    dv_gen,
    min_xid,
    max_xid,
    dv_max_xid,
    nrows,
    ndead,
    nbytes,
    key_lo,
    key_hi,
    time_min,
    time_max,
    tid_min,
    tid_max,
    col_delta_blk,
    col_delta_nblocks,
    col_delta_gen,
    ngranules,
    section_flags,
    dv_nrows,
    dv_time_min,
    dv_time_max,
    variant_exact_mask,
    member_min,
    member_max,
    member_bloom,
});

/// Logical-to-physical granule range view of a `DerivedRecord` (`SiftDerivedPayloadRange`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedPayloadRange {
    pub source_gen: u64,
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
}

impl DerivedPayloadRange {
    #[inline]
    pub const fn end(self) -> u32 {
        self.logical_start.saturating_add(self.len)
    }

    #[inline]
    pub const fn contains(self, g: u32) -> bool {
        g >= self.logical_start && g < self.logical_start.saturating_add(self.len)
    }

    #[inline]
    pub const fn slot(self, g: u32) -> Option<u32> {
        if self.contains(g) {
            Some(self.physical_start + (g - self.logical_start))
        } else {
            None
        }
    }
}

/// 384-byte derived ledger record mirroring `SiftDerivedRecord` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedRecord {
    pub link: SiftDerivedLinkEntry,
    pub part: PartDesc,
    pub granule: u32,
    pub payload_slice: u32,
    pub lookup_stamp: [SiftConnStamp; 2],
}

const _: () = assert!(core::mem::size_of::<DerivedRecord>() == SIFT_DERIVED_RECORD_WIRE_SIZE);

impl DerivedRecord {
    pub const WIRE_SIZE: usize = SIFT_DERIVED_RECORD_WIRE_SIZE;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: "DerivedRecord truncated".to_owned(),
                detail: format!("need {} bytes, got {}", Self::WIRE_SIZE, bytes.len()),
            });
        }
        Ok(Self {
            link: SiftDerivedLinkEntry::decode(&bytes[0..32])?,
            part: PartDesc::decode(&bytes[32..344])?,
            granule: u32_at(bytes, 344),
            payload_slice: u32_at(bytes, 348),
            lookup_stamp: [
                SiftConnStamp::decode(&bytes[352..368])?,
                SiftConnStamp::decode(&bytes[368..384])?,
            ],
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(SiftError::InvalidParam {
                msg: "DerivedRecord output buffer too short".to_owned(),
            });
        }
        self.link.encode(&mut dst[0..32])?;
        self.part.encode(&mut dst[32..344])?;
        put_u32_at(dst, 344, self.granule);
        put_u32_at(dst, 348, self.payload_slice);
        self.lookup_stamp[0].encode(&mut dst[352..368])?;
        self.lookup_stamp[1].encode(&mut dst[368..384])?;
        Ok(())
    }

    #[inline]
    pub const fn is_slice(&self) -> bool {
        (self.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
    }

    #[inline]
    pub const fn slice_offset(&self) -> u32 {
        if self.is_slice() {
            self.payload_slice & 0xFFFF
        } else {
            0
        }
    }

    #[inline]
    pub const fn granule_span(&self) -> u32 {
        if (self.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
            1
        } else if self.is_slice() {
            self.payload_slice >> 16
        } else {
            self.part.ngranules
        }
    }

    #[inline]
    pub fn part_share(&self) -> f64 {
        let denom = self.part.ngranules.max(1) as f64;
        f64::from(self.granule_span()) / denom
    }

    #[inline]
    pub const fn payload_slot(&self, g: u32) -> u32 {
        self.slice_offset() + g.saturating_sub(self.granule)
    }

    #[inline]
    pub const fn payload_base_granule(&self) -> u32 {
        self.granule.saturating_sub(self.slice_offset())
    }

    pub fn set_slice(&mut self, slot_off: u32, span: u32) -> Result<(), SiftError> {
        if slot_off > u32::from(u16::MAX)
            || span == 0
            || span > u32::from(u16::MAX)
            || u64::from(slot_off) + u64::from(span) > u64::from(self.part.ngranules)
        {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid payload slice slot_off={slot_off} span={span} ngranules={}",
                    self.part.ngranules
                ),
            });
        }
        self.link.flags |= SIFT_DERIVED_PAYLOAD_SLICE;
        self.payload_slice = (span << 16) | (slot_off & 0xFFFF);
        Ok(())
    }

    #[inline]
    pub const fn same_payload(&self, other: &Self) -> bool {
        self.link.derived_gen != 0
            && self.link.derived_gen == other.link.derived_gen
            && self.part.header_blk == other.part.header_blk
    }

    #[inline]
    pub const fn payload_range(&self) -> DerivedPayloadRange {
        DerivedPayloadRange {
            source_gen: self.link.src_gen,
            payload_id: self.link.derived_gen,
            logical_start: self.granule,
            physical_start: self.slice_offset(),
            len: self.granule_span(),
        }
    }

    /// Slices this record to a sub-range `[sub_start, sub_start + sub_len)`.
    pub fn range_slice(&mut self, sub_start: u32, sub_len: u32, prorate_rows: bool) -> bool {
        let r = self.payload_range();
        if sub_len == 0
            || sub_start < r.logical_start
            || u64::from(sub_start) + u64::from(sub_len)
                > u64::from(r.logical_start) + u64::from(r.len)
        {
            return false;
        }
        if sub_start == r.logical_start && sub_len == r.len {
            return true;
        }
        let new_phys = r.physical_start + (sub_start - r.logical_start);
        if (self.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0
            || r.payload_id == 0
            || new_phys > u32::from(u16::MAX)
            || sub_len > u32::from(u16::MAX)
            || u64::from(new_phys) + u64::from(sub_len) > u64::from(self.part.ngranules)
        {
            return false;
        }
        if prorate_rows {
            self.part.nrows = (self.part.nrows * u64::from(sub_len)) / u64::from(r.len);
        }
        self.part.ndead = 0;
        self.granule = sub_start;
        self.link.flags |= SIFT_DERIVED_PAYLOAD_SLICE;
        self.payload_slice = (sub_len << 16) | (new_phys & 0xFFFF);
        true
    }

    #[inline]
    pub const fn max_subkey(&self, mode: SiftDerivedLinkMode) -> u64 {
        match mode {
            SiftDerivedLinkMode::GranuleLinks => {
                (self.granule as u64) + (self.granule_span() as u64).saturating_sub(1)
            }
            SiftDerivedLinkMode::MultiGen => self.link.derived_gen,
            SiftDerivedLinkMode::Part1To1 => 0,
        }
    }

    #[inline]
    pub const fn record_end(&self, mode: SiftDerivedLinkMode) -> u64 {
        match mode {
            SiftDerivedLinkMode::GranuleLinks => {
                (self.granule as u64) + (self.granule_span() as u64)
            }
            SiftDerivedLinkMode::Part1To1 | SiftDerivedLinkMode::MultiGen => 1,
        }
    }

    /// Canonical record ordering matching `sift_derived_record_cmp()`.
    #[inline]
    pub fn cmp_in_mode(&self, other: &Self, mode: SiftDerivedLinkMode) -> Ordering {
        self.link
            .src_gen
            .cmp(&other.link.src_gen)
            .then_with(|| match mode {
                SiftDerivedLinkMode::GranuleLinks => self.granule.cmp(&other.granule),
                SiftDerivedLinkMode::MultiGen => self.link.derived_gen.cmp(&other.link.derived_gen),
                SiftDerivedLinkMode::Part1To1 => Ordering::Equal,
            })
    }

    pub fn stamps_nonzero(&self) -> bool {
        self.lookup_stamp[0] != SiftConnStamp::default()
            || self.lookup_stamp[1] != SiftConnStamp::default()
    }

    pub fn certify_lookup(&mut self, stamps: [SiftConnStamp; 2]) {
        self.link.flags |= SIFT_DERIVED_LOOKUP_STAMPS;
        self.lookup_stamp = stamps;
    }

    /// Wire stamp bytes (32 bytes) matching `LOOKUP_CERT_BYTES`.
    pub fn encode_stamps(&self) -> [u8; LOOKUP_CERT_BYTES] {
        let mut out = [0u8; LOOKUP_CERT_BYTES];
        let _ = self.lookup_stamp[0].encode(&mut out[0..16]);
        let _ = self.lookup_stamp[1].encode(&mut out[16..32]);
        out
    }
}

/// Applies a certified connection stamp, advancing `cur` when `replace` or
/// when `cur` has the same lineage with a strictly older `xmin` (modulo 2^32).
#[inline]
pub fn apply_conn_stamp_cert(cert: &SiftConnStamp, cur: &mut SiftConnStamp, replace: bool) {
    let precedes = (cur.xmin.wrapping_sub(cert.xmin) as i32) < 0;
    if replace || (cur.lineage == cert.lineage && precedes) {
        *cur = *cert;
    }
}

/// Set of shadowed payload IDs requiring repack (`SiftDerivedRepackSet`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedRepackSet {
    pub pids: Vec<u64>,
    pub all: bool,
}

impl DerivedRepackSet {
    #[inline]
    pub fn contains(&self, pid: u64) -> bool {
        self.all || self.pids.contains(&pid)
    }
}

/// Evaluates whether a source part's derived payload slices should be repacked
/// once shadowed granules reach `SIFT_PREAGG_DEAD_PCT` (15%) of backing payload.
pub fn part_repack_payloads(records: &[DerivedRecord], part_gen: u64) -> (bool, DerivedRepackSet) {
    let mut seen: Vec<(u64, u64, u64)> = Vec::new();
    let mut nrecs = 0usize;
    for r in records.iter().filter(|r| r.link.src_gen == part_gen) {
        let range = r.payload_range();
        let pid = range.payload_id;
        let rec_total = u64::from(r.part.ngranules);
        let rec_live = u64::from(range.len);
        if pid == 0 || rec_total == 0 {
            continue;
        }
        nrecs += 1;
        if let Some(slot) = seen.iter_mut().find(|(p, _, _)| *p == pid) {
            slot.2 += rec_live;
        } else {
            if seen.len() == SIFT_DERIVED_MAX_PAYLOAD_LEVELS {
                return (
                    true,
                    DerivedRepackSet {
                        pids: Vec::new(),
                        all: true,
                    },
                );
            }
            seen.push((pid, rec_total, rec_live));
        }
    }
    let mut total = 0u64;
    let mut live = 0u64;
    let mut out = DerivedRepackSet::default();
    for &(pid, s_total, s_live) in &seen {
        total += s_total;
        live += s_live.min(s_total);
        if s_live < s_total && out.pids.len() < SIFT_DERIVED_MAX_PAYLOAD_LEVELS {
            out.pids.push(pid);
        }
    }
    if live == 0 || (total - live).saturating_mul(100) < live.saturating_mul(SIFT_PREAGG_DEAD_PCT) {
        out.pids.clear();
        return (false, out);
    }
    let dead_bound =
        usize::try_from(100u64.div_ceil(SIFT_PREAGG_DEAD_PCT) + 1).unwrap_or(usize::MAX);
    if nrecs > seen.len() || nrecs * 2 > dead_bound || (nrecs as u64) * 2 >= live {
        out.all = true;
    }
    (true, out)
}

// ---------------------------------------------------------------------------
// Zero-UAF Shared `DerivedListPart` & `DerivedCubeBinding` (Blueprint 3.1)
// ---------------------------------------------------------------------------

/// Owned, `'static`, thread-safe derived list payload backing shared across
/// query arms without `MemoryContext` raw pointers or `borrowed: bool` flags.
#[derive(Debug)]
pub struct DerivedListPart {
    pub part_gen: u64,
    pub entity_stamp: SiftConnStamp,
    pub lookup_stamp: SiftConnStamp,
    pub dicts: [Option<Arc<PartDict>>; 2],
    pub preagg_bytes: Arc<[u8]>,
    pub where_sql: Option<Arc<str>>,
    pub lookup_stale: bool,
}

impl DerivedListPart {
    pub fn new(
        part_gen: u64,
        entity_stamp: SiftConnStamp,
        lookup_stamp: SiftConnStamp,
        preagg_bytes: Arc<[u8]>,
    ) -> Self {
        Self {
            part_gen,
            entity_stamp,
            lookup_stamp,
            dicts: [None, None],
            preagg_bytes,
            where_sql: None,
            lookup_stale: false,
        }
    }

    pub fn open_preagg_reader(
        &self,
        ncols: usize,
        nvirtual: usize,
    ) -> Result<PreaggPartReader, SiftError> {
        PreaggPartReader::open_bytes(Arc::clone(&self.preagg_bytes), ncols, nvirtual)
    }
}

/// Replaces `ctx->derived_shared: bool` + raw `SiftDerivedListPart*` pointers
/// in `two_preagg_derived.c` (Blueprint Section 3.1).
///
/// Both owned and shared query arms hold an `Arc<DerivedListPart>`; detaching
/// simply sets `Option::None` with atomic ref-counting and zero double-free or UAF.
#[derive(Clone, Debug)]
pub struct DerivedCubeBinding {
    pub part: Arc<DerivedListPart>,
    pub cube_idx: usize,
}

impl DerivedCubeBinding {
    pub fn new(part: Arc<DerivedListPart>, cube_idx: usize) -> Self {
        Self { part, cube_idx }
    }

    #[inline]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.part)
    }
}
