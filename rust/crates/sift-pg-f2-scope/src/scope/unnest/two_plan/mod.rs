pub mod bind;
pub mod cov;
pub(crate) use crate::f2::scope::leaf::unnest_pairs::{
    new_probe, t_pg_arm_unwrap, t_pg_ast_meta, t_pg_date_in_range, t_pg_detoast_str, t_pg_fold_direct_inputs,
    t_pg_fold_new, t_pg_genkeys_intern, t_pg_genkeys_new, t_pg_genkeys_slice_apply, t_pg_node_natts, t_pg_same_expr,
    t_pg_same_resid, t_pg_same_scan_exprs, t_pg_spine_rescan, t_pg_star_open_route, t_pg_tle_expr, t_pg_unique_id,
};
use crate::f2::scope::unnest::core::sift_rs_two_stream_trunc_unit_ok;
use crate::f2::scope::unnest::run::abi::*;
use crate::host::agg_col_same;
use crate::shared::{CSiftAggExt, CSiftAggPipe, CSiftAggScopeRoute, CSiftAggSpec, CSiftClause, CSiftStarDim};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::exec::two_stream_date_bounds;
use sift_f2_agg::unnest::stream::MAX_AGGS;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
const MONTH_BIN_FIRST_DAY: i64 = sift_pg_agg_plan::plan::abi::unnest::SIFT_DATEBIN_MONTH_DAY_MIN as i64;
const MONTH_BIN_LAST_DAY: i64 = sift_pg_agg_plan::plan::abi::unnest::SIFT_DATEBIN_MONTH_DAY_MAX as i64;
use crate::abi::consts::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE,
    F_TIMESTAMPTZ_DATE,
};
use sift_col_am::expr_plan::F_DATE_PL_INTERVAL;
use sift_pg_agg_plan::plan::consts::F_INTERVAL_PL_DATE;
#[derive(Copy, Clone, Debug)]
pub struct StreamOutput {
    pub slot: c_int,
    pub constant: *const sift_pg_sys::pg::Const,
}
impl Default for StreamOutput {
    fn default() -> Self {
        Self { slot: 0, constant: ptr::null() }
    }
}
#[derive(Clone, Debug)]
pub struct StreamArm {
    pub state: *mut CSiftAggState,
    pub sub_tlist: *mut sift_abi::PgList,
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
    pub resid: *mut sift_abi::PgList,
    pub filter: [CSiftClause; MAX_AGGS],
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
            filter: [FromZeros::new_zeroed(); MAX_AGGS],
        }
    }
    #[inline]
    pub fn base(&self) -> &StreamArm {
        &self.arms[self.base_idx]
    }
    #[inline]
    pub fn base_spec(&self) -> &CSiftAggSpec {
        unsafe {
            let st = &*self.base().state;
            &*st.spec
        }
    }
}
/* ---- Guarded leaves in `src/host_pg/f2_agg_pg_unnest_two.c` & non-throwing C ---- */
pub use crate::host::{
    sift_agg_fuse_detach, sift_agg_genkeys_datum, sift_agg_genkeys_is, sift_agg_group_free, sift_agg_native_datum,
    sift_agg_scope_routers_equal, sift_agg_star_close,
};
pub use crate::host::{sift_star_lazy_same, sift_star_lazy_same_pay};
#[inline]
pub(crate) fn stream_rank(spec: &CSiftAggSpec) -> c_int {
    unsafe { (&*spec.ext).ndims * 33 + spec.keys.count() }
}
#[inline]
pub(crate) unsafe fn same_scan_exprs(a: *mut sift_abi::PgList, b: *mut sift_abi::PgList) -> bool {
    unsafe {
        if t_pg_node_pred(a.cast(), b.cast(), 0) {
            return true;
        }
        if !t_pg_node_pred(a.cast(), ptr::null(), 4) || !t_pg_node_pred(b.cast(), ptr::null(), 4) {
            return false;
        }
        t_pg_same_scan_exprs(a.cast(), b.cast())
    }
}
#[inline]
pub(crate) unsafe fn same_expr_nodes(ast: *const CSiftAggState, a: *mut c_void, b: *mut c_void) -> bool {
    unsafe {
        let ca = t_pg_node_pred(a, ptr::null(), 6);
        let cb = t_pg_node_pred(b, ptr::null(), 6);
        if !ca && !cb {
            return t_pg_node_pred(a, b, 0);
        }
        if !t_pg_node_pred(a, ptr::null(), 5) || !t_pg_node_pred(b, ptr::null(), 5) {
            return false;
        }
        t_pg_same_expr(ast, a, b)
    }
}
/* ---- Two-stream date key check (`two_stream_dates.c`) ---- */
fn as_func_call(n: Option<&sift_abi::PgNode>, fid: u32, nargs: c_int) -> Option<*const c_void> {
    let n = n?;
    let mut ni = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(ptr::from_ref(n).cast(), false, &mut ni) };
    (ni.kind == UN_NODE_FUNCEXPR && ni.oid == fid && ni.i1 == nargs && !ni.p1.is_null()).then_some(ni.p1)
}
fn date_range_safe(
    dim: Option<&CSiftStarDim>,
    base: Option<&u8>,
    iv_m: i32,
    iv_d: i32,
    iv_t: i64,
    finite: bool,
) -> bool {
    if !finite {
        return false;
    }
    let (lo, hi) = two_stream_date_bounds(MONTH_BIN_FIRST_DAY, MONTH_BIN_LAST_DAY, iv_m, iv_d, iv_t);
    if let Some(base) = base {
        lo <= hi && unsafe { t_pg_date_in_range(base, lo, hi) }
    } else if let Some(dr) = dim {
        dr.hull_min >= lo && dr.hull_max <= hi
    } else {
        false
    }
}
fn bounded_shift(
    x: &CSiftAggExt,
    d: c_int,
    dim: Option<&CSiftStarDim>,
    base: Option<&u8>,
    shift: Option<&sift_abi::PgNode>,
) -> bool {
    unsafe {
        if !date_range_safe(dim, base, 0, 0, 0, true) {
            return false;
        }
        let Some(shift) = shift else {
            return true;
        };
        let mut si = CUNodeInfo::default();
        u_pg_node_unpack(ptr::from_ref(shift).cast(), false, &mut si);
        if si.kind == UN_NODE_CONST {
            if si.oid != UN_OID_INTERVAL {
                return false;
            }
            if si.b1 {
                return true;
            }
            let (mut sp, mut sl, mut im, mut id, mut it, mut fin) = (ptr::null(), 0, 0, 0, 0, false);
            u_pg_const_extract(ptr::from_ref(shift).cast(), 1, &mut sp, &mut sl, &mut im, &mut id, &mut it, &mut fin);
            return date_range_safe(dim, base, im, id, it, fin);
        }
        if si.kind != UN_NODE_VAR || si.i2 <= 0 || si.i2 > x.nrcol {
            return false;
        }
        let c = &x.rcol[(si.i2 - 1) as usize];
        if c.src != UN_SRC_DIM || c.dim != d || c.typid != UN_OID_INTERVAL {
            return false;
        }
        let Some(dr) = dim else {
            return false;
        };
        let pay = c.slot as usize;
        let nrows = dr.nrows as usize;
        let dnull = opt_slice(dr.dnull[pay], nrows.div_ceil(64));
        let col_idx = dr.shape.nkeys as usize + pay;
        let nc = opt_slice(dr.null[col_idx], nrows);
        let col_s = opt_slice(dr.col[col_idx], nrows);
        for i in 0..nrows {
            let is_null = if dr.dense {
                !dnull.is_empty() && ((dnull[i >> 6] >> (i & 63)) & 1) != 0
            } else {
                !nc.is_empty() && nc[i] != 0
            };
            if is_null {
                continue;
            }
            let off = if dr.dense {
                dr.dpay[pay].cast::<u8>().byte_add(i * 8).cast::<u64>().read_unaligned()
            } else {
                col_s[i]
            } as usize;
            let iv_bytes = opt_slice(dr.arena.cast::<u8>().byte_add(off), 16);
            let (it, id, im) = (
                i64::from_ne_bytes(iv_bytes[0..8].try_into().unwrap_or([0; 8])),
                i32::from_ne_bytes(iv_bytes[8..12].try_into().unwrap_or([0; 4])),
                i32::from_ne_bytes(iv_bytes[12..16].try_into().unwrap_or([0; 4])),
            );
            let finite = it != i64::MAX && it != i64::MIN;
            if !date_range_safe(dim, base, im, id, it, finite) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn two_stream_date_key(x: &CSiftAggExt, n: *const c_void, dims: &CSiftAggPipe) -> bool {
    unsafe {
        let mut shift: *const c_void = ptr::null();
        let mut base = n;
        if let Some(dargs) = as_func_call(n.cast::<sift_abi::PgNode>().as_ref(), F_DATE_TIMESTAMP, 1) {
            let arg = sift_r3_pg_list_nth(dargs.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
            let mut oi = CUNodeInfo::default();
            u_pg_node_unpack(arg, false, &mut oi);
            if oi.kind == UN_NODE_OPEXPR
                && oi.i1 == 2
                && (oi.oid2 == F_DATE_PL_INTERVAL || oi.oid2 == F_INTERVAL_PL_DATE)
            {
                let a0 = sift_r3_pg_list_nth(oi.p1.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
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
        let shift_ref = shift.cast::<sift_abi::PgNode>().as_ref();
        if !shift.is_null() && t_pg_node_pred(base, ptr::null(), 1) {
            let mut si = CUNodeInfo::default();
            u_pg_node_unpack(shift, false, &mut si);
            if si.kind == UN_NODE_CONST && bounded_shift(x, -1, None, base.cast::<u8>().as_ref(), shift_ref) {
                return true;
            }
            for d in 0..(x.ndims.max(0) as usize) {
                if x.dim[d].mode == UN_J_RANGE_SMALL
                    && bounded_shift(x, d as c_int, dims.dim[d].as_ref(), base.cast::<u8>().as_ref(), shift_ref)
                {
                    return true;
                }
            }
        }
        let base_ref = base.cast::<sift_abi::PgNode>().as_ref();
        let (tz, dargs) = if let Some(a) = as_func_call(base_ref, F_DATE_TIMESTAMPTZ, 1) {
            (true, a)
        } else if let Some(a) = as_func_call(base_ref, F_DATE_TIMESTAMP, 1) {
            (false, a)
        } else {
            return false;
        };
        let pick = |tz_oid, plain_oid| if tz { tz_oid } else { plain_oid };
        let a0 = sift_r3_pg_list_nth(dargs.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
        let Some(targs) = as_func_call(
            a0.cast::<sift_abi::PgNode>().as_ref(),
            pick(F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP),
            2,
        ) else {
            return false;
        };
        let u_node = sift_r3_pg_list_nth(targs.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
        let ts_arg = sift_r3_pg_list_nth(targs.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr();
        let Some(ts_args) =
            as_func_call(ts_arg.cast::<sift_abi::PgNode>().as_ref(), pick(F_TIMESTAMPTZ_DATE, F_TIMESTAMP_DATE), 1)
        else {
            return false;
        };
        let v_node = sift_r3_pg_list_nth(ts_args.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
        let mut ui = CUNodeInfo::default();
        let mut vi = CUNodeInfo::default();
        u_pg_node_unpack(u_node, false, &mut ui);
        u_pg_node_unpack(v_node, false, &mut vi);
        if ui.kind != UN_NODE_CONST || ui.b1 || vi.kind != UN_NODE_VAR || vi.i2 <= 0 || vi.i2 > x.nrcol {
            return false;
        }
        let (mut sp, mut slen, mut im, mut id, mut it, mut fin) = (ptr::null(), 0, 0, 0, 0, false);
        u_pg_const_extract(u_node, 0, &mut sp, &mut slen, &mut im, &mut id, &mut it, &mut fin);
        if !sift_rs_two_stream_trunc_unit_ok(opt_slice(sp.cast::<u8>(), slen as usize), slen as usize) {
            return false;
        }
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            if xd.mode == UN_J_RANGE_SMALL && xd.kx[0] == 0 && xd.ftype[0] == UN_OID_DATE {
                let c = xdim_key_col(xd, 0);
                if agg_col_same(&x.rcol[(vi.i2 - 1) as usize], &c)
                    && bounded_shift(x, d as c_int, dims.dim[d].as_ref(), None, shift_ref)
                {
                    return true;
                }
            }
        }
        false
    }
}
/* ---- Plan eligibility & matching (`two_stream_plan.c`) ---- */
fn test_parts_quiet(parts: Option<&sift_abi::PgList>) -> bool {
    let Some(parts) = parts else {
        return true;
    };
    unsafe {
        for qs in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(ptr::from_ref(parts).cast_mut().cast()) {
            for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(qs.cast()) {
                let mut ni = CUNodeInfo::default();
                u_pg_node_unpack(q, false, &mut ni);
                let tgt = if ni.kind == 8 && !ni.p2.is_null() { ni.p2 } else { q };
                if !t_pg_node_pred(tgt, ptr::null(), 1) {
                    return false;
                }
            }
        }
        true
    }
}
pub(crate) fn stream_spec_ok(spec: &CSiftAggSpec) -> bool {
    u_pg_phase_visit(3);
    if spec.ext.is_null() {
        return false;
    }
    unsafe {
        let x = &*spec.ext;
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
            || spec.sets.count() != 0
            || !spec.funcs.is_empty()
            || spec.affine
            || !spec.scope_weights.is_null()
            || spec.tid_range
            || spec.text_indexoid != 0
            || spec.calls.count() < 1
            || spec.calls.count() > MAX_AGGS as c_int
            || !x.test_inits.is_null()
            || t_pg_node_pred(x.stream_arrays.cast(), ptr::null(), 3)
            || !t_pg_node_pred(x.stream_arrays.cast(), ptr::null(), 1)
        {
            return false;
        }
        for (i, tq) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(x.test_quals.cast()).enumerate() {
            let t = &x.test[i];
            let l0 = sift_r3_pg_list_nth(tq.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
            let l1 = sift_r3_pg_list_nth(tq.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr();
            let l2 = sift_r3_pg_list_nth(tq.cast::<sift_abi::PgList>().as_ref(), 2).as_ptr();
            if t.joined
                || t.dim >= 0
                || t_pg_node_pred(tq, ptr::null(), 3)
                || (l1.is_null() && ext_stream(x, t.stream as usize).r#fn != UN_E_UNNEST)
                || !test_parts_quiet(l0.cast::<sift_abi::PgList>().as_ref())
                || !t_pg_node_pred(l1, ptr::null(), 1)
                || !test_parts_quiet(l2.cast::<sift_abi::PgList>().as_ref())
            {
                return false;
            }
            for d in 0..(x.ndims.max(0) as usize) {
                let xd = &x.dim[d];
                if star_preserves_dim(xd.mode) || xd.guard_dims != 0 || (star_keeps_fact(xd.mode) && !x.on[d].is_null())
                {
                    return false;
                }
            }
        }
        for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(x.elem_where.cast()) {
            if t_pg_node_pred(q, ptr::null(), 2) {
                return false;
            }
        }
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            if star_preserves_dim(xd.mode) || xd.guard_dims != 0 || (star_keeps_fact(xd.mode) && !x.on[d].is_null()) {
                return false;
            }
        }
        for ag in &*spec.calls {
            let ok = ag.kind == sift_abi::agg::SAGG_COUNT
                || ag.kind == sift_abi::agg::SAGG_COUNT_STAR
                || (ag.kind == sift_abi::agg::SAGG_AVG && ag.arg.typid == UN_OID_FLOAT8 && ag.restype == UN_OID_FLOAT8);
            if !ok {
                return false;
            }
        }
        for c in &*spec.keys {
            let t = c.typid;
            let det = t_pg_node_pred(core::ptr::with_exposed_provenance(c.collid as usize), ptr::null(), 8);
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
                let mut it: Box<CSiftAggPgItem> = Box::new(FromZeros::new_zeroed());
                sift_agg_pgexpr_item(spec, dr, &mut *it);
                if !t_pg_node_pred(it.expr.cast(), ptr::null(), 5) {
                    return false;
                }
            }
        }
        true
    }
}
pub(crate) fn same_spec_rows(p: &CSiftAggSpec, bp: &CSiftAggSpec) -> bool {
    unsafe {
        let (x, y) = (&*p.ext, &*bp.ext);
        if x.ntests != y.ntests
            || x.nstreams != y.nstreams
            || !t_pg_node_pred(x.elem_names.cast(), y.elem_names.cast(), 0)
            || !t_pg_node_pred(x.stream_names.cast(), y.stream_names.cast(), 0)
            || !same_scan_exprs(x.elem_array.cast(), y.elem_array.cast())
            || !same_scan_exprs(x.stream_arrays.cast(), y.stream_arrays.cast())
        {
            return false;
        }
        for (i, (l, r)) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(x.test_quals.cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(y.test_quals.cast()))
            .take(x.ntests.max(0) as usize)
            .enumerate()
        {
            let ta = &x.test[i];
            let tb = &y.test[i];
            let (l0, l1, l2) = (
                sift_r3_pg_list_nth(l.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr(),
                sift_r3_pg_list_nth(l.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr(),
                sift_r3_pg_list_nth(l.cast::<sift_abi::PgList>().as_ref(), 2).as_ptr(),
            );
            let (r0, r1, r2) = (
                sift_r3_pg_list_nth(r.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr(),
                sift_r3_pg_list_nth(r.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr(),
                sift_r3_pg_list_nth(r.cast::<sift_abi::PgList>().as_ref(), 2).as_ptr(),
            );
            if ta.need != tb.need
                || ta.nullable != tb.nullable
                || ta.stream != tb.stream
                || ta.doc_leaf != tb.doc_leaf
                || ta.ncmps != tb.ncmps
                || !t_pg_node_pred(l0, r0, 0)
                || !same_scan_exprs(l1.cast(), r1.cast())
                || !t_pg_node_pred(l2, r2, 0)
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
                (false, false) => CStr::from_ptr(ea.key) == CStr::from_ptr(eb.key),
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
        let ip = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(p.jmembers.cast());
        let ib = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(bp.jmembers.cast());
        if ip.len() > ib.len() {
            return false;
        }
        for (a, b) in ip.zip(ib) {
            if !t_pg_node_pred(a, b, 0) {
                return false;
            }
        }
        t_pg_node_pred(p.indexqual, bp.indexqual, 0)
            && t_pg_node_pred(p.vqual, bp.vqual, 0)
            && t_pg_node_pred(p.jsonqual, bp.jsonqual, 0)
            && t_pg_node_pred(x.r#where.cast(), y.r#where.cast(), 0)
            && same_scan_exprs(x.heap_where.cast(), y.heap_where.cast())
            && t_pg_node_pred(x.elem_where.cast(), y.elem_where.cast(), 0)
            && t_pg_node_pred(x.late_probe.cast(), y.late_probe.cast(), 0)
    }
}
pub(crate) unsafe fn two_stream_arm_inner(
    arm: &mut StreamArm,
    node: *mut sift_abi::PgNode,
    id_attno: i32,
    nout: i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        u_pg_phase_visit(4);
        *ok_out = false;
        if id_attno <= 0 || id_attno > nout || t_pg_node_natts(node.cast(), None) != nout {
            return Ok(());
        }
        let mut ast_p = ptr::null_mut();
        let mut sub_tl = ptr::null_mut();
        let mut node_tl = ptr::null_mut();
        let mut is_unnest = false;
        if !t_pg_arm_unwrap(node, &mut ast_p, &mut sub_tl, &mut node_tl, &mut is_unnest) {
            return Ok(());
        }
        arm.state = ast_p;
        arm.sub_tlist = sub_tl.cast();
        let ast = &*ast_p;
        let spec = &*ast.spec;
        let mut started = false;
        t_pg_ast_meta(ast, None, Some(&mut started), None);
        if ast.ran || started || !stream_spec_ok(spec) || ast.nsources != 1 || !is_unnest {
            return Ok(());
        }
        let src = &*ast.sources;
        if src.nrt != 0 || src.spec != ast.spec {
            return Ok(());
        }
        arm.out = vec![StreamOutput::default(); nout as usize];
        for i in 0..(nout as usize) {
            let mut expr = t_pg_tle_expr(if !sub_tl.is_null() { sub_tl } else { node_tl }, (i + 1) as c_int);
            if !sub_tl.is_null() && !expr.is_null() {
                let mut ni = CUNodeInfo::default();
                u_pg_node_unpack(expr, false, &mut ni);
                if ni.kind == UN_NODE_VAR {
                    expr = t_pg_tle_expr(node_tl, ni.i2);
                }
            }
            if expr.is_null() {
                return Ok(());
            }
            let mut ni = CUNodeInfo::default();
            u_pg_node_unpack(expr, false, &mut ni);
            if ni.kind == UN_NODE_CONST {
                arm.out[i] = StreamOutput { slot: -1, constant: expr.cast() };
            } else if ni.kind == UN_NODE_VAR
                && ni.i1 == UN_INDEX_VAR
                && ni.i2 > 0
                && ni.i2 <= spec.keys.count() + spec.calls.count()
            {
                arm.out[i] = StreamOutput { slot: ni.i2 - 1, constant: ptr::null() };
            } else {
                return Ok(());
            }
        }
        arm.id = arm.out[(id_attno - 1) as usize].slot;
        if arm.id < 0 || arm.id >= spec.keys.count() {
            return Ok(());
        }
        let id = &spec.keys[arm.id as usize];
        for ag in &*spec.calls {
            if ag.kind == sift_abi::agg::SAGG_COUNT && !agg_col_same(&ag.arg, id) {
                return Ok(());
            }
        }
        if id.src != UN_SRC_ATTR
            || id.derive != 0
            || id.jleaf != 0
            || id.attno <= 0
            || (id.typid != UN_OID_INT2 && id.typid != UN_OID_INT4 && id.typid != UN_OID_INT8)
        {
            return Ok(());
        }
        t_pg_unique_id(&*src, id.attno, id.typid, ok_out)
    }
}
pub(crate) fn two_stream_match_inner(plan: &mut StreamPlan) -> bool {
    unsafe {
        let bs = &*plan.base().state;
        let (b, bp) = (&*bs.sources, &*bs.spec);
        let br = bp.route.cast::<CSiftAggScopeRoute>().as_ref();
        let b_star = br.is_some_and(|r| r.keys.is_null());
        let base_id_col = &bp.keys[plan.base().id as usize];
        let bp_ext = &*bp.ext;
        let narms = plan.arms.len();
        for a in 0..narms {
            let ast = &*plan.arms[a].state;
            let (s, p) = (&*ast.sources, &*ast.spec);
            let r = p.route.cast::<CSiftAggScopeRoute>().as_ref();
            let s_star = r.is_some_and(|rr| rr.keys.is_null());
            let sr = s_star && b_star && p.marker.is_null() && bp.marker.is_null();
            let route_eq = if sr {
                matches!((r, br), (Some(rr), Some(brr)) if rr.summary_oid == brr.summary_oid && rr.ord == brr.ord)
            } else {
                s.router.is_null() == b.router.is_null()
                    && (s.router.is_null()
                        || matches!(
                            (r, br),
                            (Some(rr), Some(brr))
                                if rr.summary_oid == brr.summary_oid
                                    && rr.ord == brr.ord
                                    && rr.keys.is_null() == brr.keys.is_null()
                                    && t_pg_node_pred(rr.keys.cast(), brr.keys.cast(), 0)
                        ))
            };
            let same_src =
                s.heap == b.heap && s.index == b.index && same_spec_rows(p, bp) && s_star == b_star && route_eq;
            let arm_id_col = &p.keys[plan.arms[a].id as usize];
            if !same_src
                || p.calls.count() != bp.calls.count()
                || p.nfcols != bp.nfcols
                || (&*p.ext).ndims > bp_ext.ndims
                || !agg_col_same(arm_id_col, base_id_col)
            {
                plan.arms.truncate(a);
                return a >= 2 && plan.base_idx < a;
            }
        }
        true
    }
}
pub unsafe extern "C" fn sift_rs_two_stream_specs(
    specs: *const *const c_void,
    n: i32,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        u_pg_phase_visit(2);
        *ok_out = false;
        let (mut wm, mut hm, mut exact_f) = (0, 0, false);
        u_pg_globals(&mut wm, &mut hm, &mut exact_f);
        if n < 2 || n > 32 || exact_f {
            return SiftStatus::Ok;
        }
        let sl = sift_pg_base::guard::opt_slice(specs.cast::<*const CSiftAggSpec>(), n as usize);
        let mut base: Option<&CSiftAggSpec> = None;
        for &sp in sl {
            let s = &*sp;
            if !stream_spec_ok(s) {
                return SiftStatus::Ok;
            }
            if base.is_none_or(|b| stream_rank(s) > stream_rank(b)) {
                base = Some(s);
            }
        }
        let Some(bs) = base else { return SiftStatus::Ok };
        let br = bs.route.cast::<CSiftAggScopeRoute>();
        for &sp in sl {
            let p = &*sp;
            let r = p.route.cast::<CSiftAggScopeRoute>();
            if p.relid != bs.relid
                || p.is_table != bs.is_table
                || !same_spec_rows(p, bs)
                || r.is_null() != br.is_null()
                || (!r.is_null()
                    && ((*r).summary_oid != (*br).summary_oid
                        || (*r).ord != (*br).ord
                        || !t_pg_node_pred((*r).keys.cast(), (*br).keys.cast(), 0)))
                || p.calls.count() != bs.calls.count()
                || p.nfcols != bs.nfcols
                || (*p.ext).ndims > (*bs.ext).ndims
            {
                return SiftStatus::Ok;
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
