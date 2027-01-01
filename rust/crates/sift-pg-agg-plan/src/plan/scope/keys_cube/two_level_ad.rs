use super::two_level::{InnerCol, RTE_KIND_SUBQUERY, ST_OPEXPR, ST_VAR, addr_ptr};
use super::two_level_arm::DirectArmResult;
use super::two_level_union::{MappedArm, non_resjunk_tlist};
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::plan::scope::periods::{PlannedRel, period_groups};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{TryAuxCtx, bms_count, bms_is_member, expr_eq, list_len, list_nth, strip_relabel};
use sift_abi::HostPlannerInfo;
use sift_host::SiftError;
use sift_pg_base::abi::consts::JOIN_LEFT;
use sift_pg_base::pg::borrow::PgRefOpt;

pub(super) struct OuterAdShape<'p> {
    ad_rti: i32,
    ad_rel: PlannedRel<'p>,
    join_pairs: Vec<(i16, i16)>,
    left_join: bool,
}

pub(super) struct OuterAd {
    pub(super) ad_rti: i32,
    pub(super) join_pairs: Vec<(i16, i16)>,
    pub(super) ad_date_att: i16,
    pub(super) period_row_idxs: Vec<Vec<usize>>,
    pub(super) rows: Vec<Vec<u64>>,
    pub(super) left_join: bool,
}

pub(super) fn is_ad_date_var(ad: &OuterAd, var_node: u64) -> Result<bool, SiftError> {
    if ad.ad_date_att <= 0 {
        return Ok(false);
    }
    let (t, bare) = strip_relabel(var_node)?;
    if t != ST_VAR {
        return Ok(false);
    }
    let v = scope_pg::variable(bare, 0)?;
    Ok(v[0] as i32 == ad.ad_rti && v[2] == 0 && v[1] as i16 == ad.ad_date_att)
}

pub(super) fn ad_col_label_vals(ad: &OuterAd, var_node: u64) -> Result<Option<Vec<u64>>, SiftError> {
    let (t, bare) = strip_relabel(var_node)?;
    if t != ST_VAR {
        return Ok(None);
    }
    let v = scope_pg::variable(bare, 0)?;
    let att = v[1] as i16;
    if v[0] as i32 != ad.ad_rti || v[2] != 0 || att < 1 || att == ad.ad_date_att {
        return Ok(None);
    }
    let ci = (att - 1) as usize;
    if ad.period_row_idxs.is_empty() || ad.rows.iter().any(|r| ci >= r.len()) {
        return Ok(None);
    }
    let mut vals = Vec::with_capacity(ad.period_row_idxs.len());
    for idxs in &ad.period_row_idxs {
        let Some(&first) = idxs.first() else {
            return Ok(None);
        };
        let v0 = ad.rows[first][ci];
        for &ri in &idxs[1..] {
            if !expr_eq(crate::pg::planner_node(&addr_ptr(v0)), crate::pg::planner_node(&addr_ptr(ad.rows[ri][ci])))? {
                return Ok(None);
            }
        }
        vals.push(v0);
    }
    Ok(Some(vals))
}

fn find_ec_join_pairs(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    r1: i32,
    r2: i32,
) -> Result<Vec<(i16, i16)>, SiftError> {
    let ecs = scope_pg::planner_join_info(Some(root)).0;
    let mut pairs = Vec::new();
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
        if a1 > 0 && a2 > 0 && !pairs.contains(&(a1, a2)) {
            pairs.push((a1, a2));
        }
    }
    Ok(pairs)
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

pub(super) fn is_plain_subquery_rel(tc: &TryAuxCtx<'_>, rti: i32) -> Result<bool, SiftError> {
    let sub_rel = opt_abi(tc.query.root().rel(rti as u32)).as_ptr();
    if sub_rel.is_null() || list_len(scope_pg::relation_base(planner_node(&sub_rel)).1)? != 0 {
        return Ok(false);
    }
    let rte = opt_abi(tc.query.root().rte(rti as u32)).as_ptr();
    Ok((scope_pg::range_entry(planner_node(&rte)).0 & 0xF) == RTE_KIND_SUBQUERY)
}

