#[cfg(feature = "host-pg")]
pub mod base;
pub mod consts;
#[cfg(feature = "host-pg")]
pub mod granule;
#[cfg(feature = "host-pg")]
pub mod granule_gp;
#[cfg(feature = "host-pg")]
mod hybrid;
#[cfg(feature = "host-pg")]
pub mod plain;
#[cfg(feature = "host-pg")]
pub mod structs;
#[cfg(feature = "host-pg")]
pub mod views;
#[cfg(feature = "host-pg")]
pub use crate::abi::consts::SIFT_MANIFEST_TIME_COLS;
#[cfg(feature = "host-pg")]
use crate::f2::storage::abi::base::CGranuleDesc;
#[cfg(feature = "host-pg")]
use crate::f2::storage::store::types_scan::CSiftGranuleView;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
pub use sift_abi::format::SIFT_BOUND_BYTES;
#[cfg(feature = "host-pg")]
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;
#[cfg(feature = "host-pg")]
pub use views::{ColSchemaRef, Deletes, GranuleViewRef, PartDescRef, PartSection, PartViewRef};
/// C-ABI mirror of `SiftPartBuf` in `src/col/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPartBuf {
    pub data: *mut u8,
    pub len: u64,
    pub cap: u64,
}
/// C-ABI mirror of `SiftZone` in `src/col/f2/meta.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftZone {
    pub min_bits: u64,
    pub max_bits: u64,
    pub nnull: u32,
    pub flags: u32,
}
const _: () = assert!(core::mem::size_of::<SiftZone>() == 24);
/// C-ABI mirror of `SiftSpan` in `src/core/span.h`.
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSpan {
    pub ptr: *const u8,
    pub len: usize,
}
#[cfg(feature = "host-pg")]
pub type SiftPartDesc = sift_f2_derived::PartDesc;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<SiftPartDesc>() == 312);
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::CSiftPartitionEntry as SiftPartitionEntry;
/// C-ABI mirror of `SiftColDeltaAnchor` in `src/core/f2/meta.h` (32 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDeltaAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<SiftColDeltaAnchor>() == 32);
/// C-ABI mirror of PostgreSQL `MemoryContextCallback` (24 bytes).
#[cfg(feature = "host-pg")]
pub use crate::abi::pg_types::PgMemoryContextCallback as PgMcxtCallback;
/// C-ABI mirror of `SiftChunkRef` in `src/col/f2/meta.h` (16 bytes).
#[cfg(feature = "host-pg")]
pub use crate::abi::sift_types::SiftChunkRef as CSiftChunkRef;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftFfiFrame;
#[cfg(feature = "host-pg")]
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<CSiftChunkRef>() == 16);
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedPayloadRange {
    pub src_gen: u64,
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
    pub _pad: u32,
}
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<CDerivedPayloadRange>() == 32);
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct DerivedStrHdr {
    pub len: u32,
    pub hash: u32,
}
/// C-ABI mirror of `SiftTierReadReq` in `src/col/f2/tier/remote.h` (24 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierReadReq {
    pub off: u64,
    pub len: u64,
    pub dst: *mut u8,
}
pub use crate::f2::storage::abi::consts::SIFT_KEY_PLAN_EMPTY;
pub const SIFT_TTL_PARTIAL: i32 = 1;
#[cfg(feature = "host-pg")]
pub use crate::abi::consts::{SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1};
pub use crate::f2::consts::SIFT_TTL_EXPIRED;
#[cfg(feature = "host-pg")]
pub use crate::f2::consts::{SIFT_DICT_KIND_STR, SIFT_PAG_BUDGET_SLACK, SIFT_PARTENTRY_TAIL_BACKED};
#[cfg(feature = "host-pg")]
pub use sift_f2_manifest::wire::SIFT_PARTENTRY_HAS_COL_DELTA;
#[cfg(feature = "host-pg")]
pub use sift_f2_part::lookup::SIFT_DERIVED_LEAF_BASE;
#[cfg(feature = "host-pg")]
pub const OFF_PART_HDR_NGRANULES: usize = 48;
#[cfg(feature = "host-pg")]
pub use crate::f2::consts::{DERIVED_DICT_BYTES, SEC_LOOKUP_DEPS, SEC_LOOKUP_RAW_CUBE};
#[cfg(feature = "host-pg")]
pub use crate::f2::consts::{SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS, SIFT_DERIVED_UNSETTLED_DV};
#[cfg(feature = "host-pg")]
pub const LOCK_EX: c_int = 2;
#[cfg(feature = "host-pg")]
pub const LOCK_NB: c_int = 4;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::abi::agg_types::ESRCH;
#[cfg(feature = "host-pg")]
pub const SIFT_TIER_CHUNK: u64 = 1 << 20;
#[cfg(feature = "host-pg")]
pub const SIFT_TIER_ETAG_LEN: usize = 64;
#[cfg(feature = "host-pg")]
pub const LISTING_CAP: usize = 128;
#[cfg(feature = "host-pg")]
pub const KEY_SLOT_LEN: usize = 160;
#[cfg(feature = "host-pg")]
pub use crate::f2::consts::SIFT_TIER_FETCH_BATCH;
#[cfg(feature = "host-pg")]
pub const S3_PART_MIN: u64 = 16 << 20;
#[cfg(feature = "host-pg")]
pub(crate) use crate::pg::externs::{MemoryContextDelete as mcxt_delete_raw, MemoryContextReset as mcxt_reset_raw};
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn mcxt_register_cb(cx: &sift_abi::HostMemCtx, cb: &mut PgMcxtCallback) {
    unsafe { crate::pg::externs::MemoryContextRegisterResetCallback(cx.as_ptr(), core::ptr::from_mut(cb).cast()) };
}
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn flock(fd: c_int, op: c_int) -> c_int;
    pub fn sift_f2st_phase_visit(which: c_int);
    pub fn sift_tier_phase_visit(which: c_int);
    pub fn sift_r3_tier_single_put_max() -> u64;
}
#[cfg(feature = "host-pg")]
pub use crate::pg::externs::sift_pg_raise_status;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn sift_granule_open_part(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    rec: &[u8],
    desc: &CGranuleDesc,
) -> CSiftGranuleView {
    // SAFETY: `rel`, `part`, `rec`, and `desc` are live references for the call.
    unsafe {
        crate::host::sift_granule_open_part(
            rel.as_ptr(),
            core::ptr::from_ref(part).cast(),
            rec.as_ptr().cast(),
            rec.len() as u32,
            core::ptr::from_ref(desc).cast(),
        )
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn sift_part_granule_dir<'a>(
    rel: &sift_abi::HostRel,
    part: &'a sift_pg_col::host::types::CSiftPart,
) -> &'a [CGranuleDesc] {
    unsafe {
        let dir = crate::host::sift_part_granule_dir(rel.as_ptr(), part);
        crate::guard::opt_slice(dir.cast(), part.hdr().ngranules as usize)
    }
}
