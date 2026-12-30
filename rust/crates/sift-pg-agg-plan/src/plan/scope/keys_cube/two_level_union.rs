use super::two_level::{
    InnerCol, KIND_PERIOD, RTE_KIND_SUBQUERY, SLC_FLT_ROLLUP_ARM, ST_OPEXPR, ST_RTREF, ST_SETOP, ST_VAR, addr_ptr,
    emit_two_level_cand, lc_where_str_mask, ptr_addr, query_plain_agg_shape, query_plain_select_shape, resolve_sub_var,
    strip_oj_relids, two_level_summary_covered,
};
use super::two_level_arm::compile_direct_arm;
use super::two_level_outer::walk_outer_expr_ex;
use super::two_level_periods::{eval_to_const, extract_const_rows, period_shifts_eq, walk_union_all_rtrefs};
use crate::plan::abi::scope::{CScopeListCubeFilter, CScopePlan, SCOPE_LAYOUT_LC_STR, SCOPE_MAX_LC_FILTERS_C};
use crate::plan::scope::compile::{KIND_LC_STR, KIND_LOOKUP, scope_col_slot};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_count, bms_is_member, expr_eq, lappend, list_len, list_nth, rel_at, rte_fetch, strip_relabel, tag,
};
use crate::plan::scope::plan_driver::sift_rs_scope_plan_add_col;
use core::ptr;
use sift_f2_agg::scope::exec::SLC_FLT_IS_NOT_NULL;
use sift_host::SiftError;
use sift_pg_base::abi::consts::JOIN_LEFT;
use sift_scope_plan::spec::SCOPE_COL_MONTH;
use sift_vec::scope_plan::cube_dim_engine::lc_assign_group_slot;

pub(super) fn add_scope_col(cand: *mut CScopePlan, expr: *mut sift_abi::PgNode, slot: i32) -> Result<(), SiftError> {
    unsafe { sift_rs_scope_plan_add_col(cand, expr, slot) }
}

fn bms_iter_u64(bms: u64) -> impl Iterator<Item = i32> {
    unsafe { sift_pg_base::pg::ast::bms_iter(bms as *const _) }
}

pub(super) fn add_lc_group_str(
    cand: &mut CScopePlan,
    gexpr: *mut sift_abi::PgNode,
    sidx: u8,
    outer_mask: &mut u8,
) -> Result<bool, SiftError> {
    let Some(slot) =
        lc_assign_group_slot(&mut cand.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR], &mut cand.spec.lc_ngroup_strs, sidx)
    else {
        return Ok(false);
    };
    add_scope_col(cand, gexpr, scope_col_slot(KIND_LC_STR, slot))?;
    *outer_mask |= 1u8 << sidx;
    Ok(true)
}

fn map_col_expr(e: u64, child_rti: i32) -> Result<Option<(i16, Option<u64>)>, SiftError> {
    let (t, bare) = strip_relabel(e)?;
    if t == ST_VAR {
        let v = scope_pg::variable(bare, 0)?;
        if v[0] as i32 != child_rti || v[2] != 0 || (v[1] as i16) <= 0 {
            return Ok(None);
        }
        return Ok(Some((v[1] as i16, None)));
    }
    Ok(eval_to_const(e)?.map(|c| (0, Some(c))))
}

pub(super) fn ad_col_label_vals(ad: &OuterAd, var_node: u64) -> Result<Option<Vec<u64>>, SiftError> {
    let (t, bare) = strip_relabel(var_node)?;
    if t != ST_VAR {
        return Ok(None);
    }
    let v = scope_pg::variable(bare, 0)?;
    let att = v[1] as i16;
    if v[0] as i32 != ad.ad_rti || v[2] != 0 || att < 1 {
        return Ok(None);
    }
    let ci = (att - 1) as usize;
    if ad.rows.iter().all(|r| ci < r.len()) { Ok(Some(ad.rows.iter().map(|r| r[ci]).collect())) } else { Ok(None) }
}

pub(super) struct OuterAd {
    pub(super) ad_rti: i32,
    pub(super) ad_join_att: i16,
    pub(super) sub_join_att: i16,
    pub(super) rows: Vec<Vec<u64>>,
    pub(super) left_join: bool,
}

pub(super) struct MappedArm {
    pub(super) root: *mut sift_abi::HostPlannerInfo,
    pub(super) outer_rti: i32,
    pub(super) col_map: Vec<i16>,
    pub(super) const_cols: Vec<Option<u64>>,
}

pub(super) struct LabelTable {
    pub(super) nperiods: usize,
    pub(super) cols: Vec<(u64, Vec<u64>)>,
}

impl LabelTable {
    pub(super) fn new(nperiods: usize) -> Self {
        Self { nperiods, cols: Vec::new() }
    }

