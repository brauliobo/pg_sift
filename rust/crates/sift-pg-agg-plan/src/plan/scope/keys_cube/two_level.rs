use super::{lc_prepare_schema, lc_var_col_idx, mm_test, with_lc_host};
use crate::guard::opt_slice_mut;
use crate::plan::abi::scope::{
    CScopeListCubeFilter, CScopePlan, CSiftScopeOpsPrefix, SCOPE_LAYOUT_LC_STR,
    SCOPE_MAX_LC_FILTERS_C, pg_regrow_array, plain_agg_col,
};
use crate::plan::consts::OID_INT8;
use crate::plan::scope::compile::{KIND_LC_STR, compile_fact_quals_rs, scope_col_slot};
use crate::plan::scope::keys_cube::keys::key_filter;
use crate::plan::scope::lookup_map::map_each::{fn_rel_isolated, fn_rel_path};
use crate::plan::scope::match_driver::{
    sift_agg_scope_folded_semi, sift_agg_scope_matches, sift_agg_scope_pairs_joined,
    sift_agg_scope_pairs_ok,
};
use crate::plan::scope::periods::cover::{outer_join, semi_ok, table_col_is_unique};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, bms_next, list_len, list_make1,
    list_nth, pg_alloc_typed, rel_at, rte_fetch, strip_relabel, tag,
};
use crate::plan::scope::plan_driver::{
    reset_plan_spec, sift_rs_scope_plan_add_col, sift_rs_scope_plan_order_target_plan,
};
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col, plan_pairs_groups_ok};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::FLOAT8OID;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_vec::scope_plan::cube_dim_engine::lc_assign_group_slot;

const ST_VAR: u64 = 1;
const ST_OPEXPR: u64 = 3;
const ST_NULLTEST: u64 = 6;
const ST_BOOLEXPR: u64 = 8;
const ST_AGGREF: u64 = 21;
const RTE_KIND_SUBQUERY: u64 = 2;

const SLC_FLT_VAL_NOT_NULL: u8 = 4;
const LC_ATT_PF_VAL_BASE: i32 = 200;
const LC_ATT_PF_FACT_COUNT: i32 = 210;
const LC_ATT_PF_DISTINCT_MEMBER: i32 = 211;
const LC_ATT_PF_BIN_BASE: i32 = 220;
const LC_ATT_ELEM_VAL_NN_BASE: i32 = 300;

#[inline]
fn ptr_addr<T>(p: *const T) -> u64 {
    p.addr() as u64
}

#[inline]
fn addr_ptr<T>(a: u64) -> *mut T {
    core::ptr::with_exposed_provenance_mut(a as usize)
}

#[derive(Copy, Clone, Debug)]
enum InnerCol {
    Other,
    FactId,
    MemberId,
    LcStr(u8),
    FactAvg(u8),
    ElemCount { fclause: i32 },
}

fn query_plain_agg_shape(root: *mut sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    let r = scope_pg::planner_query(root.cast())?;
    if r.0.is_null() {
        return Ok(false);
    }
    let feat = scope_pg::query_features(r.0)?;
    let clauses = scope_pg::query_clauses(r.0)?;
    let lim = scope_pg::query_limits(r.0)?;
    // Disallow window funcs (bit 1), SRFs (bit 2), RLS (bit 3), distinctOn (bit 4),
    // modifying CTE (bit 6), groupingSets, distinctClause, setOperations, havingQual,
    // limit/offset, rowMarks.
    if (feat.0 & ((1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6))) != 0
        || feat.2 != 0
        || feat.3 != 0
        || !clauses.0.is_null()
        || !clauses.2.is_null()
        || lim.0 != 0
        || lim.1 != 0
        || lim.3 != 0
    {
        return Ok(false);
    }
    Ok(true)
}

fn resolve_sub_var(
    expr: u64,
    sub_rti: u64,
    cols: &[InnerCol],
) -> Result<Option<InnerCol>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != 1 {
        return Ok(None);
    }
    let v0 = scope_pg::variable(bare, 0)?;
    let att = v0[1] as i16 as i32;
    if v0[0] != sub_rti || v0[2] != 0 || att < 1 || (att as usize) > cols.len() {
        return Ok(None);
    }
    Ok(Some(cols[(att - 1) as usize]))
}

