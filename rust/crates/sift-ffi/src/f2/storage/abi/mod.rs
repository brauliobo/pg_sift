//! Shared C-ABI structs, constants, and `extern "C"` declarations for `f2::storage`.

#[cfg(feature = "host-pg")]
pub mod base;
pub mod consts;
#[cfg(feature = "host-pg")]
pub mod granule;
#[cfg(feature = "host-pg")]
pub mod granule_gp;
#[cfg(feature = "host-pg")]
pub mod structs;

#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};

#[cfg(feature = "host-pg")]
use crate::f2_store::store::types_scan::CSiftGranuleView;
#[cfg(feature = "host-pg")]
use crate::f2d_storage_ffi::abi::CGranuleDesc;

#[cfg(feature = "host-pg")]
pub use sift_abi::format::SIFT_BOUND_BYTES;
#[cfg(feature = "host-pg")]
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(crate) use sift_abi::pg::PG_MAX_ALLOC_SIZE;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_MANIFEST_TIME_COLS;

/// C-ABI mirror of `SiftPartBuf` in `src/col/f2/part/format.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartBuf {
    pub data: *mut u8,
    pub len: u64,
    pub cap: u64,
}

/// C-ABI mirror of `SiftZone` in `src/col/f2/part/format.h` (24 bytes).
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

/// C-ABI mirror of `SiftPartDesc` in `src/core/f2/manifest/manifest.h` (312 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartDesc {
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<SiftPartDesc>() == 312);

/// C-ABI mirror of `SiftPartitionEntry` in `src/core/f2/manifest/manifest.h` (192 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartitionEntry {
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub manifest_blk: u32,
    pub nparts: u32,
    pub manifest_gen: u64,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub flags: u32,
    pub l1_count_low: u16,
    pub l0_count: u16,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub time_min: [i64; SIFT_MANIFEST_TIME_COLS],
    pub time_max: [i64; SIFT_MANIFEST_TIME_COLS],
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<SiftPartitionEntry>() == 192);

/// C-ABI mirror of `SiftColDeltaAnchor` in `src/core/f2/col_delta_anchor.h` (32 bytes).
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

/// C-ABI mirror of `SiftFfiFrame` in `src/host_pg/ffi_pg.h` (32 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
pub(crate) struct CSiftFfiFrame {
    pub prev: *mut CSiftFfiFrame,
    pub caller_cx: *mut c_void,
    pub saved_err: *mut c_void,
    pub rel: *mut c_void,
}

/// C-ABI mirror of PostgreSQL `MemoryContextCallback` (24 bytes).
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::abi::pg_types::PgMemoryContextCallback as PgMcxtCallback;

/// C-ABI mirror of `SiftChunkRef` in `src/col/f2/part/format.h` (16 bytes).
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use crate::abi::sift_types::SiftChunkRef as CSiftChunkRef;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<CSiftChunkRef>() == 16);

/// C-ABI mirror of `SiftDynStats` in `src/col/f2/dyn.h` (56 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDynStats {
    pub nrows: u32,
    pub ngranules: u32,
    pub n_distinct_keys: u32,
    pub n_subcols: u32,
    pub raw_input_bytes: u64,
    pub subcol_bytes: u64,
    pub residual_bytes: u64,
    pub blob_bytes: u64,
    pub mixed_type_subcols: u32,
    pub blob_values: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<CSiftDynStats>() == 56);

/// C-ABI mirror of `SiftDynZone` in `src/col/f2/dyn.h` (80 bytes).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDynZone {
    pub imin: i64,
    pub imax: i64,
    pub fmin: f64,
    pub fmax: f64,
    pub bloom: u64,
    pub str_min_len: u32,
    pub str_max_len: u32,
    pub n_present: u32,
    pub n_null: u32,
    pub n_int: u32,
    pub n_float: u32,
    pub n_str: u32,
    pub n_blob: u32,
    pub type_mask: u16,
    pub flags: u16,
    pub pad: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<CSiftDynZone>() == 80);

/// C-ABI mirror of `SiftDerivedPayloadRange` in `src/col/f2/derived/ledger.h` (32 bytes).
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

/// Header prefix of a pooled lookup string stored in PG memory.
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct DerivedStrHdr {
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
    pub dst: *mut c_void,
}

pub use crate::f2::storage::abi::consts::SIFT_KEY_PLAN_EMPTY;
pub const SIFT_TTL_PARTIAL: i32 = 1;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TTL_EXPIRED;

