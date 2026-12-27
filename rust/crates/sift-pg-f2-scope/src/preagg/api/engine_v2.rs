use super::super::decl::SiftPreaggDecl;
use super::super::distinct::SiftDictEnc;
use super::super::plan::{SiftColIn, SiftPreaggPlan};
use super::super::soa_pack::SiftPreaggGranNulls;
use super::CPreaggSectionOpener;
pub use super::stream_img::*;
use crate::f2::consts::{
    SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT, SIFT_PAG_HAS_MULTIKEY, SIFT_PDIST_PATCHED,
};
pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::{SIFT_PAG_HAS_PACKED_DIST, SIFT_PMEAS_F4};
pub(super) use crate::f2::preagg::part::{
    part_buf_reserve as sift_part_buf_reserve, pg_memctx_switch as MemoryContextSwitchTo,
    preagg_budget_add_granule as sift_preagg_budget_add_granule,
    sift_host_stat_add as sift_stat_add,
};
#[cfg(feature = "testing")]
pub(crate) use crate::f2::preagg::pdl::preagg::sift_host_preagg_set_cancel_pending;
pub(crate) use crate::host::sift_part_section_length;
use crate::host::{
    sift_part_section, sift_rs_preagg_cube_skipped_grans, sift_rs_preagg_dist_span_read,
    sift_rs_preagg_gran_dist_batch_read, sift_rs_preagg_gran_exceeds_budget,
    sift_rs_preagg_gran_nulls_read, sift_rs_preagg_gran_read, sift_rs_preagg_gran_wire_len,
    sift_rs_preagg_part_open_embedded, sift_rs_preagg_v2_add_selected,
    sift_rs_preagg_v2_copy_granule, sift_rs_preagg_v2_finish_ng, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_join, sift_rs_preagg_v2_remap_images, sift_rs_preagg_v2_skip_granule,
};
use crate::shared::{CPreaggBudget, CPreaggBuild, CPreaggGran, CPreaggPart, pg_rs_seg_call};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;
use sift_pg_base::pg::frame::pg_result;
unsafe extern "C" {
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub static mut sift_test_preagg_cancel_runs: c_int;
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_engine_probes: i64;
}
pub(super) use crate::f2::preagg::common::PgMcxtCallback;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct StreamRunHdr {
    pub(super) len: u64,
    pub(super) rows: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CPreaggStream {
    pub(super) plan: SiftPreaggPlan,
    pub(super) budget: *mut CPreaggBudget,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) run_cx: *mut sift_abi::HostMemCtx,
    pub(super) reset_cb: PgMcxtCallback,
    pub(super) rs: *mut c_void,
    pub(super) dicts: *const *const SiftDictEnc,
    pub(super) rows: u64,
    pub(super) member_rows: u64,
    pub(super) cube_elems: [u64; SIFT_PREAGG_MAX_CUBES],
    pub(super) opener: *const CPreaggSectionOpener,
    pub(super) runs: *mut c_void,
    pub(super) nruns: c_int,
    pub(super) flags: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct CPreaggImage {
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) reset_cb: PgMcxtCallback,
    pub(super) rs: *mut c_void,
    pub(super) provisional: *mut SiftDictEnc,
    pub(super) ncols: c_int,
    pub(super) _pad0: u32,
}
unsafe extern "C" {
    pub(super) static sift_nan_next: [u8; 8];
}
pub(super) use crate::f2::preagg::api::delta_merge::MemoryContextRegisterResetCallback;
pub(super) use crate::f2::preagg::api::delta_merge::sift_mem_allocset_create;
pub(super) use crate::f2::preagg::common::{MemoryContextReset, bms_is_member, bms_next_member};
pub(super) use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_read, sift_spool_rewind, sift_spool_write,
};
#[inline]
pub(super) fn compute_plan_flags(plan: &SiftPreaggPlan) -> u32 {
    let mut flags = 0u32;
    for k in 0..(plan.ncubes.max(0) as usize) {
        let cd = &plan.cube[k];
        if cd.ndims > 1 {
            flags |= SIFT_PAG_HAS_MULTIKEY;
        }
        if cd.ndistinct > 0 {
            flags |= SIFT_PAG_HAS_DISTINCT;
            if plan.packed_distinct {
                flags |= SIFT_PAG_HAS_PACKED_DIST;
            }
        }
        for m in 0..(cd.nmeasures as usize) {
            if cd.meas_kind[m] >= SIFT_PMEAS_F4 {
                flags |= SIFT_PAG_HAS_FLOAT;
            }
        }
    }
    flags
}
/* ---- 1. Direct exports replacing pg_engine_bridge.c (32 functions) ---- */
pub unsafe extern "C" fn sift_preagg_gran_exceeds_budget(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
) -> bool {
    let mut ex = false;
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_exceeds_budget(rel, pp, cube, g, spec, &mut ex)
            })
        });
    }
    ex
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_part_open_embedded(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    off: u64,
    len: u64,
    nvirtual: c_int,
) -> *mut CPreaggPart {
    let mut pp = ptr::null_mut();
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_part_open_embedded(rel, part, tag, off, len, nvirtual, &mut pp)
            })
        });
    }
    pp
}
pub unsafe extern "C" fn sift_preagg_part_open_section(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> *mut CPreaggPart {
    unsafe {
        let sec = sift_part_section(part, tag);
        if sec.is_null() {
            return ptr::null_mut();
        }
        let len = sift_part_section_length(rel, part, sec);
        sift_preagg_part_open_embedded(rel, part, tag, 0, len, 0)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_part_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CPreaggPart {
    unsafe {
        sift_preagg_part_open_section(
            rel,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
        )
    }
}
pub unsafe extern "C" fn sift_preagg_gran_nulls_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut SiftPreaggGranNulls,
) -> bool {
    let mut ok = false;
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_nulls_read(rel, pp, cube, g, out, &mut ok)
            })
        });
    }
    ok
}
unsafe fn gran_read_impl(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: *const c_void,
    out: *mut CPreaggGran,
) {
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_read(rel, pp, cube, g, borrow, spec, out)
            })
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
) {
    unsafe { gran_read_impl(rel, pp, cube, g, false, ptr::null(), out) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read_view(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
) {
    unsafe { gran_read_impl(rel, pp, cube, g, true, ptr::null(), out) };
}
pub unsafe extern "C" fn sift_preagg_gran_read_projected(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
    out: *mut CPreaggGran,
) {
    unsafe { gran_read_impl(rel, pp, cube, g, true, spec, out) };
}
pub unsafe extern "C" fn sift_preagg_gran_read_projected_owned(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
    out: *mut CPreaggGran,
) {
    unsafe { gran_read_impl(rel, pp, cube, g, false, spec, out) };
}
pub unsafe extern "C" fn sift_preagg_gran_wire_len(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
) -> u64 {
    let mut len = 0u64;
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_wire_len(rel, pp, cube, g, &mut len)
            })
        });
    }
    len
}
pub unsafe extern "C" fn sift_preagg_cube_skipped_grans(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
) -> u32 {
    let mut cnt = 0u32;
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_cube_skipped_grans(rel, pp, cube, &mut cnt)
            })
        });
    }
    cnt
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_span_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
) -> *mut u8 {
    let mut p = ptr::null_mut();
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_preagg_dist_span_read(rel, pp, off, len, &mut p)
            })
        });
    }
    p
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    dref: *const crate::shared::SiftPreaggDistRef,
) -> *mut u8 {
    unsafe { sift_preagg_dist_span_read(rel, pp, u64::from((*dref).off), u64::from((*dref).len)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_dist_read(
    rel: *mut sift_abi::HostRel,
    gran: *const CPreaggGran,
    dref: *const crate::shared::SiftPreaggDistRef,
) -> *mut u8 {
    unsafe {
        if ((*dref).mode & SIFT_PDIST_PATCHED) != 0 {
            if (*dref).len > 0 {
                return (*gran).dist.data.add((*dref).off as usize);
            }
            return ptr::null_mut();
        }
        sift_preagg_dist_read(rel, (*gran).pp, dref)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_dist_batch_read(
    rel: *mut sift_abi::HostRel,
    gran: *const CPreaggGran,
    refs: *const *const crate::shared::SiftPreaggDistRef,
    n: c_int,
    out: *mut *const u8,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_preagg_gran_dist_batch_read(rel, gran, refs, n, out)
        });
    }
}
pub unsafe extern "C" fn sift_preagg_v2_finish_ng(
    b: *mut CPreaggBuild,
    ng: u32,
    len: *mut u64,
) -> *mut c_void {
    let mut sec = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_preagg_v2_finish_ng(b, ng, len, &mut sec)
        });
    }
    sec
}
pub unsafe extern "C" fn sift_preagg_v2_grow(b: *mut CPreaggBuild, new_ng: u32) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_preagg_v2_grow(b, new_ng))
    };
}
pub(crate) unsafe fn sift_preagg_v2_skip_granule(b: *mut CPreaggBuild, g: u32) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_preagg_v2_skip_granule(b, g)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_add_selected(
    b: *mut CPreaggBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    granule_bytes: u64,
) -> bool {
    let mut all = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_preagg_v2_add_selected(
                b,
                g,
                cols,
                nrows,
                dicts,
                selected,
                granule_bytes,
                &mut all,
            )
        });
    }
    all
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_add_granule(
    b: *mut CPreaggBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    granule_bytes: u64,
) -> bool {
    unsafe { sift_preagg_v2_add_selected(b, g, cols, nrows, dicts, ptr::null(), granule_bytes) }
}
pub(crate) unsafe fn sift_preagg_v2_remap_images(
    b: *mut CPreaggBuild,
    ng: u32,
    dicts: *const *const SiftDictEnc,
    ndicts: c_int,
) -> bool {
    let mut fits = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_preagg_v2_remap_images(b, ng, dicts, ndicts, &mut fits)
        });
    }
    fits
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_preagg_v2_copy_granule(
    b: *mut CPreaggBuild,
    rel: *mut sift_abi::HostRel,
    src: *const CPreaggPart,
    sec: *const c_char,
    from: u32,
    to: u32,
    gd: *const sift_abi::ffi::CSiftGranuleDesc,
    map_key: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut i64) -> bool>,
    arg: *mut c_void,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_result(rel, || {
            sift_rs_preagg_v2_copy_granule(
                b,
                rel.cast(),
                src,
                sec,
                from,
                to,
                gd.cast(),
                map_key,
                arg,
                &mut ok,
            )
        });
    }
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_join(
    rel: *mut sift_abi::HostRel,
    src: *const *mut c_void,
    n: c_int,
    dir: *mut sift_abi::ffi::CSiftGranuleDesc,
    decl: *const SiftPreaggDecl,
    len: *mut u64,
) -> *mut c_void {
    let mut sec = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_preagg_v2_join(rel, src.cast(), n, dir.cast(), decl.cast(), len, &mut sec)
        });
    }
    sec
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_api_engine_v2: sift_pg_base::FnTable<8> =
    sift_pg_base::FnTable([
        sift_preagg_cube_skipped_grans as *const ::core::ffi::c_void,
        sift_preagg_gran_dist_batch_read as *const ::core::ffi::c_void,
        sift_preagg_gran_exceeds_budget as *const ::core::ffi::c_void,
        sift_preagg_gran_nulls_read as *const ::core::ffi::c_void,
        sift_preagg_gran_read_projected as *const ::core::ffi::c_void,
        sift_preagg_gran_read_projected_owned as *const ::core::ffi::c_void,
        sift_preagg_gran_wire_len as *const ::core::ffi::c_void,
        sift_preagg_part_open_section as *const ::core::ffi::c_void,
    ]);
