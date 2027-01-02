//! Safe Rust driver for CTE materialization and competing-index policy (`src/agg/plan/cte_policy.c`).

use sift_abi::hash::FxBuildHasher;
use std::collections::{HashMap, HashSet};
type FxMap<K, V> = HashMap<K, V, FxBuildHasher>;
type FxSet<K> = HashSet<K, FxBuildHasher>;

use crate::pg_ast::{
    CTE_MAX_COPIES, PG_CTE_MAT_DEFAULT, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_Q_HAS_AGGS, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET,
    PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_FUNCTION,
    PG_RTE_JOIN, PG_RTE_LATERAL, PG_RTE_RELATION, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgVarInfo, QueryTree,
};

/// Lead column summary of non-Sift valid indexes on one fact relation.
#[derive(Clone, Debug, Default)]
pub struct RelIndexLeads {
    pub has_expr_index: bool,
    pub lead_attnos: Vec<i16>,
}

/// Host callbacks required by `cte_policy_driver`.
pub trait CtePolicyHost: QueryTree<Node: Eq + std::hash::Hash> {
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, Self::Error>;
    fn collect_agg_fact_oids(&mut self, stmt: Self::Node) -> Result<Vec<u32>, Self::Error>;
    fn rel_competing_index_leads(&mut self, relid: u32) -> Result<RelIndexLeads, Self::Error>;
    fn collect_expr_vars(&mut self, expr: Self::Node) -> Result<Vec<PgVarInfo>, Self::Error>;
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DimCteUse {
    pub copies: i32,
    pub has_target: bool,
    pub has_other_scan: bool,
    pub has_lateral: bool,
    pub solo: bool,
}

impl DimCteUse {
    fn merge(&mut self, src: Self) {
        if !src.has_target {
            return;
        }
        self.copies = self.copies.saturating_add(src.copies).min(CTE_MAX_COPIES + 1);
        self.has_target = true;
        self.has_other_scan |= src.has_other_scan;
        self.has_lateral |= src.has_lateral;
        self.solo |= src.solo;
    }

    fn keep_shared(self) -> bool {
        self.has_target && !self.solo && self.has_other_scan && self.has_lateral && self.copies >= 2
    }
}

struct DimCteWalk<'a, N> {
    target: N,
    target_relids: &'a FxSet<u32>,
    stack: Vec<N>,
    seen: FxMap<N, DimCteUse>,
}

fn dim_cte_query_use<H: CtePolicyHost>(
    h: &mut H,
    q: H::Node,
    w: &mut DimCteWalk<'_, H::Node>,
) -> Result<DimCteUse, H::Error> {
    let mut u = DimCteUse::default();

    h.check_stack_and_int()?;
    let mut local_other_scan = false;
    let mut local_lateral = false;
    let mut local_target_refs = 0i32;

    w.stack.insert(0, q);
    for rte in h.cells(h.query_info(q).rtable).flatten() {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_RELATION {
            if !w.target_relids.contains(&ri.relid) && h.rel_scannable(ri.relid)? {
                local_other_scan = true;
            }
        } else if ri.kind == PG_RTE_FUNCTION {
            if (ri.flags & PG_RTE_LATERAL) != 0 {
                local_lateral = true;
            }
        } else if let (PG_RTE_SUBQUERY, Some(subquery)) = (ri.kind, ri.subquery) {
            if (ri.flags & PG_RTE_LATERAL) != 0 {
                local_lateral = true;
            }
            let sub = dim_cte_query_use(h, subquery, w)?;
            u.merge(sub);
        } else if ri.kind == PG_RTE_CTE
            && (ri.flags & PG_RTE_SELF_REF) == 0
            && (ri.ctelevelsup as usize) < w.stack.len()
        {
            let owner = w.stack[ri.ctelevelsup as usize];
            if let Some((cte, ci)) = h.find_cte(owner, &ri.ctename) {
                if cte == w.target {
                    local_target_refs += 1;
                } else if !ci.recursive
                    && let Some(body) = ci.ctequery.filter(|&n| h.node_kind(n) == PG_NODE_QUERY)
                {
                    let sub = if let Some(&cached) = w.seen.get(&cte) {
                        cached
                    } else {
                        let saved = w.stack.clone();
                        w.stack = saved[ri.ctelevelsup as usize..].to_vec();
                        let computed = dim_cte_query_use(h, body, w)?;
                        w.stack = saved;
                        w.seen.insert(cte, computed);
                        computed
                    };
                    u.merge(sub);
                }
            }
        }
    }
    w.stack.remove(0);

    if local_target_refs > 0 {
        u.copies = (u.copies + local_target_refs).min(CTE_MAX_COPIES + 1);
        u.has_target = true;
        if local_other_scan {
            u.has_other_scan = true;
        } else {
            u.solo = true;
        }
    }
    if u.has_target {
        u.has_other_scan |= local_other_scan;
        u.has_lateral |= local_lateral;
    }
    Ok(u)
}

