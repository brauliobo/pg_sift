use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::f2::consts::SIFT_PREAGG_GLOBAL;
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::engine_v2::sift_part_section_length;
use crate::f2::preagg::common::SIFT_AM_PREAGG;
use crate::f2::preagg::common::{pod_cast, sift_bsort_begin_raw, sift_part_open_desc};
use crate::f2::preagg::part::{tail_blocks_from as sift_tail_blocks_from, tail_stream_hi as sift_tail_stream_hi};
use crate::f2::preagg::pdl::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl::derived_bind::{sift_derived_base_close, sift_derived_bind, sift_derived_identity};
use crate::f2::preagg::pdl::derived_run::{
    sift_host_derived_corrupt, sift_host_derived_crash_tail_move_post_p2, sift_host_derived_rel_nblocks,
    sift_host_derived_rel_oid,
};
use crate::f2::preagg::pdl::preagg::{sift_preagg_verdict, sift_preagg_verdict_certify};
#[cfg(feature = "testing")]
use crate::host::sift_f2_build_set_derived_parts;
use crate::host::sift_part_view_section;
use crate::host::{
    host_alloc_bytes, sift_colz_cctx_release, sift_horizon_read_unguard, sift_mem_budget_bytes, sift_mem_trim_os,
    sift_part_section, sift_worker_paced,
};
use crate::host::{
    sift_f2_step_budget, sift_maint_page_write_cost, sift_maint_step_can_write_est, sift_maint_step_spent,
};
use crate::preagg::api::abi::{CColMetaPageData, CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use crate::preagg::api::am::sift_preagg_packed_dv;
use crate::preagg::api::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use crate::preagg::derived::abi::{
    SiftConnStamp, SiftDerivedBuild, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived_maint_api::check::CCheckMetaTotals;
use crate::preagg::derived_maint_api::tail::{CPartTailInfo, CTailCoarse};
use crate::preagg::lookup::read_api::{sift_derived_list_close, sift_derived_list_open};
use crate::shared::{CPreaggGran, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::ffi::CSiftExtent;
use sift_abi::ffi::CSiftGranuleDesc;
const SKIP_HELD_SNAPSHOT: c_int = 12;
const SKIP_OLTP_PRESSURE: c_int = sift_pg_base::abi::consts::SIFT_SKIP_PACER_OLTP as c_int;
#[derive(Copy, Clone)]
struct CDerivedTailPart {
    stream: *const CSiftExtent,
    nstream: u32,
    _pad: [u8; 4],
}
use crate::shared::CPartMove;
const _: () = assert!(size_of::<CPartMove>() == 40);
const _: () = assert!(offset_of!(CPartMove, freed) == 24);
const _: () = assert!(offset_of!(CPartMove, nfreed) == 32);
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CF2Free {
    reusable_blocks: u64,
    _mid0: u64,
    quarantine_blocks: u64,
    struct_pending_blocks: u64,
    _tail: [u8; 32],
}
const _: () = assert!(size_of::<CF2Free>() == 64);
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CTailShrinkResult {
    blocks_truncated: u64,
    lock_skipped: bool,
    standby_skipped: bool,
    _pad: [u8; 6],
}
const _: () = assert!(size_of::<CTailShrinkResult>() == 16);
#[repr(C)]
#[derive(Copy, Clone)]
struct CPartEntry {
    part_id: u64,
    _rest: [u8; 184],
}
const _: () = assert!(size_of::<CPartEntry>() == 192);
#[repr(C)]
struct CollectBaseCtx {
    gens: *const u64,
    ngens: c_int,
    found: *mut bool,
    descs: *mut SiftPartDesc,
    pids: *mut u32,
}
use crate::f2::preagg::common::sift_part_granule_dir;
use crate::pg::externs::{ReadNextFullTransactionId, bms_free};
#[inline]
unsafe fn sift_manifest_read_parts(
    base: *mut sift_abi::HostRel,
    entry: *const CPartEntry,
    np: *mut c_int,
) -> *mut SiftPartDesc {
    unsafe { crate::f2::preagg::common::sift_manifest_read_parts(base, entry.cast(), np) }.cast()
}
use crate::host::sift_f2_progress_part_done;
#[inline]
pub(crate) unsafe fn sift_col_meta_read(rel: *mut sift_abi::HostRel) -> CColMetaPageData {
    unsafe { crate::f2::preagg::common::pod_cast(crate::host::sift_col_meta_read(rel)) }
}
use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;
use sift_pg_base::abi::counted::CountedArray;
/* ---- 1. DerivedOps & build guard direct struct accessors ---- */
#[inline]
pub(crate) fn sift_host_derived_ops_kind(ops: &CDerivedOps) -> c_int {
    ops.kind
}
#[inline]
pub(crate) fn sift_host_derived_ops_has_merge(ops: &CDerivedOps) -> bool {
    ops.merge_part.is_some()
}
#[inline]
pub(crate) fn sift_host_derived_ops_has_finish(ops: &CDerivedOps) -> bool {
    ops.finish.is_some()
}
#[inline]
pub(crate) fn sift_host_derived_ops_has_build(ops: &CDerivedOps) -> bool {
    ops.build.is_some()
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_parallel_ok(
    ops: &CDerivedOps,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
) -> bool {
    unsafe { ops.parallel && ops.allow_parallel.is_none_or(|f| f(spec)) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_prepare(
    ops: &CDerivedOps,
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
) -> *mut crate::preagg::api::abi::CPreaggIndexSpec {
    unsafe {
        let f = ops.prepare.unwrap_unchecked();
        f(heap.as_ptr().cast(), index.as_ptr().cast(), base.cast(), false)
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_finish(
    ops: &CDerivedOps,
    index: &sift_abi::HostRel,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    prev: Option<&SiftDerivedLedger>,
    build: *mut c_void,
) {
    unsafe {
        let f = ops.finish.unwrap_unchecked();
        f(index.as_ptr().cast(), spec, prev, build.cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_reuse_part(
    ops: &CDerivedOps,
    index: &sift_abi::HostRel,
    s: *const SiftDerivedSourcePart,
    r: *const SiftDerivedRecord,
) -> bool {
    unsafe {
        let f = ops.reuse_part.unwrap_unchecked();
        f(index.as_ptr().cast(), s, r)
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_check_source(
    ops: &CDerivedOps,
    index: &sift_abi::HostRel,
    base: *const u8,
    r: *const SiftDerivedRecord,
    v: *mut c_void,
) -> bool {
    unsafe {
        match ops.check_source {
            Some(f) => f(index.as_ptr().cast(), base.cast(), r, v),
            None => true,
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_reuse_check(
    ops: &CDerivedOps,
    index: &sift_abi::HostRel,
    s: *const SiftDerivedSourcePart,
    r: *const SiftDerivedRecord,
    v: *mut c_void,
) -> bool {
    unsafe {
        sift_host_derived_ops_reuse_part(ops, index, s, r)
            && sift_host_derived_ops_check_source(ops, index, ptr::null(), r, v)
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_refresh_needed(
    ops: &CDerivedOps,
    base_rel: Option<&sift_abi::HostRel>,
    index: &sift_abi::HostRel,
    prev: &SiftDerivedLedger,
    for_refresh: bool,
) -> bool {
    unsafe {
        match ops.refresh_needed {
            Some(f) => f(
                base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                index.as_ptr().cast(),
                prev,
                for_refresh,
            ),
            None => false,
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_ops_call_build(
    ops: &CDerivedOps,
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
    old: Option<&SiftDerivedLedger>,
    plan: *const sift_pg_sys::pg::Plan,
    build: *mut c_void,
    info: *const sift_abi::PgIndexInfo,
    cap: u64,
) -> c_int {
    unsafe {
        let f = ops.build.unwrap_unchecked();
        f(heap.as_ptr().cast(), index.as_ptr().cast(), base.cast(), old, plan.cast(), build, info.cast(), cap)
    }
}
pub(crate) unsafe fn sift_host_derived_ops_merge_or_build(
    ops: &CDerivedOps,
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    s: *const SiftDerivedSourcePart,
    previous: Option<&SiftDerivedLedger>,
    build: *mut c_void,
) -> bool {
    unsafe {
        let merged = match ops.merge_part {
            Some(m) => m(heap.as_ptr().cast(), index.as_ptr().cast(), base.cast(), spec, s, previous, build.cast()),
            None => false,
        };
        if !merged {
            let b = ops.build_part.unwrap_unchecked();
            b(heap.as_ptr().cast(), index.as_ptr().cast(), base.cast(), spec, s, build.cast());
        }
        merged
    }
}
pub(crate) unsafe fn sift_host_derived_ops_build_or_merge_one(
    ops: &CDerivedOps,
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    s: *const SiftDerivedSourcePart,
    previous: Option<&SiftDerivedLedger>,
    build: *mut SiftDerivedBuild<'_>,
    dirty: CountedArray<u64>,
    building: bool,
) -> bool {
    unsafe {
        let bp = build;
        (*bp).plan_dirty = dirty;
        let merged = if !building {
            match ops.merge_part {
                Some(m) => m(heap.as_ptr().cast(), index.as_ptr().cast(), base.cast(), spec, s, previous, bp),
                None => false,
            }
        } else {
            false
        };
        if !merged {
            let b = ops.build_part.unwrap_unchecked();
            b(heap.as_ptr().cast(), index.as_ptr().cast(), base.cast(), spec, s, bp);
        }
        (*bp).plan_dirty = CountedArray::default();
        merged
    }
}
#[inline]
pub(crate) fn sift_host_derived_alloc_build<'a>() -> *mut SiftDerivedBuild<'a> {
    unsafe { host_alloc_bytes(size_of::<SiftDerivedBuild<'_>>(), true).cast() }
}
/* ---- 2. Misc direct wrappers ---- */
#[inline]
pub(crate) unsafe fn sift_host_derived_pstrdup(s: *const core::ffi::c_char) -> *mut core::ffi::c_char {
    unsafe {
        crate::pg::pg_try_call(|| crate::pg::externs::MemoryContextStrdup(crate::pg::externs::CurrentMemoryContext, s))
            .unwrap_or(ptr::null_mut())
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_base_rel(base: *const CDerivedBase) -> *mut c_void {
    if base.is_null() {
        return ptr::null_mut();
    }
    unsafe { (*base).rel.cast() }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_base_has_rel(base: *const u8) -> bool {
    unsafe { !sift_host_derived_base_rel(base.cast()).is_null() }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_identity(
    base: *const u8,
    index: Option<&sift_abi::HostRel>,
    out: &mut SiftDerivedLinkHeader,
) {
    unsafe { *out = sift_derived_identity(base.cast(), index.map_or(::core::ptr::null_mut(), |r| r.as_ptr())) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_bind_open(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base_buf: *mut CDerivedBase,
) -> *mut c_void {
    unsafe {
        let b = sift_derived_bind(heap.as_ptr(), index.as_ptr());
        *base_buf = b;
        b.rel.cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_bind_cleanup(heap: &sift_abi::HostRel, base_buf: *mut CDerivedBase) {
    unsafe {
        sift_derived_base_close(base_buf.cast(), heap.as_ptr());
        let b = &*base_buf;
        sift_pg_base::guard::free_opt(b.leaf);
        bms_free(b.required.cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_preagg_verdict(index: Option<&sift_abi::HostRel>) -> *mut c_void {
    unsafe { sift_preagg_verdict(index).cast() }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_preagg_verdict_certify(
    v: *mut c_void,
    cert: bool,
    stamps: *const SiftConnStamp,
) {
    unsafe { sift_preagg_verdict_certify(v.cast(), cert, stamps) }
}
#[inline]
pub(crate) fn sift_host_derived_maint_budget_div(div: c_int) -> usize {
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / (div as usize)
}
#[inline]
pub(crate) fn sift_host_derived_bsort_begin(budget: usize) -> *mut c_void {
    unsafe {
        sift_bsort_begin_raw(
            sift_f2c_current_mem_ctx().cast(),
            budget,
            -1,
            false,
            false,
            crate::host::sift_bsort_bytes_cmp,
            ptr::null_mut(),
        )
    }
}
#[inline]
pub(crate) fn sift_host_derived_step_budget_spent() -> bool {
    sift_maint_step_spent(sift_f2_step_budget())
}
#[inline]
pub(crate) unsafe fn sift_host_derived_maint_can_write_pages(index: Option<&sift_abi::HostRel>, pages: u64) -> bool {
    unsafe {
        sift_maint_step_can_write_est(
            sift_f2_step_budget(),
            sift_maint_page_write_cost(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), pages),
            false,
        )
    }
}
#[inline]
pub(crate) fn sift_host_derived_spec_is_global(ops: &CDerivedOps, spec: &CPreaggIndexSpec) -> bool {
    ops.kind == SIFT_AM_PREAGG && spec.granularity == SIFT_PREAGG_GLOBAL
}
#[inline]
pub(crate) fn sift_host_derived_maint_skip_snapshot() {
    crate::host::sift_maint_skip(SKIP_HELD_SNAPSHOT as _)
}
pub(crate) use crate::host::sift_f2_pace_pay as sift_host_derived_vac_pace_pay;
#[inline]
pub(crate) fn sift_host_derived_trim_part_scratch() {
    sift_colz_cctx_release();
    sift_mem_trim_os();
}
pub(crate) use crate::host::sift_progress_subphase as sift_host_derived_progress_subphase;
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_part_done(index: *mut sift_abi::HostRel, nrows: u64) {
    unsafe { sift_f2_progress_part_done(&*index, nrows) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) unsafe fn sift_host_derived_set_build_parts_test(n: c_int, build: *const c_void) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_f2_build_set_derived_parts(n, (*build.cast::<SiftDerivedBuild<'_>>()).guard.part_count());
    }
    #[cfg(not(feature = "testing"))]
    let _ = (n, build);
}
mod check_tail;
pub(crate) use crate::preagg::derived_run::check_tail::*;

sift_pg_base::from_zeros!(CPartEntry);
