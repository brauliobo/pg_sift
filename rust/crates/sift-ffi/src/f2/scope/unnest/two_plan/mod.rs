//! Rust-owned `unnest/two_stream_plan` (`StreamPlan`, `StreamArm`, `StreamOuterPlan`,
//! `two_stream_date_key`, `stream_spec_ok`, `same_spec_rows`, `two_stream_arm`,
//! `two_stream_match`, `sift_rs_two_stream_specs`).

pub mod bind;
pub mod cov;
pub mod driver;
pub mod helpers;
pub mod spine;

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    t_pg_arm_unwrap, t_pg_ast_meta, t_pg_date_in_range, t_pg_detoast_str, t_pg_explain,
    t_pg_fold_direct_inputs, t_pg_fold_new, t_pg_genkeys_intern, t_pg_genkeys_new,
    t_pg_genkeys_slice_apply, t_pg_node_natts, t_pg_same_expr, t_pg_same_resid,
    t_pg_same_scan_exprs, t_pg_slot_ops, t_pg_spine_rescan, t_pg_star_open_route, t_pg_tle_expr,
    t_pg_unique_id,
};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;
use crate::f2::scope::unnest::core::{
    sift_rs_two_stream_date_bounds, sift_rs_two_stream_trunc_unit_ok,
};
use crate::f2::scope::unnest::run::abi::*;
use crate::flip5_agg_exec::filter_eval::CSiftClause;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggPipe, CSiftAggSpec, agg_col_same};
use crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute;

pub use crate::f2::scope::common::STREAM_MAX_AGGS;
pub use crate::f2::scope::common::STREAM_OUTER_AGGS;
pub use crate::f2::scope::common::STREAM_OUTER_KEY_CONST;
pub use crate::f2::scope::common::STREAM_OUTER_KEY_NULL;
pub use crate::f2::scope::common::STREAM_OUTER_KEY_SPINE;

const SIFT_DATEBIN_MONTH_DAY_MIN: i64 = -2_451_000;
const SIFT_DATEBIN_MONTH_DAY_MAX: i64 = 106_751_000;
#[allow(unused_imports)]
use crate::abi::consts::F_DATE_TIMESTAMP;
#[allow(unused_imports)]
use crate::abi::consts::F_DATE_TIMESTAMPTZ;
const F_DATE_PL_INTERVAL: u32 = 2071;
const F_INTERVAL_PL_DATE: u32 = 2546;
#[allow(unused_imports)]
use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMP;
#[allow(unused_imports)]
use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
#[allow(unused_imports)]
use crate::abi::consts::F_TIMESTAMP_DATE;
#[allow(unused_imports)]
use crate::abi::consts::F_TIMESTAMPTZ_DATE;

#[derive(Copy, Clone, Debug)]
pub struct StreamOutput {
    pub slot: c_int,
    pub constant: *const c_void,
}