#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDLA_DIRTY_TIME0;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDLA_DIRTY_TIME1;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_PARTENTRY_TAIL_BACKED;
#[cfg(feature = "host-pg")]
pub(crate) use sift_f2_manifest::wire::SIFT_PARTENTRY_HAS_COL_DELTA;
#[cfg(feature = "host-pg")]
pub(crate) const SIFT_DICT_KIND_STR: u8 = 0;

#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_PAG_BUDGET_SLACK;
#[cfg(feature = "host-pg")]
pub(crate) use sift_f2_part::lookup::SIFT_DERIVED_LEAF_BASE;
#[cfg(feature = "host-pg")]
pub(crate) const OFF_PART_HDR_NGRANULES: usize = 48;
#[cfg(feature = "host-pg")]
pub(crate) const DERIVED_DICT_BYTES: u64 = 32u64 << 20;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SEC_LOOKUP_DEPS;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SEC_LOOKUP_RAW_CUBE;
#[cfg(feature = "host-pg")]
pub(crate) const OFF_DLPART_PREAGG: usize = 272;

#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_DERIVED_GRANULE_PAYLOAD;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_DERIVED_LOOKUP_STAMPS;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_DERIVED_UNSETTLED_DV;
#[cfg(feature = "host-pg")]
pub(crate) const OFF_LEDGER_N: usize = 264;
#[cfg(feature = "host-pg")]
pub(crate) const OFF_REC_SRC_DV_GEN: usize = 16;
#[cfg(feature = "host-pg")]
pub(crate) const OFF_REC_SRC_NDEAD: usize = 24;
#[cfg(feature = "host-pg")]
pub(crate) const OFF_REC_FLAGS: usize = 28;
#[cfg(feature = "host-pg")]
pub(crate) const SIZEOF_DERIVED_REC: usize = 384;

#[cfg(feature = "host-pg")]
pub(crate) const LOCK_EX: c_int = 2;
#[cfg(feature = "host-pg")]
pub(crate) const LOCK_NB: c_int = 4;
#[cfg(feature = "host-pg")]
pub(crate) const ESRCH: c_int = 3;
#[cfg(feature = "host-pg")]
pub(crate) const SIFT_TIER_CHUNK: u64 = 1 << 20;
#[cfg(feature = "host-pg")]
pub(crate) const SIFT_TIER_ETAG_LEN: usize = 64;
#[cfg(feature = "host-pg")]
pub(crate) const LISTING_CAP: usize = 128;
#[cfg(feature = "host-pg")]
pub(crate) const KEY_SLOT_LEN: usize = 160;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_TIER_FETCH_BATCH;
#[cfg(feature = "host-pg")]
pub(crate) const S3_PART_MIN: u64 = 16 << 20;

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn mcxt_reset_raw(cx: *mut c_void) {
    // SAFETY: forwards to PostgreSQL `MemoryContextReset`.
    unsafe { crate::pg::externs::MemoryContextReset(cx) };
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn mcxt_delete_raw(cx: *mut c_void) {
    // SAFETY: forwards to PostgreSQL `MemoryContextDelete`.
    unsafe { crate::pg::externs::MemoryContextDelete(cx) };
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn mcxt_register_cb(cx: *mut c_void, cb: *mut PgMcxtCallback) {
    // SAFETY: forwards to PostgreSQL `MemoryContextRegisterResetCallback`.
    unsafe { crate::pg::externs::MemoryContextRegisterResetCallback(cx, cb.cast()) };
}

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_ffi_frame_push(f: *mut CSiftFfiFrame, rel: *mut c_void);
    pub(crate) fn sift_ffi_frame_pop(f: *mut CSiftFfiFrame);
    pub(crate) fn AcquireExternalFD() -> bool;
    pub(crate) fn ReleaseExternalFD();
    pub(crate) fn flock(fd: c_int, op: c_int) -> c_int;

    pub(crate) fn sift_f2st_phase_visit(which: c_int);
    pub(crate) fn sift_tier_phase_visit(which: c_int);
    pub(crate) fn sift_f2_pg_next_full_xid() -> u64;
    pub(crate) fn sift_r3_tier_single_put_max() -> u64;

}
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::pg::externs::sift_pg_raise_status;

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_delete(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_host_pg_mcxt_delete(cx, err) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_reset(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_host_pg_mcxt_reset(cx, err) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sift_granule_open_part(
    rel: *mut c_void,
    part: *const c_void,
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
) -> CSiftGranuleView {
    {
        let _r = unsafe {
            crate::r3_col_ffi::gran_tramps_b::sift_granule_open_part(
                rel,
                part,
                rec,
                len,
                desc.cast(),
            )
        };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sift_part_granule_dir(
    rel: *mut c_void,
    part: *const c_void,
) -> *mut CGranuleDesc {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_granule_dir(rel, part) }).cast()
}