fn compile_lc_pred_on(
    p: *mut CScopePlan,
    pred: u64,
    is_where: bool,
) -> Result<Option<i32>, SiftError> {
    // Check `en.val IS NOT NULL` for WHERE predicates first.
    if is_where {
        let (t, n) = strip_relabel(pred)?;
        if t == ST_NULLTEST {
            let nt = nodes::nulltest_arg_fields(n)?;
            // nt.1 == 1 => IS_NOT_NULL, nt.2 == 0 => !argisrow
            if nt.1 == 1
                && nt.2 == 0
                && let Some(vidx) = lc_var_col_idx(p, addr_ptr(nt.0), true)?
            {
                let pl = unsafe { &mut *p };
                if usize::from(pl.spec.lc_nfilters) >= SCOPE_MAX_LC_FILTERS_C {
                    return Ok(None);
                }
                let fidx = pl.spec.lc_nfilters as usize;
                pl.spec.lc_filters[fidx] = CScopeListCubeFilter {
                    str_idx: vidx as u8,
                    op: SLC_FLT_VAL_NOT_NULL,
                    is_where: 1,
                    val_idx: -1,
                };
                pl.spec.lc_nfilters += 1;
                return Ok(Some(fidx as i32));
            }
        }
    }
    with_lc_host(|h| {
        sift_vec::scope_plan::cube_dim_engine::run_compile_lc_pred_pub(
            h,
            ptr_addr(p),
            pred,
            is_where,
        )
    })
}

