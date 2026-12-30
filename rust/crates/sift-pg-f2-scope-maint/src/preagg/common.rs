pub(crate) use crate::f2::consts::{
    F2C_PV_ELIDE, F2C_PV_ELIDE_CHILDREN, F2C_PV_ELIDE_GRANULE, F2C_PV_ELIDE_GROUP_END,
    F2C_PV_ELIDE_SAME_REFS, F2C_PV_LDEP_BLOOM, F2C_PV_LDEP_GRAN_FINISH, F2C_PV_LDEP_INTERSECT,
    F2C_PV_LDEP_MAP_HASH, F2C_PV_LDEP_RANGE_OVERLAP, F2C_PV_LDEP_SORT_UNIQUE,
    F2C_PV_LDEP_V2_CONTAINS, F2C_PV_LDEP_V2_POOL_PARSE, F2C_PV_LDEP_V2_POOLED_VAL,
    F2C_PV_LDEP_V2_VALIDATE, F2C_PV_LDEP_VEC_PUSH, F2C_PV_SOA_BINS_PICK, F2C_PV_SOA_BINS_TRACK,
    F2C_PV_SOA_PACK_BINS, F2C_PV_SOA_PACK_FACT, F2C_PV_SOA_PUT_MEAS_HEAD,
};
#[cfg(feature = "testing")]
pub(crate) use crate::f2::consts::{
    F2C_PV_SOA_GET_MEAS_HEAD, F2C_PV_SOA_UNPACK_BINS, F2C_PV_SOA_UNPACK_FACT,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) fn host_err_from_buf(
    st: sift_abi::SiftStatus,
    eb: &sift_abi::SiftErrBuf,
) -> sift_host::SiftError {
    let n = (eb.msg_len as usize).min(eb.msg.len());
    let msg = core::str::from_utf8(&eb.msg[..n])
        .unwrap_or("host callback error")
        .to_owned();
    if st == sift_abi::SiftStatus::ErrCorruptIndex {
        sift_host::SiftError::corrupt_index(msg)
    } else {
        sift_host::SiftError::invalid(msg)
    }
}
#[inline]
pub(crate) fn try_host_status(
    f: impl FnOnce(*mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<(), sift_host::SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let rc = f(&mut eb);
    rc.into_result().map_err(|err| host_err_from_buf(err, &eb))
}
#[inline]
pub(crate) unsafe fn host_alloc_array<T>(n: usize, zeroed: bool) -> *mut T {
    unsafe {
        sift_pg_f2_storage::storage::common::host_alloc_bytes(n.max(1) * size_of::<T>(), zeroed)
            .cast::<T>()
    }
}
#[inline]
pub(crate) unsafe fn read_pod<T: Default>(src: *const u8) -> T {
    let mut out = T::default();
    unsafe { sift_pg_base::guard::copy_opt(src, (&raw mut out).cast::<u8>(), size_of::<T>()) };
    out
}
#[inline]
pub(crate) unsafe fn write_pod_and_tail<'a, H, T>(
    buf: *mut u8,
    hdr: &H,
    count: usize,
) -> &'a mut [T] {
    unsafe {
        sift_pg_base::guard::copy_opt(core::ptr::from_ref(hdr).cast::<u8>(), buf, size_of::<H>());
        {
            let ptr: *mut T = buf.add(size_of::<H>()).cast();
            sift_pg_base::guard::opt_slice_mut(ptr, count)
        }
    }
}
#[inline]
pub(crate) fn hash_insert_unique(seen: &mut [u64], mut h: u64) -> bool {
    h |= 1;
    let mask = seen.len() - 1;
    let mut at = (h as usize) & mask;
    while seen[at] != 0 && seen[at] != h {
        at = (at + 1) & mask;
    }
    if seen[at] == 0 {
        seen[at] = h;
        true
    } else {
        false
    }
}
#[inline]
pub(crate) unsafe fn read_sec_pod<T: Default>(sec: *const c_void, len: u64) -> Option<T> {
    if sec.is_null() || (len as usize) < size_of::<T>() {
        return None;
    }
    Some(unsafe { read_pod(sec.cast::<u8>()) })
}
#[cfg(feature = "testing")]
pub use sift_pg_f2_storage::host::{SiftPreaggReadStats, SiftPreaggRefreshStats};
#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftPreaggRefreshStats>() == 24 * 8);
#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftPreaggReadStats>() == 24 * 8);
unsafe extern "C" {
    pub(crate) static sift_format_24_compat: c_int;
    pub fn sift_f2c_phase_visit(which: c_int);
}
#[cfg(feature = "testing")]
#[inline]
pub fn f2c_phase_visit(which: c_int) {
    unsafe { sift_f2c_phase_visit(which) };
}
#[cfg(not(feature = "testing"))]
#[inline]
pub fn f2c_phase_visit(_which: c_int) {}
#[inline]
pub fn format_24_ext_write_allowed() -> bool {
    unsafe {
        sift_format_version >= 4 && sift_format_write_ceiling >= 4 && sift_format_24_compat >= 1
    }
}
/// Converts between two identical-size `#[repr(C)]` mirrors of the same C struct without `transmute`.
#[inline]
pub(crate) fn pod_cast<A, B>(v: A) -> B {
    const { assert!(size_of::<A>() == size_of::<B>()) };
    let md = core::mem::ManuallyDrop::new(v);
    unsafe { ptr::read(ptr::from_ref(&*md).cast::<B>()) }
}
pub use crate::pg::server::{MemoryContextAlloc, MemoryContextAllocZero, bms_add_member};
unsafe extern "C" {
    pub fn sift_manifest_read_parts(
        a0: *mut sift_abi::HostRel,
        a1: *const sift_abi::handles::SiftPartitionEntry,
        a2: *mut core::ffi::c_int,
    ) -> *mut core::ffi::c_void;
}
pub unsafe fn sift_uncommitted_guard_track_part(
    a0: *mut sift_abi::HostBuildGuard,
    a1: *const core::ffi::c_void,
    a2: u32,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |eb| {
            crate::host::sift_rs_uncommitted_guard_track_part(a0.cast(), a1.cast(), a2, eb)
        });
    }
}
pub unsafe fn sift_col_delta_part_map_free(source: *mut sift_abi::handles::SiftColDeltaPartMap) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |eb| {
            crate::host::sift_rs_col_delta_part_map_free(source.cast(), eb)
        });
    }
}
pub use crate::abi::externs::MemoryContextDelete;
#[cfg(feature = "testing")]
pub use crate::host::sift_part_read_granule;
pub use crate::host::{
    sift_granule_chunk_len, sift_granule_f8, sift_granule_ints, sift_granule_strs,
    sift_part_dict_load,
};
pub use crate::pg::externs::{
    MemoryContextMemAllocated, MemoryContextRegisterResetCallback, MemoryContextReset,
    UnlockRelationOid, UnregisterSnapshot, bms_is_member, bms_next_member, index_close,
    sift_crc32c, sift_manifest_new_gen,
};
#[inline]
pub unsafe fn sift_part_granule_dir(
    a0: *mut sift_abi::HostRel,
    a1: *const sift_pg_col::host::types::CSiftPart,
) -> *const sift_abi::ffi::CSiftGranuleDesc {
    unsafe {
        crate::host::sift_part_granule_dir(a0, a1)
            .cast_const()
            .cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::shared::SiftPartDesc,
    part_id: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { crate::host::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
pub(crate) unsafe fn sift_dv_read(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::shared::SiftPartDesc,
    part_id: u32,
    grows: *const u16,
) -> *mut crate::shared::CDv {
    unsafe { crate::host::sift_dv_read(rel, desc.cast(), part_id, grows) }
}
#[inline]
pub(crate) unsafe fn sift_part_write(
    rel: *mut sift_abi::HostRel,
    part_in: *const crate::shared::CPartIn,
) -> crate::shared::SiftPartDesc {
    unsafe { pod_cast(crate::host::sift_part_write(rel, part_in.cast())) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_begin_raw(
    cx: *mut c_void,
    budget: usize,
    limit: i64,
    dedup: bool,
    in_mem: bool,
    cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::host::sift_bsort_begin_raw(
            cx.cast(),
            budget as _,
            limit,
            dedup,
            in_mem,
            Some(cmp),
            arg,
        )
        .cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_bsort_put_raw(
    bs: *mut sift_abi::handles::SiftBlockSort,
    key: u64,
    data: *const u8,
    len: u32,
) {
    unsafe { crate::host::sift_bsort_put_raw(bs.cast(), key, data.cast(), len) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_finish(bs: *mut sift_abi::handles::SiftBlockSort) {
    unsafe { crate::host::sift_bsort_finish(bs.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_next_raw(
    bs: *mut sift_abi::handles::SiftBlockSort,
    data: *mut *const u8,
    len: *mut u32,
) -> bool {
    unsafe { crate::host::sift_bsort_next_raw(bs.cast(), data, len) }
}
#[inline]
pub(crate) unsafe fn sift_plan_cache_get<T>(
    rel: *mut sift_abi::HostRel,
    cx: *mut sift_abi::HostMemCtx,
) -> *const T {
    unsafe { crate::host::sift_plan_cache_get(rel, cx).cast() }
}
#[inline]
pub unsafe fn sift_part_read_granule_into(
    a0: *mut sift_abi::HostRel,
    a1: *const sift_abi::handles::SiftPart,
    a2: u32,
    a3: *const bool,
    a4: *const core::ffi::c_void,
    a5: *mut core::ffi::c_char,
) {
    unsafe {
        crate::host::sift_part_read_granule_into(a0, a1.cast(), a2, a3, a4.cast(), a5.cast())
    };
}
pub use crate::abi::consts::ACCESS_SHARE_LOCK;
pub use crate::f2::consts::DERIVED_DICT_BYTES;
pub const DERIVED_LOOKUP_HEAP_PAGES: u32 = 1024;
pub use crate::f2::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
pub const GUARD_ARMED_OFF: usize = 1392;
pub use crate::abi::consts::NO_LOCK;
pub use crate::f2::consts::SIFT_AM_PREAGG;
pub const SIFT_AM_PROJ: core::ffi::c_int = 5;
pub use crate::f2::consts::{SIFT_AM_SCOPE, SIFT_CLNG_GRANULE_CONCAT};
pub const SIFT_CLNG_GRANULE_MAP: u32 = 1u32 << 1;
pub use crate::f2::consts::SIFT_CLNG_GRAN_EXACT;
pub const SIFT_DDEFER_BUDGET: u16 = 1u16 << 0;
pub const SIFT_DDEFER_LOCK_WAITER: u16 = 2;
pub use crate::f2::consts::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BUILDING,
};
pub const SIFT_DERIVED_CONTRIB_GEN_BASE: u64 = 1u64 << 62;
pub const SIFT_DERIVED_DETACHED: u8 = 3;
pub const SIFT_DERIVED_DIAG_HAS_DIRTY: u16 = 1u16 << 0;
pub use crate::f2::consts::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_DERIVED_LIST_BYPASS_ONLY,
};
pub const SIFT_DERIVED_LIST_REFS: u16 = 2;
pub const SIFT_DERIVED_LOOKUP_REFS: u32 = 128;
pub const SIFT_DERIVED_PART_ID: u32 = 1;
pub use crate::f2::consts::{
    SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_READY, SIFT_DERIVED_RETAINED,
    SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_DICT_KIND_STR,
};
pub const SIFT_DPART_LINEAGE: core::ffi::c_int = 4;
pub const SIFT_DPART_REBUILD: core::ffi::c_int = 5;
pub const SIFT_DREBUILD_COL_DELTA: u16 = 8;
pub const SIFT_DREBUILD_DICT_OR_META: u16 = 64;
pub const SIFT_DREBUILD_DV: u16 = 2;
pub const SIFT_DREBUILD_LINEAGE: u16 = 32;
pub const SIFT_DREBUILD_UNSETTLED_DV: u16 = 4;
pub const SIFT_DTRIG_MANUAL: core::ffi::c_int = 5;
pub const SIFT_F21_PREAGG_GRANULE_DIR: u64 = 131_072;
pub const SIFT_F21_PREAGG_GRANULE_RANGES: u64 = 1_048_576;
pub const SIFT_F23_DERIVED_DIR_V3: u64 = 1_073_741_824;
pub const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 137_438_953_472;
pub const SIFT_F25_DERIVED_EPOCH_TREE: u64 = 576_460_752_303_423_488;
pub use crate::f2::consts::SIFT_F2_HOST_TABLE;
pub const SIFT_FSM_QUEUE_CAP: usize = 505;
pub const SIFT_LDEP_HDR_HAS_RDEP: u16 = 1u16 << 2;
pub const SIFT_LOOKUP_BUSY: core::ffi::c_int = 1;
pub const SIFT_LOOKUP_OK: core::ffi::c_int = 0;
pub const SIFT_LOOKUP_SNAPSHOT: core::ffi::c_int = 5;
pub use crate::f2::consts::SIFT_MEM_MAX_BLOCK;
pub const SIFT_MLU_CLEAN: core::ffi::c_int = 0;
pub const SIFT_MLU_DIRTY: core::ffi::c_int = 2;
pub const SIFT_MLU_ROUTE_ONLY: core::ffi::c_int = 1;
pub const SIFT_MLU_UNUSABLE: core::ffi::c_int = 3;
pub use crate::f2::consts::{SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE};
pub const SIFT_PAG_COND_VERSION: u16 = 1;
pub const SIFT_PAG_HAS_PACKED_DIST: u32 = 1u32 << 3;
#[cfg(feature = "testing")]
pub use crate::f2::consts::SIFT_PAG_NBINS;
pub const SIFT_PCOND_EQ: u8 = 1;
pub const SIFT_PCOND_ISNULL: u8 = 7;
pub const SIFT_PCOND_NOTNULL: u8 = 8;
pub const SIFT_PCOND_VAL_I64: u8 = 1;
pub use crate::f2::consts::{
    SIFT_PDIM_MONTH, SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64,
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
    SIFT_PREAGG_PART, SIFT_ROCOMPAT_SCOPE_BASE_ROWS, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED,
};
pub use sift_pg_f2_storage::host::SIFT_PREAGG_MAX_SKETCHES;
pub const SIFT_STAT_PREAGG_DICT_SORT_VALUES: core::ffi::c_int = 34;
pub const SPM_COUNT: core::ffi::c_int = 1;
pub const SPM_COUNT_DISTINCT: core::ffi::c_int = 6;
pub const SPM_COUNT_STAR: core::ffi::c_int = 0;
pub const SPM_MAX: core::ffi::c_int = 5;
pub const SPM_MIN: core::ffi::c_int = 4;
pub const STR_POOL_BYTES: usize = 16 << 20;
pub const UNCOMMITTED_GUARD_BYTES: usize = 1400;
pub use crate::abi::pg_types::PgMemoryContextCallback as PgMcxtCallback;
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct SiftDerivedPgIoCtxC {
    pub index: *mut sift_abi::HostRel,
    pub guard: *mut core::ffi::c_void,
}
pub use sift_pg_f2_storage::host::SiftPreaggSketchSpec;
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedLeafInput {
    pub pruned: bool,
    pub has_derived: bool,
    pub live_enabled: bool,
    pub has_prior_cd: bool,
    pub cd_matches: bool,
    pub prior_cd_ready: bool,
    pub has_col_delta: bool,
    pub has_dv_delta: bool,
    pub baseline_valid: bool,
    pub has_rel_edit: bool,
    pub delta_bounded: bool,
}
#[inline]
pub const fn sift_derived_classify_leaf(inp: &CSiftDerivedLeafInput) -> u32 {
    if inp.pruned {
        return 4;
    }
    if !inp.has_derived {
        return 3;
    }
    if !inp.has_col_delta
        && !inp.has_dv_delta
        && !inp.has_rel_edit
        && (!inp.has_prior_cd || inp.cd_matches)
    {
        return crate::f2::consts::SIFT_COV_DIRECT;
    }
    if !inp.live_enabled || !inp.baseline_valid || !inp.delta_bounded {
        return crate::f2::consts::SIFT_COV_REFOLD;
    }
    if inp.has_prior_cd && (!inp.cd_matches || inp.has_dv_delta) && !inp.prior_cd_ready {
        return crate::f2::consts::SIFT_COV_REFOLD;
    }
    crate::f2::consts::SIFT_COV_CORRECT
}
pub(crate) use sift_pg_f2_storage::host::{sift_format_version, sift_format_write_ceiling};
#[cfg(feature = "testing")]
pub(crate) use sift_pg_f2_storage::host::{sift_preagg_read_stats, sift_preagg_refresh_stats};
