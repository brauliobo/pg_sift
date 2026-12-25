//! Direct Rust entrypoints replacing `src/col/f2/preagg/{pg_engine_bridge.c, v2.c, image.c}`.
//!
//! Exports all `sift_preagg_*` V2 engine/stream/image symbols directly from Rust,
//! eliminating 32 C trampolines in `pg_engine_bridge.c` and all orchestration in `v2.c`/`image.c`.

#[cfg(feature = "testing")]
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_host_preagg_set_cancel_pending;

#[inline]
pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_part_section_length(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> u64 {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_section_length(rel, part, sec.cast())
    }
}
pub(super) use crate::f2c_preagg_derived_ffi::inline_compat::part_buf_reserve as sift_part_buf_reserve;
pub(super) use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
pub(super) use crate::f2c_preagg_derived_ffi::inline_compat::preagg_budget_add_granule as sift_preagg_budget_add_granule;
pub(super) use crate::f2c_preagg_derived_ffi::inline_compat::sift_host_stat_add as sift_stat_add;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use sift_abi::HostMemCtx;
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;
const SIFT_PAG_BUDGET_SLACK: u64 = 65_536;

use crate::f2_derived_compact_ffi::SiftPartBuf;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::preagg_engine::sift_rs_preagg_gran_exceeds_budget;
use crate::r3_f2_pc_ffi::preagg_v2_add::{
    sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow, sift_rs_preagg_v2_remap_images,
    sift_rs_preagg_v2_skip_granule,
};
use crate::r3_f2_pc_ffi::preagg_v2_join::{
    sift_rs_preagg_v2_copy_granule, sift_rs_preagg_v2_join, sift_rs_preagg_v2_put_granule_cells,
};
use crate::r3_f2_pc_ffi::preagg_v2_read::entry::{
    sift_rs_preagg_cube_skipped_grans, sift_rs_preagg_dist_span_read,
    sift_rs_preagg_ensure_granule_dir, sift_rs_preagg_gran_dist_batch_read,
    sift_rs_preagg_gran_nulls_read, sift_rs_preagg_gran_read, sift_rs_preagg_gran_wire_len,
};
use crate::r3_f2_pc_ffi::preagg_v2_stage::{
    CPreaggBudget, CPreaggBuild, sift_rs_preagg_build_granule_cells, sift_rs_preagg_build_seal,
    sift_rs_preagg_build_stage_run, sift_rs_preagg_v2_finish_ng,
};
use crate::r3_f2_pc_ffi::preagg_v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, sift_rs_preagg_check_cubes,
    sift_rs_preagg_check_granule_dir, sift_rs_preagg_check_places, sift_rs_preagg_check_sketches,
    sift_rs_preagg_part_open_embedded,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_seg_call};

use super::super::preagg_decl::SiftPreaggDecl;
use super::super::preagg_distinct::SiftDictEnc;
use super::super::preagg_plan::{SiftColIn, SiftPreaggPlan};
use super::super::preagg_soa_pack::{SiftPreaggGranNulls, SiftPreaggSecHdr, SiftPreaggSketchSpec};
use super::CPreaggSectionOpener;
pub(crate) use super::stream_img::*;

const SIFT_PAG_HAS_MULTIKEY: u32 = 4;
const SIFT_PAG_HAS_DISTINCT: u32 = 1u32 << 1;
const SIFT_PAG_HAS_FLOAT: u32 = 1;
const SIFT_PAG_HAS_PACKED_DIST: u32 = 1u32 << 3;
const SIFT_PMEAS_F4: u8 = 3;
const SIFT_PDIST_PATCHED: u8 = 1u8 << 7;
const SIFT_PREAGG_PART: c_int = 0;
const SIFT_STAT_PREAGG_DICT_SORT_VALUES: c_int = 34;

unsafe extern "C" {
    pub static mut sift_test_preagg_cancel_runs: c_int;
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_engine_probes: i64;
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct PgMcxtCallback {
    pub(super) func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub(super) arg: *mut c_void,
    pub(super) next: *mut c_void,
}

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
    pub(super) cx: *mut c_void,
    pub(super) run_cx: *mut c_void,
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
    pub(super) cx: *mut c_void,
    pub(super) reset_cb: PgMcxtCallback,
    pub(super) rs: *mut c_void,
    pub(super) provisional: *mut SiftDictEnc,
    pub(super) ncols: c_int,
    pub(super) _pad0: u32,
}