unsafe fn compile_inner_spec(
    p: *mut CScopePlan,
    subroot: *mut sift_abi::HostPlannerInfo,
    id_attno_out: &mut i16,
    inner_mask_out: &mut u8,
    val_nn_mask_out: &mut u8,
    cols_out: &mut Vec<InnerCol>,
) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        let Some(matched) = lc_prepare_schema(p)? else {
            return Ok(false);
        };
        // Check lc_rel baserestrictinfo.
        let lc_br = scope_pg::relation_base(pl.lc_rel.cast())?.1;
        let mut val_nn_mask = 0u8;
        for item in crate::plan::scope::pg_leaf::list_ptrs(lc_br) {
            let ri = nodes::restrict_info_fields(item)?;
            if ri.1 != 0 {
                return Ok(false);
            }
            let Some(fidx) = compile_lc_pred_on(p, ri.0, true)? else {
                return Ok(false);
            };
            let flt = pl.spec.lc_filters[fidx as usize];
            if flt.op == SLC_FLT_VAL_NOT_NULL {
                val_nn_mask |= 1u8 << flt.str_idx;
            }
        }
        pl.spec.list_cube = true;
        pl.spec.lc_group_idx = matched as u8;

        // Inspect inner GROUP BY: require unique fact ID + optional member_id + lc string cols.
        let r6 = scope_pg::planner_query(subroot.cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        let ng = list_len(ptr_addr(r6.2))?;
        if ng == 0 {
            return Ok(false);
        }
        let fid = scope_pg::relation_base(pl.fact.cast())?.0;
        let fact_relid = scope_pg::range_relation(rte_fetch(subroot.cast(), fid as u32)?)?.0 as u32;
        let fnn = scope_pg::relation_paths(pl.fact.cast())?.2;
        let mut id_attno = 0i16;
        let mut id_notnull = false;
        let mut inner_mask = 0u8;
        for i in 0..ng {
            let expr = cat::sort_expression(list_nth(ptr_addr(r6.2), i)?, tlist)?;
            if let Some(sidx) = lc_var_col_idx(p, expr, false)? {
                inner_mask |= 1u8 << (sidx as u8);
                continue;
            }
            let (t, bare) = strip_relabel(ptr_addr(expr))?;
            if t != 1 {
                return Ok(false);
            }
            let v0 = scope_pg::variable(bare, 0)?;
            let att = v0[1] as i16;
            if v0[0] != fid || v0[2] != 0 || att <= 0 {
                return Ok(false);
            }
            if index_col(p, addr_ptr(bare))? == pl.layout.member_col
                || att == fact_attno(p, pl.layout.member_col)?
            {
                continue;
            }
            if table_col_is_unique(fact_relid, att)? {
                id_attno = att;
                id_notnull = bms_is_member(i32::from(att), fnn)?;
                continue;
            }
            return Ok(false);
        }
        if id_attno <= 0 || !matches!(inner_mask, 0b000 | 0b001 | 0b011 | 0b111) {
            return Ok(false);
        }

        // Classify inner targetList entries.
        let nt = list_len(tlist)?;
        cols_out.clear();
        cols_out.resize(nt as usize, InnerCol::Other);
        for i in 0..nt {
            let te = list_nth(tlist, i)?;
            let tf = nodes::target_entry_fields(te)?;
            if tf.1 != 0 {
                continue; // resjunk
            }
            let resno = (i as usize) + 1;
            let e = tf.0;
            if let Some(sidx) = lc_var_col_idx(p, addr_ptr(e), false)? {
                cols_out[resno - 1] = InnerCol::LcStr(sidx as u8);
                continue;
            }
            let (t, bare) = strip_relabel(e)?;
            if t == 1 {
                let v0 = scope_pg::variable(bare, 0)?;
                let att = v0[1] as i16;
                if v0[0] == fid && v0[2] == 0 {
                    if att == id_attno {
                        cols_out[resno - 1] = InnerCol::FactId;
                    } else if index_col(p, addr_ptr(bare))? == pl.layout.member_col
                        || att == fact_attno(p, pl.layout.member_col)?
                    {
                        cols_out[resno - 1] = InnerCol::MemberId;
                    }
                }
                continue;
            }
            if t == ST_AGGREF {
                // Aggref
                let af = nodes::aggref_args_fields(addr_ptr(bare))?;
                // Reject distinct / ordered inner aggs.
                if (af.3 & 3) != 0 {
                    continue;
                }
                let mut fclause = 0i32;
                if af.1 != 0 {
                    let Some(fidx) = compile_lc_pred_on(p, af.1, false)? else {
                        continue;
                    };
                    fclause = 1 + fidx;
                }
                if (af.3 & 4) != 0 {
                    // count(*)
                    cols_out[resno - 1] = InnerCol::ElemCount { fclause };
                    continue;
                }
                if list_len(af.0)? != 1 {
                    continue;
                }
                let ak = cat::tail::unfiltered_aggregate_kind(addr_ptr(bare))?;
                if ak.0 == 0 {
                    continue;
                }
                let kind = ak.1 as u32;
                let arg = nodes::target_entry_fields(list_nth(af.0, 0)?)?.0;
                if kind == SAGG_AVG && fclause == 0 {
                    if let Some(vidx) = lc_var_col_idx(p, addr_ptr(arg), true)? {
                        cols_out[resno - 1] = InnerCol::FactAvg(vidx as u8);
                    }
                } else if kind == SAGG_COUNT {
                    let (at, abare) = strip_relabel(arg)?;
                    if at == 1 {
                        let v0 = scope_pg::variable(abare, 0)?;
                        let att = v0[1] as i16;
                        if v0[0] == fid && v0[2] == 0 && att == id_attno && id_notnull {
                            cols_out[resno - 1] = InnerCol::ElemCount { fclause };
                            continue;
                        }
                    }
                    if let Some(vidx) = lc_var_col_idx(p, addr_ptr(arg), true)?
                        && (val_nn_mask & (1u8 << (vidx as u8))) != 0
                    {
                        cols_out[resno - 1] = InnerCol::ElemCount { fclause };
                    }
                }
            }
        }
        *id_attno_out = id_attno;
        *inner_mask_out = inner_mask;
        *val_nn_mask_out = val_nn_mask;
        Ok(true)
    }
}

