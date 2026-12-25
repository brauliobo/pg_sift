//! Full Rust implementation of `agg_plan_star_run.c` (996 LOC), backed by
//! safe `sift_planner::star_run_plan` and existing `agg2_planner_ffi::star_*` engines.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::star_run_plan::{
    StarDimRunInfo, StarPassDim, star_budget, star_dim_budget, star_dim_none_empty,
    star_filters_fact, star_guards_ok, star_in_keys_budget, star_joins_none, star_next_pass,
    star_order_build_dims, star_pass_mode,
};

use crate::agg2_planner_ffi::star_abi::{
    CSiftStarDim, CSiftStarRow, CSiftStarShape, SAGG_J_ANTI_EQUI, SAGG_J_FULL_EQUI,
    SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_J_RANGE_ANTI, SAGG_J_RANGE_LEFT,
    SAGG_J_RANGE_RIGHT, SAGG_J_RANGE_SEMI, SAGG_J_RANGE_SMALL, SAGG_J_RIGHT_ANTI,
    SAGG_J_RIGHT_EQUI, SAGG_J_SEMI_EQUI,
};
use crate::agg2_planner_ffi::star_exec::{
    sift_star_dim_init, sift_star_min_hash_bytes, sift_star_table_est,
};
use crate::agg2_planner_ffi::star_probe::sift_star_dim_splits;
use crate::flip6_planner::star_lazy_ffi::star_lazy_try;
use crate::flip6_planner::star_leaves_ffi::{dim_leaves_close, dim_leaves_next};
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use crate::r3_ajsp_ffi::s1_star_host::{first_row_open, star_try_scope_probe};
use crate::r3_apv_ffi::s1_host::{s1_ast_q, s1_exec_6, s1_exec_q};

const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
const SSO_DONE: u64 = 0;
const SSO_EMPTY: u64 = 1;
const SSO_SCAN: u64 = 2;
const SAGG_EMPTY_ALL: u32 = 2;
const SAGG_EMPTY_ANY: u32 = 3;

/// C-ABI mirror of `SiftAggFoundFact` (`src/agg/join/found.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFoundFact {
    pub ops: *const c_void,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub snap: *mut c_void,
}

/// C-ABI mirror of `SiftAggFoundStats` (`src/agg/join/found.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFoundStats {
    pub proofs: u32,
    pub keys: u64,
    pub probes: u64,
    pub why: *const c_char,
}

/// C-ABI mirror of `SiftMemTracker` (`src/core/memtrack.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMemTracker {
    pub name: *const c_char,
    pub root_cx: *mut c_void,
    pub cls: u32,
    pub budget: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub peak_bytes: usize,
    pub checks: u64,
    pub sample_mask: u32,
    pub sample_cnt: u32,
    pub last_used: usize,
    pub admitted_bytes: usize,
    pub admit_denied: bool,
    pub owns_cx: bool,
    pub parent: *mut CSiftMemTracker,
    pub base: usize,
}

/// C-ABI mirror of `SiftAggStarRun` (`src/agg/star/run_int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggStarRun {
    pub x: *const CSiftAggExt,
    pub css: *mut c_void,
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
    pub qcx: *mut c_void,
    pub cx: *mut c_void,
    pub rowcx: *mut c_void,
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
pub(crate) fn star_shape_preserves_dim(m: u32) -> bool {
    matches!(m, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI)
}

#[inline]
fn star_preserves_only_dim(m: u32) -> bool {
    matches!(m, SAGG_J_RIGHT_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI)
}

#[inline]
pub(crate) fn star_shape_emptied_by_dim(m: u32) -> bool {
    matches!(m, SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_RANGE_SMALL | SAGG_J_RANGE_SEMI)
}

#[inline]
fn star_keeps_fact(m: u32) -> bool {
    matches!(m, SAGG_J_LEFT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_LEFT)
}

#[inline]
fn star_filters(m: u32) -> bool {
    matches!(m, SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI | SAGG_J_RANGE_SEMI | SAGG_J_RANGE_ANTI)
}

#[inline]
fn star_period(m: u32) -> bool {
    matches!(m, SAGG_J_RANGE_SMALL | SAGG_J_RANGE_SEMI | SAGG_J_RANGE_ANTI | SAGG_J_RANGE_RIGHT | SAGG_J_RANGE_LEFT)
}