impl Default for StreamOutput {
    fn default() -> Self {
        Self {
            slot: 0,
            constant: ptr::null(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StreamArm {
    pub state: *mut CSiftAggState,
    pub sub_tlist: *mut c_void,
    pub out: Vec<StreamOutput>,
    pub key: [c_int; 32],
    pub id: c_int,
    pub notnull: u32,
    pub key_mask: u32,
    pub dim: [c_int; UN_STAR_MAX_DIMS],
    pub pay: [[c_int; 16]; UN_STAR_MAX_DIMS],
}

impl Default for StreamArm {
    fn default() -> Self {
        Self {
            state: ptr::null_mut(),
            sub_tlist: ptr::null_mut(),
            out: Vec::new(),
            key: [0; 32],
            id: 0,
            notnull: 0,
            key_mask: 0,
            dim: [-1; UN_STAR_MAX_DIMS],
            pay: [[0; 16]; UN_STAR_MAX_DIMS],
        }
    }
}

#[derive(Debug)]
pub struct StreamPlan {
    pub outer: *const CSiftAggSpec,
    pub arms: Vec<StreamArm>,
    pub base_idx: usize,
    pub nout: usize,
    pub residual: bool,
    pub nroots: usize,
    pub nchildren: usize,
    pub rollup_parent: [i8; 32],
    pub roots: [u8; 32],
    pub children: [u8; 32],
    pub resid: *mut c_void,
    pub filter: [CSiftClause; STREAM_MAX_AGGS],
}

impl StreamPlan {
    pub fn new(outer: *const CSiftAggSpec, nout: usize, residual: bool) -> Self {
        Self {
            outer,
            arms: Vec::new(),
            base_idx: 0,
            nout,
            residual,
            nroots: 0,
            nchildren: 0,
            rollup_parent: [-1; 32],
            roots: [0; 32],
            children: [0; 32],
            resid: ptr::null_mut(),
            filter: [unsafe { core::mem::zeroed() }; STREAM_MAX_AGGS],
        }
    }
    #[inline]
    pub fn base(&self) -> &StreamArm {
        &self.arms[self.base_idx]
    }
    #[inline]
    pub fn base_spec(&self) -> &CSiftAggSpec {
        // SAFETY: `base.state` and its `spec` are valid.
        unsafe { &*(*self.base().state).spec }
    }
}

#[derive(Clone, Debug)]
pub struct StreamSpineMap {
    pub nskeys: usize,
    pub nproj: usize,
    pub proj_slot: [i8; 32],
    pub src: [[i8; 32]; 32],
    pub src_const: [[i64; 32]; 32],
    pub null_safe: u32,
    pub coded_keys: u32,
    pub nrows: u32,
    pub ht_mask: u32,
    pub ht: Vec<u32>,
    pub join_keys: Vec<i64>,
    pub join_valid: Vec<u32>,
    pub proj_keys: Vec<i64>,
    pub proj_valid: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct StreamOuterPlan {
    pub plan: *const StreamPlan,
    pub inputs: *const c_void,
    pub spine_hash: *mut c_void,
    pub spine: Option<StreamSpineMap>,
    pub key: [[i8; 32]; 32],
    pub key_source: [i8; 32],
    pub const_word: [[i64; 32]; 32],
    pub lit_sv: Vec<CSiftStrView>,
    pub lit_datum: Vec<usize>,
    pub strings: u32,
    pub jsonb: u32,
    pub spine_keys: u32,
    pub disjoint: u32,
    pub distinct: u32,
    pub f64_mask: u32,
    pub sums: u32,
    pub counts: u32,
    pub averages: u32,
}

// SAFETY: `StreamOuterPlan` is immutable during parallel worker execution.
unsafe impl Send for StreamOuterPlan {}
// SAFETY: `StreamOuterPlan` is immutable during parallel worker execution.
unsafe impl Sync for StreamOuterPlan {}

/* ---- Guarded leaves in `src/host_pg/f2_agg_pg_unnest_two.c` & non-throwing C ---- */
unsafe extern "C" {

    pub fn get_typbyval(typid: u32) -> bool;
}

#[inline]
pub unsafe fn sift_star_lazy_same(a: *const c_void, b: *const c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::flip6_planner::star_lazy_ffi::sift_star_lazy_same(a, b) }
}

#[inline]
pub unsafe fn sift_star_lazy_same_pay(
    a: *const c_void,
    ap: c_int,
    b: *const c_void,
    bp: c_int,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::flip6_planner::star_lazy_ffi::sift_star_lazy_same_pay(a, ap, b, bp) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_is(codes: *const c_void, k: c_int) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_is(codes.cast(), k) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_datum(codes: *const c_void, k: c_int, code: i64) -> usize {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_datum(codes.cast(), k, code) }
}

#[inline]
pub unsafe fn sift_agg_native_datum(v: *const CSiftVec, r: u16, typid: u32, scale: c_int) -> usize {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_native_datum(v, r, typid, scale) }
}

#[inline]
pub unsafe fn sift_agg_star_close(star: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::agg_core::plan::star_run_exports::sift_agg_star_close(star.cast()) }
}

#[inline]
pub unsafe fn sift_agg_scope_routers_equal(
    a: *const CSiftAggScanSrc,
    b: *const CSiftAggScanSrc,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_routers_equal(a.cast(), b.cast())
    }
}

#[inline]
pub unsafe fn sift_agg_fuse_detach(arm: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::plan_pg_ffi::plan_fuse_scope::sift_agg_fuse_detach(arm.cast()) }
}

#[inline]
pub unsafe fn sift_agg_group_free(g: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_apv_ffi::core_a::group_node::sift_agg_group_free(g.cast()) }
}

#[inline]
pub(crate) fn stream_rank(spec: &CSiftAggSpec) -> c_int {
    unsafe { (*spec.ext).ndims * 33 + spec.nkeys }
}

