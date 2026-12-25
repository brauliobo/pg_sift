//! Inline self-FFI cast adapters for `derived_host_plan`.

use super::*;

#[inline]
pub(super) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
pub(super) unsafe fn sift_host_preagg_stamp_part(
    hdr: *const crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr,
    index: *mut c_void,
    where_str: *const c_char,
    e_stamp: *const SiftConnStamp,
    l_stamp: *const SiftConnStamp,
    out: *mut SiftDerivedListPart,
) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_stamp_part(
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
pub(super) unsafe fn sift_plan_cache_get(rel: *mut c_void, cx: *mut c_void) -> *const CPlanSnapshot {
    unsafe { (crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(rel, cx)).cast() }
}

#[inline]
pub(super) unsafe fn sift_plan_ensure_hydrated(
    rel: *mut c_void,
    plan: *mut *const CPlanSnapshot,
    cx: *mut c_void,
) {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_hydrated(
            rel,
            plan.cast(),
            cx.cast(),
        )
    }
}

#[inline]
pub(super) unsafe fn sift_plan_ensure_inputs(
    rel: *mut c_void,
    plan: *mut *const CPlanSnapshot,
    cx: *mut c_void,
    flags: u64,
) {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_inputs(
            rel,
            plan.cast(),
            cx.cast(),
            flags,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_col_delta_part_att_bloom(
    base: *mut c_void,
    entry: *const CPartitionEntry,
    tv: *const CPartTailView,
    part: *const SiftPartDesc,
    vis: *mut c_void,
    ver: u64,
    att_bloom: u64,
) -> u64 {
    unsafe {
        crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_part_att_bloom(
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
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
) -> bool {
    unsafe { crate::f2b_scope_ffi::am_rt::sift_scope_am_pairs_changed_nowait(index, ledger.cast()) }
}

#[inline]
pub(super) unsafe fn sift_scope_am_plan_impact(
    heap: *mut c_void,
    base_rel: *mut c_void,
    index: *mut c_void,
    full: *const SiftDerivedLedger,
    plan: *const CPlanSnapshot,
    out: *mut CScopeImpactPlan,
) -> bool {
    unsafe {
        crate::f2b_scope_ffi::scope_io_api::sift_scope_am_plan_impact(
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
        (crate::r3_apc_ffi::bsort_cursor::sift_bsort_begin_raw(
            cx,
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
pub(super) unsafe fn sift_bsort_put_raw(bs: *mut c_void, key: u64, data: *const c_void, len: u32) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_put_raw(bs.cast(), key, data, len) }
}

#[inline]
pub(super) unsafe fn sift_bsort_finish(bs: *mut c_void) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_finish(bs.cast()) }
}

#[inline]
pub(super) unsafe fn sift_scope_am_delta_only(
    base_rel: *mut c_void,
    index: *mut c_void,
    prev: *const SiftDerivedLedger,
    plan: *const c_void,
) -> bool {
    unsafe {
        crate::f2b_scope_ffi::am_rt::sift_scope_am_delta_only(
            base_rel,
            index,
            prev.cast(),
            plan.cast(),
        )
    }
}

#[inline]
pub(super) unsafe fn sift_scope_am_replay_lineage(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    build: *mut c_void,
    superseded: *mut SiftPartDesc,
) -> bool {
    unsafe {
        crate::f2b_scope_ffi::am_rt::sift_scope_am_replay_lineage(
            heap,
            index,
            base.cast(),
            build.cast(),
            superseded,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_scope_cow_needs_repack(index: *mut c_void, part: *const SiftPartDesc) -> bool {
    unsafe { crate::f2b_scope_ffi::scope_cow_api::sift_scope_cow_needs_repack(index, part.cast()) }
}

#[inline]
pub(super) unsafe fn sift_maint_skip(reason: c_int) {
    unsafe { crate::maint_pg_ffi::runtime_loops::sift_maint_skip(reason as _) }
}

#[inline]
pub(super) unsafe fn sift_fsm_tail_shrink(index: *mut c_void, aggressive: bool) -> CTailShrinkRes {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_shrink(index, aggressive),
        )
    }
}

#[inline]
pub(super) unsafe fn sift_f2_maint_request(index: *mut c_void, kind: c_int, a: u64, b: *const c_void) -> bool {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
            index,
            kind,
            a,
            b.cast(),
        )
    }
}
