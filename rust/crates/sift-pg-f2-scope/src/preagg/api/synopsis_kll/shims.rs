use super::*;
pub(super) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
pub(super) use crate::f2::preagg::pdl::derived_bind::sift_derived_identity;
use sift_abi::handles::*;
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
        crate::f2::preagg::pdl::preagg::sift_host_preagg_kll_open(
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
pub(super) use crate::f2::preagg::api::am::{sift_part_open_desc, sift_part_read_section_bytes};
pub(super) use crate::f2::preagg::api::engine_v2::sift_part_section_length;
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
) -> *const SiftPlanSnapshot {
    unsafe { (crate::host::sift_plan_cache_get(rel, mcxt)).cast() }
}
pub(super) use crate::host::sift_plan_ensure_hydrated;
pub(super) use crate::host::sift_plan_has_l0;
#[inline]
pub(super) unsafe fn sift_agg_preagg_visible_parts(
    heap: *mut sift_abi::HostRel,
    base: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    plan_p: *mut *const SiftPlanSnapshot,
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
