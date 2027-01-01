use super::super::decl::SiftPreaggDecl;
use super::super::distinct::SiftDictEnc;
use super::super::fold::sift_rs_preagg_v2_cube_granule;
use super::super::plan::{SiftColIn, SiftPreaggPlan};
use super::super::soa_pack::SiftPreaggSketchSpec;
use crate::f2::consts::{SIFT_PAG_BUDGET_SLACK, SIFT_PAG_HAS_DISTINCT, SIFT_PAG_HAS_FLOAT, SIFT_PAG_HAS_MULTIKEY};
pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::{SIFT_PAG_HAS_PACKED_DIST, SIFT_PMEAS_F4, host_alloc_array};
pub(super) use crate::f2::preagg::part::part_buf_reserve as sift_part_buf_reserve;
#[cfg(feature = "testing")]
pub(crate) use crate::f2::preagg::pdl::preagg::sift_host_preagg_set_cancel_pending;
pub(crate) use crate::host::sift_part_section_length;
use crate::host::{
    SiftRsPreaggV2AddSelectedArgs, sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_finish_ng, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_join, sift_rs_preagg_v2_remap_images, sift_rs_preagg_v2_skip_granule,
};
use crate::shared::{CPreaggBudget, CPreaggBuild, CPreaggGran, CPreaggPart, SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_f2_storage::storage::preagg::v2_read::section::{self, PreaggSection};
#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_test_preagg_cancel_runs: c_int;
    static mut sift_preagg_engine_probes: i64;
}
/// Counts how often folds looked for the group of a row.
#[cfg_attr(not(feature = "testing"), expect(unused_variables))]
pub(crate) fn count_probes(probes: u64) {
    #[cfg(feature = "testing")]
    // SAFETY: a counter of this backend.
    unsafe {
        sift_preagg_engine_probes += probes as i64;
    }
}
/// Cancels the query after the number of runs that a test asks for.
#[cfg(feature = "testing")]
pub(crate) fn cancel_after_run(nruns: usize) {
    // SAFETY: a setting of this backend, and a flag that the next check for interrupts reads.
    unsafe {
        if nruns as c_int == sift_test_preagg_cancel_runs {
            sift_host_preagg_set_cancel_pending();
        }
    }
}
pub(super) use crate::f2::preagg::api::delta_merge::sift_mem_allocset_create;
pub(super) use crate::f2::preagg::common::bms_is_member;
#[inline]
pub(crate) fn compute_plan_flags(plan: &SiftPreaggPlan) -> u32 {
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
pub unsafe extern "C" fn sift_preagg_part_open_embedded(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    off: u64,
    len: u64,
    nvirtual: c_int,
) -> *mut CPreaggPart {
    unsafe {
        crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
            section::open_within(sift_pg_base::pg::held(rel), &*part, tag, off, len, nvirtual).map(ptr::from_mut)
        })
    }
}
pub unsafe fn sift_preagg_part_open_section(
    rel: Option<&sift_abi::HostRel>,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> *mut CPreaggPart {
    unsafe {
        crate::pg_result_val(rel, || {
            section::open_section(
                rel.ok_or_else(|| sift_host::SiftError::invariant("missing preaggregate relation"))?,
                &*part,
                tag,
            )
            .map(|p| p.map_or(ptr::null_mut(), ptr::from_mut))
        })
    }
}
pub unsafe extern "C" fn sift_preagg_part_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CPreaggPart {
    unsafe {
        crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
            section::open_preagg(sift_pg_base::pg::held(rel), &*part).map(|p| p.map_or(ptr::null_mut(), ptr::from_mut))
        })
    }
}
unsafe fn read_preagg<T>(
    rel: Option<&sift_abi::HostRel>,
    part: Option<&CPreaggPart>,
    read: impl FnOnce(PreaggSection<'_>) -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe {
        crate::pg_result_val(rel, || {
            let rel = rel.ok_or_else(|| sift_host::SiftError::invariant("missing preaggregate relation"))?;
            let part = part.ok_or_else(|| sift_host::SiftError::invariant("missing preaggregate part"))?;
            read(PreaggSection::new(rel, part))
        })
    }
}
pub unsafe extern "C" fn sift_preagg_gran_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
) {
    unsafe { *out = read_preagg(rel.as_ref(), pp.as_ref(), |section| section.granule(cube, g, false, None)) }
}
pub unsafe extern "C" fn sift_preagg_gran_read_view(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    cube: c_int,
    g: u32,
    out: *mut CPreaggGran,
) {
    unsafe { *out = read_preagg(rel.as_ref(), pp.as_ref(), |section| section.granule(cube, g, true, None)) }
}
pub unsafe extern "C" fn sift_preagg_dist_span_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
) -> *mut u8 {
    unsafe {
        read_preagg(rel.as_ref(), pp.as_ref(), |section| {
            section.values(off, len).map(|data| data.map_or(ptr::null_mut(), |s| s.leak().as_mut_ptr()))
        })
    }
}
pub unsafe extern "C" fn sift_preagg_dist_read(
    rel: *mut sift_abi::HostRel,
    pp: *const CPreaggPart,
    dref: *const crate::shared::SiftPreaggDistRef,
) -> *mut u8 {
    unsafe { sift_preagg_dist_span_read(rel, pp, u64::from((*dref).off), u64::from((*dref).len)) }
}
pub unsafe extern "C" fn sift_preagg_gran_dist_read(
    rel: *mut sift_abi::HostRel,
    gran: *const CPreaggGran,
    dref: *const crate::shared::SiftPreaggDistRef,
) -> *mut u8 {
    unsafe {
        crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
            section::distinct_values(&*gran, &*dref).map(|values| match values {
                section::DistinctValues::Patched(s) => {
                    if s.is_empty() {
                        ptr::null_mut()
                    } else {
                        s.as_ptr().cast_mut()
                    }
                }
                section::DistinctValues::Stored(s) => s.leak().as_mut_ptr(),
            })
        })
    }
}
/// Makes the section of the first `ng` granules of a build. Returns `None` if it is too large.
///
/// # Safety
/// The build is live, and the current context outlives `'a`.
pub unsafe fn sift_preagg_v2_finish_ng<'a>(b: *mut CPreaggBuild, ng: u32) -> Option<&'a [u8]> {
    unsafe {
        pg_global::result_out(None, |out| {
            *out = sift_rs_preagg_v2_finish_ng(&mut *b, ng, &[])?.map(|s| &*s);
            Ok(())
        })
    }
}
pub unsafe fn sift_preagg_v2_grow(b: *mut CPreaggBuild, new_ng: u32) {
    unsafe { pg_global::result(|| sift_rs_preagg_v2_grow(&mut *b, new_ng)) };
}
pub(crate) unsafe fn sift_preagg_v2_skip_granule(b: &mut CPreaggBuild, g: u32) {
    unsafe { pg_global::result(|| sift_rs_preagg_v2_skip_granule(&mut *b, g)) };
}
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
        pg_global::result(|| {
            sift_rs_preagg_v2_add_selected(SiftRsPreaggV2AddSelectedArgs {
                b,
                g,
                cols,
                nrows,
                dicts,
                selected,
                granule_bytes,
                out_all: &mut all,
            })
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
    b: &mut CPreaggBuild,
    ng: u32,
    dicts: *const *const SiftDictEnc,
    ndicts: c_int,
) -> bool {
    let mut fits = false;
    unsafe {
        pg_global::result(|| {
            sift_rs_preagg_v2_remap_images(&mut *b, ng, opt_slice(dicts.cast(), ndicts as usize), &mut fits)
        });
    }
    fits
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_begin(
    plan: *const SiftPreaggPlan,
    ngranules: u32,
    budget: *mut CPreaggBudget,
) -> *mut CPreaggBuild {
    unsafe {
        let b = host_alloc_array::<CPreaggBuild>(1, true);
        let cur_cx = sift_f2c_current_mem_ctx().cast::<u8>();
        let b_ref = &mut *b;
        b_ref.own.slack = SIFT_PAG_BUDGET_SLACK;
        b_ref.budget = if !budget.is_null() { budget } else { &raw mut b_ref.own };
        b_ref.cx = cur_cx.cast();
        b_ref.gcx = sift_mem_allocset_create(cur_cx.cast(), c"sift preagg v2 granule".as_ptr()).cast();
        b_ref.plan = *plan;
        b_ref.ng = ngranules;
        sift_part_buf_reserve(&mut b_ref.dist, 1024);
        b_ref.flags = compute_plan_flags(&*plan);
        let nc = ((*plan).ncubes.max(0) as usize).min(b_ref.first.len()).min(b_ref.cells.len());
        for (first_slot, cell_slot) in b_ref.first.iter_mut().zip(b_ref.cells.iter_mut()).take(nc) {
            *first_slot = callback_result(alloc_typed::<u32>(ngranules as usize + 1, true));
            sift_part_buf_reserve(&mut *cell_slot, 1024);
        }
        b
    }
}
#[derive(Debug)]
pub struct SiftPreaggV2CubeGranuleArgs {
    pub cd: *const SiftPreaggCubeDesc,
    pub sketches: *const SiftPreaggSketchSpec,
    pub cols: *const SiftColIn,
    pub ncols: c_int,
    pub nrows: c_int,
    pub dicts: *const *const SiftDictEnc,
    pub selected: *const bool,
    pub plan: *const SiftPreaggPlan,
    pub budget: *mut CPreaggBudget,
    pub cells: *mut SiftPartBuf,
    pub dist: *mut SiftPartBuf,
    pub ncells: *mut u32,
    pub cflags: *mut u8,
}
pub unsafe fn sift_preagg_v2_cube_granule(
    SiftPreaggV2CubeGranuleArgs {
        cd,
        sketches,
        cols,
        ncols,
        nrows,
        dicts,
        selected,
        plan,
        budget,
        cells,
        dist,
        ncells,
        cflags,
    }: SiftPreaggV2CubeGranuleArgs,
) -> bool {
    // SAFETY: the caller upholds the same contract.
    unsafe {
        crate::pg_result_val(None, || {
            sift_rs_preagg_v2_cube_granule(
                cd, sketches, cols, ncols, nrows, dicts, selected, &*plan, budget, cells, dist, ncells, cflags,
            )
        })
    }
}
pub unsafe extern "C" fn sift_preagg_v2_join(
    rel: *mut sift_abi::HostRel,
    src: *const *mut c_void,
    n: c_int,
    dir: *mut sift_abi::ffi::CSiftGranuleDesc,
    decl: *const SiftPreaggDecl,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        crate::pg_result_val(rel.as_ref(), || {
            let parts = opt_slice(src, n.max(0) as usize)
                .iter()
                .map(|&p| sift_pg_col::host::types::OpenPart::borrow(p.cast()))
                .collect::<Result<Vec<_>, _>>()?;
            let ng = parts.iter().map(|p| (*p.raw().as_ptr()).hdr().ngranules as usize).sum();
            let dir = sift_pg_base::guard::opt_slice_mut(dir.cast(), ng);
            let Some(section) = sift_rs_preagg_v2_join(&*rel, &parts, dir, decl.as_ref())? else {
                return Ok(ptr::null_mut());
            };
            *len = section.len() as u64;
            Ok(section.into_raw().cast())
        })
    }
}