    pub(super) fn add_or_find(
        &mut self,
        cand: *mut CScopePlan,
        expr: u64,
        vals: Vec<u64>,
    ) -> Result<Option<i32>, SiftError> {
        if vals.len() != self.nperiods {
            return Ok(None);
        }
        for (i, (e, _)) in self.cols.iter().enumerate() {
            if expr_eq(addr_ptr(*e), addr_ptr(expr))? {
                return Ok(Some(scope_col_slot(KIND_PERIOD, i as i32)));
            }
        }
        let idx = self.cols.len() as i32;
        self.cols.push((expr, vals));
        let slot = scope_col_slot(KIND_PERIOD, idx);
        add_scope_col(cand, addr_ptr(expr), slot)?;
        Ok(Some(slot))
    }

    pub(super) fn build_period_labels(&self) -> Result<u64, SiftError> {
        let mut labels_list = 0u64;
        for p in 0..self.nperiods {
            let mut row = 0u64;
            for (_, vals) in &self.cols {
                row = lappend(row, vals[p])?;
            }
            labels_list = lappend(labels_list, row)?;
        }
        Ok(labels_list)
    }
}

pub(super) fn non_resjunk_tlist(tlist: u64) -> Result<Vec<u64>, SiftError> {
    let nt = list_len(tlist)?;
    let mut out = Vec::with_capacity(nt.max(0) as usize);
    for i in 0..nt {
        let tf = nodes::target_entry_fields(list_nth(tlist, i)?)?;
        if tf.1 == 0 {
            out.push(tf.0);
        }
    }
    Ok(out)
}

fn find_ec_join_pair(root: *mut sift_abi::HostPlannerInfo, r1: i32, r2: i32) -> Result<Option<(i16, i16)>, SiftError> {
    let ecs = scope_pg::planner_join_info(root.cast())?.0;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        if (scope_pg::equivalence(ec, 0)?[0] & 1) != 0 {
            continue;
        }
        let (mut a1, mut a2) = (0i16, 0i16);
        for em in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::equivalence(ec, 1)?[1]) {
            if let (ST_VAR, bare) = strip_relabel(scope_pg::equivalence(em, 2)?[0])? {
                let v = scope_pg::variable(bare, 0)?;
                if v[2] == 0 {
                    if v[0] as i32 == r1 {
                        a1 = v[1] as i16;
                    } else if v[0] as i32 == r2 {
                        a2 = v[1] as i16;
                    }
                }
            }
        }
        if a1 > 0 && a2 > 0 {
            return Ok(Some((a1, a2)));
        }
    }
    Ok(None)
}

fn match_var_eq_pair(clause: u64, r1: i32, r2: i32) -> Result<Option<(i16, i16)>, SiftError> {
    let (t, bare) = strip_relabel(clause)?;
    if t != ST_OPEXPR {
        return Ok(None);
    }
    let op = nodes::op_expr_fields(bare)?;
    if list_len(op.0)? != 2 {
        return Ok(None);
    }
    let (lt, lb) = strip_relabel(list_nth(op.0, 0)?)?;
    let (rt, rb) = strip_relabel(list_nth(op.0, 1)?)?;
    if lt != ST_VAR || rt != ST_VAR {
        return Ok(None);
    }
    let lv = scope_pg::variable(lb, 0)?;
    let rv = scope_pg::variable(rb, 0)?;
    if lv[2] != 0 || rv[2] != 0 {
        return Ok(None);
    }
    let (l_rti, l_att) = (lv[0] as i32, lv[1] as i16);
    let (r_rti, r_att) = (rv[0] as i32, rv[1] as i16);
    if l_att <= 0 || r_att <= 0 {
        return Ok(None);
    }
    if l_rti == r1 && r_rti == r2 {
        Ok(Some((l_att, r_att)))
    } else if l_rti == r2 && r_rti == r1 {
        Ok(Some((r_att, l_att)))
    } else {
        Ok(None)
    }
}

