use super::*;
pub(super) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use sift_abi::handles::{SiftBlockSort, SiftTblVis};
#[inline]
pub(super) unsafe fn sift_host_preagg_stamp_part(
    hdr: *const crate::shared::CDerivedListHdr,
    index: *mut sift_abi::HostRel,
    where_str: *const c_char,
    e_stamp: *const SiftConnStamp,
    l_stamp: *const SiftConnStamp,
    out: *mut SiftDerivedListPart,
) {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_stamp_part(
            hdr.cast(),
            index,
            where_str,
            e_stamp,
            l_stamp,
            out,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_plan_cache_get(
    rel: *mut sift_abi::HostRel,
    cx: *mut sift_abi::HostMemCtx,
) -> *const CPlanSnapshot {
    unsafe { (crate::host::sift_plan_cache_get(rel, cx)).cast() }
}
#[inline]
pub(super) unsafe fn sift_plan_ensure_hydrated(
    rel: *mut sift_abi::HostRel,
    plan: *mut *const CPlanSnapshot,
    cx: *mut sift_abi::HostMemCtx,
) {
    unsafe { crate::host::sift_plan_ensure_hydrated(rel, plan.cast(), cx) }
}
#[inline]
pub(super) unsafe fn sift_plan_ensure_inputs(
    rel: *mut sift_abi::HostRel,
    plan: *mut *const CPlanSnapshot,
    cx: *mut sift_abi::HostMemCtx,
    flags: u64,
) {
    unsafe { crate::host::sift_plan_ensure_inputs(rel, plan.cast(), cx, flags) }
}
#[inline]
pub(super) unsafe fn sift_col_delta_part_att_bloom(
    base: *mut sift_abi::HostRel,
    entry: *const CPartitionEntry,
    tv: *const CPartTailView,
    part: *const SiftPartDesc,
    vis: *mut SiftTblVis,
    ver: u64,
    att_bloom: u64,
) -> u64 {
    unsafe {
        crate::host::sift_col_delta_part_att_bloom(
            base,
            entry.cast(),
            tv.cast(),
            part.cast(),
            vis,
            ver,
            att_bloom,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_scope_am_pairs_changed_nowait(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
) -> bool {
    unsafe {
        crate::f2::scope::store::am_rt::sift_scope_am_pairs_changed_nowait(index, ledger.cast())
    }
}
#[inline]
pub(super) unsafe fn sift_scope_am_plan_impact(
    heap: *mut sift_abi::HostRel,
    base_rel: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    full: *const SiftDerivedLedger,
    plan: *const CPlanSnapshot,
    out: *mut CScopeImpactPlan,
) -> bool {
    unsafe {
        crate::f2::scope::store::io_api::sift_scope_am_plan_impact(
            heap,
            base_rel,
            index,
            full.cast(),
            plan.cast(),
            out.cast(),
        )
    }
}
#[inline]
pub(super) unsafe fn sift_bsort_begin_raw(
    cx: *mut c_void,
    budget: usize,
    limit: i64,
    dedup: bool,
    in_mem: bool,
    cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        (crate::host::sift_bsort_begin_raw(
            cx.cast(),
            budget as _,
            limit,
            dedup,
            in_mem,
            Some(cmp),
            arg,
        ))
        .cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_bsort_put_raw(
    bs: *mut SiftBlockSort,
    key: u64,
    data: *const u8,
    len: u32,
) {
    unsafe { crate::host::sift_bsort_put_raw(bs.cast(), key, data.cast(), len) }
}
#[inline]
pub(crate) unsafe fn sift_bsort_finish(bs: *mut SiftBlockSort) {
    unsafe { crate::host::sift_bsort_finish(bs.cast()) }
}
#[inline]
pub(super) unsafe fn sift_scope_am_delta_only(
    base_rel: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    prev: *const SiftDerivedLedger,
    plan: *const sift_abi::handles::Plan,
) -> bool {
    unsafe {
        crate::f2::scope::store::am_rt::sift_scope_am_delta_only(
            base_rel,
            index,
            prev.cast(),
            plan.cast(),
        )
    }
}
#[inline]
pub(super) unsafe fn sift_scope_am_replay_lineage(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    build: *mut c_void,
    superseded: *mut SiftPartDesc,
) -> bool {
    unsafe {
        crate::f2::scope::store::am_rt::sift_scope_am_replay_lineage(
            heap,
            index,
            base.cast(),
            build.cast(),
            superseded,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_scope_cow_needs_repack(
    index: *mut sift_abi::HostRel,
    part: *const SiftPartDesc,
) -> bool {
    unsafe { crate::f2::scope::store::cow::api::sift_scope_cow_needs_repack(index, part.cast()) }
}
#[inline]
pub(super) fn sift_maint_skip(reason: c_int) {
    crate::host::sift_maint_skip(reason as _)
}
#[inline]
pub(super) unsafe fn sift_fsm_tail_shrink(
    index: *mut sift_abi::HostRel,
    aggressive: bool,
) -> CTailShrinkRes {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_fsm_tail_shrink(index, aggressive))
    }
}
#[inline]
pub(super) unsafe fn sift_f2_maint_request(
    index: *mut sift_abi::HostRel,
    kind: c_int,
    a: u64,
    b: *const u8,
) -> bool {
    unsafe { crate::host::sift_f2_maint_request(index, kind, a, b.cast()) }
}