#[inline]
fn star_chunks(m: u32, on: bool) -> bool {
    match m {
        SAGG_J_INNER_EQUI | SAGG_J_RANGE_SMALL => true,
        SAGG_J_LEFT_EQUI | SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI => !on,
        SAGG_J_RANGE_LEFT | SAGG_J_RANGE_RIGHT => !on,
        _ => false,
    }
}

#[inline]
fn star_parts_split(sh: &CSiftStarShape) -> bool {
    sh.nkeys > 0 && !star_period(sh.mode)
}

#[inline]
pub(crate) fn star_dim_split(r: &CSiftAggStarRun, d: usize) -> bool {
    r.pass[d].nparts > 1 || r.pass[d].chunk > 0 || r.pass[d].chunk_more || (r.pass[d].keyed && !r.pass[d].in_keys)
}

#[inline]
pub(crate) fn star_dim_lim(r: &CSiftAggStarRun, d: usize) -> bool {
    r.pass[d].nparts > 1 || r.pass[d].chunk_more || r.pass[d].keyed
}

pub(crate) fn star_streams_nulls(r: &CSiftAggStarRun, d: usize) -> Result<bool, SiftError> {
    // SAFETY: `r.x` is valid.
    let mode = unsafe { (*r.x).dim[d].mode };
    if !star_shape_preserves_dim(mode) || !r.found[d].is_null() || r.pass[d].part != 0 || r.pass[d].chunk_more || r.pass[d].in_keys || r.radix[d].is_null() {
        return Ok(false);
    }
    Ok(s1_exec_6(23, [r.radix[d] as usize as u64, 0, 0, 0, 0, 0], 4, 7)?[0] > 0)
}

pub(crate) fn star_free_dim(r: &mut CSiftAggStarRun, d: usize) -> Result<(), SiftError> {
    if r.have[d] && !r.kept[d] && !r.shared[d] {
        let _ = s1_exec_6(23, [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0], 3, 1)?;
    }
    r.have[d] = false;
    r.kept[d] = false;
    r.shared[d] = false;
    Ok(())
}

