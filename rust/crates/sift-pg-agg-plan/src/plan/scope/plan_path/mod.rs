use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
pub mod emit;
#[cfg(feature = "host-pg")]
pub mod path;
use crate::plan::abi::scope::{CScopePlan, CScopeSpec, plain_agg_col};
use crate::plan::scope::compile::{compile_fact_quals_rs, sift_rs_scope_plan_compile_agg};
use crate::plan::scope::dim_compose::dimension_groups::{CScopeTopkDim, topk_dim_expr};
use crate::plan::scope::dim_map::sift_agg_scope_dim_join_paths;
use crate::plan::scope::dimension_filters::{
    sift_agg_scope_measure_json, sift_agg_scope_topk_collect_quals, sift_agg_scope_topk_find_dims,
};
use crate::plan::scope::keys_cube::keys::key_var;
use crate::plan::scope::keys_cube::list_cube_out_col;
use crate::plan::scope::lookup_graph::{
    sift_agg_scope_lookup_cost, sift_agg_scope_lookup_group_rows, sift_agg_scope_lookup_out_col,
    sift_agg_scope_lookup_paths,
};
use crate::plan::scope::map_summary::sift_agg_scope_map_each_out_col;
use crate::plan::scope::match_driver::{sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok};
use crate::plan::scope::matching::pairs::plain_table;
use crate::plan::scope::periods::cover::{key_state, topk_in_reach};
use crate::plan::scope::periods::{is_int_type, period_col};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{exec, nodes};
use crate::plan::scope::pg_leaf::{
    PgScopeHost, bms_add_range, bms_count, bms_equal, bms_intersect, bms_is_member, collect_rtis,
    copy_obj, cost_snapshot, cstr_to_pg, expr_eq, expr_type_mod_coll, guc_snapshot, lappend,
    linitial_set, list_concat, list_copy_tail, list_delete_ptr, list_len, list_make1, list_member,
    list_member_ptr, list_nth, list_nth_int, p2u, pg_alloc_typed, pg_free, pg_only_host, rte_fetch,
    scope_pg_call, sift_agg_scope_scan_methods, strip_relabel, tag, u2p,
};
use crate::plan::scope::plan_driver::sift_rs_scope_plan_add_col;
use crate::plan::scope::route_plan::plan::route_share_summary;
use crate::plan::scope::route_plan::route_keys_eval;
use crate::plan::views::ScopePlanView;
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostPlannerInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggCol, CSiftAggSpec};
use sift_scope_plan::plan_core::{
    rows_counted_ok, summary_shape_ok, topk_shape_ok, validate_topk_tie,
};
use sift_scope_plan::spec;
use sift_vec::scope_plan::path_engine::{
    ReadPriceIn, ScanPriceIn, candidate_cost_total, out_price_delta, read_price_compute,
    run_detach_summary_paths, run_out_has_summary_path, run_pathkey_is_month_asc,
    run_reattach_summary_paths, run_take_child, scan_price_compute,
};
use sift_vec::scope_plan::spec_codec::{InputLayoutError, InputLayoutParams, compute_input_layout};
const TOPK_LIMIT: f64 = spec::SCOPE_TOPK_MAX as f64;
use crate::abi::consts::BTREE_AM_OID;
use crate::plan::consts::{SCOPE_TOPK_MAX_KEYS, SIFT_AGG_MAX_KEYS_INT as SIFT_AGG_MAX_KEYS};
sift_pg_base::pg_backend_local! {
    static DETACHED_SKIP_PREAGG: Cell<(u64, f64)> = const { Cell::new((0, f64::INFINITY)) };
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
pub fn index_col(p: *const CScopePlan, v: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    let pl = unsafe { &*p };
    let v0 = scope_pg::variable((v.cast_mut()) as usize as u64, 0)?;
    let fid = scope_pg::relation_base(pl.fact.cast())?.0;
    if v0[0] != fid || v0[2] != 0 {
        return Ok(-1);
    }
    let att = v0[1] as i16;
    if pl.index.is_null() {
        if att <= 0 {
            return Ok(-1);
        }
        return Ok(if pl.leaf.is_null() {
            i32::from(att)
        } else {
            crate::plan::host::scope::summary::leaf_attno_of(
                pl.root.cast(),
                pl.leaf.cast(),
                fid,
                att as u64,
            )? as i64 as i32
        });
    }
    let ncols = ((nodes::indexoptinfo_indexoid_fields(pl.index.cast())?.2 >> 24) & 0xFFFF) as i32;
    for i in 0..ncols {
        if nodes::indexoptinfo_indexkeys_fields(pl.index.cast(), i as u64)?.0 as i16 == att {
            return Ok(i + 1);
        }
    }
    Ok(-1)
}
pub unsafe extern "C" fn sift_agg_scope_index_col(
    p: *const CScopePlan,
    v: *const sift_abi::handles::Var,
) -> c_int {
    unsafe { scope_pg_call(-1, || index_col(p, v.cast())) }
}
pub fn fact_attno(p: *const CScopePlan, col: i32) -> Result<i16, SiftError> {
    let pl = unsafe { &*p };
    if !pl.index.is_null() {
        return Ok(
            nodes::indexoptinfo_indexkeys_fields(pl.index.cast(), (col - 1) as u64)?.0 as i16,
        );
    }
    if pl.leaf.is_null() {
        return Ok(col as i16);
    }
    let fid = scope_pg::relation_base(pl.fact.cast())?.0;
    Ok(crate::plan::host::scope::summary::top_attno_of(
        pl.root.cast(),
        pl.leaf.cast(),
        fid,
        col as u64,
    )? as i64 as i16)
}
pub fn opfamily(p: *const CScopePlan, col: i32) -> Result<u32, SiftError> {
    let pl = unsafe { &*p };
    if pl.index.is_null() {
        Ok(ScopePlanView::new(pl).table_opfamily_at(col as usize))
    } else {
        Ok(nodes::indexoptinfo_indexkeys_fields(pl.index.cast(), (col - 1) as u64)?.1 as u32)
    }
}
pub fn measure_col(
    p: *mut CScopePlan,
    arg: *const sift_abi::PgNode,
    is_f8_leaf: *mut bool,
) -> Result<i32, SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(is_f8_leaf, false);
        if tag((arg.cast_mut()) as usize as u64)? == 1 {
            let col = index_col(p, arg)?;
            let pl = &*p;
            if col > 0 {
                for m in 0..pl.layout.nmeas.max(0) as usize {
                    if pl.layout.meas_col[m] == col
                        && pl.layout.meas_path[m] == 0
                        && pl.layout.meas_key[m][0] == 0
                    {
                        return Ok(m as i32);
                    }
                }
            }
            return Ok(-1);
        }
        Ok(sift_agg_scope_measure_json(p, arg.cast(), is_f8_leaf))
    }
}
pub fn measure_of(p: *mut CScopePlan, arg: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    measure_col(p, arg, ptr::null_mut())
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
pub fn member_var(p: *const CScopePlan, n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel((n) as usize as u64)?;
    Ok(t == 1 && index_col(p, u2p(bare))? == unsafe { (*p).layout.member_col })
}
fn compile_walk(n: *mut sift_abi::PgNode, p: *mut CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        if n.is_null() {
            return Ok(false);
        }
        let t = tag((n) as usize as u64)?;
        if t == 23 || t == 22 {
            return Ok(true);
        }
        if t == 21 {
            return Ok(!sift_rs_scope_plan_compile_agg(p, n));
        }
        let pl = &*p;
        if key_var(p, n)? && (pl.spec.by_key || pl.spec.key_given) {
            sift_rs_scope_plan_add_col(p, n, -1);
            return Ok(false);
        }
        if pl.spec.by_member && member_var(p, n)? {
            sift_rs_scope_plan_add_col(p, n, -5);
            return Ok(false);
        }
        if !pl.month_expr.is_null() && expr_eq(n, pl.month_expr.cast())? {
            sift_rs_scope_plan_add_col(p, n, -2);
            return Ok(false);
        }
        for (i, dg) in ScopePlanView::new(pl).dim_groups().iter().enumerate() {
            if expr_eq(n, dg.expr.cast())? {
                sift_rs_scope_plan_add_col(p, n, -6 - (i as i32) * 8);
                return Ok(false);
            }
        }
        for i in 0..list_len((pl.key_rel_group_exprs) as usize as u64)? {
            if expr_eq(
                n,
                list_nth((pl.key_rel_group_exprs) as usize as u64, i)? as usize
                    as *mut sift_abi::PgNode,
            )? {
                sift_rs_scope_plan_add_col(p, n, -6 - 1 - i * 8);
                return Ok(false);
            }
        }
        let pc = period_col(p, n)?;
        if pc != 0 {
            sift_rs_scope_plan_add_col(p, n, pc);
            return Ok(false);
        }
        if pl.spec.gset_flags != 0 {
            let n_base = crate::plan::scope::compile::unwrap_phv(n);
            let sn = crate::plan::scope::compile::strip_nulling_ptr(n_base)?;
            let pc2 = period_col(p, sn)?;
            if pc2 != 0 {
                sift_rs_scope_plan_add_col(p, n, pc2);
                return Ok(false);
            }
            if !pl.bin_band_expr.is_null() {
                let sb = crate::plan::scope::compile::strip_nulling_ptr(pl.bin_band_expr.cast())?;
                if expr_eq(sn, sb)? {
                    sift_rs_scope_plan_add_col(p, n, -6 - 6);
                    return Ok(false);
                }
            }
        }
        let (mut slot, mut kind) = (-1i32, 3i32);
        if pl.spec.map_each {
            let s = sift_agg_scope_map_each_out_col(p, n);
            if s >= 0 {
                slot = s;
                kind = 3;
            }
        }
        if slot < 0 && pl.spec.list_cube {
            let s = list_cube_out_col(p, n)?;
            if s >= 0 {
                slot = s;
                kind = 7;
            }
        }
        if slot < 0 && pl.spec.nlookup_groups > 0 {
            let s = sift_agg_scope_lookup_out_col(p, n);
            if s >= 0 {
                slot = s;
                kind = 5;
            }
        }
        if slot >= 0 {
            sift_rs_scope_plan_add_col(p, n, -6 - kind - slot * 8);
            return Ok(false);
        }
        if !pl.bin_band_expr.is_null() && expr_eq(n, pl.bin_band_expr.cast())? {
            sift_rs_scope_plan_add_col(p, n, -6 - 6);
            return Ok(false);
        }
        if t == 1 {
            return Ok(true);
        }
        let kids = cat::walk_expr_children((n) as usize as u64)?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
            if compile_walk(item as usize as *mut sift_abi::PgNode, p)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn plan_fact_rinfo_clause(
    p: *const CScopePlan,
    idx: i32,
) -> Result<(*mut sift_abi::PgNode, bool), SiftError> {
    let pl = unsafe { &*p };
    let br = scope_pg::relation_base(pl.fact.cast())?.1;
    let ri = nodes::restrict_info_fields(list_nth(br, idx)?)?;
    if ri.1 != 0 {
        return Ok((ptr::null_mut(), false));
    }
    let cl = ri.0;
    let in_ix = !pl.index.is_null()
        && list_member(nodes::indexoptinfo_indexoid_fields(pl.index.cast())?.3, cl)?;
    let in_sum = !pl.summary_index.is_null()
        && nodes::implied(
            list_make1(cl)?,
            nodes::indexoptinfo_indexoid_fields(pl.summary_index.cast_mut().cast())?.3,
        )? != 0;
    if in_ix || in_sum {
        return Ok((ptr::null_mut(), true));
    }
    Ok((cl as usize as *mut sift_abi::PgNode, false))
}
pub fn plan_inspect_qual(
    p: &CScopePlan,
    clause: u64,
) -> Result<(bool, bool, i32, bool), SiftError> {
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
    p: *mut CScopePlan,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(bool, *const sift_abi::PgNode), SiftError> {
    let exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(out)?.0)? as usize
        as *mut sift_abi::PgNode;
    let hv = nodes::grouppathextradata_havingqual(extra.cast())? as usize as *mut sift_abi::PgNode;
    let ok = !compile_walk(exprs, p)? && (hv.is_null() || !compile_walk(hv, p)?);
    Ok((ok, exprs))
}
pub fn plan_agg_prep(
    p: &CScopePlan,
    written: *mut sift_abi::PgNode,
    star_buf: *mut u64,
) -> Result<
    (
        *mut sift_abi::PgNode,
        u32,
        bool,
        *const sift_abi::PgNode,
        *const sift_abi::PgNode,
    ),
    SiftError,
> {
    let pl = &*p;
    let wr = nodes::aggref_args_fields(written)?;
    let restype = wr.2 as u32;
    let has_distinct = (wr.3 & 1) != 0;
    let single_arg = if list_len(wr.0)? == 1 {
        nodes::target_entry_fields(list_nth(wr.0, 0)?)?.0
    } else {
        0
    };
    let mut is_rows_counted = false;
    if single_arg != 0 && tag(single_arg)? == 1 {
        let v0 = scope_pg::variable(single_arg, 0)?;
        let fid = scope_pg::relation_base(pl.fact.cast())?.0;
        let fnn = scope_pg::relation_paths(pl.fact.cast())?.2;
        let att = v0[1] as i16;
        if v0[0] == fid
            && v0[2] == 0
            && att > 0
            && (bms_is_member(i32::from(att), fnn)?
                || index_col(p, u2p(single_arg))? == pl.layout.member_col)
        {
            let kr = tail::unfiltered_aggregate_kind(written)?;
            if kr.0 != 0 {
                let kind = kr.1 as u32;
                let dist_row =
                    kind == 6 && tail::distinct_key_of_row(written, pl.fact.cast())? != 0;
                if rows_counted_ok(
                    kind,
                    pl.spec.by_key,
                    pl.spec.key_given,
                    pl.spec.key_array,
                    pl.once,
                    dist_row,
                ) {
                    is_rows_counted = true;
                }
            }
        }
    }
    let _ = star_buf;
    if is_rows_counted {
        return Ok((
            ptr::null_mut(),
            restype,
            has_distinct,
            u2p(wr.1),
            ptr::null(),
        ));
    }
    Ok((written, restype, has_distinct, u2p(wr.1), u2p(single_arg)))
}
pub fn plan_pairs_groups_ok(p: *mut CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        let pid = scope_pg::relation_base(pl.pairs.cast())?.0 as i32;
        for lr in ScopePlanView::new(pl).lookup_rels() {
            if lr.rel == pl.pairs
                || bms_is_member(pid, scope_pg::relation_shape(lr.rel.cast())?.1)?
            {
                return Ok(true);
            }
        }
        let r6 = scope_pg::planner_query(pl.root.cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        for i in 0..list_len((r6.2) as usize as u64)? {
            let g = cat::sort_expression(list_nth((r6.2) as usize as u64, i)?, tlist)?;
            if !key_var(p, g)?
                && bms_is_member(pid, nodes::varnos(pl.root.cast(), g as usize as u64)?)?
            {
                if pl.why.is_null() {
                    let dp = cat::deparse_planning(pl.root.cast(), g, 1)?;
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
    in_rel: *mut sift_abi::PgNode,
    out_rel: *mut sift_abi::PgNode,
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
pub fn plan_refuse_derived(p: *const CScopePlan) -> Result<(), SiftError> {
    let sum = unsafe { (*p).summary };
    let oid = tail::relation_info(sum.cast())?[0];
    let am = tail::relation_shape(sum.cast())?.0;
    let name = tail::open_relation_name(sum.cast())?;
    let _ = tail::report_candidate(oid, am, 1, name, 0)?;
    Ok(())
}
pub fn plan_route_fact_ok(
    root: *mut HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let guc = guc_snapshot()?.0;
    let fid = scope_pg::relation_base(fact)?.0 as u32;
    Ok((guc & 1) != 0
        && (scope_pg::relation_shape(fact)?.0 & 1) != 0
        && plain_table(rte_fetch(root.cast(), fid)?)?)
}
pub fn plan_int_keys_expr(keys: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let t = expr_type_mod_coll((keys.cast_mut()) as usize as u64)?.0;
    let base = if nodes::type_is_array(u64::from(t))? != 0 {
        nodes::type_element(u64::from(t))? as u32
    } else {
        t
    };
    Ok(is_int_type(base))
}
fn topk_limit_param(limit: u64) -> Result<bool, SiftError> {
    if limit == 0 {
        return Ok(false);
    }
    let b = nodes::strip_coercions(limit as usize as *mut sift_abi::PgNode)?;
    Ok(!b.is_null() && tag((b) as usize as u64)? == 9 && nodes::param_paramkind_fields(b)? == 0)
}
pub fn plan_topk_precheck(
    root: *mut HostPlannerInfo,
    in_rel: *mut sift_abi::PgNode,
) -> Result<
    Option<(
        Vec<i32>,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        i32,
        i32,
    )>,
    SiftError,
> {
    let guc = guc_snapshot()?.0;
    let r6 = scope_pg::planner_query(root.cast())?;
    let r7 = scope_pg::upper_targets(root.cast())?;
    let r8 = scope_pg::planner_limits(root.cast())?;
    let target = r7.1;
    let brels = bms_intersect(scope_pg::relation_shape(in_rel)?.1, r6.1)?;
    let q = r6.0;
    let q0 = scope_pg::query_shape(q)?;
    let q1 = scope_pg::query_clauses(q)?;
    let q2 = scope_pg::query_features(q)?;
    let q3 = scope_pg::query_limits(q)?;
    let plain = (q2.0 & (1 | 2 | 16 | 4)) == 0 && q2.1 == 0 && q2.2 == 0 && q2.3 == 0;
    let lc = q3.0 != 0 && tag(q3.0)? == 2 && scope_pg::constant(q3.0, 0)?[0] == 0;
    let oc = q3.1 != 0 && tag(q3.1)? == 2;
    let onull = oc && scope_pg::constant(q3.1, 0)?[0] != 0;
    let lv = if lc {
        scope_pg::constant(q3.0, 0)?[2] as i64
    } else {
        0
    };
    let ov = if oc && !onull {
        scope_pg::constant(q3.1, 0)?[2] as i64
    } else {
        0
    };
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
    Ok(Some((
        collect_rtis(brels)?,
        brels as usize as *mut sift_abi::PgNode,
        target,
        limit,
        offset,
    )))
}
pub fn plan_topk_pair_ok(
    p: *mut CScopePlan,
    brels: *mut sift_abi::PgNode,
    target: *mut sift_abi::PgNode,
    nr: i32,
) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        Ok(!pl.fact.is_null()
            && !pl.pairs.is_null()
            && fact_ok(pl.root, pl.fact.cast())?
            && sift_agg_scope_pairs_ok(p)
            && sift_agg_scope_pairs_joined(p)
            && !pl.outer
            && scope_pg::relation_shape(pl.pairs.cast())?.2 == 0
            && (nr <= 2 || { sift_agg_scope_topk_find_dims(p, brels, target) }))
    }
}
fn topk_order(p: *mut CScopePlan, sgc: u64) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let tl = scope_pg::query_shape(scope_pg::planner_query(pl.root.cast())?.0)?[3];
    let v = cat::sort_expression(sgc, tl)?;
    let col = if tag(v as usize as u64)? == 1 {
        index_col(p, v)?
    } else {
        -1
    };
    let has_ring = if !pl.summary.is_null() {
        bms_is_member(col, (pl.layout.ring_cols) as usize as u64)?
    } else {
        exec::host_operation(
            exec::HostOperation::Scope,
            pl.scope.cast_mut().cast(),
            3,
            [(pl.irel) as usize as u64, col as u64],
        )?[0]
            != 0
    };
    let sgi = nodes::sortgroupclause_sortop_fields(sgc)?;
    if col < 1 || !has_ring || nodes::operator_strategy(sgi.0, u64::from(opfamily(p, col)?))? != 5 {
        return Ok(false);
    }
    pl.spec.ring_col = col;
    pl.spec.nulls_first = sgi.1 != 0;
    let fnn = scope_pg::relation_paths(pl.fact.cast())?.2;
    pl.spec.leaf_not_null = bms_is_member(
        scope_pg::variable(v as usize as u64, 0)?[1] as i16 as i32,
        fnn,
    )?;
    Ok(true)
}
fn topk_tie(p: *mut CScopePlan, sgc: u64) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let tl = scope_pg::query_shape(scope_pg::planner_query(pl.root.cast())?.0)?[3];
    let v = cat::sort_expression(sgc, tl)? as usize as u64;
    if tag(v)? != 1 {
        return Ok(false);
    }
    let col = index_col(p, u2p(v))?;
    let sgi = nodes::sortgroupclause_sortop_fields(sgc)?;
    let strat = if col > 0 {
        nodes::operator_strategy(sgi.0, u64::from(opfamily(p, col)?))? as i32
    } else {
        0
    };
    let fnn = scope_pg::relation_paths(pl.fact.cast())?.2;
    let nn = bms_is_member(scope_pg::variable(v, 0)?[1] as i16 as i32, fnn)?;
    let vty = scope_pg::variable(v, 1)?[0] as u32;
    let Some(tie_desc) = validate_topk_tie(col, nn, strat, vty) else {
        return Ok(false);
    };
    pl.spec.tie_desc = tie_desc;
    pl.spec.tie_col = col;
    Ok(true)
}
fn topk_fetch_key(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let fid = scope_pg::relation_base(pl.fact.cast())?.0 as u32;
    let relid = scope_pg::range_relation(rte_fetch(pl.root.cast(), fid)?)?.0;
    let fnn = scope_pg::relation_paths(pl.fact.cast())?.2;
    let ixs = scope_pg::relation_size(pl.fact.cast())?[2];
    let irel_oid = tail::relation_info(pl.irel.cast())?[0];
    for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
        let ix = item as usize as *mut sift_abi::PgNode;
        let info = nodes::indexoptinfo_indexoid_fields(ix)?;
        let fl = info.2;
        let nkey = ((fl >> 8) & 0xFFFF) as u16;
        if info.1 as u32 != BTREE_AM_OID
            || (fl & 1) == 0
            || (fl & 2) == 0
            || (fl & 4) != 0
            || info.3 != 0
            || nkey != 1
        {
            continue;
        }
        let att = nodes::indexoptinfo_indexkeys_fields(ix, 0)?.0 as i16;
        if att <= 0 || !bms_is_member(i32::from(att), fnn)? {
            continue;
        }
        let ty = tail::attribute_type(relid, att as u64)?[0] as u32;
        if !is_int_type(ty) {
            continue;
        }
        let v = cat::make_var(u64::from(fid), 0, 0, 0, att as u64)?;
        let col = index_col(p, v)?;
        let cls = nodes::type_class(u64::from(ty))?[0];
        if col > 0
            && exec::host_operation(
                exec::HostOperation::Scope,
                pl.ops.cast_mut().cast(),
                10,
                [irel_oid, u64::from(pl.index.is_null()), col as u64, cls],
            )?[0]
                != 0
        {
            pl.spec.fetch_index = info.0 as u32;
            pl.spec.fetch_col = col;
            return Ok(true);
        }
    }
    Ok(false)
}
fn topk_output(p: *mut CScopePlan, target: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        let relid = tail::relation_info(pl.irel.cast())?[0];
        let fid = scope_pg::relation_base(pl.fact.cast())?.0 as u32;
        let fact_oid = scope_pg::range_relation(rte_fetch(pl.root.cast(), fid)?)?.0;
        let exprs = nodes::pathtarget_exprs((target) as usize as u64)?;
        let nexprs = list_len(exprs)?;
        let mut fetch = false;
        let mut dim_needed = vec![false; pl.ndim_rels.max(0) as usize];
        pl.scan_spec = FromZeros::new_zeroed();
        let _ = exec::set_aggspec_relid((&raw mut pl.scan_spec).cast(), relid)?;
        pl.scan_spec.is_table = pl.index.is_null();
        pl.scan_spec.key = pg_alloc_typed::<CSiftAggCol>(nexprs.max(1) as usize, false)?;
        for i in 0..nexprs {
            let e = list_nth(exprs, i)?;
            let is_key = key_var(p, u2p(e))?;
            let is_var = tag(e)? == 1;
            let col = if is_key || !is_var {
                -1
            } else {
                index_col(p, u2p(e))?
            };
            let mut what = if is_key { -1 } else { col };
            let vty = if is_var {
                scope_pg::variable(e, 1)?[0] as u32
            } else {
                0
            };
            let holds = !is_key
                && col >= 1
                && exec::host_operation(
                    exec::HostOperation::Scope,
                    pl.ops.cast_mut().cast(),
                    10,
                    [
                        relid,
                        u64::from(pl.index.is_null()),
                        col as u64,
                        nodes::type_class(u64::from(vty))?[0],
                    ],
                )?[0]
                    != 0;
            if !is_key && !holds {
                let dwhat = topk_dim_expr(&mut *p, e, &mut dim_needed)?;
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
            if pl.scan_spec.nkeys == SIFT_AGG_MAX_KEYS {
                return Ok(false);
            }
            let ety = expr_type_mod_coll(e)?.0;
            *(pl.scan_spec.key.cast_mut()).add(pl.scan_spec.nkeys as usize) =
                plain_agg_col(what, ety, 0);
            pl.scan_spec.nkeys += 1;
            let _ = tail::target_list_add((&raw mut pl.fact_tlist).cast(), copy_obj(e)?)?;
        }
        pl.spec.ntopk_dims = pl.ndim_rels;
        let tds = pg_alloc_typed::<CScopeTopkDim>(pl.ndim_rels.max(0) as usize, true)?;
        pl.spec.topk_dims = tds.cast();
        for (k, dr) in ScopePlanView::new(pl).dim_rels().iter().enumerate() {
            let td = &mut *tds.add(k);
            td.left = dr.left;
            td.pk_index = if dim_needed[k] { dr.pk_index } else { 0 };
            if dim_needed[k] {
                let ftype = tail::attribute_type(fact_oid, dr.fk_att as u64)?[0] as u32;
                let fv = cat::make_var(u64::from(fid), 0, 0, 0, dr.fk_att as u64)?;
                let fcol = index_col(p, fv)?;
                td.fk_att = dr.fk_att;
                td.fk_type = ftype;
                if fcol > 0
                    && exec::host_operation(
                        exec::HostOperation::Scope,
                        pl.ops.cast_mut().cast(),
                        10,
                        [
                            relid,
                            0,
                            fcol as u64,
                            nodes::type_class(u64::from(ftype))?[0],
                        ],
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
        sift_agg_scope_topk_collect_quals(p, dim_needed.as_ptr());
        Ok(!fetch || topk_fetch_key(p)?)
    }
}
pub fn plan_topk_step(
    p: *mut CScopePlan,
    target: *mut sift_abi::PgNode,
    step: u8,
) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        let sort_cl =
            scope_pg::query_clauses(scope_pg::planner_query(pl.root.cast())?.0)?.3 as usize as u64;
        Ok(match step {
            0 => {
                (!pl.spec.key_array
                    || tag((pl.key_expr) as usize as u64)? != 2
                    || crate::plan::host::scope::summary::scope_const_keys(pl.key_expr.cast())?
                        as i32
                        <= SCOPE_TOPK_MAX_KEYS)
                    && (pl.summary.is_null() || pl.layout.topk > 0)
            }
            1 => (compile_fact_quals_rs(p)) && pl.spec.ndim_filters == 0,
            2 => topk_order(p, list_nth(sort_cl, 0)?)?,
            3 => !pl.spec.ranged || pl.spec.ring_col == pl.layout.time_col,
            4 => list_len(sort_cl)? == 1 || topk_tie(p, list_nth(sort_cl, 1)?)?,
            _ => topk_output(p, target)?,
        })
    }
}
pub fn plan_topk_emit(
    p: *mut CScopePlan,
    root: *mut HostPlannerInfo,
    out_rel: *mut sift_abi::PgNode,
    target: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if !topk_in_reach(p)? {
        return Ok(false);
    }
    let lim_tup = f64::from_bits(scope_pg::planner_limits(root.cast())?.1);
    let join = take_child(out_rel, lim_tup)?;
    if join.is_null() {
        return Ok(false);
    }
    let pl = unsafe { &mut *p };
    let join_p2 = nodes::path_startup_cost_fields((join) as usize as u64)?;
    let join_rows = f64::from_bits(join_p2.2);
    let join_cost = f64::from_bits(join_p2.1);
    let est_rows = if pl.spec.limit > 0 && pl.spec.offset >= 0 {
        f64::from(pl.spec.limit + pl.spec.offset)
    } else {
        join_rows
    };
    let sort_pks = scope_pg::upper_targets(root.cast())?.3;
    let cp = cat::custom_path(
        out_rel,
        0.0f64.to_bits(),
        0.0f64.to_bits(),
        est_rows.to_bits(),
        sort_pks,
        ptr::null_mut(),
        list_make1((join) as usize as u64)?,
        ptr::null_mut(),
    )?;
    let (mut st, mut tot) = read_price(pl)?;
    let (ost, otot) = out_price_delta_for(pl, est_rows.min(TOPK_LIMIT))?;
    st += ost;
    tot += otot;
    pl.spec.once = pl.once;
    let priv_list = lappend(
        lappend(
            lappend(
                lappend(
                    list_make1(list_make1(
                        crate::plan::host::scope::summary::scope_spec_pack(
                            (&raw const pl.spec).cast_mut().cast(),
                        )? as usize as u64,
                    )?)?,
                    (pl.fact_tlist) as usize as u64,
                )?,
                0,
            )?,
            scope_exprs(pl)?,
        )?,
        crate::plan::host::scope::summary::spec_pack((&raw const pl.scan_spec).cast_mut().cast())?
            as usize as u64,
    )?;
    let _ = cat::set_path_startup_cost_fields(cp, st.to_bits(), tot.to_bits(), 0)?;
    let _ = cat::cat_ap_set_path_pathkeys_fields(
        cp,
        sort_pks as usize as u64,
        list_make1((join) as usize as u64)?,
        priv_list,
        target.cast(),
    )?;
    let _ = crate::plan::host::scope::summary::force_price(cp)?;
    let cp_tot = f64::from_bits(nodes::path_startup_cost_fields((cp) as usize as u64)?.1);
    if pl.spec.summary_oid != 0 {
        let scope_am = tail::catalog_state()?.0;
        let _ = tail::report_candidate(
            u64::from(pl.spec.summary_oid),
            scope_am,
            0,
            cp_tot.to_bits(),
            join_cost.to_bits(),
        )?;
    }
    if cp_tot >= join_cost {
        let _ = cat::add_path(out_rel, join)?;
        return Ok(false);
    }
    let _ = cat::add_path(out_rel, cp)?;
    if !list_member_ptr(
        scope_pg::relation_paths(out_rel)?.1 as usize as *mut sift_abi::PgList,
        cp,
    )? {
        let _ = cat::add_path(out_rel, join)?;
    }
    Ok(true)
}
pub use crate::plan::scope::plan_path::emit::*;
pub use crate::plan::scope::plan_path::path::*;