fn pf_bin_cuts(p: *const CScopePlan, vidx: u8) -> Option<[f64; 2]> {
    let pl = unsafe { &*p };
    let gi = usize::from(pl.spec.lc_group_idx);
    if gi >= usize::from(pl.layout.nlist_cubes) || usize::from(vidx) >= 2 {
        return None;
    }
    let vleaf = i32::from(pl.layout.list_cubes[gi].val_leaf[usize::from(vidx)]);
    for m in 0..(pl.layout.nmeas.max(0) as usize).min(pl.layout.meas_path.len()) {
        if pl.layout.meas_path[m] == vleaf && mm_test(&pl.layout.bin_meas.w, m as u32) {
            let cuts = pl.layout.bin_cut[m];
            if cuts[0].is_finite() && cuts[1].is_finite() && cuts[0] < cuts[1] {
                return Some(cuts);
            }
        }
    }
    None
}

fn match_pf_bin_atom(
    p: *const CScopePlan,
    node: u64,
    sub_rti: u64,
    cols: &[InnerCol],
) -> Result<Option<(u8, u8)>, SiftError> {
    let (t, bare) = strip_relabel(node)?;
    if t != ST_OPEXPR {
        return Ok(None);
    }
    let op = nodes::op_expr_fields(bare)?;
    if list_len(op.0)? != 2 {
        return Ok(None);
    }
    let lhs = list_nth(op.0, 0)?;
    let rhs = list_nth(op.0, 1)?;
    let mut cval = 0.0f64;
    let (vidx, swapped) = if let Some(InnerCol::FactAvg(v)) = resolve_sub_var(lhs, sub_rti, cols)?
        && crate::plan::scope::lookup_map::map_each::const_double(addr_ptr(rhs), &mut cval)?
    {
        (v, false)
    } else if let Some(InnerCol::FactAvg(v)) = resolve_sub_var(rhs, sub_rti, cols)?
        && crate::plan::scope::lookup_map::map_each::const_double(addr_ptr(lhs), &mut cval)?
    {
        (v, true)
    } else {
        return Ok(None);
    };
    let Some(cuts) = pf_bin_cuts(p, vidx) else {
        return Ok(None);
    };
    let strat = nodes::operator_strategy(op.1, 701)? as i32;
    let strat = if swapped {
        match strat {
            1 => 5,
            2 => 4,
            4 => 2,
            5 => 1,
            s => s,
        }
    } else {
        strat
    };
    let ci = if cval == cuts[0] {
        0
    } else if cval == cuts[1] {
        1
    } else {
        return Ok(None);
    };
    let mask = match (strat, ci) {
        (1, 0) => 0x01, // < c0
        (1, 1) => 0x07, // < c1
        (2, 0) => 0x03, // <= c0
        (2, 1) => 0x0F, // <= c1
        (3, 0) => 0x02, // = c0
        (3, 1) => 0x08, // = c1
        (4, 0) => 0x1E, // >= c0
        (4, 1) => 0x18, // >= c1
        (5, 0) => 0x1C, // > c0
        (5, 1) => 0x10, // > c1
        _ => return Ok(None),
    };
    Ok(Some((vidx, mask)))
}

fn match_pf_bin_pred(
    p: *const CScopePlan,
    pred: u64,
    sub_rti: u64,
    cols: &[InnerCol],
) -> Result<Option<(u8, u8)>, SiftError> {
    let (t, bare) = strip_relabel(pred)?;
    if t == ST_BOOLEXPR {
        let be = nodes::boolexpr_args_fields(bare)?;
        // AND_EXPR == 0
        if be.1 != 0 {
            return Ok(None);
        }
        let n = list_len(be.0)?;
        if n == 0 {
            return Ok(None);
        }
        let mut cur_v: Option<u8> = None;
        let mut mask = 0x1Fu8;
        for i in 0..n {
            let Some((v, m)) = match_pf_bin_pred(p, list_nth(be.0, i)?, sub_rti, cols)? else {
                return Ok(None);
            };
            if let Some(prev) = cur_v {
                if prev != v {
                    return Ok(None);
                }
            } else {
                cur_v = Some(v);
            }
            mask &= m;
        }
        return Ok(cur_v.filter(|_| mask != 0).map(|v| (v, mask)));
    }
    match_pf_bin_atom(p, bare, sub_rti, cols)
}

