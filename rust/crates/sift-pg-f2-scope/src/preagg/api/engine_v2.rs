//! Direct Rust entrypoints replacing `src/col/f2/preagg/{pg_engine_bridge.c, v2.c, image.c}`.
//!
//! Exports all `sift_preagg_*` V2 engine/stream/image symbols directly from Rust,
//! eliminating 32 C trampolines in `pg_engine_bridge.c` and all orchestration in `v2.c`/`image.c`.

#[cfg(feature = "testing")]
pub(crate) use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_set_cancel_pending;
use sift_pg_base::pg::frame::pg_result;

pub(crate) use crate::f2::preagg::api::am_bridge::sift_f2c_current_mem_ctx;
#[inline]
pub(crate) unsafe fn sift_part_section_length(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const crate::shared::CSecDirEntry,
) -> u64 {
    unsafe { crate::host::sift_part_section_length(rel, part, sec) }
}
pub(super) use crate::f2::preagg::part_helpers::{
    part_buf_reserve as sift_part_buf_reserve, pg_memctx_switch as MemoryContextSwitchTo,
    preagg_budget_add_granule as sift_preagg_budget_add_granule,
    sift_host_stat_add as sift_stat_add,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;

use crate::host::sift_part_section;
use crate::host::sift_rs_preagg_cube_skipped_grans;
use crate::host::sift_rs_preagg_dist_span_read;
use crate::host::sift_rs_preagg_gran_dist_batch_read;
use crate::host::sift_rs_preagg_gran_exceeds_budget;
use crate::host::sift_rs_preagg_gran_nulls_read;
use crate::host::sift_rs_preagg_gran_read;
use crate::host::sift_rs_preagg_gran_wire_len;
use crate::host::sift_rs_preagg_part_open_embedded;
use crate::host::sift_rs_preagg_v2_add_selected;
use crate::host::sift_rs_preagg_v2_copy_granule;
use crate::host::sift_rs_preagg_v2_finish_ng;
use crate::host::sift_rs_preagg_v2_grow;
use crate::host::sift_rs_preagg_v2_join;
use crate::host::sift_rs_preagg_v2_remap_images;
use crate::host::sift_rs_preagg_v2_skip_granule;
use crate::shared::CPreaggBudget;
use crate::shared::CPreaggBuild;
use crate::shared::CPreaggGran;
use crate::shared::CPreaggPart;
use crate::shared::pg_rs_seg_call;

use super::super::decl::SiftPreaggDecl;
use super::super::distinct::SiftDictEnc;
use super::super::plan::{SiftColIn, SiftPreaggPlan};
use super::super::soa_pack::SiftPreaggGranNulls;
use super::CPreaggSectionOpener;
pub use super::stream_img::*;

use crate::f2::consts::{
    SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT, SIFT_PAG_HAS_MULTIKEY, SIFT_PDIST_PATCHED,
};
use crate::f2::preagg::common::{SIFT_PAG_HAS_PACKED_DIST, SIFT_PMEAS_F4};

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

/// C-ABI opaque `SiftPreaggStream` backing struct (`v2.c`).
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

/// C-ABI opaque `SiftPreaggImage` backing struct (`image.c`).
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
pub(super) use crate::f2::preagg::common::{MemoryContextReset, bms_is_member, bms_next_member};

pub(super) use crate::f2::preagg::api::delta_merge::sift_mem_allocset_create;

pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_budget;
pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_close;
pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_read;
pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_rewind;
pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_write;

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

/// Checks if reading a granule exceeds memory budget (`sift_preagg_gran_exceeds_budget`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_exceeds_budget(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
) -> bool {
    let mut ex = false;
    // SAFETY: delegates directly to `sift_rs_preagg_gran_exceeds_budget`.
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_exceeds_budget(rel, pp, cube, g, spec, &mut ex)
            })
        });
    }
    ex
}