unsafe extern "C" {
    pub(super) static sift_nan_next: [u8; 8];

    pub(super) fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char)
    -> *mut c_void;
    pub(super) fn MemoryContextReset(cx: *mut c_void);
    pub(super) fn MemoryContextRegisterResetCallback(cx: *mut c_void, cb: *mut PgMcxtCallback);

    pub(super) fn bms_next_member(a: *const c_void, prevbit: c_int) -> c_int;
    pub(super) fn bms_is_member(x: c_int, a: *const c_void) -> bool;

}

pub(super) use crate::core_runtime::spool_ffi::{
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

/// Checks if reading a granule exceeds memory budget (`sift_preagg_gran_exceeds_budget`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_exceeds_budget(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    spec: *const c_void,
) -> bool {
    let mut ex = false;
    // SAFETY: delegates directly to `sift_rs_preagg_gran_exceeds_budget`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_gran_exceeds_budget(rel, pp, cube, g, spec.cast(), &mut ex, eb)
        });
    }
    ex
}

/// Validates section places (`sift_preagg_check_places`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_check_places(
    rel: *mut c_void,
    part: *const c_void,
    hdr: *const SiftPreaggSecHdr,
    layout: u32,
    len: u64,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_check_places`.
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_check_places(hdr, layout, len, eb)
        })
    };
}

/// Validates cube descriptors (`sift_preagg_check_cubes`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_check_cubes(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    hdr: *const SiftPreaggSecHdr,
    layout: u32,
    cube: *const SiftPreaggCubeDesc,
    len: u64,
    nvirtual: c_int,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_check_cubes`.
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_check_cubes(part, tag, hdr, layout, cube, len, nvirtual, eb)
        });
    }
}

/// Validates sketch descriptors (`sift_preagg_check_sketches`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_check_sketches(
    rel: *mut c_void,
    part: *const c_void,
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_check_sketches`.
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_check_sketches(part, cd, sketches, eb)
        });
    }
}

/// Validates granule directory (`sift_preagg_check_granule_dir`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_check_granule_dir(
    rel: *mut c_void,
    part: *const c_void,
    cd: *const SiftPreaggCubeDesc,
    layout: u32,
    dir: *const u32,
    ng: u32,
    len: u64,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_check_granule_dir`.
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_check_granule_dir(cd, layout, dir, ng, len, eb)
        });
    }
}

/// Opens an embedded preagg section (`sift_preagg_part_open_embedded`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_part_open_embedded(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    off: u64,
    len: u64,
    nvirtual: c_int,
) -> *mut CPreaggPart {
    let mut pp: *mut CPreaggPart = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_part_open_embedded`.
    unsafe {
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_part_open_embedded(rel, part, tag, off, len, nvirtual, &mut pp, eb)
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
    rel: *mut c_void,
    part: *const c_void,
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
    rel: *mut c_void,
    part: *const c_void,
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
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut SiftPreaggGranNulls,
) -> bool {
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_gran_nulls_read`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_gran_nulls_read(rel, pp, cube, g, out, &mut ok, eb)
        });
    }
    ok
}

/// Ensures granule directory is loaded (`sift_preagg_ensure_granule_dir`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_ensure_granule_dir(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cd: *const SiftPreaggCubeDesc,
    r: *mut CPreaggRead,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_ensure_granule_dir`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_ensure_granule_dir(rel, pp, cd, r, eb)
        });
    }
}

unsafe fn gran_read_impl(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: *const c_void,
    out: *mut CPreaggGran,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_gran_read`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_gran_read(rel, pp, cube, g, borrow, spec.cast(), out, eb)
        });
    }
}

/// Reads an owned preagg granule (`sift_preagg_gran_read`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_read(
    rel: *mut c_void,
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
    rel: *mut c_void,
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
    rel: *mut c_void,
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
    rel: *mut c_void,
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
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
) -> u64 {
    let mut len = 0u64;
    // SAFETY: delegates directly to `sift_rs_preagg_gran_wire_len`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_gran_wire_len(rel, pp, cube, g, &mut len, eb)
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
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: c_int,
) -> u32 {
    let mut cnt = 0u32;
    // SAFETY: delegates directly to `sift_rs_preagg_cube_skipped_grans`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_cube_skipped_grans(rel, pp, cube, &mut cnt, eb)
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
    rel: *mut c_void,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
) -> *mut u8 {
    let mut p: *mut u8 = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_dist_span_read`.
    unsafe {
        let part = if pp.is_null() {
            ptr::null()
        } else {
            (*pp).part
        };
        pg_rs_seg_call(rel, part, |eb| {
            sift_rs_preagg_dist_span_read(rel, pp, off, len, &mut p, eb)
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
    rel: *mut c_void,
    pp: *const CPreaggPart,
    dref: *const crate::f2_derived_compact_ffi::preagg_types::SiftPreaggDistRef,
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
    rel: *mut c_void,
    gran: *const CPreaggGran,
    dref: *const crate::f2_derived_compact_ffi::preagg_types::SiftPreaggDistRef,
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
    rel: *mut c_void,
    gran: *const CPreaggGran,
    refs: *const *const crate::f2_derived_compact_ffi::preagg_types::SiftPreaggDistRef,
    n: c_int,
    out: *mut *const u8,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_gran_dist_batch_read`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_preagg_gran_dist_batch_read(rel, gran, refs, n, out, eb)
        });
    }
}

