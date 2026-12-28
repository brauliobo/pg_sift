use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
pub mod exec;
use crate::plan::abi::star::{
    CSiftStarRow, SAGG_J_ANTI_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_SEMI, SAGG_J_RANGE_SMALL,
    SAGG_J_SEMI_EQUI, star_filters, star_keeps_fact, star_period,
};
use crate::plan::bridge::support::sift_star_chunks;
use crate::plan::consts::MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE;
use crate::plan::consts::SAGG_EMPTY_ALL;
use crate::plan::consts::SSO_DONE_WORD as SSO_DONE;
use crate::plan::consts::SSO_EMPTY;
use crate::plan::consts::SSO_SCAN_WORD as SSO_SCAN;
use crate::plan::consts::{
    SAGG_J_FULL_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI, SAGG_J_RIGHT_EQUI,
};
use crate::plan::s1::ast;
use crate::plan::s1::exec::star_leaves;
use crate::plan::star::exec::{sift_star_dim_init, sift_star_min_hash_bytes, sift_star_table_est};
use crate::plan::star::host::first_row_open;
use crate::plan::star::host::key_filters::star_try_scope_probe;
use crate::plan::star::lazy::exec::star_lazy_try;
use crate::plan::star::leaves::{dim_leaves_close, dim_leaves_next};
use crate::plan::star::probe::sift_star_dim_splits;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_planner::star_run_plan::{
    StarDimRunInfo, StarPassDim, star_budget, star_dim_budget, star_dim_none_empty,
    star_filters_fact, star_guards_ok, star_in_keys_budget, star_joins_none, star_next_pass,
    star_order_build_dims, star_pass_mode,
};
const SAGG_EMPTY_ANY: u32 = 3;
pub use crate::plan::join::pg::{CSiftAggFoundFact, CSiftAggFoundStats};
/// C-ABI mirror of `SiftMemTracker` (`src/core/memtrack.h`).
pub use sift_pg_agg_abi::f2_scope_exec_run::CSiftMemTracker;
/// C-ABI mirror of `SiftAggStarRun` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggStarRun {
    pub x: *const CSiftAggExt,
    pub css: *mut sift_abi::PgCustomScanState,
    pub first: *mut c_void,
    pub ps: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub leaves: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub dim: [CSiftStarDim; SIFT_STAR_MAX_DIMS],
    pub have: [bool; SIFT_STAR_MAX_DIMS],
    pub pass: [StarPassDim; SIFT_STAR_MAX_DIMS],
    pub read: [bool; SIFT_STAR_MAX_DIMS],
    pub fact: CSiftAggFoundFact,
    pub fact_src: *const c_void,
    pub found: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub fstats: CSiftAggFoundStats,
    pub keyed_read: *mut c_void,
    pub dc: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub kept: [bool; SIFT_STAR_MAX_DIMS],
    pub hits: u32,
    pub built: u32,
    pub shared: [bool; SIFT_STAR_MAX_DIMS],
    pub nshared: u32,
    pub radix: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub deferred: c_int,
    pub pair_empty: bool,
    pub passes: u32,
    pub nulls: [u32; SIFT_STAR_MAX_DIMS],
    pub key_filters: u32,
    pub scans_left: u32,
    pub budget: u64,
    pub bytes: u64,
    pub tracked_dim: u64,
    pub exec_budget: *mut c_void,
    pub unfiltered_fact_rows: f64,
    pub qcx: *mut sift_abi::HostMemCtx,
    pub cx: *mut sift_abi::HostMemCtx,
    pub rowcx: *mut sift_abi::HostMemCtx,
    pub mt: CSiftMemTracker,
}
/// C-ABI mirror of `SiftStarIntersectIn` (`src/agg/star/intersect.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftStarIntersectIn {
    pub x: *const CSiftAggExt,
    pub dim: *const CSiftStarDim,
    pub have: *const bool,
    pub pushes: *const bool,
    pub found: *const *const c_void,
    pub budget: u64,
}
#[inline]
pub fn star_shape_preserves_dim(m: u32) -> bool {
    matches!(
        m,
        SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}
#[inline]
fn star_preserves_only_dim(m: u32) -> bool {
    matches!(
        m,
        SAGG_J_RIGHT_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}
#[inline]
pub fn star_shape_emptied_by_dim(m: u32) -> bool {
    matches!(
        m,
        SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_RANGE_SMALL | SAGG_J_RANGE_SEMI
    )
}
#[inline]
fn star_parts_split(sh: &CSiftStarShape) -> bool {
    sh.nkeys > 0 && !star_period(sh.mode)
}
#[inline]
pub fn star_dim_split(r: &CSiftAggStarRun, d: usize) -> bool {
    r.pass[d].nparts > 1
        || r.pass[d].chunk > 0
        || r.pass[d].chunk_more
        || (r.pass[d].keyed && !r.pass[d].in_keys)
}
#[inline]
pub fn star_dim_lim(r: &CSiftAggStarRun, d: usize) -> bool {
    r.pass[d].nparts > 1 || r.pass[d].chunk_more || r.pass[d].keyed
}
pub fn star_streams_nulls(r: &CSiftAggStarRun, d: usize) -> Result<bool, SiftError> {
    let mode = unsafe { (*r.x).dim[d].mode };
    if !star_shape_preserves_dim(mode)
        || !r.found[d].is_null()
        || r.pass[d].part != 0
        || r.pass[d].chunk_more
        || r.pass[d].in_keys
        || r.radix[d].is_null()
    {
        return Ok(false);
    }
    Ok(star_leaves::starradix_parts_fields(r.radix[d].cast())?.0 > 0)
}
pub fn star_free_dim(r: &mut CSiftAggStarRun, d: usize) -> Result<(), SiftError> {
    if r.have[d] && !r.kept[d] && !r.shared[d] {
        let _ = star_leaves::star_dim_free((&raw mut r.dim[d]).cast())?;
    }
    r.have[d] = false;
    r.kept[d] = false;
    r.shared[d] = false;
    Ok(())
}
#[inline]
pub unsafe fn star_fill_shape(
    x: *const CSiftAggExt,
    d: usize,
    budget: u64,
) -> Result<CSiftStarShape, SiftError> {
    let mut sh: CSiftStarShape = FromZeros::new_zeroed();
    let _ =
        star_leaves::star_shape_of(x.cast_mut().cast(), d as u64, budget, (&raw mut sh).cast())?;
    Ok(sh)
}
#[inline]
unsafe fn star_radix_load_checked(
    rx: *mut sift_abi::PgNode,
    part: u32,
    sh: &CSiftStarShape,
    dim: *mut CSiftStarDim,
    fl: u64,
    chunk_more: &mut bool,
) -> Result<(), SiftError> {
    let ld = star_leaves::star_radix_load(
        rx,
        u64::from(part),
        (sh as *const CSiftStarShape).cast_mut().cast(),
        dim.cast(),
        fl,
    )?;
    *chunk_more = ld.1 != 0;
    if ld.0 == 0 {
        return Err(SiftError::limit(
            "the keys of a dimension of a star join do not fit work_mem",
            "Increase work_mem.",
        ));
    }
    Ok(())
}
#[inline]
fn star_radix_put_row<T>(
    radix: *mut sift_abi::PgNode,
    rd_buf: &[T],
    row_ptr: *mut sift_abi::PgNode,
    is_null: u64,
) -> Result<(), SiftError> {
    let _ =
        star_leaves::star_radix_put(radix, rd_buf.as_ptr().cast_mut().cast(), row_ptr, is_null)?;
    Ok(())
}
pub fn star_skip_dim(r_u64: *mut sift_abi::PgNode, d: usize) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *r_u64.cast::<CSiftAggStarRun>();
        let old = crate::plan::host::pg::switch(r.cx.cast());
        star_free_dim(r, d)?;
        r.dc[d] = ptr::null_mut();
        r.found[d] = ptr::null_mut();
        let b = star_dim_budget_impl(r_u64, d)?;
        let sh = star_fill_shape(r.x, d, b)?;
        sift_star_dim_init(&mut r.dim[d], &sh);
        let _ = star_leaves::star_dim_finish((&raw mut r.dim[d]).cast())?;
        r.have[d] = true;
        r.pass[d].dirty = true;
        let _ = crate::plan::host::pg::switch(old);
        Ok(())
    }
}
pub fn star_budget_for(ndims: c_int) -> Result<u64, SiftError> {
    let lim = star_leaves::hash_limit()?;
    Ok(star_budget(lim, ndims, MAX_ALLOC_SIZE))
}
pub fn star_dim_budget_impl(r_u64: *mut sift_abi::PgNode, d: usize) -> Result<u64, SiftError> {
    unsafe {
        let r = &*r_u64.cast::<CSiftAggStarRun>();
        let ndims = ((*r.x).ndims) as usize;
        let mut has_found = [false; SIFT_STAR_MAX_DIMS];
        let mut dim_bytes = [0u64; SIFT_STAR_MAX_DIMS];
        let mut min_hash = [0u64; SIFT_STAR_MAX_DIMS];
        let mut sh: CSiftStarShape = FromZeros::new_zeroed();
        for e in 0..ndims {
            has_found[e] = !r.found[e].is_null();
            dim_bytes[e] = r.dim[e].bytes;
            if !r.have[e] && r.found[e].is_null() && e != d {
                let _ = star_leaves::star_shape_of(
                    r.x.cast_mut().cast(),
                    e as u64,
                    0,
                    (&raw mut sh).cast(),
                )?;
                min_hash[e] = sift_star_min_hash_bytes(&sh);
            }
        }
        let _ =
            star_leaves::star_shape_of(r.x.cast_mut().cast(), d as u64, 0, (&raw mut sh).cast())?;
        let dense_shape = star_leaves::star_dense_shape((&raw const sh).cast_mut().cast())? != 0;
        let room = star_leaves::budget_room(r.exec_budget.cast(), r.tracked_dim)?;
        Ok(star_dim_budget(
            sift_planner::star_run_plan::StarDimBudgetArgs {
                lim: r.budget.min(room),
                ndims,
                d,
                have: &r.have[..ndims],
                has_found: &has_found[..ndims],
                dim_bytes: &dim_bytes[..ndims],
                min_hash_bytes: &min_hash[..ndims],
                target_is_dense: dense_shape,
                max_alloc_size: MAX_ALLOC_SIZE,
            },
        ))
    }
}
fn star_in_keys_budget_impl(r_u64: *mut sift_abi::PgNode, d: usize) -> Result<u64, SiftError> {
    unsafe {
        let r = &*r_u64.cast::<CSiftAggStarRun>();
        let ndims = ((*r.x).ndims) as usize;
        let mut dim_bytes = [0u64; SIFT_STAR_MAX_DIMS];
        for e in 0..ndims {
            dim_bytes[e] = r.dim[e].bytes;
        }
        let wm = ast::planner_settings()?;
        Ok(star_in_keys_budget(
            wm * 1024,
            ndims,
            d,
            &r.have[..ndims],
            &dim_bytes[..ndims],
            MAX_ALLOC_SIZE,
        ))
    }
}
pub fn star_guards_ok_impl(r: &CSiftAggStarRun, d: usize) -> bool {
    let x = unsafe { &*r.x };
    let ndims = x.ndims as usize;
    let mut nrows = [0u32; SIFT_STAR_MAX_DIMS];
    let mut any_row = [false; SIFT_STAR_MAX_DIMS];
    for g in 0..ndims {
        nrows[g] = r.dim[g].nrows;
        any_row[g] = r.pass[g].any_row;
    }
    star_guards_ok(
        ndims,
        x.dim[d].guard_dims,
        x.dim[d].guard_any_row,
        &nrows[..ndims],
        &any_row[..ndims],
    )
}
fn build_dim_run_info(
    r: &CSiftAggStarRun,
) -> Result<([StarDimRunInfo; SIFT_STAR_MAX_DIMS], usize), SiftError> {
    unsafe {
        let x = &*r.x;
        let ndims = x.ndims as usize;
        let mut out = [StarDimRunInfo::default(); SIFT_STAR_MAX_DIMS];
        for d in 0..ndims {
            out[d] = StarDimRunInfo {
                mode: x.dim[d].mode,
                nkeys: x.dim[d].nkeys,
                has_on: !x.on[d].is_null(),
                has_found: !r.found[d].is_null(),
                nrows: r.dim[d].nrows,
                nnull: r.dim[d].nnull,
                nparts: r.pass[d].nparts,
                chunk: r.pass[d].chunk,
                streams_nulls: star_streams_nulls(r, d)?,
            };
        }
        Ok((out, ndims))
    }
}
pub fn star_joins_none_impl(r: &CSiftAggStarRun) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    let x = unsafe { &*r.x };
    Ok(star_joins_none(
        sift_planner::star_run_plan::StarJoinsNoneArgs {
            dims: &dims[..ndims],
            nmain: x.nmain as usize,
            elem_semi: x.elem.semi,
            td_after: x.td_after as usize,
            empty_reads: x.empty_reads,
            probe_empty: x.probe_empty,
            pair_empty: r.pair_empty,
            quals_first: x.quals_first,
            key_raises: x.key_raises,
            dim_empty_none: x.dim_empty_none,
            dim_null_skips_fact: x.dim_null_skips_fact,
            td_empty_none: x.td_empty_none,
            td_empty_any_row: x.td_empty_any_row,
        },
    ))
}
fn star_dim_none_empty_impl(r: &CSiftAggStarRun) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    let x = unsafe { &*r.x };
    Ok(star_dim_none_empty(
        &dims[..ndims],
        x.nmain as usize,
        x.probe_empty,
        x.dim_empty_none,
    ))
}
pub fn star_filters_fact_impl(r_u64: *mut sift_abi::PgNode, d: usize) -> Result<bool, SiftError> {
    unsafe {
        let r = &*r_u64.cast::<CSiftAggStarRun>();
        let (dims, ndims) = build_dim_run_info(r)?;
        if d >= ndims {
            return Ok(false);
        }
        let x = &*r.x;
        Ok(star_filters_fact(
            sift_planner::star_run_plan::StarFiltersFactArgs {
                dims: &dims[..ndims],
                d,
                nmain: x.nmain as usize,
                elem_semi: x.elem.semi,
                td_after: x.td_after as usize,
                unnest: x.unnest,
                empty_reads: x.empty_reads,
                quals_first: x.quals_first,
                key_raises: x.key_raises,
                cut_equi_only: x.cut_equi_only,
            },
        ))
    }
}
fn star_load_radix(
    r_u64: *mut sift_abi::PgNode,
    d: usize,
    budget: u64,
    pass: u32,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *r_u64.cast::<CSiftAggStarRun>();
        let x = &*r.x;
        let rx = r.radix[d];
        let mut sh = star_fill_shape(r.x, d, budget)?;
        if r.pass[d].chunk > 0 || r.pass[d].in_keys {
            if r.pass[d].in_keys {
                sh.budget = star_in_keys_budget_impl(r_u64, d)?;
            }
            sh.mode = star_pass_mode(x.dim[d].mode, r.pass[d].keyed, r.pass[d].in_keys);
            let fl = u64::from(!r.pass[d].in_keys)
                | (u64::from(r.pass[d].in_keys) << 1)
                | (u64::from(r.pass[d].in_keys) << 2);
            star_radix_load_checked(
                rx.cast(),
                r.pass[d].part,
                &sh,
                &raw mut r.dim[d],
                fl,
                &mut r.pass[d].chunk_more,
            )?;
            return Ok(());
        }
        sh.mode = x.dim[d].mode;
        let fit = star_leaves::star_radix_fit(
            rx.cast(),
            u64::from(r.pass[d].part),
            (&raw const sh).cast_mut().cast(),
            (&raw mut r.dim[d]).cast(),
            u64::from(r.pass[d].part == 0 && pass == 0),
            (&raw mut r.pass[d].nparts).cast(),
        )?;
        r.pass[d].chunk_more = fit.1 != 0;
        if fit.0 != 0 {
            return Ok(());
        }
        let _ = star_leaves::star_dim_free((&raw mut r.dim[d]).cast())?;
        if !sift_star_chunks(x.dim[d].mode, !x.on[d].is_null()) {
            return Err(SiftError::limit("a dimension of a star join does not fit work_mem and no chunks of it answer the join", "Increase work_mem.").with_detail("A range semi or anti join, or an outer, semi or anti join with a condition on its pairs, is not read in chunks."));
        }
        let m = x.dim[d].mode;
        r.pass[d].keyed = m == SAGG_J_SEMI_EQUI || m == SAGG_J_ANTI_EQUI || star_keeps_fact(m);
        r.pass[d].chunk = 0;
        r.pass[d].in_keys = m == SAGG_J_SEMI_EQUI || m == SAGG_J_ANTI_EQUI;
        if r.pass[d].in_keys {
            sh.budget = star_in_keys_budget_impl(r_u64, d)?;
        }
        sh.mode = star_pass_mode(m, r.pass[d].keyed, r.pass[d].in_keys);
        let fl = u64::from(!r.pass[d].in_keys) | 2u64 | (u64::from(r.pass[d].in_keys) << 2);
        star_radix_load_checked(
            rx.cast(),
            r.pass[d].part,
            &sh,
            &raw mut r.dim[d],
            fl,
            &mut r.pass[d].chunk_more,
        )
    }
}
fn finish_cached_dim_hit(
    r: &mut CSiftAggStarRun,
    d: usize,
    old: *mut sift_abi::PgNode,
    is_shared: bool,
) -> Result<(), SiftError> {
    if !r.keyed_read.is_null() {
        let _ = star_leaves::dimcache_keyed_close(r.keyed_read.cast())?;
        r.keyed_read = ptr::null_mut();
    }
    if is_shared {
        r.shared[d] = true;
        r.nshared += 1;
    } else {
        r.pass[d].any_row = r.dim[d].nrows > 0 || r.dim[d].nnull > 0;
        r.kept[d] = true;
        r.hits += 1;
    }
    r.have[d] = true;
    r.pass[d].dirty = false;
    let _ = crate::plan::host::pg::switch(old);
    Ok(())
}
pub fn star_set_pair_empty(
    r: &mut CSiftAggStarRun,
    pushes: &[bool; SIFT_STAR_MAX_DIMS],
) -> Result<(), SiftError> {
    let isin = CSiftStarIntersectIn {
        x: r.x,
        dim: r.dim.as_ptr(),
        have: r.have.as_ptr(),
        pushes: pushes.as_ptr(),
        found: (r.found.as_ptr() as *const *const sift_abi::PgNode).cast(),
        budget: r.budget,
    };
    r.pair_empty = star_leaves::star_intersect_empty((&raw const isin).cast_mut().cast())? != 0;
    Ok(())
}