unsafe fn compile_outer_agg(
    p: *mut CScopePlan,
    agg: *mut sift_abi::PgNode,
    sub_rti: u64,
    cols: &[InnerCol],
    val_nn_mask: u8,
) -> Result<bool, SiftError> {
    unsafe {
        let af = nodes::aggref_args_fields(agg)?;
        let restype = af.2 as u32;
        let has_distinct = (af.3 & 1) != 0;
        let has_order = (af.3 & 2) != 0;
        let is_star = (af.3 & 4) != 0;
        if has_order {
            return Ok(false);
        }
        let mut call: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        call.restype = restype;
        if af.1 != 0 {
            if has_distinct {
                return Ok(false);
            }
            let Some((vidx, bmask)) = match_pf_bin_pred(p, af.1, sub_rti, cols)? else {
                return Ok(false);
            };
            if !is_star {
                if list_len(af.0)? != 1 {
                    return Ok(false);
                }
                let ak = cat::tail::unfiltered_aggregate_kind(agg)?;
                if ak.0 == 0 || ak.1 as u32 != SAGG_COUNT {
                    return Ok(false);
                }
                let arg = nodes::target_entry_fields(list_nth(af.0, 0)?)?.0;
                if !matches!(
                    resolve_sub_var(arg, sub_rti, cols)?,
                    Some(InnerCol::FactAvg(v)) if v == vidx
                ) && !matches!(resolve_sub_var(arg, sub_rti, cols)?, Some(InnerCol::FactId))
                {
                    return Ok(false);
                }
            }
            call.kind = SAGG_COUNT;
            call.arg = plain_agg_col(
                LC_ATT_PF_BIN_BASE + i32::from(vidx) * 32 + i32::from(bmask),
                OID_INT8,
                0,
            );
            call.fclause = 0;
        } else if is_star {
            call.kind = SAGG_COUNT;
            call.arg = plain_agg_col(LC_ATT_PF_FACT_COUNT, OID_INT8, 0);
            call.fclause = 0;
        } else {
            if list_len(af.0)? != 1 {
                return Ok(false);
            }
            let ak = cat::tail::unfiltered_aggregate_kind(agg)?;
            if ak.0 == 0 {
                return Ok(false);
            }
            let kind = ak.1 as u32;
            let arg = nodes::target_entry_fields(list_nth(af.0, 0)?)?.0;
            let Some(ic) = resolve_sub_var(arg, sub_rti, cols)? else {
                return Ok(false);
            };
            match (kind, has_distinct, ic) {
                (
                    SAGG_AVG | SAGG_SUM | SAGG_MIN | SAGG_MAX | SAGG_COUNT,
                    false,
                    InnerCol::FactAvg(vidx),
                ) => {
                    call.kind = kind;
                    call.arg = plain_agg_col(LC_ATT_PF_VAL_BASE + i32::from(vidx), FLOAT8OID, 0);
                    call.fclause = 0;
                }
                (SAGG_SUM, false, InnerCol::ElemCount { fclause }) => {
                    call.kind = SAGG_SUM;
                    let att = if val_nn_mask != 0 {
                        LC_ATT_ELEM_VAL_NN_BASE + (val_nn_mask.trailing_zeros() as i32)
                    } else {
                        -1
                    };
                    call.arg = plain_agg_col(att, OID_INT8, 0);
                    call.fclause = fclause;
                }
                (SAGG_COUNT_DISTINCT, true, InnerCol::FactId)
                | (SAGG_COUNT, false, InnerCol::FactId) => {
                    call.kind = SAGG_COUNT;
                    call.arg = plain_agg_col(LC_ATT_PF_FACT_COUNT, OID_INT8, 0);
                    call.fclause = 0;
                }
                (SAGG_COUNT_DISTINCT, true, InnerCol::MemberId) => {
                    call.kind = SAGG_COUNT;
                    call.arg = plain_agg_col(LC_ATT_PF_DISTINCT_MEMBER, OID_INT8, 0);
                    call.fclause = 0;
                }
                _ => return Ok(false),
            }
        }
        let pl = &mut *p;
        pg_regrow_array(&mut pl.spec.agg, pl.spec.naggs, &mut pl.cap_aggs, 16);
        let idx = pl.spec.naggs;
        opt_slice_mut(pl.spec.agg, (idx + 1).max(0) as usize)[idx as usize] = call;
        pl.spec.naggs += 1;
        sift_rs_scope_plan_add_col(p, agg, idx);
        Ok(true)
    }
}

