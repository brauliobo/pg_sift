//! Whether a stored pre-aggregate record and its packed deletion vector still
//! describe their source part (`src/col/f2/preagg/am.c`).

use crate::merge_plan::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD};
use crate::merge_runs_exec::SIFT_DERIVED_UNSETTLED_DV;

pub const SIFT_DERIVED_SRC_PATCHED: u32 = 1 << 5;
pub const SIFT_DERIVED_LOOKUP_STAMPS: u32 = 1 << 9;
pub const SIFT_DERIVED_BATCH_CD: u32 = 1 << 12;

const DV_HAS_XMAX: u16 = 1 << 0;
const DV_ALL_SETTLED: u16 = 1 << 1;
const DV_SINGLE_XMAX: u16 = 1 << 2;
const DV_RLE_XMAX: u16 = 1 << 4;
const DV_HAS_COV: u16 = 1 << 5;
const DV_PACKED_FLAGS: u16 =
    DV_ALL_SETTLED | DV_HAS_XMAX | DV_SINGLE_XMAX | DV_RLE_XMAX | DV_HAS_COV;
const DV_HEADER_LEN: usize = 72;

/// The source state a derived record was built from.
#[derive(Copy, Clone, Debug, Default)]
pub struct RecordSource {
    pub flags: u32,
    pub src_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
}

/// The current state of a source part.
#[derive(Copy, Clone, Debug, Default)]
pub struct PartState {
    pub has_dv: bool,
    pub dv_settled: bool,
    pub dv_gen: u64,
    pub ndead: u32,
    pub patched: bool,
}

/// True when the record can be carried over for `part` without a rebuild.
#[must_use]
pub const fn record_reusable(rec: RecordSource, part: PartState, global: bool) -> bool {
    if (rec.flags & SIFT_DERIVED_SRC_PATCHED) != 0 {
        return part.patched && global;
    }
    if !part.patched && (rec.flags & SIFT_DERIVED_BATCH_CD) != 0 {
        return false;
    }
    let unsettled = part.has_dv && !part.dv_settled;
    let same_dv = rec.src_dv_gen == if part.has_dv { part.dv_gen } else { 0 }
        && unsettled == ((rec.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
    if (rec.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)) != 0 {
        return same_dv;
    }
    // ndead stays 0 until the vector settles, so an open snapshot does not rebuild the part.
    let ndead = if part.has_dv && !unsettled {
        part.ndead
    } else {
        0
    };
    same_dv && rec.src_ndead == ndead
}

/// Verdict on the deletion vector packed beside a pre-aggregate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PackedDv {
    Absent,
    Present,
    UnsettledStored,
    InvalidHeader,
}

/// Validates the packed vector header in `sec` against the record and part shape.
#[must_use]
pub fn check_packed_dv(
    rec: RecordSource,
    is_slice: bool,
    sec: Option<&[u8]>,
    ngranules: u32,
    rows: u64,
) -> PackedDv {
    let batch = (rec.flags & SIFT_DERIVED_BATCH_DV) != 0;
    let clean = rec.src_dv_gen == 0 && rec.src_ndead == 0;
    if (rec.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
        return if sec.is_some() {
            PackedDv::UnsettledStored
        } else {
            PackedDv::Absent
        };
    }
    if (is_slice && !batch && clean) || (sec.is_none() && (batch || clean)) {
        return PackedDv::Absent;
    }
    match sec {
        Some(sec) if packed_header_valid(rec, batch, sec, ngranules, rows) => PackedDv::Present,
        _ => PackedDv::InvalidHeader,
    }
}

fn packed_header_valid(rec: RecordSource, batch: bool, sec: &[u8], ng: u32, rows: u64) -> bool {
    if sec.len() < DV_HEADER_LEN || u32::try_from(sec.len()).is_err() {
        return false;
    }
    let u32_at = |at: usize| u32::from_ne_bytes([sec[at], sec[at + 1], sec[at + 2], sec[at + 3]]);
    let u64_at = |at: usize| u64::from(u32_at(at)) | (u64::from(u32_at(at + 4)) << 32);
    let flags = u16::from_ne_bytes([sec[6], sec[7]]);
    let (part_gen, dv_gen, ndead, ndirty) = (u64_at(16), u64_at(24), u64_at(48), u32_at(56));
    let gen_ok = if batch {
        dv_gen <= rec.src_dv_gen
    } else {
        dv_gen == rec.src_dv_gen
    };
    let dead_ok = if batch {
        ndead != 0 && ndead <= u64::from(rec.src_ndead)
    } else {
        ndead == u64::from(rec.src_ndead)
    };
    part_gen == rec.src_gen
        && dv_gen != 0
        && gen_ok
        && u32_at(12) == ng
        && ndirty <= ng
        && dead_ok
        && ndead <= rows
        && (flags & DV_ALL_SETTLED) != 0
        && (flags & !DV_PACKED_FLAGS) == 0
}