#[inline]
pub(crate) unsafe fn same_scan_exprs(a: *mut c_void, b: *mut c_void) -> bool {
    if unsafe { t_pg_node_pred(a, b, 0) } {
        return true;
    }
    if !unsafe { t_pg_node_pred(a, ptr::null(), 4) }
        || !unsafe { t_pg_node_pred(b, ptr::null(), 4) }
    {
        return false;
    }
    unsafe { t_pg_same_scan_exprs(a, b) }
}

#[inline]
pub(crate) unsafe fn same_expr_nodes(
    ast: *const CSiftAggState,
    a: *mut c_void,
    b: *mut c_void,
) -> bool {
    let ca = unsafe { t_pg_node_pred(a, ptr::null(), 6) };
    let cb = unsafe { t_pg_node_pred(b, ptr::null(), 6) };
    if !ca && !cb {
        return unsafe { t_pg_node_pred(a, b, 0) };
    }
    if !unsafe { t_pg_node_pred(a, ptr::null(), 5) }
        || !unsafe { t_pg_node_pred(b, ptr::null(), 5) }
    {
        return false;
    }
    unsafe { t_pg_same_expr(ast, a, b) }
}

/* ---- Two-stream date key check (`two_stream_dates.c`) ---- */

unsafe fn as_func_call(n: *const c_void, fid: u32, nargs: c_int) -> Option<*const c_void> {
    if n.is_null() {
        return None;
    }
    let mut ni = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(n, false, &mut ni) };
    (ni.kind == UN_NODE_FUNCEXPR && ni.oid == fid && ni.i1 == nargs).then_some(ni.p1)
}

unsafe fn date_range_safe(
    dim: *const CSiftStarDim,
    base: *const c_void,
    iv_m: i32,
    iv_d: i32,
    iv_t: i64,
    finite: bool,
) -> bool {
    if !finite {
        return false;
    }
    let (mut lo, mut hi) = (0i64, 0i64);
    unsafe {
        sift_rs_two_stream_date_bounds(
            SIFT_DATEBIN_MONTH_DAY_MIN,
            SIFT_DATEBIN_MONTH_DAY_MAX,
            iv_m,
            iv_d,
            iv_t,
            &mut lo,
            &mut hi,
        );
    }
    if !base.is_null() {
        lo <= hi && unsafe { t_pg_date_in_range(base, lo, hi) }
    } else {
        let dr = unsafe { &*dim };
        dr.hull_min >= lo && dr.hull_max <= hi
    }
}

unsafe fn bounded_shift(
    x: &CSiftAggExt,
    d: c_int,
    dim: *const CSiftStarDim,
    base: *const c_void,
    shift: *const c_void,
) -> bool {
    if !unsafe { date_range_safe(dim, base, 0, 0, 0, true) } {
        return false;
    }
    if shift.is_null() {
        return true;
    }
    let mut si = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(shift, false, &mut si) };
    if si.kind == UN_NODE_CONST {
        if si.oid != UN_OID_INTERVAL {
            return false;
        }
        if si.b1 {
            return true;
        }
        let (mut sp, mut sl, mut im, mut id, mut it, mut fin) = (ptr::null(), 0, 0, 0, 0, false);
        unsafe {
            u_pg_const_extract(
                shift, 1, &mut sp, &mut sl, &mut im, &mut id, &mut it, &mut fin,
            )
        };
        return unsafe { date_range_safe(dim, base, im, id, it, fin) };
    }
    if si.kind != UN_NODE_VAR || si.i2 <= 0 || si.i2 > x.nrcol {
        return false;
    }
    let c = &x.rcol[(si.i2 - 1) as usize];
    if c.src != UN_SRC_DIM || c.dim != d || c.typid != UN_OID_INTERVAL {
        return false;
    }
    let dr = unsafe { &*dim };
    let pay = c.slot as usize;
    for i in 0..(dr.nrows as usize) {
        let is_null = if dr.dense {
            !dr.dnull[pay].is_null()
                && ((unsafe { *dr.dnull[pay].add(i >> 6) } >> (i & 63)) & 1) != 0
        } else {
            let nc = dr.null[dr.shape.nkeys as usize + pay];
            !nc.is_null() && unsafe { *nc.add(i) } != 0
        };
        if is_null {
            continue;
        }
        let off = if dr.dense {
            unsafe { *dr.dpay[pay].cast::<u64>().add(i) }
        } else {
            unsafe { *dr.col[dr.shape.nkeys as usize + pay].add(i) }
        } as usize;
        // PG Interval layout: { TimeOffset time (8); int32 day (4); int32 month (4); }
        let iv_ptr = unsafe { dr.arena.cast::<u8>().add(off) };
        let it = unsafe { ptr::read_unaligned(iv_ptr.cast::<i64>()) };
        let id = unsafe { ptr::read_unaligned(iv_ptr.add(8).cast::<i32>()) };
        let im = unsafe { ptr::read_unaligned(iv_ptr.add(12).cast::<i32>()) };
        let finite = it != i64::MAX && it != i64::MIN;
        if !unsafe { date_range_safe(dim, base, im, id, it, finite) } {
            return false;
        }
    }
    true
}