pub(super) fn detect_outer_ad_and_sub(
    root: *mut sift_abi::HostPlannerInfo,
    rels: u64,
) -> Result<Option<(i32, Option<OuterAd>)>, SiftError> {
    let n = bms_count(rels)?;
    if n == 1 {
        let sub_rti = bms_iter_u64(rels).next().unwrap_or(-1);
        let sub_rel = rel_at(root.cast(), sub_rti)?;
        if sub_rel.is_null() || list_len(scope_pg::relation_base(sub_rel)?.1)? != 0 {
            return Ok(None);
        }
        let rte = rte_fetch(root.cast(), sub_rti as u32)?;
        if (scope_pg::range_entry(rte)?.0 & 0xF) != RTE_KIND_SUBQUERY {
            return Ok(None);
        }
        return Ok(Some((sub_rti, None)));
    }
    if n != 2 {
        return Ok(None);
    }
    let mut it = bms_iter_u64(rels);
    let a = it.next().unwrap_or(-1);
    let b = it.next().unwrap_or(-1);
    for swap in 0..2 {
        let (ad_rti, sub_rti) = if swap == 0 { (a, b) } else { (b, a) };
        let ad_rel = rel_at(root.cast(), ad_rti)?;
        let sub_rel = rel_at(root.cast(), sub_rti)?;
        if ad_rel.is_null() || sub_rel.is_null() {
            continue;
        }
        let sub_rte = rte_fetch(root.cast(), sub_rti as u32)?;
        if (scope_pg::range_entry(sub_rte)?.0 & 0xF) != RTE_KIND_SUBQUERY
            || list_len(scope_pg::relation_base(sub_rel)?.1)? != 0
        {
            continue;
        }
        let Some(rows) = extract_const_rows(root, ad_rel)? else {
            continue;
        };
        let jinfo = scope_pg::planner_join_info(root.cast())?.1;
        let nj = list_len(jinfo)?;
        let left_join = if nj == 0 {
            false
        } else if nj == 1 {
            let sj = nodes::specialjoininfo_jointype_fields(list_nth(jinfo, 0)?)?;
            if sj.0 == JOIN_LEFT
                && bms_count(sj.1)? == 1
                && bms_is_member(sub_rti, sj.1)?
                && bms_count(sj.2)? == 1
                && bms_is_member(sub_rti, sj.2)?
            {
                true
            } else {
                continue;
            }
        } else {
            continue;
        };

        let mut join_pair: Option<(i16, i16)> = None;
        let mut bad_qual = false;
        let sub_ji = scope_pg::relation_shape(sub_rel)?.2;
        for ri in crate::plan::scope::pg_leaf::list_ptrs(sub_ji) {
            let rinfo = nodes::restrict_info_fields(ri)?;
            if let Some(pair) = match_var_eq_pair(rinfo.0, ad_rti, sub_rti)? {
                if join_pair.is_some() {
                    bad_qual = true;
                    break;
                }
                join_pair = Some(pair);
            } else {
                bad_qual = true;
                break;
            }
        }
        if bad_qual {
            continue;
        }
        if join_pair.is_none() && !left_join {
            join_pair = find_ec_join_pair(root, ad_rti, sub_rti)?;
        }
        let Some((ad_join_att, sub_join_att)) = join_pair else {
            continue;
        };
        let ja = (ad_join_att - 1) as usize;
        if rows.iter().any(|r| ja >= r.len()) {
            continue;
        }
        let mut keys_ok = true;
        for (i, r) in rows.iter().enumerate() {
            if scope_pg::constant(r[ja], 0)?[0] != 0 {
                keys_ok = false;
                break;
            }
            for prev in &rows[..i] {
                if expr_eq(addr_ptr(prev[ja]), addr_ptr(r[ja]))? {
                    keys_ok = false;
                    break;
                }
            }
            if !keys_ok {
                break;
            }
        }
        if !keys_ok {
            continue;
        }
        return Ok(Some((sub_rti, Some(OuterAd { ad_rti, ad_join_att, sub_join_att, rows, left_join }))));
    }
    Ok(None)
}

fn try_unwrap_select_star(
    root: *mut sift_abi::HostPlannerInfo,
    col_map: &[i16],
    const_cols: &[Option<u64>],
) -> Result<Option<(*mut sift_abi::HostPlannerInfo, Vec<i16>, Vec<Option<u64>>)>, SiftError> {
    let parse = scope_pg::planner_query(root.cast())?.0;
    if !query_plain_select_shape(parse, false)? {
        return Ok(None);
    }
    let base = strip_oj_relids(root, ptr_addr(scope_pg::planner_query(root.cast())?.1))?;
    if bms_count(base)? != 1 {
        return Ok(None);
    }
    let child_rti = bms_iter_u64(base).next().unwrap_or(-1);
    let child_rel = rel_at(root.cast(), child_rti)?;
    if child_rel.is_null() || list_len(scope_pg::relation_base(child_rel)?.1)? != 0 {
        return Ok(None);
    }
    let child_rte = rte_fetch(root.cast(), child_rti as u32)?;
    if (scope_pg::range_entry(child_rte)?.0 & 0xF) != RTE_KIND_SUBQUERY {
        return Ok(None);
    }
    let child_subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(child_rel)?[3]);
    if child_subroot.is_null() {
        return Ok(None);
    }
    let exprs = non_resjunk_tlist(scope_pg::query_shape(parse)?[3])?;
    let mut new_map = Vec::with_capacity(col_map.len());
    let mut new_consts = Vec::with_capacity(col_map.len());
    for (i, &att) in col_map.iter().enumerate() {
        if att == 0 {
            new_map.push(0);
            new_consts.push(const_cols.get(i).copied().flatten());
            continue;
        }
        let Some(&e) = exprs.get((att - 1) as usize) else {
            return Ok(None);
        };
        let Some((mapped, cst)) = map_col_expr(e, child_rti)? else {
            return Ok(None);
        };
        new_map.push(mapped);
        new_consts.push(cst);
    }
    Ok(Some((child_subroot, new_map, new_consts)))
}

