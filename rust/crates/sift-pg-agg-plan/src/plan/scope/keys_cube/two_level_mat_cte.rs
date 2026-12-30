use super::two_level::{
    AP_RTE_CTE, AP_RTE_RELATION, ST_BOOLEXPR, ST_NULLTEST, ST_RTREF, ST_VAR, addr_ptr, ptr_addr,
    query_plain_select_shape,
};
use crate::plan::abi::scope::{CScopePlan, CSiftScopeLeg, CSiftScopeOpsPrefix};
use crate::plan::scope::keys_cube::keys::any_sublink_lhs;
use crate::plan::scope::matching::pairs::{cte_query, joined_by_member};
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{list_len, list_nth, rte_fetch, strip_relabel, tag};
use crate::plan::scope::plan_path::fact_attno;
use crate::plan::scope::union_probe::sift_agg_scope_match_union_probe;
use core::ptr;
use sift_host::SiftError;

pub(super) const ST_SUBLINK: u64 = 8;
const ST_LIST: u64 = 28;

pub(super) fn flatten_and_quals(q: u64, out: &mut Vec<u64>) -> Result<(), SiftError> {
    if q == 0 {
        return Ok(());
    }
    let t = tag(q)?;
    if t == ST_LIST {
        for i in 0..list_len(q)? {
            flatten_and_quals(list_nth(q, i)?, out)?;
        }
        return Ok(());
    }
    if t == ST_BOOLEXPR {
        let be = nodes::boolexpr_args_fields(q)?;
        if be.1 == 0 {
            for i in 0..list_len(be.0)? {
                flatten_and_quals(list_nth(be.0, i)?, out)?;
            }
            return Ok(());
        }
    }
    out.push(q);
    Ok(())
}

pub(super) fn plain_single_rel_select(q: *mut sift_abi::PgNode) -> Result<Option<(i32, u32, u64)>, SiftError> {
    if q.is_null()
        || nodes::query_reads_rls(q)? != 0
        || nodes::volatile(q)? != 0
        || !query_plain_select_shape(q, false)?
    {
        return Ok(None);
    }
    let shape = scope_pg::query_shape(q)?;
    let fl = nodes::fromexpr_fromlist_fields(shape[2])?;
    let fromlist = ptr_addr(fl.0);
    if list_len(fromlist)? != 1 {
        return Ok(None);
    }
    let f0 = list_nth(fromlist, 0)?;
    if tag(f0)? != ST_RTREF {
        return Ok(None);
    }
    let rti = nodes::rangetblref_rtindex(f0)? as i32;
    let rtable = shape[1];
    if rti < 1 || rti > list_len(rtable)? {
        return Ok(None);
    }
    let rte: *mut sift_abi::PgNode = addr_ptr(list_nth(rtable, rti - 1)?);
    let r0 = scope_pg::range_entry(rte)?;
    if (r0.0 & 0xF) != AP_RTE_RELATION || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let oid = scope_pg::range_relation(rte)?.0 as u32;
    Ok(Some((rti, oid, ptr_addr(fl.1))))
}

pub(super) fn match_single_leg_subquery(sub: *mut sift_abi::PgNode, leg: CSiftScopeLeg) -> Result<bool, SiftError> {
    let Some((rti, oid, _)) = plain_single_rel_select(sub)? else {
        return Ok(false);
    };
    if oid != leg.rel {
        return Ok(false);
    }
    let tlist = scope_pg::query_shape(sub)?[3];
    if list_len(tlist)? != 1 {
        return Ok(false);
    }
    let tf = nodes::target_entry_fields(list_nth(tlist, 0)?)?;
    if tf.1 != 0 {
        return Ok(false);
    }
    let (t, bare) = strip_relabel(tf.0)?;
    if t != ST_VAR {
        return Ok(false);
    }
    let v = scope_pg::variable(bare, 0)?;
    Ok(v[0] as i32 == rti && v[2] == 0 && v[1] as i16 == leg.member)
}