/// Rust port of `sift_two_stream_date_key` (`two_stream_dates.c`).
pub(crate) unsafe fn two_stream_date_key(
    x: &CSiftAggExt,
    n: *const c_void,
    dims: &CSiftAggPipe,
) -> bool {
    let mut shift: *const c_void = ptr::null();
    let mut base: *const c_void = n;
    if let Some(dargs) = unsafe { as_func_call(n, F_DATE_TIMESTAMP, 1) } {
        let arg = unsafe { sift_r3_pg_list_nth(dargs, 0) };
        let mut oi = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(arg, false, &mut oi) };
        if oi.kind == UN_NODE_OPEXPR
            && oi.i1 == 2
            && (oi.oid2 == F_DATE_PL_INTERVAL || oi.oid2 == F_INTERVAL_PL_DATE)
        {
            let a0 = unsafe { sift_r3_pg_list_nth(oi.p1, 0) };
            let a1 = oi.p2;
            if oi.oid2 == F_DATE_PL_INTERVAL {
                base = a0;
                shift = a1;
            } else {
                shift = a0;
                base = a1;
            }
        }
    }
    if !shift.is_null() && unsafe { t_pg_node_pred(base, ptr::null(), 1) } {
        let mut si = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(shift, false, &mut si) };
        if si.kind == UN_NODE_CONST && unsafe { bounded_shift(x, -1, ptr::null(), base, shift) } {
            return true;
        }
        for d in 0..(x.ndims.max(0) as usize) {
            if x.dim[d].mode == UN_J_RANGE_SMALL
                && unsafe { bounded_shift(x, d as c_int, dims.dim[d], base, shift) }
            {
                return true;
            }
        }
    }
    let (tz, dargs) = if let Some(a) = unsafe { as_func_call(base, F_DATE_TIMESTAMPTZ, 1) } {
        (true, a)
    } else if let Some(a) = unsafe { as_func_call(base, F_DATE_TIMESTAMP, 1) } {
        (false, a)
    } else {
        return false;
    };
    let pick = |tz_oid, plain_oid| if tz { tz_oid } else { plain_oid };
    let a0 = unsafe { sift_r3_pg_list_nth(dargs, 0) };
    let Some(targs) = (unsafe {
        as_func_call(
            a0,
            pick(F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP),
            2,
        )
    }) else {
        return false;
    };
    let u_node = unsafe { sift_r3_pg_list_nth(targs, 0) };
    let ts_arg = unsafe { sift_r3_pg_list_nth(targs, 1) };
    let Some(ts_args) =
        (unsafe { as_func_call(ts_arg, pick(F_TIMESTAMPTZ_DATE, F_TIMESTAMP_DATE), 1) })
    else {
        return false;
    };
    let v_node = unsafe { sift_r3_pg_list_nth(ts_args, 0) };
    let mut ui = CUNodeInfo::default();
    let mut vi = CUNodeInfo::default();
    unsafe {
        u_pg_node_unpack(u_node, false, &mut ui);
        u_pg_node_unpack(v_node, false, &mut vi);
    }
    if ui.kind != UN_NODE_CONST || ui.b1 || vi.kind != UN_NODE_VAR || vi.i2 <= 0 || vi.i2 > x.nrcol
    {
        return false;
    }
    let (mut sp, mut slen, mut im, mut id, mut it, mut fin) = (ptr::null(), 0, 0, 0, 0, false);
    unsafe {
        u_pg_const_extract(
            u_node, 0, &mut sp, &mut slen, &mut im, &mut id, &mut it, &mut fin,
        )
    };
    if !unsafe { sift_rs_two_stream_trunc_unit_ok(sp.cast::<u8>(), slen as usize) } {
        return false;
    }
    for d in 0..(x.ndims.max(0) as usize) {
        let xd = &x.dim[d];
        if xd.mode == UN_J_RANGE_SMALL && xd.kx[0] == 0 && xd.ftype[0] == UN_OID_DATE {
            let c = xdim_key_col(xd, 0);
            if agg_col_same(&x.rcol[(vi.i2 - 1) as usize], &c)
                && unsafe { bounded_shift(x, d as c_int, dims.dim[d], ptr::null(), shift) }
            {
                return true;
            }
        }
    }
    false
}