fn collect_setop_leaves(
    root: *mut sift_abi::HostPlannerInfo,
    node: u64,
    col_map: &[i16],
    const_cols: &[Option<u64>],
    out: &mut Vec<MappedArm>,
) -> Result<bool, SiftError> {
    walk_union_all_rtrefs(node, &mut |rti| {
        if out.len() >= 8 {
            return Ok(false);
        }
        let rel = rel_at(root.cast(), rti)?;
        if rel.is_null() {
            return Ok(false);
        }
        let subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(rel)?[3]);
        if subroot.is_null() {
            return Ok(false);
        }
        collect_arms_rec(subroot, 0, col_map, const_cols, out)
    })
}

fn collect_arms_rec(
    root: *mut sift_abi::HostPlannerInfo,
    outer_rti: i32,
    col_map: &[i16],
    const_cols: &[Option<u64>],
    out: &mut Vec<MappedArm>,
) -> Result<bool, SiftError> {
    if out.len() >= 8 {
        return Ok(false);
    }
    let parse = scope_pg::planner_query(root.cast())?.0;
    if parse.is_null() || nodes::volatile(parse)? != 0 {
        return Ok(false);
    }
    let setop = scope_pg::query_clauses(parse)?.0;
    if !setop.is_null() {
        return collect_setop_leaves(root, ptr_addr(setop), col_map, const_cols, out);
    }
    if let Some((child_root, child_map, child_consts)) = try_unwrap_select_star(root, col_map, const_cols)? {
        return collect_arms_rec(child_root, 0, &child_map, &child_consts, out);
    }
    if !query_plain_agg_shape(root)? {
        return Ok(false);
    }
    out.push(MappedArm { root, outer_rti, col_map: col_map.to_vec(), const_cols: const_cols.to_vec() });
    Ok(true)
}

fn collect_pulled_up_union_arms(
    root: *mut sift_abi::HostPlannerInfo,
    parent_rti: i32,
    col_map: &[i16],
    const_cols: &[Option<u64>],
    out: &mut Vec<MappedArm>,
) -> Result<bool, SiftError> {
    if out.len() >= 8 {
        return Ok(false);
    }
    let rtable = scope_pg::query_shape(scope_pg::planner_query(root.cast())?.0)?[1];
    let nrt = list_len(rtable)?;
    let mut found = 0usize;
    for rti in 1..=nrt {
        let app = crate::plan::host::inspect::append_rel(root.cast(), rti as u64);
        if app.is_null() {
            continue;
        }
        let a0 = crate::plan::host::rewrite::append_relation(app);
        if a0[0] != parent_rti as u64 {
            continue;
        }
        let child_rel = rel_at(root.cast(), rti)?;
        if child_rel.is_null() {
            return Ok(false);
        }
        let tv = a0[2];
        let mut child_map = Vec::with_capacity(col_map.len());
        let mut child_consts = Vec::with_capacity(col_map.len());
        for (i, &att) in col_map.iter().enumerate() {
            if att == 0 {
                child_map.push(0);
                child_consts.push(const_cols.get(i).copied().flatten());
                continue;
            }
            if att < 1 || i32::from(att) > list_len(tv)? {
                return Ok(false);
            }
            let te = list_nth(tv, i32::from(att) - 1)?;
            let Some((mapped, cst)) = map_col_expr(te, rti)? else {
                return Ok(false);
            };
            child_map.push(mapped);
            child_consts.push(cst);
        }
        let child_subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(child_rel)?[3]);
        if !child_subroot.is_null() {
            if !collect_arms_rec(child_subroot, rti, &child_map, &child_consts, out)? {
                return Ok(false);
            }
        } else if !collect_pulled_up_union_arms(root, rti, &child_map, &child_consts, out)? {
            return Ok(false);
        }
        found += 1;
    }
    Ok(found > 0)
}

fn subquery_output_ncols(root: *mut sift_abi::HostPlannerInfo) -> Result<usize, SiftError> {
    let mut cur = root;
    for _ in 0..16 {
        let parse = scope_pg::planner_query(cur.cast())?.0;
        if parse.is_null() {
            return Ok(0);
        }
        let setop = scope_pg::query_clauses(parse)?.0;
        if setop.is_null() {
            return Ok(non_resjunk_tlist(scope_pg::query_shape(parse)?[3])?.len());
        }
        let mut node = ptr_addr(setop);
        while tag(node)? == ST_SETOP {
            node = nodes::setoperationstmt_op_fields(addr_ptr(node))?[1];
            if node == 0 {
                return Ok(0);
            }
        }
        if tag(node)? != ST_RTREF {
            return Ok(0);
        }
        let rti = nodes::rangetblref_rtindex(node)? as i32;
        let rel = rel_at(cur.cast(), rti)?;
        if rel.is_null() {
            return Ok(0);
        }
        cur = addr_ptr(scope_pg::relation_size(rel)?[3]);
        if cur.is_null() {
            return Ok(0);
        }
    }
    Ok(0)
}