/// Opens an embedded preagg section (`sift_preagg_part_open_embedded`).
///
/// # Safety
/// All pointers must be valid.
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
    // SAFETY: delegates directly to `sift_rs_preagg_part_open_embedded`.
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_preagg_part_open_embedded(rel, part, tag, off, len, nvirtual, &mut pp)
            })
        });
    }
    pp
}

/// Opens a named preagg section on `part` (`sift_preagg_part_open_section`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_part_open_section(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> *mut CPreaggPart {
    // SAFETY: checks section directory and opens embedded section.
    unsafe {
        let sec = sift_part_section(part, tag);
        if sec.is_null() {
            return ptr::null_mut();
        }
        let len = sift_part_section_length(rel, part, sec);
        sift_preagg_part_open_embedded(rel, part, tag, 0, len, 0)
    }
}

/// Opens `(sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16)` on `part` (`sift_preagg_part_open`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_part_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CPreaggPart {
    // SAFETY: delegates to `sift_preagg_part_open_section` with `(sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16)` (12).
    unsafe {
        sift_preagg_part_open_section(
            rel,
            part,
            sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
        )
    }
}

/// Reads granule null patterns (`sift_preagg_gran_nulls_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_nulls_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut SiftPreaggGranNulls,
) -> bool {
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_gran_nulls_read`.
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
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
    // SAFETY: delegates directly to `sift_rs_preagg_gran_read`.
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_read(rel, pp, cube, g, borrow, spec, out)
            })
        });
    }
}

/// Reads an owned preagg granule (`sift_preagg_gran_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
) {
    // SAFETY: delegates to `gran_read_impl`.
    unsafe { gran_read_impl(rel, pp, cube, g, false, ptr::null(), out) };
}

/// Reads a borrowed-view preagg granule (`sift_preagg_gran_read_view`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read_view(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
) {
    // SAFETY: delegates to `gran_read_impl`.
    unsafe { gran_read_impl(rel, pp, cube, g, true, ptr::null(), out) };
}

/// Reads a projected borrowed-view preagg granule (`sift_preagg_gran_read_projected`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read_projected(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
    out: *mut CPreaggGran,
) {
    // SAFETY: delegates to `gran_read_impl`.
    unsafe { gran_read_impl(rel, pp, cube, g, true, spec, out) };
}

/// Reads a projected owned preagg granule (`sift_preagg_gran_read_projected_owned`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read_projected_owned(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
    out: *mut CPreaggGran,
) {
    // SAFETY: delegates to `gran_read_impl`.
    unsafe { gran_read_impl(rel, pp, cube, g, false, spec, out) };
}

/// Returns wire length of granule `g` in `cube` (`sift_preagg_gran_wire_len`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_wire_len(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
) -> u64 {
    let mut len = 0u64;
    // SAFETY: delegates directly to `sift_rs_preagg_gran_wire_len`.
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_preagg_gran_wire_len(rel, pp, cube, g, &mut len)
            })
        });
    }
    len
}

/// Counts skipped granules in `cube` (`sift_preagg_cube_skipped_grans`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cube_skipped_grans(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
) -> u32 {
    let mut cnt = 0u32;
    // SAFETY: delegates directly to `sift_rs_preagg_cube_skipped_grans`.
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_preagg_cube_skipped_grans(rel, pp, cube, &mut cnt)
            })
        });
    }
    cnt
}

/// Reads a distinct/sketch byte span (`sift_preagg_dist_span_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_span_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
) -> *mut u8 {
    let mut p = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_dist_span_read`.
    unsafe {
        let part = pp.as_ref().map_or(ptr::null(), |part| part.part);
        pg_rs_seg_call(rel, part, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_preagg_dist_span_read(rel, pp, off, len, &mut p)
            })
        });
    }
    p
}

/// Reads a distinct value list from `pp` (`sift_preagg_dist_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    dref: *const crate::shared::SiftPreaggDistRef,
) -> *mut u8 {
    // SAFETY: `dref` is valid.
    unsafe { sift_preagg_dist_span_read(rel, pp, u64::from((*dref).off), u64::from((*dref).len)) }
}

