//! Wire-exact `PartDesc` (312 B), `DerivedRecord` (384 B), payload slice
//! manipulation, repack evaluation, and `Arc`-backed `DerivedCubeBinding`
//! eliminating `borrowed: bool` UAFs (Blueprint Section 3.1).

use sift_f2_wire::caps::{SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PAYLOAD_SLICE, SiftDerivedLinkEntry};
use sift_f2_wire::epoch_wire::{
    DerivedCompactPart, SIFT_DERIVED_RECORD_WIRE_SIZE, SIFT_PART_DESC_WIRE_SIZE, SiftConnStamp,
};
use sift_host::SiftError;

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(crate) const INVALID_FULL_XID: u64 = 0;

pub use sift_abi::format::SIFT_BOUND_BYTES;
pub(crate) const SIFT_MANIFEST_TIME_COLS: usize = 2;

pub(crate) const SIFT_PART_DESC_VARIANT_EXC: u32 = 1u32 << 1;
pub(crate) const SIFT_PART_DESC_EXACT_MASK: u32 = 1u32 << 2;

pub const SIFT_DERIVED_PART_ID: u32 = 1;
pub const SIFT_DERIVED_CONTRIB_GEN_BASE: u64 = 1u64 << 62;
pub const SIFT_DERIVED_GLOBAL_GEN: u64 = u64::MAX;
pub const SIFT_LOOKUP_ROUTE_SRC_GEN: u64 = SIFT_DERIVED_GLOBAL_GEN - 2;
pub const SIFT_LOOKUP_ROUTE_MAX_LEAVES: u64 = 64;
pub const SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN: u64 = SIFT_LOOKUP_ROUTE_SRC_GEN - SIFT_LOOKUP_ROUTE_MAX_LEAVES + 1;

#[inline]
pub const fn is_lookup_route_gen(generation: u64) -> bool {
    generation >= SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN && generation <= SIFT_LOOKUP_ROUTE_SRC_GEN
}

#[inline]
pub const fn is_synthetic_gen(generation: u64) -> bool {
    generation >= SIFT_DERIVED_CONTRIB_GEN_BASE
}

pub(crate) use sift_abi::bytes::{put_u32_at, u32_at};

/// C-ABI mirror of `SiftPartDesc` in `src/core/f2/meta.h` (312 bytes).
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
        Self::zero()
    }
}

impl PartDesc {
    pub const WIRE_SIZE: usize = SIFT_PART_DESC_WIRE_SIZE;

    pub const fn zero() -> Self {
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

    #[inline]
    pub(crate) fn is_zero(&self) -> bool {
        *self == Self::zero()
    }

    /// Converts a compact V4 descriptor back into a full 312-byte `PartDesc`
    /// matching `v4_decode_slice()` in `src/col/f2/derived/ledger_dir_v4.c`.
    pub(crate) const fn from_compact(derived_gen: u64, nrows_lo: u32, cp: DerivedCompactPart) -> Self {
        let mut out = Self::zero();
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
        if (out.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0 && (out.section_flags & SIFT_PART_DESC_VARIANT_EXC) == 0
        {
            out.variant_exact_mask = u64::MAX;
        }
        out
    }

    /// Attempts lossless compression to a 16-byte `DerivedCompactPart`
    /// matching `v4_part_to_compact()` in `src/col/f2/derived/ledger_dir_v4_write.c`.
    pub(crate) fn to_compact(&self, derived_gen: u64) -> Option<DerivedCompactPart> {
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

sift_f2_wire::impl_seq_wire_codec!(PartDesc, PartDesc::WIRE_SIZE, {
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
            return Err(SiftError::corrupt_index("DerivedRecord truncated").with_detail(format!(
                "need {} bytes, got {}",
                Self::WIRE_SIZE,
                bytes.len()
            )));
        }
        Ok(Self {
            link: SiftDerivedLinkEntry::decode(&bytes[0..32])?,
            part: PartDesc::decode(&bytes[32..344])?,
            granule: u32_at(bytes, 344),
            payload_slice: u32_at(bytes, 348),
            lookup_stamp: [SiftConnStamp::decode(&bytes[352..368])?, SiftConnStamp::decode(&bytes[368..384])?],
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(SiftError::invalid("DerivedRecord output buffer too short"));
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
        if self.is_slice() { self.payload_slice & 0xFFFF } else { 0 }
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
    pub fn key_fields_from_raw(raw: &[u8; Self::WIRE_SIZE]) -> (u64, u64, u32, u32) {
        let src_gen = u64::from_le_bytes([raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]]);
        let derived_gen = u64::from_le_bytes([raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]]);
        let flags = u32_at(raw, core::mem::offset_of!(SiftDerivedLinkEntry, flags));
        let ngranules = u32_at(raw, 32 + core::mem::offset_of!(PartDesc, ngranules));
        let granule = u32_at(raw, 344);
        let payload_slice = u32_at(raw, 348);
        let span = if (flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
            1
        } else if (flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0 {
            payload_slice >> 16
        } else {
            ngranules
        };
        (src_gen, derived_gen, granule, span)
    }

    pub(crate) fn stamps_nonzero(&self) -> bool {
        self.lookup_stamp[0] != SiftConnStamp::default() || self.lookup_stamp[1] != SiftConnStamp::default()
    }
}

/// Applies a certified connection stamp, advancing `cur` when `replace` or
/// when `cur` has the same lineage with a strictly older `xmin`.
#[inline]
pub fn apply_conn_stamp_cert(cert: &SiftConnStamp, cur: &mut SiftConnStamp, replace: bool) {
    let precedes = sift_abi::xid::xid_precedes(cur.xmin, cert.xmin);
    if replace || (cur.lineage == cert.lineage && precedes) {
        *cur = *cert;
    }
}

// ---------------------------------------------------------------------------
// Zero-UAF Shared `DerivedListPart` & `DerivedCubeBinding` (Blueprint 3.1)
// ---------------------------------------------------------------------------