pub(super) fn collect_outer_union_arms(
    root: *mut sift_abi::HostPlannerInfo,
    sub_rti: i32,
) -> Result<Option<(usize, Vec<MappedArm>)>, SiftError> {
    let sub_rel = rel_at(root.cast(), sub_rti)?;
    let subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(sub_rel)?[3]);
    if !subroot.is_null() {
        let nc = subquery_output_ncols(subroot)?;
        if nc == 0 {
            return Ok(None);
        }
        let init_map: Vec<i16> = (1..=nc as i16).collect();
        let init_consts: Vec<Option<u64>> = vec![None; nc];
        let mut a = Vec::new();
        if !collect_arms_rec(subroot, sub_rti, &init_map, &init_consts, &mut a)? || a.is_empty() {
            return Ok(None);
        }
        return Ok(Some((nc, a)));
    }
    let rtable = scope_pg::query_shape(scope_pg::planner_query(root.cast())?.0)?[1];
    let nrt = list_len(rtable)?;
    let mut nc = 0usize;
    for rti in 1..=nrt {
        let app = crate::plan::host::inspect::append_rel(root.cast(), rti as u64);
        if !app.is_null() {
            let a0 = crate::plan::host::rewrite::append_relation(app);
            if a0[0] == sub_rti as u64 {
                nc = list_len(a0[2])?.max(0) as usize;
                break;
            }
        }
    }
    if nc == 0 {
        return Ok(None);
    }
    let init_map: Vec<i16> = (1..=nc as i16).collect();
    let init_consts: Vec<Option<u64>> = vec![None; nc];
    let mut a = Vec::new();
    if !collect_pulled_up_union_arms(root, sub_rti, &init_map, &init_consts, &mut a)? || a.is_empty() {
        return Ok(None);
    }
    Ok(Some((nc, a)))
}

