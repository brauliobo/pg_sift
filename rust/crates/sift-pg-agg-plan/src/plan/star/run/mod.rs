#[cfg(feature = "host-pg")]
pub mod exec;
use crate::pg::NodeOpt;
use crate::plan::abi::star::{
    CSiftStarRow, SAGG_J_ANTI_EQUI, SAGG_J_INNER_EQUI, SAGG_J_RANGE_SEMI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI,
    star_filters, star_keeps_fact, star_period,
};
use crate::plan::bridge::shells::sift_star_intersect_empty;
use crate::plan::bridge::support::sift_star_chunks;
use crate::plan::consts::{
    MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE, SAGG_EMPTY_ALL, SAGG_J_FULL_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI,
    SAGG_J_RIGHT_EQUI, SSO_DONE_WORD as SSO_DONE, SSO_EMPTY, SSO_SCAN_WORD as SSO_SCAN,
};
use crate::plan::join::lookup_found::CSiftAggFound;
use crate::plan::s1::ast;
use crate::plan::s1::exec::star_leaves;
use crate::plan::star::exec::{sift_star_dim_init, sift_star_min_hash_bytes, sift_star_table_est};
use crate::plan::star::host::first_row_open;
use crate::plan::star::host::key_filters::star_try_scope_probe;
use crate::plan::star::lazy::exec::star_lazy_try;
use crate::plan::star::leaves::{RustDimLeaves, dim_leaves_close, dim_leaves_next};
use crate::plan::star::probe::sift_star_dim_splits;
use crate::plan::star::radix::{RadixPass, RadixSlot, StarRadix};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_planner::star_run_plan::{
    StarDimRunInfo, StarPassDim, star_budget, star_dim_budget, star_dim_none_empty, star_filters_fact, star_guards_ok,
    star_in_keys_budget, star_joins_none, star_next_pass, star_order_build_dims, star_pass_mode,
};
const SAGG_EMPTY_ANY: u32 = 3;
pub use crate::plan::join::pg::{CSiftAggFoundFact, CSiftAggFoundStats};
/// C-ABI mirror of `SiftMemTracker` (`src/core/memtrack.h`).
pub use sift_pg_agg_abi::f2_scope_exec_run::CSiftMemTracker;
/// C-ABI mirror of `SiftAggStarRun` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggStarRun {
    x: *const CSiftAggExt,
    css: *mut sift_abi::PgCustomScanState,
    first: *mut c_void,
    ps: [*mut c_void; SIFT_STAR_MAX_DIMS],
    leaves: [*mut RustDimLeaves; SIFT_STAR_MAX_DIMS],
    pub dim: [CSiftStarDim; SIFT_STAR_MAX_DIMS],
    pub have: [bool; SIFT_STAR_MAX_DIMS],
    pub pass: [StarPassDim; SIFT_STAR_MAX_DIMS],
    pub read: [bool; SIFT_STAR_MAX_DIMS],
    pub fact: CSiftAggFoundFact,
    fact_src: *const c_void,
    pub(super) found: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub fstats: CSiftAggFoundStats,
    keyed_read: *mut c_void,
    dc: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub kept: [bool; SIFT_STAR_MAX_DIMS],
    pub hits: u32,
    pub built: u32,
    pub shared: [bool; SIFT_STAR_MAX_DIMS],
    pub nshared: u32,
    pub radix: [RadixSlot; SIFT_STAR_MAX_DIMS],
    pub deferred: c_int,
    pub pair_empty: bool,
    pub passes: u32,
    pub nulls: [u32; SIFT_STAR_MAX_DIMS],
    pub key_filters: u32,
    pub scans_left: u32,
    pub budget: u64,
    pub bytes: u64,
    pub tracked_dim: u64,
    exec_budget: *mut c_void,
    pub unfiltered_fact_rows: f64,
    qcx: *mut sift_abi::HostMemCtx,
    cx: *mut sift_abi::HostMemCtx,
    rowcx: *mut sift_abi::HostMemCtx,
    pub mt: CSiftMemTracker,
}
macro_rules! star_ptr_get {
    ($($get:ident: $field:ident -> $ty:ty),* $(,)?) => {$(
        #[inline]
        pub(crate) fn $get(&self) -> $ty {
            self.$field.cast()
        }
    )*};
}
macro_rules! star_indexed_opt {
    ($($get:ident: $field:ident -> $ty:ty),* $(,)?) => {$(
        #[inline]
        pub(crate) fn $get(&self, d: usize) -> Option<&$ty> {
            unsafe { self.$field[d].cast::<$ty>().as_ref() }
        }
    )*};
}
impl CSiftAggStarRun {
    /// # Safety
    /// All pointers must be valid for the lifetime of this star run.
    pub(crate) fn init_ptrs(
        &mut self,
        x: &CSiftAggExt,
        css: Option<PgRef<'_, sift_abi::PgCustomScanState>>,
        first: NodeOpt<'_>,
        qcx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
        cx: &sift_abi::HostMemCtx,
        rowcx: &sift_abi::HostMemCtx,
    ) {
        self.x = x;
        self.css = css.as_ptr();
        self.first = first.as_ptr().cast();
        self.qcx = qcx.as_ptr();
        self.cx = cx.as_ptr();
        self.rowcx = rowcx.as_ptr();
    }
    #[inline]
    pub(crate) fn ext(&self) -> &CSiftAggExt {
        // SAFETY: `x` is initialized via `init_ptrs` from a live `CSiftAggExt`.
        unsafe { &*self.x }
    }
    pub(crate) fn mem_used(&mut self) -> Result<(), SiftError> {
        unsafe { sift_pg_base::pg::pg_try_call(|| crate::hooks::sift_mem_used((&raw mut self.mt).cast())) }.map(|_| ())
    }
    #[inline]
    pub(crate) fn as_node(&self) -> NodeOpt<'_> {
        crate::plan::join::pg::ref_as_node(self)
    }
    star_indexed_opt!(leaves_ref: leaves -> RustDimLeaves, found: found -> CSiftAggFound);
    #[inline]
    pub(crate) fn leaves_mut(&mut self, d: usize) -> Option<&mut RustDimLeaves> {
        unsafe { self.leaves[d].as_mut() }
    }
    #[inline]
    pub(crate) fn init_dim(&mut self, d: usize, ps: NodeOpt<'_>, leaves: Option<PgRef<'_, RustDimLeaves>>) {
        self.ps[d] = ps.as_ptr().cast();
        self.leaves[d] = leaves.as_ptr();
    }
    #[inline]
    pub(crate) fn ps(&self, d: usize) -> NodeOpt<'_> {
        crate::plan::join::pg::u64_node(crate::pg::p2u(self.ps[d]))
    }
    #[inline]
    pub(crate) fn set_ps(&mut self, d: usize, p: NodeOpt<'_>) {
        self.ps[d] = p.as_ptr().cast();
    }
    #[inline]
    pub(crate) fn set_found(&mut self, d: usize, p: Option<PgRef<'_, CSiftAggFound>>) {
        self.found[d] = p.as_ptr().cast();
    }
    #[inline]
    pub(crate) fn clear_found(&mut self, d: usize) {
        self.found[d] = ptr::null_mut();
    }
    #[inline]
    pub(crate) fn clear_dc(&mut self, d: usize) {
        self.dc[d] = ptr::null_mut();
    }
    #[inline]
    pub(crate) fn set_fact_src(&mut self, p: NodeOpt<'_>) {
        self.fact_src = p.as_ptr().cast();
    }
    #[inline]
    pub(crate) fn set_exec_budget(&mut self, p: NodeOpt<'_>) {
        self.exec_budget = p.as_ptr().cast();
    }
    #[inline]
    pub(crate) fn qcx_mcxt(&self) -> sift_pg_base::pg::McxtRef<'_> {
        use sift_pg_base::pg::McxtOps;
        unsafe { sift_pg_base::pg::McxtRef::from_raw(self.qcx) }
    }
    #[inline]
    pub(crate) fn css_node(&self) -> NodeOpt<'_> {
        crate::plan::join::pg::u64_node(crate::pg::p2u(self.css))
    }
    star_ptr_get!(
        css: css -> *mut sift_abi::PgCustomScanState,
        first: first -> *mut sift_abi::PgNode,
        fact_src: fact_src -> *const sift_abi::PgNode,
        exec_budget: exec_budget -> *mut sift_abi::PgNode,
        cx: cx -> *mut sift_abi::HostMemCtx,
    );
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
pub fn star_streams_nulls(r: &CSiftAggStarRun, d: usize) -> Result<bool, SiftError> {
    let mode = r.ext().dim[d].mode;
    if !star_shape_preserves_dim(mode)
        || !r.found[d].is_null()
        || r.pass[d].part != 0
        || r.pass[d].chunk_more
        || r.pass[d].in_keys
    {
        return Ok(false);
    }
    Ok(r.radix[d].has_nulls())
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
fn star_radix_load_checked(
    r: &mut CSiftAggStarRun,
    d: usize,
    sh: &CSiftStarShape,
    from_start: bool,
) -> Result<(), SiftError> {
    let (in_keys, part) = (r.pass[d].in_keys, r.pass[d].part);
    let pass = RadixPass { chunked: !in_keys, from_start, in_keys };
    let fits;
    (fits, r.pass[d].chunk_more) = star_radix_of(&mut r.radix[d])?.load(part, sh, &mut r.dim[d], pass)?;
    if fits {
        Ok(())
    } else {
        Err(SiftError::limit("the keys of a dimension of a star join do not fit work_mem", "Increase work_mem."))
    }
}
fn star_radix_of(slot: &mut RadixSlot) -> Result<&mut StarRadix, SiftError> {
    slot.get().ok_or_else(|| SiftError::invariant("star join: a dimension without partitions"))
}
pub fn star_skip_dim(r: &mut CSiftAggStarRun, d: usize) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.cx.cast());
        star_free_dim(r, d)?;
        r.dc[d] = ptr::null_mut();
        r.found[d] = ptr::null_mut();
        let b = star_dim_budget_impl(r, d)?;
        let sh = crate::plan::scope::scan_shell::star_shape(r.ext(), d, b)?;
        sift_star_dim_init(&mut r.dim[d], &sh);
        let _ = star_leaves::star_dim_finish((&raw mut r.dim[d]).cast())?;
        r.have[d] = true;
        r.pass[d].dirty = true;
    }
    Ok(())
}
pub fn star_budget_for(ndims: c_int) -> Result<u64, SiftError> {
    let lim = star_leaves::hash_limit()?;
    Ok(star_budget(lim, ndims, MAX_ALLOC_SIZE))
}
pub fn star_dim_budget_impl(r: &CSiftAggStarRun, d: usize) -> Result<u64, SiftError> {
    let x = r.ext();
    let ndims = x.ndims as usize;
    let mut has_found = [false; SIFT_STAR_MAX_DIMS];
    let mut dim_bytes = [0u64; SIFT_STAR_MAX_DIMS];
    let mut min_hash = [0u64; SIFT_STAR_MAX_DIMS];
    for e in 0..ndims {
        has_found[e] = !r.found[e].is_null();
        dim_bytes[e] = r.dim[e].bytes;
        if !r.have[e] && r.found[e].is_null() && e != d {
            let sh = crate::plan::scope::scan_shell::star_shape(x, e, 0)?;
            min_hash[e] = sift_star_min_hash_bytes(&sh);
        }
    }
    let sh = crate::plan::scope::scan_shell::star_shape(x, d, 0)?;
    let (dense_shape, room) = unsafe {
        (
            star_leaves::star_dense_shape(PgRef::from_raw((&raw const sh) as *mut sift_abi::PgNode))? != 0,
            star_leaves::budget_room(PgRef::from_raw(r.exec_budget.cast()), r.tracked_dim)?,
        )
    };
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
fn star_in_keys_budget_impl(r: &CSiftAggStarRun, d: usize) -> Result<u64, SiftError> {
    let ndims = r.ext().ndims as usize;
    let mut dim_bytes = [0u64; SIFT_STAR_MAX_DIMS];
    for e in 0..ndims {
        dim_bytes[e] = r.dim[e].bytes;
    }
    let wm = ast::planner_settings()?;
    Ok(star_in_keys_budget(wm * 1024, ndims, d, &r.have[..ndims], &dim_bytes[..ndims], MAX_ALLOC_SIZE))
}
pub fn star_guards_ok_impl(r: &CSiftAggStarRun, d: usize) -> bool {
    let x = r.ext();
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
    let x = r.ext();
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
pub fn star_joins_none_impl(r: &CSiftAggStarRun) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    let x = r.ext();
    Ok(star_joins_none(
        &dims[..ndims],
        x.nmain as usize,
        x.elem.semi,
        x.td_after as usize,
        x.empty_reads,
        x.probe_empty,
        r.pair_empty,
        x.quals_first,
        x.key_raises,
        x.dim_empty_none,
        x.dim_null_skips_fact,
        x.td_empty_none,
        x.td_empty_any_row,
    ))
}
fn star_dim_none_empty_impl(r: &CSiftAggStarRun) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    let x = r.ext();
    Ok(star_dim_none_empty(&dims[..ndims], x.nmain as usize, x.probe_empty, x.dim_empty_none))
}
pub fn star_filters_fact_impl(r: &CSiftAggStarRun, d: usize) -> Result<bool, SiftError> {
    let (dims, ndims) = build_dim_run_info(r)?;
    if d >= ndims {
        return Ok(false);
    }
    let x = r.ext();
    Ok(star_filters_fact(
        &dims[..ndims],
        d,
        x.nmain as usize,
        x.elem.semi,
        x.td_after as usize,
        x.unnest,
        x.empty_reads,
        x.quals_first,
        x.key_raises,
        x.cut_equi_only,
    ))
}
fn star_load_radix(r: &mut CSiftAggStarRun, d: usize, budget: u64, pass: u32) -> Result<(), SiftError> {
    unsafe {
        let x = &*r.x;
        let mut sh = crate::plan::scope::scan_shell::star_shape(x, d, budget)?;
        if r.pass[d].chunk > 0 || r.pass[d].in_keys {
            if r.pass[d].in_keys {
                sh.budget = star_in_keys_budget_impl(r, d)?;
            }
            sh.mode = star_pass_mode(x.dim[d].mode, r.pass[d].keyed, r.pass[d].in_keys);
            return star_radix_load_checked(r, d, &sh, r.pass[d].in_keys);
        }
        sh.mode = x.dim[d].mode;
        let (max_parts, split) = (star_leaves::star_run_star_join_parts()? as u32, r.pass[d].part == 0 && pass == 0);
        let (part, dim, nparts) = (r.pass[d].part, &mut r.dim[d], &mut r.pass[d].nparts);
        let fits = star_radix_of(&mut r.radix[d])?.load_split(part, &sh, dim, max_parts, split, nparts)?;
        r.pass[d].chunk_more = false;
        if fits {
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
            sh.budget = star_in_keys_budget_impl(r, d)?;
        }
        sh.mode = star_pass_mode(m, r.pass[d].keyed, r.pass[d].in_keys);
        star_radix_load_checked(r, d, &sh, true)
    }
}
fn finish_cached_dim_hit(r: &mut CSiftAggStarRun, d: usize, is_shared: bool) -> Result<(), SiftError> {
    if let Some(reader) = ptr::NonNull::new(r.keyed_read) {
        crate::plan::dim::keyed_open::dimcache_keyed_close(reader.cast())?;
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
    Ok(())
}
pub fn star_set_pair_empty(r: &mut CSiftAggStarRun, pushes: &[bool; SIFT_STAR_MAX_DIMS]) -> Result<(), SiftError> {
    let isin = CSiftStarIntersectIn {
        x: r.x,
        dim: r.dim.as_ptr(),
        have: r.have.as_ptr(),
        pushes: pushes.as_ptr(),
        found: (r.found.as_ptr() as *const *const sift_abi::PgNode).cast(),
        budget: r.budget,
    };
    r.pair_empty = sift_star_intersect_empty(&isin);
    Ok(())
}
pub fn star_shape_preserves_dim(m: u32) -> bool {
    matches!(m, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI)
}
fn star_preserves_only_dim(m: u32) -> bool {
    matches!(m, SAGG_J_RIGHT_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI)
}
pub fn star_shape_emptied_by_dim(m: u32) -> bool {
    matches!(m, SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_RANGE_SMALL | SAGG_J_RANGE_SEMI)
}
fn star_parts_split(sh: &CSiftStarShape) -> bool {
    sh.nkeys > 0 && !star_period(sh.mode)
}
pub fn star_dim_split(r: &CSiftAggStarRun, d: usize) -> bool {
    r.pass[d].nparts > 1 || r.pass[d].chunk > 0 || r.pass[d].chunk_more || (r.pass[d].keyed && !r.pass[d].in_keys)
}
pub fn star_dim_lim(r: &CSiftAggStarRun, d: usize) -> bool {
    r.pass[d].nparts > 1 || r.pass[d].chunk_more || r.pass[d].keyed
}