unsafe fn walk_outer_expr(
    p: *mut CScopePlan,
    node: u64,
    sub_rti: u64,
    cols: &[InnerCol],
    val_nn_mask: u8,
) -> Result<bool, SiftError> {
    unsafe {
        if node == 0 {
            return Ok(true);
        }
        let t = tag(node)?;
        if t == ST_AGGREF {
            return compile_outer_agg(p, addr_ptr(node), sub_rti, cols, val_nn_mask);
        }
        if t == ST_VAR {
            let Some(InnerCol::LcStr(sidx)) = resolve_sub_var(node, sub_rti, cols)? else {
                return Ok(false);
            };
            let pl = &*p;
            let found = pl.spec.lc_group_str[..usize::from(pl.spec.lc_ngroup_strs)].contains(&sidx);
            return Ok(found);
        }
        let kids = cat::walk_expr_children(node)?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
            if !walk_outer_expr(p, item, sub_rti, cols, val_nn_mask)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn two_level_summary_covered(cand: &CScopePlan) -> Result<bool, SiftError> {
    if cand.spec.summary_oid == 0 || cand.ops.is_null() {
        return Ok(true);
    }
    let pa = crate::plan::host::client::field_pointer(
        cand.ops.cast::<c_void>(),
        crate::plan::host::fields::FD_SIFTSTOREOPS_PREAGG,
    )
    .cast::<sift_pg_base::abi::pg_types::SiftPreaggOps>();
    if pa.is_null() {
        return Ok(true);
    }
    unsafe {
        let mut route: sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute =
            sift_pg_base::zero::FromZeros::new_zeroed();
        let mut dummy_key: u8 = 0;
        route.keys = (&raw mut dummy_key).cast();
        route.summary_oid = cand.spec.summary_oid;
        let mut spec: sift_pg_agg_exec::abi::spec::CSiftAggSpec =
            sift_pg_base::zero::FromZeros::new_zeroed();
        spec.relid = cand.spec.relid;
        spec.is_table = cand.spec.is_table;
        spec.nparts = -1;
        spec.route = (&raw mut route).cast();
        let f = (*pa).stored_share;
        let share = sift_pg_base::pg::pg_try_call(|| f((&raw const spec).cast()))?;
        Ok(share >= 0.95)
    }
}

unsafe fn try_two_level_pair(
    tc: &TryAuxCtx,
    subroot: *mut sift_abi::HostPlannerInfo,
    sub_rti: u64,
    lc_rel: *mut sift_abi::HostRelOptInfo,
    f_rti: i32,
    p_rti: i32,
    inner_folded: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let fact = rel_at(subroot.cast(), f_rti)?;
        let pairs = rel_at(subroot.cast(), p_rti)?;
        if fact.is_null() || pairs.is_null() {
            return Ok(false);
        }
        let lc_lat = scope_pg::relation_base(lc_rel.cast())?.2;
        if !bms_is_member(scope_pg::relation_base(fact)?.0 as i32, lc_lat)?
            || !fact_ok(subroot, fact.cast())?
            || scope_pg::relation_shape(pairs)?.2 != 0
        {
            return Ok(false);
        }
        let mut p: CScopePlan = sift_pg_base::zero::FromZeros::new_zeroed();
        p.scope = tc.scope.cast();
        p.root = subroot;
        p.fact = fact.cast();
        p.pairs = pairs.cast();
        p.lc_rel = lc_rel;
        p.outer = outer_join(subroot)?;
        p.folded = inner_folded;
        if p.outer || !sift_agg_scope_pairs_ok(&mut p) || !sift_agg_scope_pairs_joined(&mut p) {
            return Ok(false);
        }

        // Iterate candidate scope indexes on `fact`.
        let ixs = scope_pg::relation_size(fact)?[2];
        for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
            let ixinfo = item as usize as *mut sift_abi::PgNode;
            let mut cand: CScopePlan = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_pg_base::guard::copy_opt(&p, &mut cand, 1);
            if crate::plan::host::scope::summary::scope_candidate(
                (&raw mut cand).cast(),
                fact,
                ixinfo,
            )? == 0
            {
                continue;
            }
            let _ = crate::plan::pb::scope::scope_open_rs((&raw mut cand).cast());
            let nscopes = crate::plan::host::scope::summary::scope_count((&raw mut cand).cast())
                .unwrap_or(0) as i32;
            let mut matched_ok = false;
            for ord in 0..nscopes {
                reset_plan_spec(&mut cand, ord);
                if !sift_agg_scope_matches(&mut cand, ord) {
                    continue;
                }
                let s = cand.scope.cast::<CSiftScopeOpsPrefix>();
                if s.is_null() || (*s).exec.is_null() || cand.summary.is_null() {
                    continue;
                }
                if !plan_pairs_groups_ok(&mut cand).unwrap_or(false) {
                    continue;
                }
                let (mut id_attno, mut inner_mask, mut val_nn_mask) = (0i16, 0u8, 0u8);
                let mut cols = Vec::new();
                if !compile_inner_spec(
                    &mut cand,
                    subroot,
                    &mut id_attno,
                    &mut inner_mask,
                    &mut val_nn_mask,
                    &mut cols,
                )? {
                    continue;
                }
                if !key_filter(&mut cand)?
                    || !compile_fact_quals_rs(&mut cand)
                    || !semi_ok(&mut cand)?
                {
                    continue;
                }
                if cand.spec.has_dim_usage
                    || cand.spec.ndim_filters > 0
                    || cand.spec.ngroup_dims > 0
                    || cand.spec.ndim_joins > 0
                    || cand.spec.by_member
                    || cand.spec.by_key
                    || cand.spec.by_month
                    || cand.spec.nlookups > 0
                    || cand.spec.nbin_bands > 0
                    || cand.spec.nperiods > 0
                    || cand.spec.nkey_rel_groups > 0
                    || cand.spec.month_shifted
                    || cand.spec.map_each
                {
                    continue;
                }

                // Compile outer GROUP BY and targetList against `tc.root`.
                let outer_r6 = scope_pg::planner_query(tc.root.cast())?;
                let outer_tl = scope_pg::query_shape(outer_r6.0)?[3];
                let ong = list_len(ptr_addr(outer_r6.2))?;
                let mut outer_mask = 0u8;
                let mut grp_ok = true;
                for gi in 0..ong {
                    let gexpr =
                        cat::sort_expression(list_nth(ptr_addr(outer_r6.2), gi)?, outer_tl)?;
                    let Some(InnerCol::LcStr(sidx)) =
                        resolve_sub_var(ptr_addr(gexpr), sub_rti, &cols)?
                    else {
                        grp_ok = false;
                        break;
                    };
                    let Some(slot) = lc_assign_group_slot(
                        &mut cand.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR],
                        &mut cand.spec.lc_ngroup_strs,
                        sidx,
                    ) else {
                        grp_ok = false;
                        break;
                    };
                    sift_rs_scope_plan_add_col(&mut cand, gexpr, scope_col_slot(KIND_LC_STR, slot));
                    outer_mask |= 1u8 << sidx;
                }
                let mut where_mask = 0u8;
                for f in 0..usize::from(cand.spec.lc_nfilters) {
                    let flt = cand.spec.lc_filters[f];
                    if flt.is_where != 0 && flt.op != SLC_FLT_VAL_NOT_NULL && flt.str_idx < 3 {
                        where_mask |= 1u8 << flt.str_idx;
                    }
                }
                if !grp_ok || (outer_mask | where_mask) != inner_mask {
                    continue;
                }
                let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(tc.out)?.0)?;
                let mut out_ok = true;
                for ei in 0..list_len(out_exprs)? {
                    if !walk_outer_expr(
                        &mut cand,
                        list_nth(out_exprs, ei)?,
                        sub_rti,
                        &cols,
                        val_nn_mask,
                    )? {
                        out_ok = false;
                        break;
                    }
                }
                if !out_ok || cand.spec.naggs == 0 {
                    continue;
                }
                if !two_level_summary_covered(&cand)? {
                    continue;
                }
                cand.root = tc.root;
                sift_rs_scope_plan_order_target_plan(&mut cand, addr_ptr(out_exprs));
                let copy = pg_alloc_typed::<CScopePlan>(1, false)?;
                sift_pg_base::guard::copy_opt(&cand, copy, 1);
                add_path_parts(
                    list_make1(ptr_addr(copy.cast::<c_void>()))?,
                    tc.input_rel,
                    tc.out,
                    tc.extra,
                )?;
                matched_ok = true;
                break;
            }
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
            if matched_ok {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(super) fn try_two_level_list_cube(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    let rels = ptr_addr(unsafe { (*tc.semi).rels });
    if bms_count(rels)? != 1 {
        return Ok(false);
    }
    if !query_plain_agg_shape(tc.root)? {
        return Ok(false);
    }
    let sub_rti = bms_next(rels, -1)?;
    let sub_rel = rel_at(tc.root.cast(), sub_rti)?;
    if sub_rel.is_null() {
        return Ok(false);
    }
    let sub_rte = rte_fetch(tc.root.cast(), sub_rti as u32)?;
    if (scope_pg::range_entry(sub_rte)?.0 & 0xF) != RTE_KIND_SUBQUERY {
        return Ok(false);
    }
    if list_len(scope_pg::relation_base(sub_rel)?.1)? != 0 {
        return Ok(false);
    }
    let subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(sub_rel)?[3]);
    if subroot.is_null() || !query_plain_agg_shape(subroot)? {
        return Ok(false);
    }
    let sub_parse = scope_pg::planner_query(subroot.cast())?.0;
    if nodes::volatile(sub_parse)? != 0 {
        return Ok(false);
    }
    let inner_base = ptr_addr(scope_pg::planner_query(subroot.cast())?.1);
    let inner_folded = sift_agg_scope_folded_semi(subroot, addr_ptr(inner_base));
    let inner_rels = bms_del(bms_copy(inner_base)?, inner_folded as i32)?;
    if bms_count(inner_rels)? != 3 {
        return Ok(false);
    }
    let jlen = scope_pg::join_summary(subroot.cast())?[0] as i32;
    if jlen > 1 + i32::from(inner_folded != 0) {
        return Ok(false);
    }
    let mut lc_rel: *mut sift_abi::PgNode = ptr::null_mut();
    let mut r = -1i32;
    loop {
        r = bms_next(inner_rels, r)?;
        if r < 0 {
            break;
        }
        let rel = rel_at(subroot.cast(), r)?;
        if fn_rel_path(
            subroot,
            rel.cast(),
            ptr::null(),
            false,
            true,
            None,
            None,
            None,
            None,
        )? {
            if !lc_rel.is_null() {
                return Ok(false);
            }
            lc_rel = rel;
        }
    }
    if lc_rel.is_null() || !fn_rel_isolated(subroot, lc_rel.cast(), inner_rels)? {
        return Ok(false);
    }
    let lc_relid = scope_pg::relation_base(lc_rel)?.0 as i32;
    let no_lc = bms_del(bms_copy(inner_rels)?, lc_relid)?;
    let a = bms_next(no_lc, -1)?;
    let b = bms_next(no_lc, a)?;
    for swap in 0..2 {
        let (f_rti, p_rti) = if swap != 0 { (b, a) } else { (a, b) };
        if unsafe {
            try_two_level_pair(
                tc,
                subroot,
                sub_rti as u64,
                lc_rel.cast(),
                f_rti,
                p_rti,
                inner_folded,
            )?
        } {
            return Ok(true);
        }
    }
    Ok(false)
}
