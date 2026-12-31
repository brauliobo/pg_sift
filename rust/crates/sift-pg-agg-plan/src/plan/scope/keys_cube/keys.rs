use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use crate::plan::abi::scope::{CSiftScopeLeg, ScopePlan};
use crate::plan::pb::backend::query::catalog_oids;
use crate::plan::scope::match_driver::{match_two_paths, open_legs, single_pairs};
use crate::plan::scope::matching::pairs::{cte_query, plain_table};
use crate::plan::scope::matching::{key_clause, plain_rel_rte};
use crate::plan::scope::periods::{is_int_eq_op, is_int_type};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf;
use crate::plan::scope::pg_leaf::{PgScopeHost, copy_obj, expr_eq, list_len, list_nth, p2u, raw, rte_fetch, u2p};
use crate::plan::scope::plan_path::fact_attno;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planning::planning;
use sift_pg_sys::Node;
use sift_pg_sys::pg::IndexOptInfo;
use sift_vec::scope_plan::route_engine::run_route_match_query;
/* ---- Route-match engine (`agg_plan_scope_a.c`) ---- */
pub fn rm_ext(
    legs_ptr: *mut CSiftScopeLeg,
    op: u32,
    a: *mut sift_abi::PgNode,
    b: u64,
    c: i32,
    _in_u64: &[u64],
    in_i32: &[i32],
    _: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            101 | 102 | 104 | 105 | 106 => {
                let mut k = 0u64;
                out[0] = match op {
                    101 => u64::from(is_int_eq_op((a) as usize as u64)?),
                    102 => u64::from(plain_rel_rte(a, c, b as u32)?),
                    104 => u64::from(key_clause((a) as usize as u64, c, in_i32[0] as i16, &mut k)?),
                    105 => u64::from((scope_pg::query_features(a)?.0 & 8) != 0 || nodes::query_reads_rls(a)? != 0),
                    _ => match_two_paths(a, &*u2p(b), true)?.map_or(0, |q| p2u(q)),
                };
                out[1] = k;
            }
            103 => {
                let mut all = true;
                for item_a in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(a.cast()) {
                    let cp = copy_obj(item_a as usize as u64)?;
                    let _ = cat::change_vars(cp, 1, c as u64)?;
                    let mut found = false;
                    for item in crate::plan::scope::pg_leaf::list_ptrs(b) {
                        if expr_eq(crate::pg::node_ptr(item), crate::pg::node_ptr(cp))? {
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        all = false;
                        break;
                    }
                }
                out[0] = u64::from(all);
            }
            107 => {
                let leg = &*a.cast::<CSiftScopeLeg>();
                out[0] = u64::from(leg.rel);
                out[1] = (leg.member as u16 as u64) | ((leg.key as u16 as u64) << 16);
                out[2] = (leg.pred) as usize as u64;
            }
            108 => {
                let r0 = scope_pg::range_entry(a)?.0;
                if (r0 & 0xF) != 6 {
                    out[0] = 0;
                } else {
                    let r2 = scope_pg::range_details(a)?;
                    let jtype = (r2.0 >> 8) as u32;
                    let av = r2.3;
                    if jtype != 0 || c > list_len(av)? {
                        out[0] = 1;
                    } else {
                        out[0] = 2;
                        out[1] = list_nth(av, c - 1)?;
                    }
                }
            }
            109 => {
                let q0 = scope_pg::query_shape(a)?;
                let q1 = scope_pg::query_clauses(a)?;
                let q2 = scope_pg::query_features(a)?;
                let base_ok = (q0[0] & 1) != 0
                    && (q2.0 & 8) == 0
                    && nodes::query_reads_rls(a)? == 0
                    && q1.0.is_null()
                    && q0[2] != 0;
                let agg_ok = c == 0 || ((q2.0 & 1) == 0 && q2.1 == 0 && q2.2 == 0 && q1.2.is_null());
                out[0] = u64::from(base_ok && agg_ok);
            }
            110 => {
                let p = &mut *a.cast::<ScopePlan<'_>>();
                let nlegs =
                    crate::plan::host::scope::summary::scope_legs(p.owner().cast(), c as u64, legs_ptr.cast())? as i32;
                let rte = if p.pairs.is_none() {
                    core::ptr::null_mut::<sift_abi::PgNode>()
                } else {
                    (rte_fetch(p.root.as_ptr().cast(), scope_pg::relation_base(raw(p.pairs))?.0 as u32)?).cast()
                };
                if p.route
                    && p.pairs.is_some()
                    && p.pairs_raw.is_some()
                    && nlegs > 0
                    && !rte.is_null()
                    && ((scope_pg::range_entry(rte.cast())?.0 & 0xF) == 2
                        || !cte_query(p.root.as_ptr().cast(), rte.cast())?.is_null())
                    && single_pairs(p, c)?
                {
                    if p.read_layout(c)? && fact_attno(p, p.layout.member_col)? == in_i32[0] as i16 {
                        let leg0 = &*legs_ptr;
                        let kt = cat::tail::attribute_type(u64::from(leg0.rel), leg0.key as u64)?[0] as u32;
                        if is_int_type(kt) && p.finds_key(kt, kt)? {
                            out[0] = 1;
                            out[1] = p2u(raw::<_, Node>(p.pairs_raw));
                            out[2] = (legs_ptr.cast::<c_void>()) as usize as u64;
                            out[3] = nlegs as u64;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn route_match_query<'p>(
    p: &mut ScopePlan<'p>,
    ord: i32,
    fact_att: i16,
    pairs_att: i16,
) -> Result<Option<PgRef<'p, Node>>, SiftError> {
    let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    let legs_ptr = legs.as_mut_ptr();
    let _ext =
        PgScopeHost::bind(|op, a, b, c, iu, ii, ib| rm_ext(legs_ptr, op, crate::pg::node_ptr(a), b, c, iu, ii, ib));
    let h = PgScopeHost::new(&_ext);
    let keys = run_route_match_query(&h, ptr::from_mut(p) as usize as u64, ord, fact_att, pairs_att)?;
    // SAFETY: the keys are a live node of the query.
    Ok(keys.and_then(|keys| unsafe { PgRef::from_raw(u2p(keys)) }))
}
pub fn route_member_matches(
    pl: &mut ScopePlan<'_>,
    dim: *const sift_abi::PgNode,
    fact_att: i16,
) -> Result<Option<c_int>, SiftError> {
    pl.open()?;
    let n = pl.scopes()?;
    let mut found = None;
    for o in 0..n {
        if !pl.read_layout(o)? || fact_attno(pl, pl.layout.member_col)? != fact_att || !single_pairs(pl, o)? {
            continue;
        }
        let (legs, nlegs) = open_legs(pl, o)?;
        let mut has_dim = false;
        if nlegs > 0 && !dim.is_null() && legs[0].rel != 0 {
            let drelids = scope_pg::relation_shape(dim.cast_mut())?.1;
            for r in crate::plan::scope::pg_leaf::bms_members(drelids) {
                let rte = rte_fetch(pl.root.as_ptr().cast(), r as u32)?;
                if (scope_pg::range_entry(rte)?.0 & 0xF) == 5 && scope_pg::range_relation(rte)?.0 as u32 == legs[0].rel
                {
                    has_dim = true;
                }
            }
        }
        if !has_dim {
            found = Some(o);
            break;
        }
    }
    pl.close()?;
    Ok(found)
}
/// Tries the scopes of `index`, or of the table, and then, with `summaries`, those of the summary indexes. Gives
/// what `routed` finds first and the summary that holds it.
pub fn route_find<'p, T>(
    plan: &mut ScopePlan<'p>,
    fact_att: i16,
    summaries: bool,
    mut routed: impl FnMut(&mut ScopePlan<'p>) -> Result<Option<T>, SiftError>,
) -> Result<Option<(T, u32)>, SiftError> {
    let index = plan.index;
    if let Some(index) = index
        && plan.index_usable(index)?
        && let Some(found) = routed(plan)?
    {
        return Ok(Some((found, 0)));
    }
    let candidates = summaries.then(|| plan.fact.indexlist().of::<IndexOptInfo>()).into_iter().flatten();
    for summary in candidates {
        if holds_fact_column(summary, fact_att)
            && plan.take_index(plan.fact, summary)?
            && raw::<_, IndexOptInfo>(plan.index) == raw(index)
            && let Some(found) = routed(plan)?
        {
            return Ok(Some((found, summary.indexoid())));
        }
    }
    Ok(None)
}
/// Whether the summary index reads `fact_att` first, or does not name what it reads.
fn holds_fact_column(summary: PgRef<'_, IndexOptInfo>, fact_att: i16) -> bool {
    let first = summary.key_columns().iter().next().filter(|_| summary.nkeycolumns() > 0);
    u64::from(summary.relam()) == catalog_oids().scope_am && first.is_none_or(|att| att == 0 || att == fact_att.into())
}
/// The first `cap` scopes, each with its summary index or 0, that list the rows of the fact table of `plan` by
/// `fact_att`.
pub fn route_members(
    plan: &ScopePlan<'_>,
    dim: *mut sift_abi::PgNode,
    fact_att: i16,
    cap: usize,
) -> Result<Vec<(c_int, u32)>, SiftError> {
    let (root, fact) = (plan.root.as_ptr().cast(), plan.fact.as_ptr().cast());
    let table = (pg_leaf::guc_snapshot()?.0 & 1) != 0
        && (scope_pg::relation_shape(fact)?.0 & 1) != 0
        && plain_table(rte_fetch(root, plan.fact.relid())?)?;
    if !table {
        return Ok(Vec::new());
    }
    if !dim.is_null() {
        let d0 = scope_pg::relation_base(dim)?;
        let d3 = scope_pg::relation_shape(dim)?;
        if (d3.0 & 1) != 0 && d0.1 == 0 && (scope_pg::range_entry(rte_fetch(root, d0.0 as u32)?)?.0 & 0xF) == 5 {
            return Ok(Vec::new());
        }
    }
    let mut routes = Vec::new();
    let mut fresh = *plan;
    fresh.route = true;
    if let Some(index) = plan.index {
        let mut own = fresh;
        if own.index_usable(index)?
            && let Some(ord) = route_member_matches(&mut own, dim, fact_att)?
        {
            routes.push((ord, 0));
        }
    }
    for summary in plan.fact.indexlist().of::<IndexOptInfo>() {
        if routes.len() >= cap {
            break;
        }
        let mut candidate = fresh;
        if holds_fact_column(summary, fact_att)
            && candidate.take_index(plan.fact, summary)?
            && raw::<_, IndexOptInfo>(candidate.index) == raw(plan.index)
            && let Some(ord) = route_member_matches(&mut candidate, dim, fact_att)?
        {
            routes.push((ord, summary.indexoid()));
        }
    }
    Ok(routes)
}
/// The first scope, with its summary index or 0, that lists the rows of `fact` by `fact_att`.
///
/// # Safety
/// Call in a hook of the planner for `root`, with its relations and an index of `fact`, or null for the table.
pub unsafe fn scope_route_member(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    [fact, dim]: [*mut HostRelOptInfo; 2],
    index: *mut HostIndexOptInfo,
    fact_att: i16,
) -> Result<Option<(c_int, u32)>, SiftError> {
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |query| {
            let Some(fact) = query.given(fact.cast()) else {
                return Ok(None);
            };
            let mut plan = ScopePlan::new(ops, query.root(), fact);
            plan.index = query.given(index.cast());
            Ok(route_members(&plan, dim.cast(), fact_att, 1)?.first().copied())
        })
    }
}