pub(super) fn verify_outer_ad_alignment(
    ad: &OuterAd,
    arm0: &MappedArm,
    nperiods: usize,
    period_rows: &[Vec<u64>],
    period_rel_rti: u64,
) -> Result<bool, SiftError> {
    if nperiods == 0 || ad.rows.len() != nperiods || period_rows.len() != nperiods {
        return Ok(false);
    }
    let arm0_exprs = non_resjunk_tlist(scope_pg::query_shape(scope_pg::planner_query(arm0.root.cast())?.0)?[3])?;
    let arm0_att = arm0.col_map[(ad.sub_join_att - 1) as usize];
    let Some(&pe) = arm0_exprs.get((arm0_att - 1) as usize) else {
        return Ok(false);
    };
    let (pt, pbare) = strip_relabel(pe)?;
    if pt != ST_VAR {
        return Ok(false);
    }
    let pv = scope_pg::variable(pbare, 0)?;
    let p_att = pv[1] as i16;
    if pv[0] != period_rel_rti || pv[2] != 0 || p_att <= 0 {
        return Ok(false);
    }
    let pa = (p_att - 1) as usize;
    let ja = (ad.ad_join_att - 1) as usize;
    for i in 0..nperiods {
        if pa >= period_rows[i].len() || !expr_eq(addr_ptr(period_rows[i][pa]), addr_ptr(ad.rows[i][ja]))? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn attach_rollup_arm_filters(cand: &mut CScopePlan, arm_specs: &[(u8, u8, u8)]) -> bool {
    if arm_specs.len() <= 1 {
        return true;
    }
    let mut keep = 0usize;
    for f in 0..usize::from(cand.spec.lc_nfilters) {
        let flt = cand.spec.lc_filters[f];
        if flt.is_where != 0 && flt.op == SLC_FLT_IS_NOT_NULL {
            continue;
        }
        cand.spec.lc_filters[keep] = flt;
        keep += 1;
    }
    cand.spec.lc_nfilters = keep as u8;
    if usize::from(cand.spec.lc_nfilters) + arm_specs.len() > SCOPE_MAX_LC_FILTERS_C {
        return false;
    }
    for &(agi, amask, ann_mask) in arm_specs {
        let fidx = cand.spec.lc_nfilters as usize;
        cand.spec.lc_filters[fidx] = CScopeListCubeFilter {
            str_idx: amask,
            op: SLC_FLT_ROLLUP_ARM,
            is_where: ann_mask,
            val_idx: i16::from(agi),
        };
        cand.spec.lc_nfilters += 1;
    }
    true
}

pub(super) fn merge_inner_col_slices(
    arms: &[&[InnerCol]],
    sub_ncols: usize,
) -> Result<Option<Vec<InnerCol>>, SiftError> {
    if arms.is_empty() {
        return Ok(None);
    }
    let mut merged = arms[0].to_vec();
    for col_i in 0..sub_ncols {
        let mut sidx_seen: Option<u8> = None;
        let mut all_const_null_or_str = true;
        for a in arms {
            match a[col_i] {
                InnerCol::LcStr(s) => {
                    if let Some(prev) = sidx_seen {
                        if prev != s {
                            all_const_null_or_str = false;
                            break;
                        }
                    } else {
                        sidx_seen = Some(s);
                    }
                }
                InnerCol::Const(c) if scope_pg::constant(c, 0)?[0] != 0 => {}
                _ => {
                    all_const_null_or_str = false;
                    break;
                }
            }
        }
        if all_const_null_or_str && let Some(s) = sidx_seen {
            merged[col_i] = InnerCol::LcStr(s);
            continue;
        }
        for a in &arms[1..] {
            let same = match (merged[col_i], a[col_i]) {
                (InnerCol::FactId, InnerCol::FactId)
                | (InnerCol::MemberId, InnerCol::MemberId)
                | (InnerCol::Period(_), InnerCol::Period(_))
                | (InnerCol::Month, InnerCol::Month)
                | (InnerCol::Other, InnerCol::Other) => true,
                (InnerCol::FactAvg(x), InnerCol::FactAvg(y)) => x == y,
                (InnerCol::FactDim(x), InnerCol::FactDim(y)) => x == y,
                (InnerCol::MemberDim(x), InnerCol::MemberDim(y)) => x == y,
                (InnerCol::ElemCount { fclause: x }, InnerCol::ElemCount { fclause: y }) => x == y,
                (InnerCol::Const(x), InnerCol::Const(y)) => expr_eq(addr_ptr(x), addr_ptr(y))?,
                _ => false,
            };
            if !same {
                merged[col_i] = InnerCol::Other;
                break;
            }
        }
    }
    Ok(Some(merged))
}

pub(super) fn try_two_level_union_list_cube(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    if try_two_level_union_list_cube_ex(tc, false)? {
        return Ok(true);
    }
    try_two_level_union_list_cube_ex(tc, true)
}

fn try_two_level_union_list_cube_ex(tc: &TryAuxCtx, member_mode: bool) -> Result<bool, SiftError> {
    if !query_plain_agg_shape(tc.root)? {
        return Ok(false);
    }
    let rels = strip_oj_relids(tc.root, ptr_addr(unsafe { (*tc.semi).rels }))?;
    let Some((sub_rti, outer_ad)) = detect_outer_ad_and_sub(tc.root, rels)? else {
        return Ok(false);
    };
    let Some((sub_ncols, arms)) = collect_outer_union_arms(tc.root, sub_rti)? else {
        return Ok(false);
    };

    let Some(arm0) = (unsafe {
        if member_mode {
            super::two_level_mat_cte_arm::compile_member_arm(tc, &arms[0], 0, -1, sub_ncols)?
        } else {
            compile_direct_arm(tc, &arms[0], 0, -1, sub_ncols)?
        }
    }) else {
        return Ok(false);
    };
    let mut compiled = vec![arm0];
    let mut arms_ok = true;
    for arm in arms.iter().skip(1) {
        let Some(mut ar) = (unsafe {
            if member_mode {
                super::two_level_mat_cte_arm::compile_member_arm(
                    tc,
                    arm,
                    compiled[0].cand.spec.summary_oid,
                    compiled[0].cand.spec.ord,
                    sub_ncols,
                )?
            } else {
                compile_direct_arm(tc, arm, compiled[0].cand.spec.summary_oid, compiled[0].cand.spec.ord, sub_ncols)?
            }
        }) else {
            arms_ok = false;
            break;
        };
        let mut same = ar.cand.spec.relid == compiled[0].cand.spec.relid
            && ar.cand.spec.has_cover_probe == compiled[0].cand.spec.has_cover_probe
            && ar.cand.spec.cover_scope_ix == compiled[0].cand.spec.cover_scope_ix
            && ar.cand.spec.cover_key == compiled[0].cand.spec.cover_key
            && ar.cand.spec.nperiods == compiled[0].cand.spec.nperiods
            && ar.cand.spec.by_month == compiled[0].cand.spec.by_month
            && ar.cand.spec.month_shifted == compiled[0].cand.spec.month_shifted
            && ar.cand.spec.has_period_shift == compiled[0].cand.spec.has_period_shift
            && ar.cand.spec.month_type == compiled[0].cand.spec.month_type
            && ar.cand.spec.month_utc == compiled[0].cand.spec.month_utc
            && ar.cand.spec.month_zoned == compiled[0].cand.spec.month_zoned
            && ar.cand.spec.shift_months == compiled[0].cand.spec.shift_months
            && ar.cand.spec.shift_days == compiled[0].cand.spec.shift_days
            && ar.cand.spec.shift_time == compiled[0].cand.spec.shift_time
            && ar.member_meta.as_ref().map_or(0, |m| m.dim_exprs.len())
                == compiled[0].member_meta.as_ref().map_or(0, |m| m.dim_exprs.len())
            && expr_eq(ar.cand.key_expr.cast(), compiled[0].cand.key_expr.cast())?
            && expr_eq(ar.cand.lo_exprs.cast(), compiled[0].cand.lo_exprs.cast())?
            && expr_eq(ar.cand.hi_exprs.cast(), compiled[0].cand.hi_exprs.cast())?
            && expr_eq(ar.cand.lo_strats.cast(), compiled[0].cand.lo_strats.cast())?
            && expr_eq(ar.cand.hi_strats.cast(), compiled[0].cand.hi_strats.cast())?
            && super::two_level_dim::fact_dim_compatible(compiled[0].fact_dim.as_ref(), ar.fact_dim.as_ref())?;
        if same && ar.cand.spec.has_period_shift {
            same = period_shifts_eq(
                ar.cand.spec.period_shift,
                compiled[0].cand.spec.period_shift,
                ar.cand.spec.nperiods.max(0) as usize,
            );
        }
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut ar.cand).cast());
        if !same {
            arms_ok = false;
            break;
        }
        compiled.push(ar);
    }
    if !arms_ok {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
        return Ok(false);
    }

    // Verify period alignment between `arm0` and `outer_ad` (if present).
    let nperiods = compiled[0].cand.spec.nperiods.max(0) as usize;
    if let Some(ref ad) = outer_ad
        && !verify_outer_ad_alignment(ad, &arms[0], nperiods, &compiled[0].period_rows, compiled[0].period_rel_rti)?
    {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
        return Ok(false);
    }

    let mut union_inner_mask = 0u8;
    let mut seen_masks = 0u16;
    let val_nn_mask = compiled[0].val_nn_mask;
    for ac in &compiled {
        let bit = 1u16 << ac.inner_mask;
        if (seen_masks & bit) != 0 || ac.val_nn_mask != val_nn_mask {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
            return Ok(false);
        }
        seen_masks |= bit;
        union_inner_mask |= ac.inner_mask;
    }
    let col_slices: Vec<&[InnerCol]> = compiled.iter().map(|a| a.cols.as_slice()).collect();
    let Some(merged_cols) = merge_inner_col_slices(&col_slices, sub_ncols)? else {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
        return Ok(false);
    };

    let member_subq_path: *mut sift_abi::PgNode = if let Some(ref meta) = compiled[0].member_meta {
        let scan_rti = arms[0].outer_rti;
        let scan_rel = if scan_rti > 0 { rel_at(tc.root.cast(), scan_rti)? } else { ptr::null_mut() };
        if scan_rel.is_null()
            || addr_ptr::<sift_abi::HostPlannerInfo>(scope_pg::relation_size(scan_rel)?[3]) != meta.subroot
        {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
            return Ok(false);
        }
        super::two_level_mat_cte_arm::build_member_subquery_path(meta, scan_rti)?
    } else {
        ptr::null_mut()
    };

    let has_overall_arm = compiled.iter().any(|ac| ac.inner_mask == 0);
    let arm_specs: Vec<(u8, u8, u8)> = compiled.iter().map(|ac| (ac.gi, ac.inner_mask, ac.arm_str_nn_mask)).collect();
    let arm0_period_col_atts = compiled[0].period_col_atts.clone();
    let arm0_period_rows = compiled[0].period_rows.clone();
    let arm0_fact_dim = compiled[0].fact_dim;
    let mut cand = compiled.swap_remove(0).cand;
    if !attach_rollup_arm_filters(&mut cand, &arm_specs) {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        return Ok(false);
    }

    // Compile outer GROUP BY and targetList against `tc.root`.
    let mut labels = LabelTable::new(nperiods);
    let outer_r6 = scope_pg::planner_query(tc.root.cast())?;
    let outer_tl = scope_pg::query_shape(outer_r6.0)?[3];
    let ong = list_len(ptr_addr(outer_r6.2))?;
    let mut outer_mask = 0u8;
    let mut outer_by_month = false;
    let mut extra_group_exprs: Vec<u64> = Vec::new();
    let mut grp_ok = true;
    for gi in 0..ong {
        let gexpr = cat::sort_expression(list_nth(ptr_addr(outer_r6.2), gi)?, outer_tl)?;
        let gaddr = ptr_addr(gexpr);
        if eval_to_const(gaddr)?.is_some() {
            continue;
        }
        if let Some(ic) = resolve_sub_var(gaddr, sub_rti as u64, &merged_cols)? {
            match ic {
                InnerCol::LcStr(sidx) => {
                    if !add_lc_group_str(&mut cand, gexpr, sidx, &mut outer_mask)? {
                        grp_ok = false;
                        break;
                    }
                }
                InnerCol::Period(pcol) => {
                    if nperiods == 0 {
                        grp_ok = false;
                        break;
                    }
                    if outer_ad.is_none() {
                        add_scope_col(&mut cand, gexpr, pcol)?;
                    } else {
                        let (_, bare) = strip_relabel(gaddr)?;
                        let att = scope_pg::variable(bare, 0)?[1] as i16;
                        let pa = arm0_period_col_atts.get((att - 1) as usize).copied().unwrap_or(0);
                        if pa <= 0 || arm0_period_rows.iter().any(|r| (pa - 1) as usize >= r.len()) {
                            grp_ok = false;
                            break;
                        }
                        let vals: Vec<u64> = arm0_period_rows.iter().map(|r| r[(pa - 1) as usize]).collect();
                        if labels.add_or_find(&mut cand, gaddr, vals)?.is_none() {
                            grp_ok = false;
                            break;
                        }
                    }
                }
                InnerCol::Month => {
                    outer_by_month = true;
                    cand.spec.by_month = true;
                    add_scope_col(&mut cand, gexpr, SCOPE_COL_MONTH)?;
                }
                InnerCol::Const(c) if nperiods > 0 => {
                    if labels.add_or_find(&mut cand, gaddr, vec![c; nperiods])?.is_none() {
                        grp_ok = false;
                        break;
                    }
                }
                InnerCol::FactDim(_) => {
                    if !super::two_level_dim::register_outer_fact_dim_opt(&mut cand, gexpr, arm0_fact_dim.as_ref())? {
                        grp_ok = false;
                        break;
                    }
                }
                InnerCol::MemberDim(didx) => {
                    add_scope_col(&mut cand, gexpr, scope_col_slot(KIND_LOOKUP, didx as i32))?;
                    extra_group_exprs.push(gaddr);
                }
                _ => {
                    grp_ok = false;
                    break;
                }
            }
            continue;
        }
        if let Some(ref ad) = outer_ad
            && let Some(vals) = ad_col_label_vals(ad, gaddr)?
        {
            if labels.add_or_find(&mut cand, gaddr, vals)?.is_none() {
                grp_ok = false;
                break;
            }
            continue;
        }
        grp_ok = false;
        break;
    }

    if cand.spec.by_month && !outer_by_month {
        cand.spec.by_month = false;
        cand.spec.month_shifted = false;
        cand.spec.has_period_shift = false;
        cand.spec.period_shift = ptr::null_mut();
        cand.month_expr = ptr::null_mut();
    }
    let where_mask = lc_where_str_mask(&cand);
    if !grp_ok || (outer_mask | where_mask) != union_inner_mask {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        return Ok(false);
    }

    let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(tc.out)?.0)?;
    let mut out_ok = true;
    for ei in 0..list_len(out_exprs)? {
        let expr = list_nth(out_exprs, ei)?;
        let ok = unsafe {
            walk_outer_expr_ex(&mut cand, expr, sub_rti as u64, &merged_cols, val_nn_mask, &mut |var_node| {
                for &ge in &extra_group_exprs {
                    if expr_eq(addr_ptr(ge), addr_ptr(var_node))? {
                        return Ok(true);
                    }
                }
                if nperiods > 0
                    && let Some(InnerCol::Const(c)) = resolve_sub_var(var_node, sub_rti as u64, &merged_cols)?
                {
                    return Ok(labels.add_or_find(&mut cand, var_node, vec![c; nperiods])?.is_some());
                }
                if let Some(ref ad) = outer_ad
                    && let Some(vals) = ad_col_label_vals(ad, var_node)?
                {
                    return Ok(labels.add_or_find(&mut cand, var_node, vals)?.is_some());
                }
                Ok(false)
            })?
        };
        if !ok {
            out_ok = false;
            break;
        }
    }
    if !out_ok || cand.spec.naggs == 0 {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        return Ok(false);
    }
    if !two_level_summary_covered(&cand)? {
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        return Ok(false);
    }

    if !labels.cols.is_empty() {
        cand.spec.period_labels = addr_ptr(labels.build_period_labels()?);
        cand.spec.nlabels = labels.cols.len() as i32;
    }
    let left_join = outer_ad.as_ref().is_some_and(|ad| ad.left_join);
    if left_join && has_overall_arm {
        cand.spec.grouped_const = false;
    }
    if !member_subq_path.is_null() {
        cand.member_cover_path = member_subq_path.cast();
        cand.spec.has_member_rel = true;
        cand.spec.has_member_subset = true;
    }
    emit_two_level_cand(tc, &mut cand, out_exprs, true)?;
    Ok(true)
}