pub(super) fn detect_outer_ad_shape<'p>(
    tc: &TryAuxCtx<'p>,
    ad_rti: i32,
    sub_rti: i32,
) -> Result<Option<OuterAdShape<'p>>, SiftError> {
    let root = tc.query.root().as_ptr().cast::<HostPlannerInfo>();
    let Some(rel) = tc.query.root().rel(ad_rti as u32) else { return Ok(None) };
    let ad_rel = PlannedRel { root: tc.query.root(), rel };
    let sub_rel = opt_abi(tc.query.root().rel(sub_rti as u32)).as_ptr();
    if !is_plain_subquery_rel(tc, sub_rti)? {
        return Ok(None);
    }
    let jinfo = scope_pg::planner_join_info(planner_node(&root.cast())).1;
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
            return Ok(None);
        }
    } else {
        return Ok(None);
    };

    let mut join_pairs: Vec<(i16, i16)> = Vec::new();
    let sub_ji = scope_pg::relation_shape(planner_node(&sub_rel)).2;
    for ri in crate::plan::scope::pg_leaf::list_ptrs(sub_ji) {
        let rinfo = nodes::restrict_info_fields(ri)?;
        let Some(pair) = match_var_eq_pair(rinfo.0, ad_rti, sub_rti)? else {
            return Ok(None);
        };
        if !join_pairs.contains(&pair) {
            join_pairs.push(pair);
        }
    }
    if !left_join {
        for pair in find_ec_join_pairs(tc.query.root(), ad_rti, sub_rti)? {
            if !join_pairs.contains(&pair) {
                join_pairs.push(pair);
            }
        }
    }
    if !(1..=2).contains(&join_pairs.len())
        || (join_pairs.len() == 2 && (join_pairs[0].0 == join_pairs[1].0 || join_pairs[0].1 == join_pairs[1].1))
    {
        return Ok(None);
    }
    Ok(Some(OuterAdShape { ad_rti, ad_rel, join_pairs, left_join }))
}

impl OuterAdShape<'_> {
    pub(super) fn load_rows(self) -> Result<Option<OuterAd>, SiftError> {
        let Some(rows) = self.ad_rel.listed_rows()? else {
            return Ok(None);
        };
        let key_cols: Vec<usize> = self.join_pairs.iter().map(|&(a, _)| (a - 1) as usize).collect();
        if rows.iter().any(|r| key_cols.iter().any(|&ja| ja >= r.len())) {
            return Ok(None);
        }
        for (i, r) in rows.iter().enumerate() {
            if key_cols.iter().any(|&ja| scope_pg::constant(r[ja], 0).map_or(true, |k| k[0] != 0)) {
                return Ok(None);
            }
            for prev in &rows[..i] {
                let mut all_eq = true;
                for &ja in &key_cols {
                    if !expr_eq(
                        crate::pg::planner_node(&addr_ptr(prev[ja])),
                        crate::pg::planner_node(&addr_ptr(r[ja])),
                    )? {
                        all_eq = false;
                        break;
                    }
                }
                if all_eq {
                    return Ok(None);
                }
            }
        }
        Ok(Some(OuterAd {
            ad_rti: self.ad_rti,
            join_pairs: self.join_pairs,
            ad_date_att: 0,
            period_row_idxs: Vec::new(),
            rows,
            left_join: self.left_join,
        }))
    }
}

fn arm0_period_att_idx(
    arm0: &MappedArm<'_>,
    sub_period_att: i16,
    period_rel_rti: u64,
) -> Result<Option<usize>, SiftError> {
    let arm0_exprs = non_resjunk_tlist(scope_pg::query_shape(arm0.root.parse())[3])?;
    let arm0_att = arm0.col_map[(sub_period_att - 1) as usize];
    let Some(&pe) = arm0_exprs.get((arm0_att - 1) as usize) else {
        return Ok(None);
    };
    let (pt, pbare) = strip_relabel(pe)?;
    if pt != ST_VAR {
        return Ok(None);
    }
    let pv = scope_pg::variable(pbare, 0)?;
    let p_att = pv[1] as i16;
    if pv[0] != period_rel_rti || pv[2] != 0 || p_att <= 0 {
        return Ok(None);
    }
    Ok(Some((p_att - 1) as usize))
}

