//! Inline self-FFI cast adapters for `synopsis_kll`.

use super::*;

pub(super) use crate::f2::preagg::api::am_bridge::sift_f2c_current_mem_ctx;
#[inline]
pub(super) unsafe fn sift_derived_identity(
    base: *const super::super::abi::CDerivedBase,
    index: *mut sift_abi::HostRel,
) -> SiftDerivedLinkHeader {
    unsafe { crate::f2::preagg::pdl_pg::derived_bind::sift_derived_identity(base, index) }
}
#[inline]
pub(super) unsafe fn sift_host_preagg_kll_open(
    heap: *mut sift_abi::HostRel,
    indexoid: u32,
    att: i16,
    base_out: *mut *mut c_void,
    index_out: *mut *mut sift_abi::HostRel,
    binding_buf: *mut c_void,
    leaf_out: *mut c_int,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_kll_open(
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

pub(super) use crate::f2::preagg::api::engine_v2::sift_part_section_length;

pub(super) use crate::f2::preagg::api::am_bridge::sift_part_read_section_bytes;

pub(super) use crate::f2::preagg::api::am_bridge::sift_part_open_desc;

#[inline]
pub(super) unsafe fn sift_col_meta_read_tail(
    rel: *mut sift_abi::HostRel,
    tail_buf: *mut c_void,
    tail_cap: usize,
    tail_len_out: *mut usize,
) -> super::super::abi::CColMetaPageData {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_col_meta_read_tail(
            rel,
            tail_buf.cast(),
            tail_cap,
            tail_len_out,
        ))
    }
}

#[inline]
pub(super) unsafe fn sift_plan_cache_get(
    rel: *mut sift_abi::HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const c_void {
    unsafe { (crate::host::sift_plan_cache_get(rel, mcxt)).cast() }
}

#[inline]
pub(super) unsafe fn sift_plan_ensure_hydrated(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) {
    unsafe { crate::host::sift_plan_ensure_hydrated(rel, plan_p, mcxt) }
}

#[inline]
pub(super) unsafe fn sift_plan_has_l0(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> bool {
    unsafe { crate::host::sift_plan_has_l0(rel, plan_p, mcxt) }
}

#[inline]
pub(super) unsafe fn sift_agg_preagg_visible_parts(
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    plan_p: *mut *const c_void,
    att_bloom: u64,
) -> CPreaggVisibleParts {
    unsafe {
        crate::f2::preagg::common::pod_cast(crate::host::sift_agg_preagg_visible_parts(
            heap,
            base,
            snap,
            plan_p.cast(),
            att_bloom,
        ))
    }
}