pub(crate) fn star_skip_dim(r_u64: u64, d: usize) -> Result<(), SiftError> {
    // SAFETY: `r_u64` is a valid `CSiftAggStarRun`.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let old = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?[0];
    star_free_dim(r, d)?;
    r.dc[d] = ptr::null_mut();
    r.found[d] = ptr::null_mut();
    let b = star_dim_budget_impl(r_u64, d)?;
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    let _ = s1_exec_6(23, [r.x as usize as u64, d as u64, b, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
    unsafe { sift_star_dim_init(&mut r.dim[d], &sh) };
    let _ = s1_exec_6(23, [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0], 3, 2)?;
    r.have[d] = true;
    r.pass[d].dirty = true;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

pub(crate) fn star_budget_for(ndims: c_int) -> Result<u64, SiftError> {
    let lim = s1_exec_6(23, [0; 6], 6, 12)?[0];
    Ok(star_budget(lim, ndims, MAX_ALLOC_SIZE))
}

pub(crate) fn star_dim_budget_impl(r_u64: u64, d: usize) -> Result<u64, SiftError> {
    // SAFETY: `r_u64` is valid `CSiftAggStarRun`.
    let r = unsafe { &*(r_u64 as usize as *const CSiftAggStarRun) };
    let ndims = unsafe { (*r.x).ndims } as usize;
    let mut has_found = [false; SIFT_STAR_MAX_DIMS];
    let mut dim_bytes = [0u64; SIFT_STAR_MAX_DIMS];
    let mut min_hash = [0u64; SIFT_STAR_MAX_DIMS];
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    for e in 0..ndims {
        has_found[e] = !r.found[e].is_null();
        dim_bytes[e] = r.dim[e].bytes;
        if !r.have[e] && r.found[e].is_null() && e != d {
            let _ = s1_exec_6(23, [r.x as usize as u64, e as u64, 0, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
            min_hash[e] = unsafe { sift_star_min_hash_bytes(&sh) };
        }
    }
    let _ = s1_exec_6(23, [r.x as usize as u64, d as u64, 0, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
    let dense_shape = s1_exec_6(23, [(&raw const sh) as usize as u64, 0, 0, 0, 0, 0], 3, 6)?[0] != 0;
    let room = s1_exec_6(23, [r.exec_budget as usize as u64, r.tracked_dim, 0, 0, 0, 0], 6, 8)?[0];
    Ok(star_dim_budget(
        r.budget.min(room),
        ndims,
        d,
        &r.have[..ndims],
        &has_found[..ndims],
        &dim_bytes[..ndims],
        &min_hash[..ndims],
        dense_shape,
        MAX_ALLOC_SIZE,
    ))
}

fn star_in_keys_budget_impl(r_u64: u64, d: usize) -> Result<u64, SiftError> {
    // SAFETY: `r_u64` is valid `CSiftAggStarRun`.
    let r = unsafe { &*(r_u64 as usize as *const CSiftAggStarRun) };
    let ndims = unsafe { (*r.x).ndims } as usize;
    let mut dim_bytes = [0u64; SIFT_STAR_MAX_DIMS];
    for e in 0..ndims {
        dim_bytes[e] = r.dim[e].bytes;
    }
    let wm = s1_ast_q(26, 0, 0, 0, 0, 5)?[3];
    Ok(star_in_keys_budget(wm * 1024, ndims, d, &r.have[..ndims], &dim_bytes[..ndims], MAX_ALLOC_SIZE))
}

pub(crate) fn star_guards_ok_impl(r: &CSiftAggStarRun, d: usize) -> bool {
    // SAFETY: `r.x` is valid.
    let x = unsafe { &*r.x };
    let ndims = x.ndims as usize;
    let mut nrows = [0u32; SIFT_STAR_MAX_DIMS];
    let mut any_row = [false; SIFT_STAR_MAX_DIMS];
    for g in 0..ndims {
        nrows[g] = r.dim[g].nrows;
        any_row[g] = r.pass[g].any_row;
    }
    star_guards_ok(ndims, x.dim[d].guard_dims, x.dim[d].guard_any_row, &nrows[..ndims], &any_row[..ndims])
}

fn build_dim_run_info(r: &CSiftAggStarRun) -> Result<([StarDimRunInfo; SIFT_STAR_MAX_DIMS], usize), SiftError> {
    // SAFETY: `r.x` is valid.
    let x = unsafe { &*r.x };
    let ndims = x.ndims as usize;
    let mut out: [StarDimRunInfo; SIFT_STAR_MAX_DIMS] = unsafe { core::mem::zeroed() };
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

pub(crate) fn star_joins_none_impl(r: &CSiftAggStarRun) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    // SAFETY: `r.x` is valid.
    let x = unsafe { &*r.x };
    Ok(star_joins_none(
        &dims[..ndims], x.nmain as usize, x.elem.semi, x.td_after as usize,
        x.empty_reads, x.probe_empty, r.pair_empty, x.quals_first, x.key_raises,
        x.dim_empty_none, x.dim_null_skips_fact, x.td_empty_none, x.td_empty_any_row,
    ))
}

fn star_dim_none_empty_impl(r: &CSiftAggStarRun) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    // SAFETY: `r.x` is valid.
    let x = unsafe { &*r.x };
    Ok(star_dim_none_empty(&dims[..ndims], x.nmain as usize, x.probe_empty, x.dim_empty_none))
}

pub(crate) fn star_filters_fact_impl(r_u64: u64, d: usize) -> Result<bool, SiftError> {
    // SAFETY: `r_u64` is valid `CSiftAggStarRun`.
    let r = unsafe { &*(r_u64 as usize as *const CSiftAggStarRun) };
    let (dims, ndims) = build_dim_run_info(r)?;
    if d >= ndims {
        return Ok(false);
    }
    // SAFETY: `r.x` is valid.
    let x = unsafe { &*r.x };
    Ok(star_filters_fact(
        &dims[..ndims], d, x.nmain as usize, x.elem.semi, x.td_after as usize,
        x.unnest, x.empty_reads, x.quals_first, x.key_raises, x.cut_equi_only,
    ))
}

fn star_load_radix(r_u64: u64, d: usize, budget: u64, pass: u32) -> Result<(), SiftError> {
    // SAFETY: `r_u64` and `r.x` are valid.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let x = unsafe { &*r.x };
    let rx = r.radix[d] as usize as u64;
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    let _ = s1_exec_6(23, [r.x as usize as u64, d as u64, budget, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
    if r.pass[d].chunk > 0 || r.pass[d].in_keys {
        if r.pass[d].in_keys {
            sh.budget = star_in_keys_budget_impl(r_u64, d)?;
        }
        sh.mode = star_pass_mode(x.dim[d].mode, r.pass[d].keyed, r.pass[d].in_keys);
        let fl = u64::from(!r.pass[d].in_keys) | (u64::from(r.pass[d].in_keys) << 1) | (u64::from(r.pass[d].in_keys) << 2);
        let ld = s1_exec_6(23, [rx, u64::from(r.pass[d].part), (&raw const sh) as usize as u64, (&raw mut r.dim[d]) as usize as u64, fl, 0], 4, 5)?;
        r.pass[d].chunk_more = ld[1] != 0;
        if ld[0] == 0 {
            return Err(SiftError::Limit { msg: "the keys of a dimension of a star join do not fit work_mem".into(), detail: String::new(), hint: "Increase work_mem.".into() });
        }
        return Ok(());
    }
    sh.mode = x.dim[d].mode;
    let fit = s1_exec_6(23, [rx, u64::from(r.pass[d].part), (&raw const sh) as usize as u64, (&raw mut r.dim[d]) as usize as u64, u64::from(r.pass[d].part == 0 && pass == 0), (&raw mut r.pass[d].nparts) as usize as u64], 4, 4)?;
    r.pass[d].chunk_more = fit[1] != 0;
    if fit[0] != 0 {
        return Ok(());
    }
    let _ = s1_exec_6(23, [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0], 3, 1)?;
    if !star_chunks(x.dim[d].mode, !x.on[d].is_null()) {
        return Err(SiftError::Limit {
            msg: "a dimension of a star join does not fit work_mem and no chunks of it answer the join".into(),
            detail: "A range semi or anti join, or an outer, semi or anti join with a condition on its pairs, is not read in chunks.".into(),
            hint: "Increase work_mem.".into(),
        });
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
    let ld = s1_exec_6(23, [rx, u64::from(r.pass[d].part), (&raw const sh) as usize as u64, (&raw mut r.dim[d]) as usize as u64, fl, 0], 4, 5)?;
    r.pass[d].chunk_more = ld[1] != 0;
    if ld[0] == 0 {
        return Err(SiftError::Limit { msg: "the keys of a dimension of a star join do not fit work_mem".into(), detail: String::new(), hint: "Increase work_mem.".into() });
    }
    Ok(())
}

fn finish_cached_dim_hit(r: &mut CSiftAggStarRun, d: usize, old: u64, is_shared: bool) -> Result<(), SiftError> {
    if !r.keyed_read.is_null() {
        let _ = s1_exec_6(23, [r.keyed_read as usize as u64, 0, 0, 0, 0, 0], 5, 6)?;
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
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

pub(crate) fn star_set_pair_empty(
    r: &mut CSiftAggStarRun,
    pushes: &[bool; SIFT_STAR_MAX_DIMS],
) -> Result<(), SiftError> {
    let isin = CSiftStarIntersectIn {
        x: r.x,
        dim: r.dim.as_ptr(),
        have: r.have.as_ptr(),
        pushes: pushes.as_ptr(),
        found: r.found.as_ptr() as *const *const c_void,
        budget: r.budget,
    };
    r.pair_empty = s1_exec_6(23, [(&raw const isin) as usize as u64, 0, 0, 0, 0, 0], 3, 8)?[0] != 0;
    Ok(())
}

pub(crate) fn star_build_dim(r_u64: u64, d: usize, pass: u32) -> Result<(), SiftError> {
    // SAFETY: `r_u64` and `r.x` are valid.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let x = unsafe { &*r.x };
    let old = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?[0];
    let budget = star_dim_budget_impl(r_u64, d)?;
    let pres = star_shape_preserves_dim(x.dim[d].mode);
    let (mut gm_all, mut gm_any) = (0u32, 0u32);
    for i in 0..(x.ndims as usize) {
        gm_all |= x.dim[i].guard_dims;
        gm_any |= x.dim[i].guard_any_row;
    }
    star_free_dim(r, d)?;
    r.dc[d] = ptr::null_mut();
    if pass == 0 && !r.radix[d].is_null() {
        let _ = s1_exec_6(23, [r.radix[d] as usize as u64, 0, 0, 0, 0, 0], 4, 1)?;
        r.radix[d] = ptr::null_mut();
    }
    if pass == 0 && (gm_all & (1u32 << d)) == 0 && star_try_scope_probe(r_u64, d as i32, budget)? {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    if pass == 0 && !r.fact.ops.is_null() && !(x.ntests > 0 && !x.quals_first) && (gm_all & (1u32 << d)) == 0 {
        r.found[d] = s1_exec_6(23, [(&raw const r.fact) as usize as u64, r.x as usize as u64, d as u64, r.ps[d] as usize as u64, r.cx as usize as u64, (&raw mut r.fstats) as usize as u64], 5, 1)?[0] as usize as *mut c_void;
    }
    if !r.found[d].is_null() {
        r.pass[d].dirty = false;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    if !r.radix[d].is_null() && s1_exec_6(23, [r.radix[d] as usize as u64, 0, 0, 0, 0, 0], 4, 7)?[1] != 0 {
        star_load_radix(r_u64, d, budget, pass)?;
        r.dim[d].nnull = r.nulls[d];
        r.pass[d].any_row = true;
        r.have[d] = true;
        r.pass[d].dirty = false;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    if pass == 0 && r.leaves[d].is_null() {
        r.keyed_read = s1_exec_6(23, [r.ps[d] as usize as u64, r.qcx as usize as u64, 0, 0, 0, 0], 5, 4)?[0] as usize as *mut c_void;
    }
    if pass == 0 && r.keyed_read.is_null() && (gm_any & (1u32 << d)) == 0
        && star_lazy_try(r.ps[d] as usize as u64, r.x as usize as u64, d as i32, budget, r.unfiltered_fact_rows, r.fact_src as usize as u64, r.cx as usize as u64, (&raw mut r.dim[d]) as usize as u64)?
    {
        if !r.dim[d].lazy.is_null() && (s1_exec_6(22, [r.dim[d].lazy as usize as u64, 0, 0, 0, 0, 0], 3, 8)?[0] >> 32) != 0 {
            r.nshared += 1;
        }
        r.have[d] = true;
        r.pass[d].dirty = false;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    if pass == 0 {
        let _ = s1_exec_6(23, [r.x as usize as u64, d as u64, budget, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
        r.dc[d] = s1_exec_6(23, [r.ps[d] as usize as u64, (&raw const x.dim[d]) as usize as u64, (&raw const sh) as usize as u64, r.cx as usize as u64, 0, 0], 5, 7)?[0] as usize as *mut c_void;
        if !r.dc[d].is_null() && s1_exec_6(23, [r.dc[d] as usize as u64, budget, (&raw mut r.dim[d]) as usize as u64, 0, 0, 0], 5, 8)?[0] != 0 {
            return finish_cached_dim_hit(r, d, old, false);
        }
        if !r.dc[d].is_null() && s1_exec_6(23, [r.dc[d] as usize as u64, 0, 0, 0, 0, 0], 5, 9)?[0] == 0 {
            r.dc[d] = ptr::null_mut();
        }
    }
    let mut keep = pass == 0 && !r.dc[d].is_null();
    let mut share = 0u64;
    let mut hit = false;
    if pass == 0 && (gm_any & (1u32 << d)) == 0 {
        let _ = s1_exec_6(23, [r.x as usize as u64, d as u64, budget, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
        let so = s1_exec_6(23, [r.ps[d] as usize as u64, (&raw const x.dim[d]) as usize as u64, (&raw const sh) as usize as u64, (&raw mut r.dim[d]) as usize as u64, 0, 0], 6, 0)?;
        share = so[0];
        hit = so[1] != 0;
        if keep && !hit && share != 0 {
            let _ = s1_exec_6(23, [share, 0, 0, 0, 0, 0], 6, 1)?;
            share = 0;
        }
    }
    if hit {
        return finish_cached_dim_hit(r, d, old, true);
    }
    if r.read[d] {
        if !r.leaves[d].is_null() {
            dim_leaves_close(r.leaves[d] as usize as u64)?;
        } else {
            let o2 = s1_exec_q(1, r.qcx as usize as u64, 0, 0, 0, 7)?[0];
            let _ = s1_exec_q(3, r.ps[d] as usize as u64, 0, 0, 0, 14)?;
            let _ = s1_exec_q(1, o2, 0, 0, 0, 7)?;
        }
    }
    r.read[d] = true;
    r.pass[d].any_row = false;
    r.nulls[d] = 0;
    if r.leaves[d].is_null() && r.keyed_read.is_null() {
        r.keyed_read = s1_exec_6(23, [r.ps[d] as usize as u64, r.qcx as usize as u64, 0, 0, 0, 0], 5, 4)?[0] as usize as *mut c_void;
    }
    let mut rd_buf = [0u64; 256];
    let _ = s1_exec_6(22, [r.x as usize as u64, budget, rd_buf.as_mut_ptr() as usize as u64, 0, 0, 0], 13, d as i64)?;
    // SAFETY: `StarRead` starts with `CSiftStarShape`.
    let rd_shape = unsafe { &*(rd_buf.as_ptr().cast::<CSiftStarShape>()) };
    let dim_cx = if keep {
        s1_exec_6(23, [r.dc[d] as usize as u64, 0, 0, 0, 0, 0], 5, 10)?[0]
    } else if share != 0 {
        s1_exec_6(23, [share, 0, 0, 0, 0, 0], 6, 2)?[0]
    } else {
        r.cx as usize as u64
    };
    let _ = s1_exec_q(1, dim_cx, 0, 0, 0, 7)?;
    unsafe { sift_star_dim_init(&mut r.dim[d], rd_shape) };
    let dedup = star_filters(rd_shape.mode) && !rd_shape.on && !star_period(rd_shape.mode) && rd_shape.npay == 0;
    let mut spilled = false;
    loop {
        let o3 = s1_exec_q(1, r.qcx as usize as u64, 0, 0, 0, 7)?[0];
        let slot = if !r.keyed_read.is_null() {
            s1_exec_6(23, [r.keyed_read as usize as u64, 0, 0, 0, 0, 0], 5, 5)?[0]
        } else if !r.leaves[d].is_null() {
            dim_leaves_next(r.leaves[d] as usize as u64)?
        } else {
            s1_exec_q(3, r.ps[d] as usize as u64, 0, 0, 0, 13)?[0]
        };
        let _ = s1_exec_q(1, o3, 0, 0, 0, 7)?;
        if slot == 0 || s1_exec_q(2, slot, 0, 0, 0, 16)?[0] != 0 {
            break;
        }
        r.pass[d].any_row = true;
        let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
        let _ = s1_exec_q(1, r.rowcx as usize as u64, 0, 0, 0, 2)?;
        let o4 = s1_exec_q(1, r.rowcx as usize as u64, 0, 0, 0, 7)?[0];
        let mut row: CSiftStarRow = unsafe { core::mem::zeroed() };
        let anynull = s1_exec_6(23, [r.x as usize as u64, d as u64, rd_buf.as_ptr() as usize as u64, slot, u64::from(pres), (&raw mut row) as usize as u64], 3, 7)?[0] != 0;
        let _ = s1_exec_q(1, o4, 0, 0, 0, 7)?;
        if anynull {
            r.nulls[d] += 1;
            if pres {
                let cur = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?[0];
                if r.radix[d].is_null() {
                    r.radix[d] = s1_exec_6(23, [r.cx as usize as u64, 0, 0, 0, 0, 0], 4, 0)?[0] as usize as *mut c_void;
                }
                let _ = s1_exec_6(23, [r.radix[d] as usize as u64, rd_buf.as_ptr() as usize as u64, (&raw const row) as usize as u64, 1, 0, 0], 4, 2)?;
                let _ = s1_exec_q(1, cur, 0, 0, 0, 7)?;
            }
            continue;
        }
        if spilled {
            let _ = s1_exec_6(23, [r.radix[d] as usize as u64, rd_buf.as_ptr() as usize as u64, (&raw const row) as usize as u64, 0, 0, 0], 4, 2)?;
            continue;
        }
        let added = s1_exec_6(23, [(&raw mut r.dim[d]) as usize as u64, (&raw const row) as usize as u64, 0, 0, 0, 0], 3, if dedup { 4 } else { 3 })?[0] != 0;
        if !added {
            let mut nparts = 1u32;
            let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?;
            if star_parts_split(rd_shape) && unsafe { sift_star_dim_splits(&r.dim[d], 2) } {
                let pm = s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 5)?;
                let er = f64::from_bits(pm[0]).max(f64::from(r.dim[d].nrows));
                let avs = if r.dim[d].nrows > 0 { (r.dim[d].bytes as f64) / f64::from(r.dim[d].nrows) } else { pm[1] as f64 };
                let maxp = s1_exec_6(23, [0; 6], 6, 11)?[0] as u32;
                let mut n = 2u32;
                while n < maxp && unsafe { sift_star_table_est(rd_shape, er / f64::from(n), avs) } > (budget as f64) {
                    n <<= 1;
                }
                nparts = n;
            }
            if r.radix[d].is_null() {
                r.radix[d] = s1_exec_6(23, [r.cx as usize as u64, 0, 0, 0, 0, 0], 4, 0)?[0] as usize as *mut c_void;
            }
            let _ = s1_exec_6(23, [r.radix[d] as usize as u64, (&raw const r.dim[d]) as usize as u64, u64::from(nparts), 0, 0, 0], 4, 3)?;
            let _ = s1_exec_6(23, [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0], 3, 1)?;
            if share != 0 {
                let _ = s1_exec_6(23, [share, 0, 0, 0, 0, 0], 6, 1)?;
                share = 0;
            }
            keep = false;
            let _ = s1_exec_6(23, [r.radix[d] as usize as u64, rd_buf.as_ptr() as usize as u64, (&raw const row) as usize as u64, 0, 0, 0], 4, 2)?;
            r.pass[d].nparts = nparts;
            r.pass[d].part = 0;
            spilled = true;
        } else if dedup && rd_shape.nkeys == 0 {
            break;
        }
    }
    if !r.keyed_read.is_null() {
        let _ = s1_exec_6(23, [r.keyed_read as usize as u64, 0, 0, 0, 0, 0], 5, 6)?;
        r.keyed_read = ptr::null_mut();
    }
    let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?;
    if spilled {
        star_load_radix(r_u64, d, budget, pass)?;
    } else {
        let _ = s1_exec_q(1, dim_cx, 0, 0, 0, 7)?;
        let _ = s1_exec_6(23, [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0], 3, 2)?;
        r.dim[d].nnull = r.nulls[d];
        let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?;
        if keep {
            r.built += 1;
            r.kept[d] = s1_exec_6(23, [r.dc[d] as usize as u64, (&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0], 5, 11)?[0] != 0;
        } else if share != 0 {
            let _ = s1_exec_6(23, [share, (&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0], 6, 3)?;
            r.shared[d] = true;
        }
    }
    r.dim[d].nnull = r.nulls[d];
    r.have[d] = true;
    r.pass[d].dirty = false;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

pub(crate) fn star_record_and_pair(r_u64: u64) -> Result<(), SiftError> {
    // SAFETY: `r_u64` and `r.x` are valid.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let ndims = unsafe { (*r.x).ndims } as usize;
    let (mut live, mut peak) = (0u64, 0u64);
    for d in 0..ndims {
        if r.have[d] {
            live += r.dim[d].bytes;
            peak = peak.max(s1_exec_6(23, [(&raw const r.dim[d]) as usize as u64, 0, 0, 0, 0, 0], 3, 5)?[0]);
        }
    }
    r.bytes = r.bytes.max(live + peak);
    if peak > 0 {
        let _ = s1_exec_6(23, [r.exec_budget as usize as u64, (&raw mut r.tracked_dim) as usize as u64, live + peak, 0, 0, 0], 6, 7)?;
    }
    let _ = s1_exec_6(23, [r.exec_budget as usize as u64, (&raw mut r.tracked_dim) as usize as u64, live, 0, 0, 0], 6, 7)?;
    let mut pushes = [false; SIFT_STAR_MAX_DIMS];
    for (d, slot) in pushes.iter_mut().take(ndims).enumerate() {
        *slot = star_filters_fact_impl(r_u64, d)?;
    }
    star_set_pair_empty(r, &pushes)
}

pub(crate) fn star_open_impl(r_u64: u64, pass: u32, scans: u32) -> Result<u64, SiftError> {
    // SAFETY: `r_u64` and `r.x` are valid.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let x = unsafe { &*r.x };
    let ndims = x.ndims as usize;
    if pass == 0 {
        for d in 0..ndims {
            r.pass[d] = StarPassDim { part: 0, nparts: r.pass[d].nparts, chunk: 0, chunk_more: false, keyed: false, in_keys: false, dirty: true, any_row: false };
        }
    } else if !star_next_pass(&mut r.pass[..ndims]) {
        return Ok(SSO_DONE);
    }
    r.passes = pass + 1;
    r.scans_left = scans;
    let (mut pres, mut any_raises) = (false, false);
    for d in 0..ndims {
        pres |= star_shape_preserves_dim(x.dim[d].mode);
        if r.pass[d].dirty {
            star_free_dim(r, d)?;
        }
        if (d as i32) != r.deferred && x.dim[d].guard_dims == 0 && r.pass[d].dirty && s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 3)?[0] != 0 {
            any_raises = true;
        }
    }
    if r.deferred >= 0 {
        // SAFETY: zero-init deferred `CSiftStarDim`.
        r.dim[r.deferred as usize] = unsafe { core::mem::zeroed() };
    }
    let (mut gd, mut dt, mut hs, mut md, mut pc) = (
        [0u32; SIFT_STAR_MAX_DIMS],
        [false; SIFT_STAR_MAX_DIMS],
        [false; SIFT_STAR_MAX_DIMS],
        [0u32; SIFT_STAR_MAX_DIMS],
        [0.0f64; SIFT_STAR_MAX_DIMS],
    );
    for d in 0..ndims {
        gd[d] = x.dim[d].guard_dims;
        dt[d] = r.pass[d].dirty;
        hs[d] = x.dim[d].scope_summary_oid != 0;
        md[d] = x.dim[d].mode;
        pc[d] = f64::from_bits(s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 4)?[0]);
    }
    let mut order: [c_int; SIFT_STAR_MAX_DIMS] = [0; SIFT_STAR_MAX_DIMS];
    let norder = star_order_build_dims(ndims, r.deferred, any_raises, x.nmain as usize, &gd[..ndims], &dt[..ndims], &hs[..ndims], &md[..ndims], &pc[..ndims], &mut order[..ndims]);
    let mut emptied = false;
    for &d_i in &order[..norder] {
        let d = d_i as usize;
        if emptied {
            star_skip_dim(r_u64, d)?;
        } else {
            star_build_dim(r_u64, d, pass)?;
            if !pres && !any_raises && x.probe_empty != SAGG_EMPTY_ALL && d < (x.nmain as usize) && star_shape_emptied_by_dim(x.dim[d].mode) && r.found[d].is_null() && r.dim[d].nrows == 0 && r.dim[d].nnull == 0 {
                emptied = true;
            }
        }
    }
    for d in 0..ndims {
        if (d as i32) != r.deferred && x.dim[d].guard_dims != 0 {
            if emptied || !star_guards_ok_impl(r, d) {
                star_skip_dim(r_u64, d)?;
            } else if r.pass[d].dirty {
                star_build_dim(r_u64, d, pass)?;
            }
        }
    }
    let _ = s1_exec_6(23, [(&raw mut r.mt) as usize as u64, 0, 0, 0, 0, 0], 6, 5)?;
    let mut split = 0u32;
    for d in 0..ndims {
        split += u32::from(star_dim_split(r, d));
    }
    star_record_and_pair(r_u64)?;
    if split > 1 && pres {
        return Err(SiftError::Limit {
            msg: "more than one star join dimension exceeded its work_mem budget".into(),
            detail: String::new(),
            hint: "Increase work_mem or run the statement with sift.enable_agg = off.".into(),
        });
    }
    let ncheck = if x.elem.semi { x.nmain } else { x.td_after } as usize;
    for d in 0..ncheck {
        let pe = x.probe_empty == SAGG_EMPTY_ALL || (x.probe_empty == SAGG_EMPTY_ANY && r.dim[d].nnull > 0);
        if star_preserves_only_dim(x.dim[d].mode) && r.found[d].is_null() && r.dim[d].nrows == 0 && !star_streams_nulls(r, d)? && !pe {
            let empty_none = x.probe_empty != SAGG_EMPTY_ALL && ((x.dim_empty_none >> d) & 1) != 0 && r.found[d].is_null() && r.dim[d].nrows == 0 && r.dim[d].nnull == 0;
            return if empty_none { Ok(SSO_EMPTY) } else { first_row_open(r.x as usize as u64, r.first as usize as u64) };
        }
    }
    if !pres && star_dim_none_empty_impl(r)? {
        return Ok(SSO_EMPTY);
    }
    if !pres && star_joins_none_impl(r)? {
        return first_row_open(r.x as usize as u64, r.first as usize as u64);
    }
    Ok(SSO_SCAN)
}

