use crate::pg::NodeOpt;
use sift_abi::{HostPlannerInfo, PgNode, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::build::PgListBuf;
use sift_pg_base::pg::planning::Planning;
use sift_pg_base::pg::{McxtOps, exprs};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Const, IndexOptInfo};

pub(super) fn unique_index(index: PgRef<'_, IndexOptInfo>) -> bool {
    index.unique() && index.immediate() && !index.hypothetical() && index.indpred().is_empty()
}

fn index_pages(index: PgRef<'_, IndexOptInfo>) -> u32 {
    index.pages() & 0x00ff_ffff
}
#[cfg(feature = "host-pg")]
pub mod emit;
#[cfg(feature = "host-pg")]
pub mod path;
use crate::plan::abi::scope::{CScopeSpec, ScopePlan, plain_agg_col};
use crate::plan::scope::compile::{compile_agg, compile_fact_quals};
use crate::plan::scope::dim_compose::dimension_groups::{CScopeTopkDim, topk_dim_expr};
use crate::plan::scope::dim_map::sift_agg_scope_dim_join_paths;
use crate::plan::scope::dimension_filters::{
    sift_agg_scope_measure_json, sift_agg_scope_topk_collect_quals, sift_agg_scope_topk_find_dims,
};
use crate::plan::scope::keys_cube::given_keys::is_key;
use crate::plan::scope::keys_cube::list_cube::list_cube_out_col;
use crate::plan::scope::lookup_graph::{
    sift_agg_scope_lookup_cost, sift_agg_scope_lookup_group_rows, sift_agg_scope_lookup_out_col,
    sift_agg_scope_lookup_paths,
};
use crate::plan::scope::map_summary::sift_agg_scope_map_each_out_col;
use crate::plan::scope::matching::pairs::{joined_pairs, plain_table};
use crate::plan::scope::periods::cover::{key_state, topk_in_reach};
use crate::plan::scope::periods::{Periods, is_int_type, period_slot};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{cat, exec, nodes};
use crate::plan::scope::pg_leaf::{
    bms_add_range, bms_count, bms_equal, bms_intersect, bms_is_member, collect_rtis, copy_obj, cost_snapshot,
    cstr_to_pg, expr_eq, expr_type_mod_coll, guc_snapshot, lappend, linitial_set, list_concat, list_copy_tail,
    list_first, list_len, list_make1, list_member, list_member_ptr, list_nth, list_nth_int, p2u, pg_alloc_typed, raw,
    rte_fetch, scope_pg_call, strip_relabel, tag, u2p,
};
use crate::plan::scope::plan_driver::sift_rs_scope_plan_add_col;
use crate::plan::scope::route_plan::plan::route_share_summary;
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_scope_plan::plan_core::{rows_counted_ok, summary_shape_ok, topk_shape_ok, validate_topk_tie};
use sift_scope_plan::spec;
use sift_vec::scope_plan::path_engine::{
    ReadPriceIn, ScanPriceIn, candidate_cost_total, limit_cost, out_price_delta, read_price_compute, scan_price_compute,
};
use sift_vec::scope_plan::spec_codec::{InputLayoutError, InputLayoutParams, compute_input_layout};
const TOPK_LIMIT: f64 = spec::SCOPE_TOPK_MAX as f64;
use crate::abi::consts::BTREE_AM_OID;
use crate::plan::consts::{SCOPE_TOPK_MAX_KEYS, SIFT_AGG_MAX_KEYS_INT as SIFT_AGG_MAX_KEYS};
sift_pg_base::pg_backend_local! {
    static DETACHED_SKIP_PREAGG: Cell<(*const sys::RelOptInfo, f64)> = const { Cell::new((ptr::null(), f64::INFINITY)) };
}
/// C-ABI mirror of `SiftScopeInputLayout` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeInputLayout {
    pub ps_dim_joins: [c_int; 2],
    pub ps_key_rel: c_int,
    pub ps_member_rel: c_int,
    pub ps_lookups: [c_int; 2],
    pub expr_key: c_int,
    pub expr_lo: [c_int; 2],
    pub expr_hi: [c_int; 2],
    pub expr_dim_sets: [c_int; 2],
    pub expr_dim_nulls: [c_int; 2],
    pub expr_dim_flt_nulls: [c_int; 2],
    pub expr_lookup_nulls: [c_int; 2],
    pub expr_limit: c_int,
    pub expr_offset: c_int,
    pub expr_member_cover: c_int,
    pub expr_scan_params: [c_int; 2],
    pub n_exprs: c_int,
}
/* ---- Column / measure / fact helpers (`agg_plan_scope_path.c`) ---- */
pub fn index_col(pl: &ScopePlan<'_>, v: *const PgNode) -> Result<i32, SiftError> {
    let v0 = scope_pg::variable((v.cast_mut()) as usize as u64, 0)?;
    let fid = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0;
    if v0[0] != fid || v0[2] != 0 {
        return Ok(-1);
    }
    let att = v0[1] as i16;
    let Some(index) = pl.index else {
        if att <= 0 {
            return Ok(-1);
        }
        return Ok(if pl.leaf.is_none() {
            i32::from(att)
        } else {
            crate::plan::host::invoke::i16_ptr_ptr_u32_i16(
                crate::plan::rewrites::partition::sift_agg_leaf_attno_of as *mut PgNode,
                pl.root.as_ptr().cast(),
                raw(pl.leaf),
                fid,
                att as u64,
            )? as i64 as i32
        });
    };
    Ok(index.key_columns().iter().position(|col| col == i32::from(att)).map_or(-1, |i| i as i32 + 1))
}
pub fn fact_attno(pl: &ScopePlan<'_>, col: i32) -> Result<i16, SiftError> {
    if let Some(index) = pl.index {
        return index
            .key_columns()
            .get((col - 1) as usize)
            .map(|att| att as i16)
            .ok_or_else(|| SiftError::invariant("scope column is in the index"));
    }
    if pl.leaf.is_none() {
        return Ok(col as i16);
    }
    let fid = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0;
    Ok(crate::plan::host::scope::summary::top_attno_of(pl.root.as_ptr().cast(), raw(pl.leaf), fid, col as u64)? as i64
        as i16)
}
pub fn opfamily(pl: &ScopePlan<'_>, col: i32) -> Result<u32, SiftError> {
    let Some(index) = pl.index else { return Ok(pl.table_opfamily_at(col as usize)) };
    index
        .key_opfamilies()
        .get((col - 1) as usize)
        .ok_or_else(|| SiftError::invariant("scope key has an operator family"))
}
pub fn measure_col(pl: &mut ScopePlan<'_>, arg: *const PgNode, is_f8_leaf: &mut bool) -> Result<i32, SiftError> {
    unsafe {
        *is_f8_leaf = false;
        if tag((arg.cast_mut()) as usize as u64)? == 1 {
            let col = index_col(pl, arg)?;
            if col > 0 {
                for m in 0..pl.layout.nmeas.max(0) as usize {
                    if pl.layout.meas_col[m] == col && pl.layout.meas_path[m] == 0 && pl.layout.meas_key[m][0] == 0 {
                        return Ok(m as i32);
                    }
                }
            }
            return Ok(-1);
        }
        Ok(sift_agg_scope_measure_json(pl, arg.cast(), is_f8_leaf))
    }
}
pub fn measure_of(p: &mut ScopePlan<'_>, arg: *const PgNode) -> Result<i32, SiftError> {
    measure_col(p, arg, &mut false)
}
pub fn fact_ok(root: *mut HostPlannerInfo, rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    if rel.is_null() {
        return Ok(false);
    }
    let r0 = scope_pg::relation_base(rel.cast())?;
    let r3 = scope_pg::relation_shape(rel.cast())?;
    Ok((r3.0 & 1) != 0 && plain_table(rte_fetch(root.cast(), r0.0 as u32)?)? && r0.2 == 0)
}
/* ---- Plan compile helpers (`agg_plan_scope_plan.c`) ---- */
pub fn member_var(p: &ScopePlan<'_>, n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel((n.as_ptr()) as usize as u64)?;
    Ok(t == 1 && index_col(p, u2p(bare))? == p.layout.member_col)
}
fn compile_walk(n: *mut PgNode, pl: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        if n.is_null() {
            return Ok(false);
        }
        let t = tag((n) as usize as u64)?;
        if t == 23 || t == 22 {
            return Ok(true);
        }
        if t == 21 {
            return Ok(!compile_agg(pl, n)?);
        }
        if (pl.spec.by_key || pl.spec.key_given) && PgRef::from_raw(n.cast()).is_some_and(|expr| is_key(pl, expr)) {
            sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -1)?;
            return Ok(false);
        }
        if pl.spec.by_member && member_var(pl, PgRef::from_raw(n))? {
            sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -5)?;
            return Ok(false);
        }
        if pl.month_expr.is_some() && expr_eq(n, raw(pl.month_expr))? {
            sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -2)?;
            return Ok(false);
        }
        for (i, dg) in pl.spec.dim_groups().iter().enumerate() {
            if expr_eq(n, dg.expr.cast())? {
                sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -6 - (i as i32) * 8)?;
                return Ok(false);
            }
        }
        for (i, item) in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(pl.key_rel_group_exprs.cast()).enumerate() {
            if expr_eq(n, item)? {
                sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -6 - 1 - (i as i32) * 8)?;
                return Ok(false);
            }
        }
        if let Some(pc) = period_slot(pl, n)? {
            sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), pc)?;
            return Ok(false);
        }
        if pl.spec.gset_flags != 0 {
            let n_base = crate::plan::scope::compile::unwrap_phv(n);
            let sn = crate::plan::scope::compile::strip_nulling_ptr(n_base)?;
            if let Some(pc2) = period_slot(pl, sn)? {
                sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), pc2)?;
                return Ok(false);
            }
            if !pl.bin_band_expr.is_null() {
                let sb = crate::plan::scope::compile::strip_nulling_ptr(pl.bin_band_expr.cast())?;
                if expr_eq(sn, sb)? {
                    sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -6 - 6)?;
                    return Ok(false);
                }
            }
        }
        let (mut slot, mut kind) = (-1i32, 3i32);
        if pl.spec.map_each {
            let s = sift_agg_scope_map_each_out_col(pl, PgRef::from_raw(n));
            if s >= 0 {
                slot = s;
                kind = 3;
            }
        }
        if slot < 0 && pl.spec.list_cube {
            if let Some(s) = list_cube_out_col(pl, PgRef::from_raw(n.cast())) {
                slot = s;
                kind = 7;
            }
        }
        if slot < 0 && pl.spec.nlookup_groups > 0 {
            let s = sift_agg_scope_lookup_out_col(pl, PgRef::from_raw(n));
            if s >= 0 {
                slot = s;
                kind = 5;
            }
        }
        if slot >= 0 {
            sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -6 - kind - slot * 8)?;
            return Ok(false);
        }
        if !pl.bin_band_expr.is_null() && expr_eq(n, pl.bin_band_expr.cast())? {
            sift_rs_scope_plan_add_col(pl, PgRef::from_raw(n), -6 - 6)?;
            return Ok(false);
        }
        if t == 1 {
            return Ok(true);
        }
        let kids = cat::walk_expr_children((n) as usize as u64)?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
            if compile_walk(crate::pg::node_ptr(item), pl)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn plan_fact_rinfo_clause(pl: &ScopePlan<'_>, idx: i32) -> Result<(*mut PgNode, bool), SiftError> {
    let br = scope_pg::relation_base(pl.fact.as_ptr().cast())?.1;
    let ri = nodes::restrict_info_fields(list_nth(br, idx)?)?;
    if ri.1 != 0 {
        return Ok((ptr::null_mut(), false));
    }
    let cl = ri.0;
    let in_ix = match pl.index {
        Some(index) => list_member(p2u(index.indpred().as_ptr()), cl)?,
        None => false,
    };
    let in_sum = match pl.summary_index {
        Some(index) => nodes::implied(list_make1(cl)?, p2u(index.indpred().as_ptr()))? != 0,
        None => false,
    };
    if in_ix || in_sum {
        return Ok((ptr::null_mut(), true));
    }
    Ok((crate::pg::node_ptr(cl), false))
}
pub fn plan_inspect_qual(p: &ScopePlan<'_>, clause: u64) -> Result<(bool, bool, i32, bool), SiftError> {
    let t = tag(clause)?;
    let is_nt = t == 6;
    let is_op = t == 3;
    let (mut is_null_op, mut null_col) = (false, -1i32);
    if is_nt {
        let nt = nodes::nulltest_arg_fields(clause)?;
        is_null_op = nt.1 == 0;
        if tag(nt.0)? == 1 && nt.2 == 0 {
            null_col = index_col(p, u2p(nt.0))?;
        }
    }
    Ok((is_nt, is_null_op, null_col, is_op))
}
pub fn plan_out_walk_and_exprs(
    p: &mut ScopePlan<'_>,
    out: NodeOpt<'_>,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(bool, *const PgNode), SiftError> {
    let exprs = crate::pg::node_ptr(nodes::pathtarget_exprs(scope_pg::relation_paths(out.as_ptr())?.0)?);
    let hv = crate::pg::node_ptr(nodes::grouppathextradata_havingqual(extra.cast())?);
    let ok = !compile_walk(exprs, p)? && (hv.is_null() || !compile_walk(hv, p)?);
    Ok((ok, exprs))
}
pub fn plan_agg_prep(
    p: &ScopePlan<'_>,
    written: NodeOpt<'_>,
    star_buf: *mut u64,
) -> Result<(*mut PgNode, u32, bool, *const PgNode, *const PgNode), SiftError> {
    let pl = &*p;
    let wr = nodes::aggref_args_fields(written)?;
    let restype = wr.2 as u32;
    let has_distinct = (wr.3 & 1) != 0;
    let single_arg = if list_len(wr.0)? == 1 { nodes::target_entry_fields(list_first(wr.0)?)?.0 } else { 0 };
    let mut is_rows_counted = false;
    if single_arg != 0 && tag(single_arg)? == 1 {
        let v0 = scope_pg::variable(single_arg, 0)?;
        let fid = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0;
        let fnn = scope_pg::relation_paths(pl.fact.as_ptr().cast())?.2;
        let att = v0[1] as i16;
        if v0[0] == fid
            && v0[2] == 0
            && att > 0
            && (bms_is_member(i32::from(att), fnn)? || index_col(p, u2p(single_arg))? == pl.layout.member_col)
        {
            let kr = tail::unfiltered_aggregate_kind(written)?;
            if kr.0 != 0 {
                let kind = kr.1 as u32;
                let dist_row = kind == 6
                    && tail::distinct_key_of_row(written, unsafe { PgRef::from_raw(pl.fact.as_ptr().cast()) })? != 0;
                if rows_counted_ok(kind, pl.spec.by_key, pl.spec.key_given, pl.spec.key_array, pl.once, dist_row) {
                    is_rows_counted = true;
                }
            }
        }
    }
    let _ = star_buf;
    if is_rows_counted {
        return Ok((ptr::null_mut(), restype, has_distinct, u2p(wr.1), ptr::null()));
    }
    Ok((written.as_ptr(), restype, has_distinct, u2p(wr.1), u2p(single_arg)))
}
pub fn plan_pairs_groups_ok(pl: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        let pid = scope_pg::relation_base(raw(pl.pairs))?.0 as i32;
        for lr in pl.lookup_rels() {
            if lr.rel == raw(pl.pairs) || bms_is_member(pid, scope_pg::relation_shape(lr.rel.cast())?.1)? {
                return Ok(true);
            }
        }
        let r6 = scope_pg::planner_query(pl.root.as_ptr().cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        for sgc in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(r6.2.cast()) {
            let g = cat::sort_expression(sgc as usize as u64, tlist)?;
            if !PgRef::from_raw(g.cast()).is_some_and(|group| is_key(pl, group))
                && bms_is_member(pid, nodes::varnos(pl.root.as_ptr().cast(), g as usize as u64)?)?
            {
                if pl.why.is_null() {
                    let dp = cat::deparse_planning(pl.root.as_ptr().cast(), g, 1)?;
                    let txt = crate::guard::cstr_or_empty(dp.cast::<c_char>());
                    pl.why = cstr_to_pg(&format!(
                        "the statement reads a column of the scope relation other than its key as a group key: {txt}"
                    ))?;
                }
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn plan_upper_precheck(
    root: *mut HostPlannerInfo,
    in_rel: *mut PgNode,
    out_rel: *mut PgNode,
) -> Result<bool, SiftError> {
    let guc = guc_snapshot()?.0;
    let q = scope_pg::planner_query(root.cast())?.0;
    let q2 = scope_pg::query_features(q)?;
    let qsec = scope_pg::planner_limits(root.cast())?.0 as u32 as i32;
    let ngsets = list_len(q2.2)?;
    Ok((guc & 1) != 0
        && summary_shape_ok(
            (guc & 2) != 0,
            (guc & 4) != 0,
            (q2.0 & 1) != 0,
            (q2.0 & 8) != 0,
            qsec,
            (q2.0 & 16) != 0,
            (q2.0 & 4) != 0,
            if ngsets == 3 { 2 } else { ngsets },
        )
        && scope_pg::relation_paths(out_rel)?.0 != 0
        && scope_pg::relation_shape(in_rel)?.3 != 0)
}
pub fn plan_refuse_derived(p: &ScopePlan<'_>) -> Result<(), SiftError> {
    let sum = p.summary;
    let oid = tail::relation_info(sum.cast())?[0];
    let am = tail::relation_shape(sum.cast())?.0;
    let name = tail::open_relation_name(sum.cast())?;
    let _ = tail::report_candidate(oid, am, 1, name, 0)?;
    Ok(())
}
pub fn plan_route_fact_ok(root: *mut HostPlannerInfo, fact: *mut PgNode) -> Result<bool, SiftError> {
    let guc = guc_snapshot()?.0;
    let fid = scope_pg::relation_base(fact)?.0 as u32;
    Ok((guc & 1) != 0 && (scope_pg::relation_shape(fact)?.0 & 1) != 0 && plain_table(rte_fetch(root.cast(), fid)?)?)
}
pub fn plan_int_keys_expr(keys: *const PgNode) -> Result<bool, SiftError> {
    let t = expr_type_mod_coll((keys.cast_mut()) as usize as u64)?.0;
    let base = if nodes::type_is_array(u64::from(t))? != 0 { nodes::type_element(u64::from(t))? as u32 } else { t };
    Ok(is_int_type(base))
}
fn topk_limit_param(limit: u64) -> Result<bool, SiftError> {
    if limit == 0 {
        return Ok(false);
    }
    let b = nodes::strip_coercions(unsafe { PgRef::from_raw(crate::pg::node_ptr(limit)) })?;
    Ok(!b.is_null() && tag((b) as usize as u64)? == 9 && nodes::param_paramkind_fields(b)? == 0)
}
pub fn plan_topk_precheck(
    root: *mut HostPlannerInfo,
    in_rel: NodeOpt<'_>,
) -> Result<Option<(Vec<i32>, *mut PgNode, *mut PgNode, i32, i32)>, SiftError> {
    let guc = guc_snapshot()?.0;
    let r6 = scope_pg::planner_query(root.cast())?;
    let r7 = scope_pg::upper_targets(root.cast())?;
    let r8 = scope_pg::planner_limits(root.cast())?;
    let target = r7.1;
    let brels = bms_intersect(scope_pg::relation_shape(in_rel.as_ptr())?.1, r6.1)?;
    let q = r6.0;
    let q0 = scope_pg::query_shape(q)?;
    let q1 = scope_pg::query_clauses(q)?;
    let q2 = scope_pg::query_features(q)?;
    let q3 = scope_pg::query_limits(q)?;
    let plain = (q2.0 & (1 | 2 | 16 | 4)) == 0 && q2.1 == 0 && q2.2 == 0 && q2.3 == 0;
    let lc = q3.0 != 0 && tag(q3.0)? == 2 && scope_pg::constant(q3.0, 0)?[0] == 0;
    let oc = q3.1 != 0 && tag(q3.1)? == 2;
    let onull = oc && scope_pg::constant(q3.1, 0)?[0] != 0;
    let lv = if lc { scope_pg::constant(q3.0, 0)?[2] as i64 } else { 0 };
    let ov = if oc && !onull { scope_pg::constant(q3.1, 0)?[2] as i64 } else { 0 };
    if (guc & 1) == 0 || target.is_null() {
        return Ok(None);
    }
    let Some((limit, offset)) = topk_shape_ok(
        (guc & 2) != 0,
        (guc & 4) != 0,
        (q0[0] & 1) != 0,
        plain,
        (q2.0 & 8) != 0,
        r8.0 as u32 as i32,
        r8.2 == 0,
        bms_count(brels)?,
        scope_pg::join_summary(root.cast())?[0] as i32,
        q3.2 != 0,
        list_len(q1.3 as usize as u64)?,
        f64::from_bits(r8.1),
        topk_limit_param(q3.0)?,
        lc,
        lv,
        q3.1 == 0,
        topk_limit_param(q3.1)?,
        oc,
        onull,
        ov,
    ) else {
        return Ok(None);
    };
    Ok(Some((collect_rtis(brels)?, crate::pg::node_ptr(brels), target, limit, offset)))
}
pub fn plan_topk_pair_ok(
    pl: &mut ScopePlan<'_>,
    brels: *mut PgNode,
    target: *mut PgNode,
    nr: i32,
) -> Result<bool, SiftError> {
    unsafe {
        Ok(pl.pairs.is_some()
            && fact_ok(pl.root.as_ptr().cast(), pl.fact.as_ptr().cast())?
            && joined_pairs(pl)?
            && !pl.outer
            && scope_pg::relation_shape(raw(pl.pairs))?.2 == 0
            && (nr <= 2 || { sift_agg_scope_topk_find_dims(pl, PgRef::from_raw(brels), PgRef::from_raw(target)) }))
    }
}
fn topk_order(pl: &mut ScopePlan<'_>, sgc: u64) -> Result<bool, SiftError> {
    let tl = scope_pg::query_shape(scope_pg::planner_query(pl.root.as_ptr().cast())?.0)?[3];
    let v = cat::sort_expression(sgc, tl)?;
    let col = if tag(v as usize as u64)? == 1 { index_col(pl, v)? } else { -1 };
    if col < 1 {
        return Ok(false);
    }
    let has_ring = if !pl.summary.is_null() {
        bms_is_member(col, (pl.layout.ring_cols) as usize as u64)?
    } else {
        exec::host_operation(exec::HostOperation::Scope, pl.scope_node(), 3, [(pl.irel) as usize as u64, col as u64])?
            [0]
            != 0
    };
    let sgi = nodes::sortgroupclause_sortop_fields(sgc)?;
    if !has_ring || nodes::operator_strategy(sgi.0, u64::from(opfamily(pl, col)?))? != 5 {
        return Ok(false);
    }
    pl.spec.ring_col = col;
    pl.spec.nulls_first = sgi.1 != 0;
    let fnn = scope_pg::relation_paths(pl.fact.as_ptr().cast())?.2;
    pl.spec.leaf_not_null = bms_is_member(scope_pg::variable(v as usize as u64, 0)?[1] as i16 as i32, fnn)?;
    Ok(true)
}
fn topk_tie(pl: &mut ScopePlan<'_>, sgc: u64) -> Result<bool, SiftError> {
    let tl = scope_pg::query_shape(scope_pg::planner_query(pl.root.as_ptr().cast())?.0)?[3];
    let v = cat::sort_expression(sgc, tl)? as usize as u64;
    if tag(v)? != 1 {
        return Ok(false);
    }
    let col = index_col(pl, u2p(v))?;
    let sgi = nodes::sortgroupclause_sortop_fields(sgc)?;
    let strat = if col > 0 { nodes::operator_strategy(sgi.0, u64::from(opfamily(pl, col)?))? as i32 } else { 0 };
    let fnn = scope_pg::relation_paths(pl.fact.as_ptr().cast())?.2;
    let nn = bms_is_member(scope_pg::variable(v, 0)?[1] as i16 as i32, fnn)?;
    let vty = scope_pg::variable(v, 1)?[0] as u32;
    let Some(tie_desc) = validate_topk_tie(col, nn, strat, vty) else {
        return Ok(false);
    };
    pl.spec.tie_desc = tie_desc;
    pl.spec.tie_col = col;
    Ok(true)
}
fn topk_fetch_key(pl: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let fid = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0 as u32;
    let relid = scope_pg::range_relation(rte_fetch(pl.root.as_ptr().cast(), fid)?)?.0;
    let fnn = scope_pg::relation_paths(pl.fact.as_ptr().cast())?.2;
    let irel_oid = tail::relation_info(pl.irel.cast())?[0];
    for index in pl.fact.indexlist().of::<IndexOptInfo>() {
        if index.relam() != BTREE_AM_OID || !unique_index(index) || index.nkeycolumns() != 1 {
            continue;
        }
        let Some(att) = index.key_columns().get(0).map(|att| att as i16) else { continue };
        if att <= 0 || !bms_is_member(i32::from(att), fnn)? {
            continue;
        }
        let ty = tail::attribute_type(relid, att as u64)?[0] as u32;
        if !is_int_type(ty) {
            continue;
        }
        let v = cat::make_var(u64::from(fid), 0, 0, 0, att as u64)?;
        let col = index_col(pl, v)?;
        let cls = nodes::type_class(u64::from(ty))?[0];
        if col > 0
            && exec::host_operation(
                exec::HostOperation::Scope,
                pl.store_node().cast(),
                10,
                [irel_oid, u64::from(pl.index.is_none()), col as u64, cls],
            )?[0]
                != 0
        {
            pl.spec.fetch_index = index.indexoid();
            pl.spec.fetch_col = col;
            return Ok(true);
        }
    }
    Ok(false)
}
fn topk_output(pl: &mut ScopePlan<'_>, target: NodeOpt<'_>) -> Result<bool, SiftError> {
    unsafe {
        let relid = tail::relation_info(pl.irel.cast())?[0];
        let fid = scope_pg::relation_base(pl.fact.as_ptr().cast())?.0 as u32;
        let fact_oid = scope_pg::range_relation(rte_fetch(pl.root.as_ptr().cast(), fid)?)?.0;
        let exprs = nodes::pathtarget_exprs((target.as_ptr()) as usize as u64)?;
        let exprs_iter = crate::plan::scope::pg_leaf::list_ptrs(exprs);
        let mut fetch = false;
        let mut dim_needed = vec![false; pl.ndim_rels.max(0) as usize];
        pl.scan_spec = FromZeros::new_zeroed();
        let _ = exec::set_aggspec_relid(PgRef::from_raw((&raw mut pl.scan_spec).cast()), relid)?;
        pl.scan_spec.is_table = pl.index.is_none();
        let planner = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut());
        for e in exprs_iter {
            let is_key = PgRef::from_raw(u2p(e)).is_some_and(|expr| is_key(pl, expr));
            let is_var = tag(e)? == 1;
            let col = if is_key || !is_var { -1 } else { index_col(pl, u2p(e))? };
            let mut what = if is_key { -1 } else { col };
            let vty = if is_var { scope_pg::variable(e, 1)?[0] as u32 } else { 0 };
            let holds = !is_key
                && col >= 1
                && exec::host_operation(
                    exec::HostOperation::Scope,
                    pl.store_node(),
                    10,
                    [relid, u64::from(pl.index.is_none()), col as u64, nodes::type_class(u64::from(vty))?[0]],
                )?[0]
                    != 0;
            if !is_key && !holds {
                let dwhat = topk_dim_expr(pl, e, &mut dim_needed)?;
                if dwhat == -1 {
                    if !is_var {
                        return Ok(false);
                    }
                    let v0 = scope_pg::variable(e, 0)?;
                    if v0[0] as u32 != fid || v0[2] != 0 || (v0[1] as i16) <= 0 {
                        return Ok(false);
                    }
                    what = -4;
                    fetch = true;
                } else {
                    what = dwhat;
                }
            }
            if pl.scan_spec.keys.count() == SIFT_AGG_MAX_KEYS {
                return Ok(false);
            }
            let ety = expr_type_mod_coll(e)?.0;
            pl.scan_spec.keys.push(planner, plain_agg_col(what, ety, 0))?;
            let _ = tail::target_list_add((&raw mut pl.fact_tlist).cast(), copy_obj(e)?)?;
        }
        pl.spec.ntopk_dims = pl.ndim_rels;
        let tds = pg_alloc_typed::<CScopeTopkDim>(pl.ndim_rels.max(0) as usize, true)?;
        pl.spec.topk_dims = tds;
        for (k, dr) in pl.dim_rels().iter().enumerate() {
            let td = &mut crate::guard::opt_slice_mut(tds, pl.ndim_rels as usize)[k];
            td.left = dr.left;
            td.pk_index = if dim_needed[k] { dr.pk_index } else { 0 };
            if dim_needed[k] {
                let ftype = tail::attribute_type(fact_oid, dr.fk_att as u64)?[0] as u32;
                let fv = cat::make_var(u64::from(fid), 0, 0, 0, dr.fk_att as u64)?;
                let fcol = index_col(pl, fv)?;
                td.fk_att = dr.fk_att;
                td.fk_type = ftype;
                if fcol > 0
                    && exec::host_operation(
                        exec::HostOperation::Scope,
                        pl.store_node(),
                        10,
                        [relid, 0, fcol as u64, nodes::type_class(u64::from(ftype))?[0]],
                    )?[0]
                        != 0
                {
                    td.fk_col = fcol;
                } else {
                    td.fk_col = 0;
                    fetch = true;
                }
            }
        }
        sift_agg_scope_topk_collect_quals(pl, dim_needed.as_ptr())?;
        Ok(!fetch || topk_fetch_key(pl)?)
    }
}
pub fn plan_topk_step(pl: &mut ScopePlan<'_>, target: NodeOpt<'_>, step: u8) -> Result<bool, SiftError> {
    unsafe {
        let sort_cl = scope_pg::query_clauses(scope_pg::planner_query(pl.root.as_ptr().cast())?.0)?.3 as usize as u64;
        Ok(match step {
            0 => {
                let listed = pl.key_expr.filter(|_| pl.spec.key_array).and_then(|key| key.cast::<Const>());
                listed.map_or(Ok(0), exprs::distinct_items)? <= SCOPE_TOPK_MAX_KEYS
                    && (pl.summary.is_null() || pl.layout.topk > 0)
            }
            1 => compile_fact_quals(pl, Periods::new(pl)?)? && pl.spec.ndim_filters == 0,
            2 => topk_order(pl, list_first(sort_cl)?)?,
            3 => !pl.spec.ranged || pl.spec.ring_col == pl.layout.time_col,
            4 => list_len(sort_cl)? == 1 || topk_tie(pl, list_nth(sort_cl, 1)?)?,
            _ => topk_output(pl, target)?,
        })
    }
}
pub fn plan_topk_emit<'p>(
    pl: &mut ScopePlan<'p>,
    plan: Planning<'p>,
    out: PgRef<'p, sys::RelOptInfo>,
    target: *mut PgNode,
) -> Result<bool, SiftError> {
    if !topk_in_reach(pl)? {
        return Ok(false);
    }
    let root = plan.root().as_ptr();
    let out_rel = out.as_ptr().cast();
    let lim_tup = f64::from_bits(scope_pg::planner_limits(root.cast())?.1);
    let Some(join) = take_child(out, lim_tup)? else { return Ok(false) };
    let join_rows = join.rows();
    let join_cost = join.total_cost();
    let est_rows =
        if pl.spec.limit > 0 && pl.spec.offset >= 0 { f64::from(pl.spec.limit + pl.spec.offset) } else { join_rows };
    let sort_pks = scope_pg::upper_targets(root.cast())?.3;
    let (mut st, mut tot) = read_price(pl)?;
    let (ost, otot) = out_price_delta_for(pl, est_rows.min(TOPK_LIMIT))?;
    st += ost;
    tot += otot;
    pl.spec.once = pl.once;
    let packed = crate::plan::host::scope::summary::scope_spec_pack((&raw const pl.spec).cast())?;
    let expressions = crate::pg::node_ptr(scope_exprs(pl)?);
    let scan = crate::ile::host_spec::spec_pack_impl((&raw const pl.scan_spec).cast())?;
    let list = PgListBuf::<PgRef<'_, sys::Node>>::list_in;
    // SAFETY: packed specs, lists and path keys belong to this planning context.
    let (private, keys) = unsafe {
        let specs = list(plan.memory(), &[plan.given(packed.cast())])?;
        let private = list(
            plan.memory(),
            &[
                plan.given(specs.as_ptr().cast()),
                plan.given(pl.fact_tlist.cast()),
                None,
                plan.given(expressions.cast()),
                plan.given(scan.cast()),
            ],
        )?;
        (private, sift_pg_base::pg::borrow::PgListRef::from_raw(sort_pks.cast()))
    };
    let inputs = PgListBuf::<PgRef<'_, sys::Path>>::list_in(plan.memory(), &[Some(join)])?;
    let custom = crate::plan::rewrites::path_build::make_path_impl(
        Some(out),
        cat::scope_methods(),
        st,
        tot,
        est_rows,
        keys,
        private,
        inputs,
    )?;
    let cp = custom.as_ptr().cast();
    if !target.is_null() {
        crate::plan::host::client::fd_set_ptr(cp, crate::plan::host::fields::FD_PATH_PATHTARGET, target);
    }
    crate::plan::host::scope::summary::force_price(cp)?;
    let cp_tot = custom.path().total_cost();
    if pl.spec.summary_oid != 0 {
        let scope_am = tail::catalog_state()?.0;
        let _ =
            tail::report_candidate(u64::from(pl.spec.summary_oid), scope_am, 0, cp_tot.to_bits(), join_cost.to_bits())?;
    }
    if cp_tot >= join_cost {
        let _ = cat::add_path(out_rel, join.as_ptr().cast())?;
        return Ok(false);
    }
    let _ = cat::add_path(out_rel, cp)?;
    if !list_member_ptr(crate::pg::u64_ptr::<sift_abi::PgList>(scope_pg::relation_paths(out_rel)?.1), cp)? {
        let _ = cat::add_path(out_rel, join.as_ptr().cast())?;
    }
    Ok(true)
}
pub use crate::plan::scope::plan_path::emit::*;
pub use crate::plan::scope::plan_path::path::*;