/* ---- Plan eligibility & matching (`two_stream_plan.c`) ---- */

unsafe fn test_parts_quiet(parts: *const c_void) -> bool {
    if parts.is_null() {
        return true;
    }
    let np = unsafe { sift_r3_pg_list_len(parts) };
    for pi in 0..np {
        let qs = unsafe { sift_r3_pg_list_nth(parts, pi) };
        let nq = unsafe { sift_r3_pg_list_len(qs) };
        for qi in 0..nq {
            let q = unsafe { sift_r3_pg_list_nth(qs, qi) };
            let mut ni = CUNodeInfo::default();
            unsafe { u_pg_node_unpack(q, false, &mut ni) };
            let tgt = if ni.kind == 8 && !ni.p2.is_null() {
                ni.p2
            } else {
                q
            };
            if !unsafe { t_pg_node_pred(tgt, ptr::null(), 1) } {
                return false;
            }
        }
    }
    true
}

pub(crate) unsafe fn stream_spec_ok(spec: &CSiftAggSpec) -> bool {
    unsafe { u_pg_phase_visit(3) };
    if spec.ext.is_null() {
        return false;
    }
    let x = unsafe { &*spec.ext };
    if !x.unnest
        || x.elem.semi
        || x.elem.r#fn != UN_E_RECORDSET
        || x.row_tests
        || x.series.lo != 0
        || x.quals_first
        || x.key_raises
        || x.jexpr_row
        || x.late_joined
        || !x.late_where.is_null()
        || spec.par_strategy != 0
        || spec.rows
        || spec.topk != 0
        || spec.nsets != 0
        || spec.nfuncs != 0
        || spec.affine
        || !spec.scope_weights.is_null()
        || spec.tid_range
        || spec.text_indexoid != 0
        || spec.naggs < 1
        || spec.naggs > STREAM_MAX_AGGS as c_int
        || !x.test_inits.is_null()
        || unsafe { t_pg_node_pred(x.stream_arrays, ptr::null(), 3) }
        || !unsafe { t_pg_node_pred(x.stream_arrays, ptr::null(), 1) }
    {
        return false;
    }
    let ntq = if x.test_quals.is_null() {
        0
    } else {
        unsafe { sift_r3_pg_list_len(x.test_quals) }
    };
    for i in 0..ntq {
        let tq = unsafe { sift_r3_pg_list_nth(x.test_quals, i) };
        let t = &x.test[i as usize];
        let l0 = unsafe { sift_r3_pg_list_nth(tq, 0) };
        let l1 = unsafe { sift_r3_pg_list_nth(tq, 1) };
        let l2 = unsafe { sift_r3_pg_list_nth(tq, 2) };
        if t.joined
            || t.dim >= 0
            || unsafe { t_pg_node_pred(tq, ptr::null(), 3) }
            || (l1.is_null() && ext_stream(x, t.stream as usize).r#fn != UN_E_UNNEST)
            || !unsafe { test_parts_quiet(l0) }
            || !unsafe { t_pg_node_pred(l1, ptr::null(), 1) }
            || !unsafe { test_parts_quiet(l2) }
        {
            return false;
        }
    }
    let new_l = if x.elem_where.is_null() {
        0
    } else {
        unsafe { sift_r3_pg_list_len(x.elem_where) }
    };
    for i in 0..new_l {
        let q = unsafe { sift_r3_pg_list_nth(x.elem_where, i) };
        if unsafe { t_pg_node_pred(q, ptr::null(), 2) } {
            return false;
        }
    }
    for d in 0..(x.ndims.max(0) as usize) {
        let xd = &x.dim[d];
        if star_preserves_dim(xd.mode)
            || xd.guard_dims != 0
            || (star_keeps_fact(xd.mode) && !x.on[d].is_null())
        {
            return false;
        }
    }
    for a in 0..(spec.naggs as usize) {
        let ag = unsafe { &*spec.agg.add(a) };
        let ok = ag.kind == sift_abi::agg::SAGG_COUNT
            || ag.kind == sift_abi::agg::SAGG_COUNT_STAR
            || (ag.kind == sift_abi::agg::SAGG_AVG
                && ag.arg.typid == UN_OID_FLOAT8
                && ag.restype == UN_OID_FLOAT8);
        if !ok {
            return false;
        }
    }
    for k in 0..(spec.nkeys.max(0) as usize) {
        let c = unsafe { &*spec.key.add(k) };
        let t = c.typid;
        let det = unsafe { t_pg_node_pred(c.collid as usize as *const c_void, ptr::null(), 8) };
        if !det
            || (t != UN_OID_TEXT
                && t != UN_OID_VARCHAR
                && t != UN_OID_INT2
                && t != UN_OID_INT4
                && t != UN_OID_INT8
                && t != UN_OID_DATE
                && t != UN_OID_BOOL
                && t != UN_OID_TIMESTAMP
                && t != UN_OID_TIMESTAMPTZ
                && t != UN_OID_JSONB)
        {
            return false;
        }
        if !col_is_flag(c) && c.derive > 0 {
            let dr = &spec.derive[(c.derive - 1) as usize];
            if dr.kind != UN_SVD_PG_EXPR {
                return false;
            }
            let mut it: Box<CSiftAggPgItem> = Box::new(unsafe { core::mem::zeroed() });
            unsafe { sift_agg_pgexpr_item(spec, dr, &mut *it) };
            if !unsafe { t_pg_node_pred(it.expr, ptr::null(), 5) } {
                return false;
            }
        }
    }
    true
}

pub(crate) unsafe fn same_spec_rows(p: &CSiftAggSpec, bp: &CSiftAggSpec) -> bool {
    let x = unsafe { &*p.ext };
    let y = unsafe { &*bp.ext };
    if x.ntests != y.ntests
        || x.nstreams != y.nstreams
        || !unsafe { t_pg_node_pred(x.elem_names, y.elem_names, 0) }
        || !unsafe { t_pg_node_pred(x.stream_names, y.stream_names, 0) }
        || !unsafe { same_scan_exprs(x.elem_array, y.elem_array) }
        || !unsafe { same_scan_exprs(x.stream_arrays, y.stream_arrays) }
    {
        return false;
    }
    for i in 0..(x.ntests.max(0) as usize) {
        let ta = &x.test[i];
        let tb = &y.test[i];
        let l = unsafe { sift_r3_pg_list_nth(x.test_quals, i as c_int) };
        let r = unsafe { sift_r3_pg_list_nth(y.test_quals, i as c_int) };
        let (l0, l1, l2) = unsafe {
            (
                sift_r3_pg_list_nth(l, 0),
                sift_r3_pg_list_nth(l, 1),
                sift_r3_pg_list_nth(l, 2),
            )
        };
        let (r0, r1, r2) = unsafe {
            (
                sift_r3_pg_list_nth(r, 0),
                sift_r3_pg_list_nth(r, 1),
                sift_r3_pg_list_nth(r, 2),
            )
        };
        if ta.need != tb.need
            || ta.nullable != tb.nullable
            || ta.stream != tb.stream
            || ta.doc_leaf != tb.doc_leaf
            || ta.ncmps != tb.ncmps
            || !unsafe { t_pg_node_pred(l0, r0, 0) }
            || !unsafe { same_scan_exprs(l1, r1) }
            || !unsafe { t_pg_node_pred(l2, r2, 0) }
        {
            return false;
        }
        for c in 0..(ta.ncmps.max(0) as usize) {
            let ca = &ta.cmp[c];
            let cb = &tb.cmp[c];
            if ca.op != cb.op
                || ca.elem != cb.elem
                || ca.outer != cb.outer
                || ca.outer_type != cb.outer_type
                || ca.group != cb.group
            {
                return false;
            }
        }
    }
    for i in 0..=(x.nstreams.max(0) as usize) {
        let ea = ext_stream(x, i);
        let eb = ext_stream(y, i);
        let key_same = match (ea.key.is_null(), eb.key.is_null()) {
            (true, true) => true,
            (false, false) => unsafe { CStr::from_ptr(ea.key) == CStr::from_ptr(eb.key) },
            _ => false,
        };
        if ea.r#fn != eb.r#fn
            || ea.attno != eb.attno
            || ea.group_leaf != eb.group_leaf
            || ea.left != eb.left
            || ea.semi != eb.semi
            || ea.vread != eb.vread
            || ea.ncols != eb.ncols
            || ea.image != eb.image
            || ea.r#type != eb.r#type
            || !key_same
        {
            return false;
        }
        for c in 0..(ea.ncols.max(0) as usize) {
            if ea.col_leaf[c] != eb.col_leaf[c]
                || ea.col_type[c] != eb.col_type[c]
                || ea.col_kind[c] != eb.col_kind[c]
                || ea.col_valid_type[c] != eb.col_valid_type[c]
            {
                return false;
            }
        }
    }
    let lj_p = if p.jmembers.is_null() {
        0
    } else {
        unsafe { sift_r3_pg_list_len(p.jmembers) }
    };
    let lj_b = if bp.jmembers.is_null() {
        0
    } else {
        unsafe { sift_r3_pg_list_len(bp.jmembers) }
    };
    if lj_p > lj_b {
        return false;
    }
    for i in 0..lj_p {
        let a = unsafe { sift_r3_pg_list_nth(p.jmembers, i) };
        let b = unsafe { sift_r3_pg_list_nth(bp.jmembers, i) };
        if !unsafe { t_pg_node_pred(a, b, 0) } {
            return false;
        }
    }
    unsafe {
        t_pg_node_pred(p.indexqual, bp.indexqual, 0)
            && t_pg_node_pred(p.vqual, bp.vqual, 0)
            && t_pg_node_pred(p.jsonqual, bp.jsonqual, 0)
            && t_pg_node_pred(x.r#where, y.r#where, 0)
            && same_scan_exprs(x.heap_where, y.heap_where)
            && t_pg_node_pred(x.elem_where, y.elem_where, 0)
            && t_pg_node_pred(x.late_probe, y.late_probe, 0)
    }
}

pub(crate) unsafe fn two_stream_arm_inner(
    arm: &mut StreamArm,
    node: *mut c_void,
    id_attno: i32,
    nout: i32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { u_pg_phase_visit(4) };
    *ok_out = false;
    if id_attno <= 0 || id_attno > nout || unsafe { t_pg_node_natts(node, ptr::null_mut()) } != nout
    {
        return SiftStatus::Ok;
    }
    let mut ast_p: *mut CSiftAggState = ptr::null_mut();
    let mut sub_tl: *mut c_void = ptr::null_mut();
    let mut node_tl: *mut c_void = ptr::null_mut();
    let mut is_unnest = false;
    if !unsafe { t_pg_arm_unwrap(node, &mut ast_p, &mut sub_tl, &mut node_tl, &mut is_unnest) } {
        return SiftStatus::Ok;
    }
    arm.state = ast_p;
    arm.sub_tlist = sub_tl;
    let ast = unsafe { &*ast_p };
    let spec = unsafe { &*ast.spec };
    let mut started = false;
    unsafe { t_pg_ast_meta(ast_p, ptr::null_mut(), &mut started, ptr::null_mut()) };
    if ast.ran || started || !unsafe { stream_spec_ok(spec) } || ast.nsources != 1 || !is_unnest {
        return SiftStatus::Ok;
    }
    let src = unsafe { &*ast.sources };
    if src.nrt != 0 || src.spec != ast.spec {
        return SiftStatus::Ok;
    }
    arm.out = vec![StreamOutput::default(); nout as usize];
    for i in 0..(nout as usize) {
        let mut expr = unsafe {
            t_pg_tle_expr(
                if !sub_tl.is_null() { sub_tl } else { node_tl },
                (i + 1) as c_int,
            )
        };
        if !sub_tl.is_null() && !expr.is_null() {
            let mut ni = CUNodeInfo::default();
            unsafe { u_pg_node_unpack(expr, false, &mut ni) };
            if ni.kind == UN_NODE_VAR {
                expr = unsafe { t_pg_tle_expr(node_tl, ni.i2) };
            }
        }
        if expr.is_null() {
            return SiftStatus::Ok;
        }
        let mut ni = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(expr, false, &mut ni) };
        if ni.kind == UN_NODE_CONST {
            arm.out[i] = StreamOutput {
                slot: -1,
                constant: expr,
            };
        } else if ni.kind == UN_NODE_VAR
            && ni.i1 == UN_INDEX_VAR
            && ni.i2 > 0
            && ni.i2 <= spec.nkeys + spec.naggs
        {
            arm.out[i] = StreamOutput {
                slot: ni.i2 - 1,
                constant: ptr::null(),
            };
        } else {
            return SiftStatus::Ok;
        }
    }
    arm.id = arm.out[(id_attno - 1) as usize].slot;
    if arm.id < 0 || arm.id >= spec.nkeys {
        return SiftStatus::Ok;
    }
    let id = unsafe { &*spec.key.add(arm.id as usize) };
    for a in 0..(spec.naggs as usize) {
        let ag = unsafe { &*spec.agg.add(a) };
        if ag.kind == sift_abi::agg::SAGG_COUNT && !agg_col_same(&ag.arg, id) {
            return SiftStatus::Ok;
        }
    }
    if id.src != UN_SRC_ATTR
        || id.derive != 0
        || id.jleaf != 0
        || id.attno <= 0
        || (id.typid != UN_OID_INT2 && id.typid != UN_OID_INT4 && id.typid != UN_OID_INT8)
    {
        return SiftStatus::Ok;
    }
    unsafe { t_pg_unique_id(src, id.attno, id.typid, ok_out, err) }
}

pub(crate) unsafe fn two_stream_match_inner(plan: &mut StreamPlan) -> bool {
    let bs = unsafe { &*plan.base().state };
    let b = unsafe { &*bs.sources };
    let bp = unsafe { &*bs.spec };
    let br = bp.route.cast::<CSiftAggScopeRoute>();
    let b_star = !br.is_null() && unsafe { (*br).keys.is_null() };
    let base_id_col = unsafe { &*bp.key.add(plan.base().id as usize) };
    let narms = plan.arms.len();
    for a in 0..narms {
        let ast = unsafe { &*plan.arms[a].state };
        let s = unsafe { &*ast.sources };
        let p = unsafe { &*ast.spec };
        let r = p.route.cast::<CSiftAggScopeRoute>();
        let s_star = !r.is_null() && unsafe { (*r).keys.is_null() };
        let sr = s_star && b_star && p.marker.is_null() && bp.marker.is_null();
        let route_eq = if sr {
            unsafe { (*r).summary_oid == (*br).summary_oid && (*r).ord == (*br).ord }
        } else {
            s.router.is_null() == b.router.is_null()
                && (s.router.is_null()
                    || (!r.is_null()
                        && !br.is_null()
                        && unsafe {
                            (*r).summary_oid == (*br).summary_oid
                                && (*r).ord == (*br).ord
                                && (*r).keys.is_null() == (*br).keys.is_null()
                                && t_pg_node_pred((*r).keys, (*br).keys, 0)
                        }))
        };
        let same_src = s.heap == b.heap
            && s.index == b.index
            && unsafe { same_spec_rows(p, bp) }
            && s_star == b_star
            && route_eq;
        let arm_id_col = unsafe { &*p.key.add(plan.arms[a].id as usize) };
        if !same_src
            || p.naggs != bp.naggs
            || p.nfcols != bp.nfcols
            || unsafe { (*p.ext).ndims > (*bp.ext).ndims }
            || !agg_col_same(arm_id_col, base_id_col)
        {
            plan.arms.truncate(a);
            return a >= 2 && plan.base_idx < a;
        }
    }
    true
}

/// Live C-ABI cutover of `sift_two_stream_specs` (called by `src/col/f2/store/ops_ext.c`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_stream_specs(
    specs: *const *const c_void,
    n: i32,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { u_pg_phase_visit(2) };
    unsafe { *ok_out = false };
    let (mut wm, mut hm, mut exact_f) = (0, 0, false);
    unsafe { u_pg_globals(&mut wm, &mut hm, &mut exact_f) };
    if n < 2 || n > 32 || exact_f {
        return SiftStatus::Ok;
    }
    let sl = unsafe { slice::from_raw_parts(specs.cast::<*const CSiftAggSpec>(), n as usize) };
    let mut base: *const CSiftAggSpec = ptr::null();
    for &sp in sl {
        let s = unsafe { &*sp };
        if !unsafe { stream_spec_ok(s) } {
            return SiftStatus::Ok;
        }
        if base.is_null() || stream_rank(s) > stream_rank(unsafe { &*base }) {
            base = sp;
        }
    }
    let bs = unsafe { &*base };
    let br = bs.route.cast::<CSiftAggScopeRoute>();
    for &sp in sl {
        let p = unsafe { &*sp };
        let r = p.route.cast::<CSiftAggScopeRoute>();
        if p.relid != bs.relid
            || p.is_table != bs.is_table
            || !unsafe { same_spec_rows(p, bs) }
            || r.is_null() != br.is_null()
            || (!r.is_null()
                && unsafe {
                    (*r).summary_oid != (*br).summary_oid
                        || (*r).ord != (*br).ord
                        || !t_pg_node_pred((*r).keys, (*br).keys, 0)
                })
            || p.naggs != bs.naggs
            || p.nfcols != bs.nfcols
            || unsafe { (*p.ext).ndims > (*bs.ext).ndims }
        {
            return SiftStatus::Ok;
        }
    }
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