/// Public entry for `sift_cte_keep_shared_non_scope_dim`.
pub fn run_keep_shared_non_scope_dim<H: CtePolicyHost>(
    h: &mut H,
    cte: H::Node,
    top: H::Node,
    scope_only: bool,
    raises: bool,
    raises_below: bool,
) -> Result<bool, H::Error> {
    let ci = h.cte_info(cte);
    let Some(body) = ci.ctequery else { return Ok(false) };
    let bqi = h.query_info(body);
    const BAD: u32 = PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET;
    if scope_only
        || ci.recursive
        || ci.mat != PG_CTE_MAT_DEFAULT
        || raises
        || raises_below
        || (bqi.flags & PG_Q_SELECT) == 0
        || (bqi.flags & BAD) != 0
        || h.contain_volatile(body)?
    {
        return Ok(false);
    }
    let mut relids: FxSet<u32> = HashSet::default();
    let mut nrels = 0usize;
    for rte in h.cells(bqi.rtable).flatten() {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_RELATION {
            nrels += 1;
            relids.insert(ri.relid);
        } else if ri.kind != PG_RTE_JOIN {
            return Ok(false);
        }
    }
    if nrels < 2 {
        return Ok(false);
    }
    let mut walk = DimCteWalk { target: cte, target_relids: &relids, stack: Vec::new(), seen: HashMap::default() };
    let u = dim_cte_query_use(h, top, &mut walk)?;
    Ok(u.keep_shared())
}

fn collect_fact_qual_vars<H: CtePolicyHost>(
    h: &mut H,
    expr: Option<H::Node>,
    fact_oid: u32,
    queries: &[H::Node],
    attnos: &mut FxSet<i16>,
) -> Result<(), H::Error> {
    let Some(expr) = expr else { return Ok(()) };
    for v in h.collect_expr_vars(expr)? {
        let depth = queries.len();
        if v.varattno > 0 && (v.levelsup as usize) < depth {
            let q = queries[depth - 1 - (v.levelsup as usize)];
            if let Some(rte) = h.rte_at(q, v.varno) {
                let ri = h.rte_info(rte);
                if ri.kind == PG_RTE_RELATION && ri.relid == fact_oid {
                    attnos.insert(v.varattno);
                }
            }
        }
    }
    Ok(())
}

fn walk_fact_jointree<H: CtePolicyHost>(
    h: &mut H,
    node: Option<H::Node>,
    fact_oid: u32,
    queries: &mut Vec<H::Node>,
    attnos: &mut FxSet<i16>,
) -> Result<(), H::Error> {
    let Some(node) = node else { return Ok(()) };
    h.check_stack_and_int()?;
    let ji = h.join_info(node);
    if ji.kind == PG_NODE_FROM_EXPR {
        collect_fact_qual_vars(h, ji.quals, fact_oid, queries, attnos)?;
        for item in h.cells(h.from_items(node)) {
            walk_fact_jointree(h, item, fact_oid, queries, attnos)?;
        }
    } else if ji.kind == PG_NODE_JOIN_EXPR {
        collect_fact_qual_vars(h, ji.quals, fact_oid, queries, attnos)?;
        walk_fact_jointree(h, ji.a, fact_oid, queries, attnos)?;
        walk_fact_jointree(h, ji.b, fact_oid, queries, attnos)?;
    } else if ji.kind == PG_NODE_RANGE_TBL_REF {
        return Ok(());
    }
    Ok(())
}

fn walk_fact_quals_query<H: CtePolicyHost>(
    h: &mut H,
    q: H::Node,
    fact_oid: u32,
    queries: &mut Vec<H::Node>,
    attnos: &mut FxSet<i16>,
) -> Result<(), H::Error> {
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    queries.push(q);
    walk_fact_jointree(h, qi.jointree, fact_oid, queries, attnos)?;
    for child in h.children(q)? {
        walk_fact_quals_query(h, child, fact_oid, queries, attnos)?;
    }
    queries.pop();
    Ok(())
}

/// Public entry for `sift_cte_fact_has_competing_index`.
pub fn run_fact_has_competing_index<H: CtePolicyHost>(
    h: &mut H,
    stmt: H::Node,
    parse: Option<H::Node>,
) -> Result<bool, H::Error> {
    let oids = h.collect_agg_fact_oids(stmt)?;
    if oids.is_empty() {
        return Ok(true);
    }
    for relid in oids {
        let leads = h.rel_competing_index_leads(relid)?;
        if leads.has_expr_index {
            return Ok(true);
        }
        if leads.lead_attnos.is_empty() {
            continue;
        }
        let mut queries = Vec::new();
        let mut attnos: FxSet<i16> = HashSet::default();
        if let Some(parse) = parse {
            walk_fact_quals_query(h, parse, relid, &mut queries, &mut attnos)?;
        }
        if leads.lead_attnos.iter().any(|a| attnos.contains(a)) {
            return Ok(true);
        }
    }
    Ok(false)
}
