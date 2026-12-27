//! Inline self-FFI cast adapters for `derived_host_ops`.

use super::*;

pub(super) use crate::f2::preagg::api::am_bridge::sift_f2c_current_mem_ctx;
#[inline]
pub(super) unsafe fn sift_derived_identity(
    base: *const c_void,
    index: *mut sift_abi::HostRel,
) -> SiftDerivedLinkHeader {
    unsafe { crate::f2::preagg::pdl_pg::derived_bind::sift_derived_identity(base.cast(), index) }
}
#[inline]
pub(super) unsafe fn sift_derived_base_close(base: *mut c_void, heap: *mut sift_abi::HostRel) {
    unsafe { crate::f2::preagg::pdl_pg::derived_bind::sift_derived_base_close(base.cast(), heap) }
}
#[inline]
pub(crate) unsafe fn sift_preagg_verdict(index: *mut sift_abi::HostRel) -> *mut c_void {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_preagg_verdict(index)).cast() }
}
#[inline]
pub(super) unsafe fn sift_preagg_verdict_certify(
    v: *mut c_void,
    cert: bool,
    stamps: *const SiftConnStamp,
) {
    unsafe {
        crate::f2::preagg::pdl_pg::preagg_core::sift_preagg_verdict_certify(v.cast(), cert, stamps)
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
        (crate::host::sift_bsort_begin_raw(cx, budget as _, limit, dedup, in_mem, Some(cmp), arg))
            .cast()
    }
}
#[inline]
pub(super) fn sift_maint_skip(reason: c_int) {
    crate::host::sift_maint_skip(reason as _)
}
#[inline]
pub(super) unsafe fn sift_compact_lineage_source_gens(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut c_void,
) {
    unsafe { crate::host::sift_compact_lineage_source_gens(rel, part, out) }
}
#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    desc: *const SiftPartDesc,
    pid: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { crate::host::sift_part_open_desc(rel, desc.cast(), pid) }
}
#[inline]
pub(super) unsafe fn sift_part_blocks(
    part: *const sift_pg_col::host::types::CSiftPart,
    n_out: *mut c_int,
) -> *mut SiftExtentC {
    unsafe { (crate::host::sift_part_blocks(part, n_out)).cast() }
}
pub(super) use crate::f2::preagg::api::build_cube::sift_part_view_section;
pub(super) use crate::f2::preagg::api::engine_v2::sift_part_section_length;
#[inline]
pub(super) unsafe fn sift_f2_inspect_free(rel: *mut sift_abi::HostRel) -> CF2Free {
    unsafe { crate::f2::preagg::common::pod_cast(crate::host::sift_f2_inspect_free(rel)) }
}
#[inline]
pub(super) unsafe fn sift_f2_reclaimable_blocks(
    rel: *mut sift_abi::HostRel,
    meta: *const CColMetaPageData,
    top: u32,
) -> u64 {
    unsafe { crate::host::sift_f2_reclaimable_blocks(rel, meta.cast(), top) }
}
#[inline]
pub(super) unsafe fn sift_fsm_tail_coarse(
    rel: *mut sift_abi::HostRel,
    hw: u32,
    nblocks: u32,
) -> CTailCoarse {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_fsm_tail_coarse(rel, hw, nblocks))
    }
}
#[inline]
pub(super) unsafe fn sift_part_move_tail_guarded(
    index: *mut sift_abi::HostRel,
    p: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const SiftExtentC,
    nto: c_int,
    guard: *mut sift_abi::HostBuildGuard,
) -> CPartMove {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_part_move_tail_guarded(
            index,
            p,
            cut,
            to.cast(),
            nto,
            guard,
        ))
    }
}
#[inline]
pub(super) unsafe fn sift_fsm_release(
    index: *mut sift_abi::HostRel,
    freed: *const SiftExtentC,
    nfreed: c_int,
    hz: u64,
) {
    unsafe { crate::host::sift_fsm_release(index, freed.cast(), nfreed, hz) }
}
#[inline]
pub(super) fn sift_pacer_defer(tier: c_int, relid: u32) -> bool {
    crate::host::sift_pacer_defer(tier as _, relid)
}
#[inline]
pub(super) unsafe fn sift_fsm_tail_shrink(
    index: *mut sift_abi::HostRel,
    aggressive: bool,
) -> CTailShrinkResult {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_fsm_tail_shrink(index, aggressive))
    }
}
#[inline]
pub(super) unsafe fn sift_f2_check_part(
    index: *mut sift_abi::HostRel,
    spec: *const c_void,
    entry: *const CPartEntry,
    desc: *const SiftPartDesc,
    granules: *mut u64,
    rows: *mut u64,
) {
    unsafe {
        crate::host::sift_f2_check_part(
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
    unsafe { crate::host::sift_manifest_any_partition(base.cast(), cb as *const c_void, arg) }
}