impl OuterAd {
    pub(super) fn verify_alignment(
        &mut self,
        arm0: &MappedArm<'_>,
        ar0: &DirectArmResult<'_>,
        merged_cols: &[InnerCol],
    ) -> Result<bool, SiftError> {
        let cand = &ar0.cand;
        let period_rows = &ar0.period_rows;
        let period_rel_rti = ar0.period_rel_rti;
        let nperiods = cand.spec.nperiods.max(0) as usize;
        if nperiods == 0 || period_rows.len() != nperiods {
            return Ok(false);
        }
        if self.join_pairs.len() == 1 {
            if self.rows.len() != nperiods {
                return Ok(false);
            }
            let (ad_p_att, sub_p_att) = self.join_pairs[0];
            let Some(pa) = arm0_period_att_idx(arm0, sub_p_att, period_rel_rti)? else {
                return Ok(false);
            };
            let ja = (ad_p_att - 1) as usize;
            for i in 0..nperiods {
                if pa >= period_rows[i].len()
                    || !expr_eq(
                        crate::pg::planner_node(&addr_ptr(period_rows[i][pa])),
                        crate::pg::planner_node(&addr_ptr(self.rows[i][ja])),
                    )?
                {
                    return Ok(false);
                }
            }
            self.ad_date_att = 0;
            self.period_row_idxs = (0..nperiods).map(|i| vec![i]).collect();
            return Ok(true);
        }
        if self.join_pairs.len() != 2 || !cand.spec.by_month || !cand.spec.ranged {
            return Ok(false);
        }
        let mut period_pair: Option<(i16, i16)> = None;
        let mut date_pair: Option<(i16, i16)> = None;
        for &(ad_att, sub_att) in &self.join_pairs {
            match merged_cols.get((sub_att - 1) as usize).copied() {
                Some(InnerCol::Period(_)) => period_pair = Some((ad_att, sub_att)),
                Some(InnerCol::Month) => date_pair = Some((ad_att, sub_att)),
                _ => return Ok(false),
            }
        }
        let (Some((ad_p_att, sub_p_att)), Some((ad_d_att, _))) = (period_pair, date_pair) else {
            return Ok(false);
        };
        let Some(pa) = arm0_period_att_idx(arm0, sub_p_att, period_rel_rti)? else {
            return Ok(false);
        };
        let jp = (ad_p_att - 1) as usize;
        let jd = (ad_d_att - 1) as usize;
        let mut by_period: Vec<Vec<usize>> = vec![Vec::new(); nperiods];
        for (ri, r) in self.rows.iter().enumerate() {
            let mut matched = None;
            for (pi, prow) in period_rows.iter().enumerate() {
                if pa < prow.len()
                    && expr_eq(crate::pg::planner_node(&addr_ptr(prow[pa])), crate::pg::planner_node(&addr_ptr(r[jp])))?
                {
                    matched = Some(pi);
                    break;
                }
            }
            let Some(pi) = matched else {
                return Ok(false);
            };
            by_period[pi].push(ri);
        }
        for (pi, ridxs) in by_period.iter().enumerate() {
            let Some(expected) = period_groups(cand, pi)? else {
                return Ok(false);
            };
            if ridxs.len() != expected.len() {
                return Ok(false);
            }
            for &exp_c in &expected {
                let mut found = false;
                for &ri in ridxs {
                    if expr_eq(
                        crate::pg::planner_node(&addr_ptr(self.rows[ri][jd])),
                        crate::pg::planner_node(&addr_ptr(exp_c)),
                    )? {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Ok(false);
                }
            }
        }
        self.ad_date_att = ad_d_att;
        self.period_row_idxs = by_period;
        Ok(true)
    }
}
