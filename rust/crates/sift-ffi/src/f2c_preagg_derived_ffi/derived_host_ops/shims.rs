//! Inline self-FFI cast adapters for `derived_host_ops`.

use super::*;

#[inline]
pub(super) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
pub(super) unsafe fn sift_derived_identity(base: *const c_void, index: *mut c_void) -> SiftDerivedLinkHeader {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_bind::sift_derived_identity(
            base.cast(),
            index,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_derived_base_close(base: *mut c_void, heap: *mut c_void) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_bind::sift_derived_base_close(
            base.cast(),
            heap,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_preagg_verdict(index: *mut c_void) -> *mut c_void {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_verdict(index)).cast()
    }
}
#[inline]
pub(super) unsafe fn sift_preagg_verdict_certify(v: *mut c_void, cert: bool, stamps: *const SiftConnStamp) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_preagg_verdict_certify(
            v.cast(),
            cert,
            stamps,
        )
    }
}
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_set_derived_parts;
use crate::maint_pg_ffi::pace_crash::sift_f2_pace_pay;
use crate::maint_pg_ffi::pace_crash::sift_f2_step_budget;
use crate::maint_pg_ffi::runtime_loops::sift_maint_page_write_cost;
use crate::maint_pg_ffi::runtime_loops::sift_maint_step_can_write_est;
use crate::maint_pg_ffi::runtime_loops::sift_maint_step_spent;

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
pub(super) unsafe fn sift_maint_skip(reason: c_int) {
    unsafe { crate::maint_pg_ffi::runtime_loops::sift_maint_skip(reason as _) }
}
#[inline]
pub(super) unsafe fn sift_compact_lineage_source_gens(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_source_gens(rel, part.cast(), out)
    }
}
#[inline]
pub(super) unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    pid: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), pid) }
}
#[inline]
pub(super) unsafe fn sift_part_blocks(part: *const c_void, n_out: *mut c_int) -> *mut SiftExtentC {
    unsafe { (crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_blocks(part, n_out)).cast() }
}
#[inline]
pub(super) unsafe fn sift_part_view_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> *const c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_view_section(rel, part, sec.cast()) }
}
#[inline]
pub(super) unsafe fn sift_part_section_length(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> u64 {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_section_length(rel, part, sec.cast())
    }
}
#[inline]
pub(super) unsafe fn sift_f2_inspect_free(rel: *mut c_void) -> CF2Free {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::f2_fsm_manifest_ffi::f2_rt_inspect::sift_f2_inspect_free(rel),
        )
    }
}
#[inline]
pub(super) unsafe fn sift_f2_reclaimable_blocks(
    rel: *mut c_void,
    meta: *const CColMetaPageData,
    top: u32,
) -> u64 {
    unsafe {
        crate::f2d_storage_ffi::f2_tail_ffi::rehome::sift_f2_reclaimable_blocks(
            rel,
            meta.cast(),
            top,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_fsm_tail_coarse(rel: *mut c_void, hw: u32, nblocks: u32) -> CTailCoarse {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_coarse(rel, hw, nblocks),
        )
    }
}
#[inline]
pub(super) unsafe fn sift_part_move_tail_guarded(
    index: *mut c_void,
    p: *const c_void,
    cut: u32,
    to: *const SiftExtentC,
    nto: c_int,
    guard: *mut c_void,
) -> CPartMove {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_move_tail_guarded(
                index,
                p,
                cut,
                to.cast(),
                nto,
                guard,
            ),
        )
    }
}
#[inline]
pub(super) unsafe fn sift_fsm_release(index: *mut c_void, freed: *const SiftExtentC, nfreed: c_int, hz: u64) {
    unsafe {
        crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_release(
            index,
            freed.cast(),
            nfreed,
            hz,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_pacer_defer(tier: c_int, relid: u32) -> bool {
    unsafe { crate::maint_pg_ffi::pacer::sift_pacer_defer(tier as _, relid) }
}
#[inline]
pub(super) unsafe fn sift_fsm_tail_shrink(index: *mut c_void, aggressive: bool) -> CTailShrinkResult {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_shrink(index, aggressive),
        )
    }
}
#[inline]
pub(super) unsafe fn sift_f2_check_part(
    index: *mut c_void,
    spec: *const c_void,
    entry: *const CPartEntry,
    desc: *const SiftPartDesc,
    granules: *mut u64,
    rows: *mut u64,
) {
    unsafe {
        crate::f2d_storage_ffi::f2_check_ffi::sift_f2_check_part(
            index,
            spec.cast(),
            entry.cast(),
            desc.cast(),
            granules,
            rows,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_manifest_any_partition(
    base: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const CPartEntry, *mut c_void) -> bool,
    arg: *mut c_void,
) -> bool {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_any_partition(
            base,
            cb as *const c_void,
            arg,
        )
    }
}