/// Reads a distinct value list from `gran` (patched or section-backed) (`sift_preagg_gran_dist_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_dist_read(
    rel: *mut sift_abi::HostRel,
    gran: *const CPreaggGran,
    dref: *const crate::shared::SiftPreaggDistRef,
) -> *mut u8 {
    // SAFETY: `gran` and `dref` are valid.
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

/// Batch-reads distinct value lists (`sift_preagg_gran_dist_batch_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_dist_batch_read(
    rel: *mut sift_abi::HostRel,
    gran: *const CPreaggGran,
    refs: *const *const crate::shared::SiftPreaggDistRef,
    n: c_int,
    out: *mut *const u8,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_gran_dist_batch_read`.
    unsafe {
        pg_result(rel, || {
            sift_rs_preagg_gran_dist_batch_read(rel, gran, refs, n, out)
        });
    }
}

/// Finishes `b` over `ng` granules (`sift_preagg_v2_finish_ng`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_preagg_v2_finish_ng(
    b: *mut CPreaggBuild,
    ng: u32,
    len: *mut u64,
) -> *mut c_void {
    let mut sec = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_v2_finish_ng`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_preagg_v2_finish_ng(b, ng, len, &mut sec)
        });
    }
    sec
}

/// Grows `b` to hold at least `new_ng` granules (`sift_preagg_v2_grow`).
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_preagg_v2_grow(b: *mut CPreaggBuild, new_ng: u32) {
    // SAFETY: delegates directly to `sift_rs_preagg_v2_grow`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_preagg_v2_grow(b, new_ng))
    };
}

/// Marks granule `g` skipped in `b` (`sift_preagg_v2_skip_granule`).
///
/// # Safety
/// `b` must be valid.
pub(crate) unsafe fn sift_preagg_v2_skip_granule(b: *mut CPreaggBuild, g: u32) {
    // SAFETY: delegates directly to `sift_rs_preagg_v2_skip_granule`.
    unsafe { pg_result(ptr::null_mut(), || sift_rs_preagg_v2_skip_granule(b, g)) };
}

/// Folds selected rows of granule `g` into `b` (`sift_preagg_v2_add_selected`).
///
/// # Safety
/// All pointers must be valid.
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
    // SAFETY: delegates directly to `sift_rs_preagg_v2_add_selected`.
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

/// Folds all rows of granule `g` into `b` (`sift_preagg_v2_add_granule`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_add_granule(
    b: *mut CPreaggBuild,
    g: u32,
    cols: *const SiftColIn,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    granule_bytes: u64,
) -> bool {
    // SAFETY: delegates to `sift_preagg_v2_add_selected`.
    unsafe { sift_preagg_v2_add_selected(b, g, cols, nrows, dicts, ptr::null(), granule_bytes) }
}

/// Remaps provisional image codes in `b` (`sift_preagg_v2_remap_images`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe extern "C" fn sift_preagg_v2_remap_images(
    b: *mut CPreaggBuild,
    ng: u32,
    dicts: *const *const SiftDictEnc,
    ndicts: c_int,
) -> bool {
    let mut fits = false;
    // SAFETY: delegates directly to `sift_rs_preagg_v2_remap_images`.
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_preagg_v2_remap_images(b, ng, dicts, ndicts, &mut fits)
        });
    }
    fits
}

/// Copies a granule from `src` into `b` (`sift_preagg_v2_copy_granule`).
///
/// # Safety
/// All pointers must be valid.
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
    // SAFETY: delegates directly to `sift_rs_preagg_v2_copy_granule`.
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

/// Joins preagg sections from `src[..n]` during compaction (`sift_preagg_v2_join`).
///
/// # Safety
/// All pointers must be valid.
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
    // SAFETY: delegates directly to `sift_rs_preagg_v2_join`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_preagg_v2_join(rel, src.cast(), n, dir.cast(), decl.cast(), len, &mut sec)
        });
    }
    sec
}