/// Extract `(cand_d_att, member_id_type, sublinks)` from a `MATERIALIZED` member CTE.
/// When `allow_extra_quals` is false (two-scope cover mode), every qual must be an
/// `IN` sublink or `IS NOT NULL` on the unique member column. When true (per-member
/// list-cube mode), extra member-table filters are permitted.
pub(super) fn extract_mat_cte_sublinks_ex(
    root: *mut sift_abi::HostPlannerInfo,
    p_rti: i32,
    allow_extra_quals: bool,
) -> Result<Option<(i16, u32, Vec<*mut sift_abi::PgNode>)>, SiftError> {
    let p_rte = rte_fetch(root.cast(), p_rti as u32)?;
    let r0 = scope_pg::range_entry(p_rte)?;
    if (r0.0 & 0xF) != AP_RTE_CTE || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let cte_q = cte_query(root, p_rte)?;
    let Some((dim_rti, dim_oid, raw_quals)) = plain_single_rel_select(cte_q)? else {
        return Ok(None);
    };
    let mut quals = Vec::new();
    flatten_and_quals(raw_quals, &mut quals)?;
    let mut cand_att = 0i16;
    let mut sublinks: Vec<*mut sift_abi::PgNode> = Vec::new();
    let mut other_nn_atts: Vec<i16> = Vec::new();
    for &q in &quals {
        if tag(q)? == ST_SUBLINK {
            let (lt, lb) = strip_relabel(any_sublink_lhs(q)?)?;
            if lt != ST_VAR {
                if !allow_extra_quals {
                    return Ok(None);
                }
                continue;
            }
            let lv = scope_pg::variable(lb, 0)?;
            let att = lv[1] as i16;
            if lv[0] as i32 != dim_rti || lv[2] != 0 || att <= 0 {
                if !allow_extra_quals {
                    return Ok(None);
                }
                continue;
            }
            let sl = scope_pg::node_fields(q, 0, 16)?;
            if sl[3] == 0 || sl[1] == 0 {
                if !allow_extra_quals {
                    return Ok(None);
                }
                continue;
            }
            if cand_att == 0 {
                cand_att = att;
            }
            if att == cand_att {
                sublinks.push(addr_ptr(sl[1]));
            } else if !allow_extra_quals {
                return Ok(None);
            }
        } else if !allow_extra_quals {
            if tag(q)? != ST_NULLTEST {
                return Ok(None);
            }
            let nt = nodes::nulltest_arg_fields(q)?;
            if nt.1 != 1 || nt.2 != 0 {
                return Ok(None);
            }
            let (at, ab) = strip_relabel(nt.0)?;
            if at != ST_VAR {
                return Ok(None);
            }
            let av = scope_pg::variable(ab, 0)?;
            if av[0] as i32 != dim_rti || av[2] != 0 || (av[1] as i16) <= 0 {
                return Ok(None);
            }
            other_nn_atts.push(av[1] as i16);
        }
    }
    if cand_att <= 0
        || sublinks.is_empty()
        || (!allow_extra_quals && other_nn_atts.iter().any(|&a| a != cand_att))
        || !table_col_is_unique(dim_oid, cand_att)?
    {
        return Ok(None);
    }
    let tlist = scope_pg::query_shape(cte_q)?[3];
    for i in 0..list_len(tlist)? {
        let tf = nodes::target_entry_fields(list_nth(tlist, i)?)?;
        if tf.1 != 0 {
            continue;
        }
        let (t, bare) = strip_relabel(tf.0)?;
        if t == ST_VAR {
            let v = scope_pg::variable(bare, 0)?;
            if v[0] as i32 == dim_rti && v[2] == 0 && v[1] as i16 == cand_att {
                let mty = scope_pg::variable(bare, 1)?[0] as u32;
                return Ok((mty != 0).then_some(((i + 1) as i16, mty, sublinks)));
            }
        }
    }
    Ok(None)
}

/// Match a `MATERIALIZED` member CTE whose `WHERE` clause intersects two scope
/// `IN` sublinks (one matching `cand`'s single-leg scope `ord` and the other
/// matching a sibling scope cover probe via `sift_agg_scope_match_union_probe`).
pub(super) unsafe fn try_match_twoscope_mat_cte(cand: *mut CScopePlan, ord: i32) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *cand;
        if pl.pairs.is_null() {
            return Ok(false);
        }
        let p_rti = scope_pg::relation_base(pl.pairs.cast())?.0 as i32;
        let Some((cand_d_att, _, sublinks)) = extract_mat_cte_sublinks_ex(pl.root, p_rti, false)? else {
            return Ok(false);
        };
        if sublinks.len() != 2 {
            return Ok(false);
        }
        let owner = if pl.summary.is_null() { pl.irel } else { pl.summary };
        let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
        let nlegs = crate::plan::pb::core::scope_legs_rs(owner.cast(), ord, legs.as_mut_ptr().cast()).unwrap_or(0);
        if nlegs != 1
            || crate::plan::host::scope::summary::spec_pairs_multiset(owner.cast(), ord as u64).map_or(true, |r| r != 0)
        {
            return Ok(false);
        }
        let mut matched: Option<(*mut sift_abi::PgNode, u32, i32, i64)> = None;
        for idx in 0..2 {
            let primary_sub = sublinks[idx];
            let cover_sub = sublinks[1 - idx];
            if !match_single_leg_subquery(primary_sub, legs[0])? {
                continue;
            }
            let (mut cix, mut ckt) = (0u32, 0u32);
            let (mut cord, mut ckey) = (0i32, 0i64);
            if sift_agg_scope_match_union_probe(cover_sub, &mut cix, &mut cord, &mut ckey, &mut ckt, ptr::null_mut()) {
                matched = Some((primary_sub, cix, cord, ckey));
                break;
            }
        }
        let Some((primary_sub, cix, cord, ckey)) = matched else {
            return Ok(false);
        };
        let ops = &*pl.scope.cast::<CSiftScopeOpsPrefix>();
        let lay_ok = if !pl.summary.is_null() {
            ops.derived_layout.is_some_and(|f| f(pl.irel.cast(), pl.summary.cast(), &mut pl.layout))
        } else {
            ops.layout.is_some_and(|f| f(pl.irel.cast(), ord, &mut pl.layout))
        };
        if !lay_ok {
            return Ok(false);
        }
        pl.spec.summary_gen = pl.layout.summary_gen;
        pl.leg = legs[0];
        pl.spec.key_type = cat::tail::attribute_type(u64::from(pl.leg.rel), pl.leg.key as u64)?[0] as u32;
        if !ops.key_codes.is_some_and(|f| f(pl.spec.key_type, pl.spec.key_type)) {
            return Ok(false);
        }
        pl.pairs_query = primary_sub.cast();
        pl.pairs_member_att = cand_d_att;
        pl.once = true;
        pl.spec.has_cover_probe = true;
        pl.spec.has_member_subset = true;
        pl.spec.cover_scope_ix = cix;
        pl.spec.cover_scope_ord = cord;
        pl.spec.cover_key = ckey;
        let fk = fact_attno(cand, pl.layout.member_col)?;
        if !joined_by_member(cand, fk)? {
            return Ok(false);
        }
        Ok(true)
    }
}