/// Stages a run of cells (`sift_preagg_build_stage_run`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_build_stage_run(
    alg: c_int,
    staged: *mut SiftPartBuf,
    scratch: *mut SiftPartBuf,
    cells: *const c_char,
    bytes: u64,
) {
    // SAFETY: delegates directly to `sift_rs_preagg_build_stage_run`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_build_stage_run(alg, staged, scratch, cells.cast(), bytes, eb)
        });
    }
}

/// Seals staged granules in `b` (`sift_preagg_build_seal`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_build_seal(b: *mut CPreaggBuild, ng: u32) {
    // SAFETY: delegates directly to `sift_rs_preagg_build_seal`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_preagg_build_seal(b, ng, eb)) };
}

/// Reads cells for granule `g` of cube `k` in `b` (`sift_preagg_build_granule_cells`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_build_granule_cells(
    b: *const CPreaggBuild,
    k: c_int,
    g: u32,
    scratch: *mut SiftPartBuf,
) -> *mut c_char {
    let mut p: *mut c_char = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_build_granule_cells`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_build_granule_cells(b, k, g, scratch, &mut p, eb)
        });
    }
    p
}

/// Finishes `b` over `ng` granules (`sift_preagg_v2_finish_ng`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_finish_ng(
    b: *mut CPreaggBuild,
    ng: u32,
    len: *mut u64,
) -> *mut c_void {
    let mut sec: *mut c_void = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_v2_finish_ng`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_finish_ng(b, ng, len, &mut sec, eb)
        });
    }
    sec
}

/// Grows `b` to hold at least `new_ng` granules (`sift_preagg_v2_grow`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_grow(b: *mut CPreaggBuild, new_ng: u32) {
    // SAFETY: delegates directly to `sift_rs_preagg_v2_grow`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_preagg_v2_grow(b, new_ng, eb)) };
}

/// Marks granule `g` skipped in `b` (`sift_preagg_v2_skip_granule`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_skip_granule(b: *mut CPreaggBuild, g: u32) {
    // SAFETY: delegates directly to `sift_rs_preagg_v2_skip_granule`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_skip_granule(b, g, eb)
        })
    };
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_add_selected(
                b,
                g,
                cols,
                nrows,
                dicts,
                selected,
                granule_bytes,
                &mut all,
                eb,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_remap_images(
    b: *mut CPreaggBuild,
    ng: u32,
    dicts: *const *const SiftDictEnc,
    ndicts: c_int,
) -> bool {
    let mut fits = false;
    // SAFETY: delegates directly to `sift_rs_preagg_v2_remap_images`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_remap_images(b, ng, dicts, ndicts, &mut fits, eb)
        });
    }
    fits
}

/// Copies a granule from `src` into `b` (`sift_preagg_v2_copy_granule`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_copy_granule(
    b: *mut CPreaggBuild,
    rel: *mut c_void,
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
        pg_rs_call(rel, |eb| {
            sift_rs_preagg_v2_copy_granule(
                b,
                rel,
                src,
                sec.cast(),
                from,
                to,
                gd.cast(),
                map_key,
                arg,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/// Inserts pre-built cells for `cube`/`to` into `b` (`sift_preagg_v2_put_granule_cells`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_put_granule_cells(
    b: *mut CPreaggBuild,
    cube: c_int,
    to: u32,
    cells: *const c_void,
    ncells: u32,
    extra_flags: u8,
    gd: *const sift_abi::ffi::CSiftGranuleDesc,
) -> bool {
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_v2_put_granule_cells`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_put_granule_cells(
                b,
                cube,
                to,
                cells.cast(),
                ncells,
                extra_flags,
                gd.cast(),
                &mut ok,
                eb,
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
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    dir: *mut sift_abi::ffi::CSiftGranuleDesc,
    decl: *const SiftPreaggDecl,
    len: *mut u64,
) -> *mut c_void {
    let mut sec: *mut c_void = ptr::null_mut();
    // SAFETY: delegates directly to `sift_rs_preagg_v2_join`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_preagg_v2_join(rel, src, n, dir.cast(), decl.cast(), len, &mut sec, eb)
        });
    }
    sec
}
