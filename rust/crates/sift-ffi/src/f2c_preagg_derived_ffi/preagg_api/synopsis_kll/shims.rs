//! Inline self-FFI cast adapters for `synopsis_kll`.

use super::*;

#[inline]
pub(super) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
pub(super) unsafe fn sift_derived_identity(
    base: *const super::super::abi::CDerivedBase,
    index: *mut c_void,
) -> SiftDerivedLinkHeader {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_bind::sift_derived_identity(
            base.cast(),
            index,
        )
    }
}
#[inline]
pub(super) unsafe fn sift_host_preagg_kll_open(
    heap: *mut c_void,
    indexoid: u32,
    att: i16,
    base_out: *mut *mut c_void,
    index_out: *mut *mut c_void,
    binding_buf: *mut c_void,
    leaf_out: *mut c_int,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_kll_open(
            heap,
            indexoid,
            att,
            base_out,
            index_out,
            binding_buf.cast(),
            leaf_out,
        )
    }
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
pub(super) unsafe fn sift_part_read_section_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes(
            rel,
            part,
            sec.cast(),
            off,
            len,
            dst,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}

#[inline]
pub(super) unsafe fn sift_col_meta_read_tail(
    rel: *mut c_void,
    tail_buf: *mut c_void,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> super::super::abi::CColMetaPageData {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_read_tail(
                rel,
                tail_buf.cast(),
                tail_cap,
                tail_len_out,
            ),
        )
    }
}

#[inline]
pub(super) unsafe fn sift_plan_cache_get(rel: *mut c_void, mcxt: *mut c_void) -> *const c_void {
    unsafe { (crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(rel, mcxt)).cast() }
}

#[inline]
pub(super) unsafe fn sift_plan_ensure_hydrated(
    rel: *mut c_void,
    plan_p: *mut *const c_void,
    mcxt: *mut c_void,
) {
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_hydrated(rel, plan_p, mcxt.cast())
    }
}

#[inline]
pub(super) unsafe fn sift_plan_has_l0(
    rel: *mut c_void,
    plan_p: *mut *const c_void,
    mcxt: *mut c_void,
) -> bool {
    unsafe { crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_has_l0(rel, plan_p, mcxt.cast()) }
}

#[inline]
pub(super) unsafe fn sift_agg_preagg_visible_parts(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    plan_p: *mut *const c_void,
    att_bloom: u64,
) -> CPreaggVisibleParts {
    unsafe {
        crate::f2c_preagg_derived_ffi::pod_cast(
            crate::f2e_f2agg_ffi::preagg_core_ffi::source::sift_agg_preagg_visible_parts(
                heap,
                base,
                snap,
                plan_p.cast(),
                att_bloom,
            ),
        )
    }
}
