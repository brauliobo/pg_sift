//! Safe Rust driver for scope-key and quiet-dimension CTE classification (`src/agg/plan/cte_scope.c`).

use std::collections::{HashMap, HashSet};

use crate::pg_ast::{
    CTE_MAX_COPIES, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_DEFAULT, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_NODE_SETOP, PG_Q_HAS_AGGS, PG_Q_HAS_CTES, PG_Q_HAS_DISTINCT_ON, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET,
    PG_Q_HAS_ROW_SEC, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS,
    PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_JOIN, PG_RTE_LATERAL,
    PG_RTE_RELATION, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr, find_cte_by_name,
    list_ptrs, rte_at,
};

/// Dimension classification matching `CteDimension` in `src/agg/plan/cte_scope.h`.
pub const CTE_DIMENSION_NONE: u8 = 0;
pub const CTE_DIMENSION_PLAIN: u8 = 1;
pub const CTE_DIMENSION_UNION: u8 = 2;

/// SubLink metadata extracted by the host.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeSublinkInfo {
    pub is_any_or_exists: bool,
    pub subselect: PgPtr,
    pub testexpr: PgPtr,
}

/// Items extracted from a single `Query` level for `reader_query_dimension_raises`.
#[derive(Clone, Debug, Default)]
pub struct DimQueryCheckItems {
    pub sorts_or_derives_raise: bool,
    pub limit_count: PgPtr,
    pub limit_count_raises: bool,
    pub limit_offset: PgPtr,
    pub limit_offset_raises: bool,
    pub rtes: Vec<PgPtr>,
    pub subqueries: Vec<PgPtr>,
    pub leaf_exprs: Vec<PgPtr>,
}

/// Vars and opacity flag extracted from an expression for `reader_dimension_input`.
#[derive(Clone, Debug, Default)]
pub struct DimInputLeaves {
    pub opaque: bool,
    pub vars: Vec<PgPtr>,
}

/// Host callbacks required by `cte_scope_driver`.
pub trait CteScopeHost: PgAstRead {
    fn plain_scope_rel(&mut self, rte: PgPtr) -> Result<bool, Self::Error>;
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, Self::Error>;
    fn query_has_outer_refs(&mut self, q: PgPtr) -> Result<bool, Self::Error>;
    fn query_expr_may_raise(&mut self, owner: PgPtr, node: PgPtr) -> Result<bool, Self::Error>;
    fn cte_query_may_raise(&mut self, node: PgPtr) -> Result<bool, Self::Error>;
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, Self::Error>;
    fn cte_union_all(&mut self, setops: PgPtr) -> Result<bool, Self::Error>;
    fn setop_is_union(&self, setop: PgPtr) -> bool;
    fn sublink_info(&self, sl: PgPtr) -> ScopeSublinkInfo;
    /// Collects direct `SubLink`s inside `node` without entering nested `Query` nodes
    /// (for a `Query`, ignores `rtable` and `cteList`; for an `RTE`, ignores `subquery`).
    fn collect_sublinks(
        &mut self,
        node: PgPtr,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<PgPtr>, Self::Error>;
    /// Checks `check_functions_in_node(..., leader_only_call)` on non-Query/non-SubLink
    /// parts of `node` (`is_query` ignores `rtable` subqueries and `cteList`).
    fn has_leader_only_call(&mut self, node: PgPtr, is_query: bool) -> Result<bool, Self::Error>;
    fn tle_expr_by_resno(&self, tlist: PgPtr, resno: i16) -> PgPtr;
    fn dim_input_leaves(&mut self, expr: PgPtr) -> Result<DimInputLeaves, Self::Error>;
    fn dim_query_check_items(&mut self, q: PgPtr) -> Result<DimQueryCheckItems, Self::Error>;
    fn rte_raises_itself(&mut self, rte: PgPtr) -> Result<bool, Self::Error>;
    fn query_qual_may_raise(&mut self, q: PgPtr, expr: PgPtr) -> Result<bool, Self::Error>;
    fn cte_ancestors(&mut self, top: PgPtr, q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn readers_raise_alike_dim(
        &mut self,
        top: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
        folded_cache: PgPtr,
        independent: &[PgPtr],
    ) -> Result<bool, Self::Error>;
}

fn scope_body_shape<H: CteScopeHost>(h: &H, body: PgPtr) -> bool {
    let qi = h.query_info(body);
    const BAD: u32 = PG_Q_HAS_MOD_CTE
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_ROW_SEC
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_DISTINCT_ON
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_CTES;
    (qi.flags & PG_Q_SELECT) != 0
        && (qi.flags & BAD) == 0
        && !qi.jointree.is_null()
        && h.list_len(qi.rtable) > 0
}

struct ScopeCteWalk<'a> {
    owner: PgPtr,
    name: &'a str,
    stack: Vec<PgPtr>,
    cur_refs: i32,
    twice: bool,
}

fn scope_cte_refs_sublink<H: CteScopeHost>(
    h: &mut H,
    sl: PgPtr,
    w: &mut ScopeCteWalk<'_>,
) -> Result<(), H::Error> {
    if w.twice {
        return Ok(());
    }
    let info = h.sublink_info(sl);
    let sub = if h.node_kind(info.subselect) == PG_NODE_QUERY {
        info.subselect
    } else {
        PgPtr::default()
    };
    let mut own_scan = false;
    if !sub.is_null() {
        for rte in list_ptrs(h, h.query_info(sub).rtable) {
            let ri = h.rte_info(rte);
            if ri.kind == PG_RTE_RELATION && h.rel_scannable(ri.relid)? {
                own_scan = true;
            }
        }
    }
    if !sub.is_null() && !own_scan && info.is_any_or_exists {
        w.stack.insert(0, sl);
        for rte in list_ptrs(h, h.query_info(sub).rtable) {
            let ri = h.rte_info(rte);
            if ri.kind == PG_RTE_CTE
                && (ri.flags & PG_RTE_SELF_REF) == 0
                && ri.ctename == w.name
                && (ri.ctelevelsup as usize) < w.stack.len()
                && w.stack[ri.ctelevelsup as usize] == w.owner
            {
                w.cur_refs += 1;
            }
        }
        if w.cur_refs > 1 {
            w.twice = true;
        }
        w.stack.remove(0);
        return Ok(());
    }
    for nested in h.collect_sublinks(info.testexpr, false, false)? {
        scope_cte_refs_sublink(h, nested, w)?;
        if w.twice {
            return Ok(());
        }
    }
    if !sub.is_null() {
        scope_cte_refs_query(h, sub, w)?;
    }
    Ok(())
}

fn scope_cte_refs_query<H: CteScopeHost>(
    h: &mut H,
    q: PgPtr,
    w: &mut ScopeCteWalk<'_>,
) -> Result<(), H::Error> {
    if q.is_null() || w.twice {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    let saved_refs = w.cur_refs;
    w.cur_refs = 0;
    w.stack.insert(0, q);
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_CTE
            && (ri.flags & PG_RTE_SELF_REF) == 0
            && ri.ctename == w.name
            && (ri.ctelevelsup as usize) < w.stack.len()
            && w.stack[ri.ctelevelsup as usize] == w.owner
        {
            w.cur_refs += 1;
        } else if ri.kind == PG_RTE_SUBQUERY && !ri.subquery.is_null() {
            scope_cte_refs_query(h, ri.subquery, w)?;
        }
        if w.twice {
            break;
        }
    }
    if w.cur_refs > 1 {
        w.twice = true;
    }
    if !w.twice {
        for cte in list_ptrs(h, qi.ctes) {
            let cq = h.cte_info(cte).ctequery;
            if h.node_kind(cq) == PG_NODE_QUERY {
                scope_cte_refs_query(h, cq, w)?;
                if w.twice {
                    break;
                }
            }
        }
    }
    if !w.twice {
        for sl in h.collect_sublinks(q, true, false)? {
            scope_cte_refs_sublink(h, sl, w)?;
            if w.twice {
                break;
            }
        }
    }
    if w.cur_refs > 1 {
        w.twice = true;
    }
    w.stack.remove(0);
    w.cur_refs = saved_refs;
    Ok(())
}

fn unsafe_scope_setop<H: CteScopeHost>(
    h: &mut H,
    n: PgPtr,
    has_union: &mut bool,
) -> Result<bool, H::Error> {
    if n.is_null() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_SETOP {
        if !h.setop_is_union(n) {
            return Ok(true);
        }
        *has_union = true;
        return Ok(
            unsafe_scope_setop(h, ji.a, has_union)? || unsafe_scope_setop(h, ji.b, has_union)?
        );
    }
    Ok(ji.kind != PG_NODE_RANGE_TBL_REF && h.has_leader_only_call(n, false)?)
}

fn unsafe_scope_sublink<H: CteScopeHost>(
    h: &mut H,
    sl: PgPtr,
    relids: &mut HashSet<u32>,
    has_union: &mut bool,
) -> Result<bool, H::Error> {
    let info = h.sublink_info(sl);
    if !info.is_any_or_exists {
        return Ok(true);
    }
    if unsafe_scope_query(h, info.subselect, true, relids, has_union)? {
        return Ok(true);
    }
    if h.has_leader_only_call(info.testexpr, false)? {
        return Ok(true);
    }
    for nested in h.collect_sublinks(info.testexpr, false, false)? {
        if unsafe_scope_sublink(h, nested, relids, has_union)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn unsafe_scope_query<H: CteScopeHost>(
    h: &mut H,
    q: PgPtr,
    scope_filter: bool,
    relids: &mut HashSet<u32>,
    has_union: &mut bool,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    if q.is_null() || !scope_body_shape(h, q) || h.query_has_outer_refs(q)? {
        return Ok(true);
    }
    let qi = h.query_info(q);
    if !qi.setops.is_null() && !scope_filter {
        return Ok(true);
    }
    if !qi.setops.is_null() && unsafe_scope_setop(h, qi.setops, has_union)? {
        return Ok(true);
    }
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_RELATION {
            relids.insert(ri.relid);
            if !h.plain_scope_rel(rte)? {
                return Ok(true);
            }
        } else if (ri.flags & PG_RTE_LATERAL) != 0
            || (ri.kind != PG_RTE_JOIN && ri.kind != PG_RTE_SUBQUERY)
            || (ri.kind == PG_RTE_SUBQUERY
                && unsafe_scope_query(h, ri.subquery, false, relids, has_union)?)
        {
            return Ok(true);
        } else if ri.kind == PG_RTE_JOIN {
            if h.has_leader_only_call(ri.aux, false)? {
                return Ok(true);
            }
            for sl in h.collect_sublinks(rte, false, true)? {
                if unsafe_scope_sublink(h, sl, relids, has_union)? {
                    return Ok(true);
                }
            }
        }
    }
    if h.has_leader_only_call(q, true)? {
        return Ok(true);
    }
    for sl in h.collect_sublinks(q, true, false)? {
        if unsafe_scope_sublink(h, sl, relids, has_union)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Copy, Clone, Debug, Default)]
struct ScopeUse {
    copies: i32,
    dimension: bool,
    fact: bool,
    has_fact: bool,
    paired: bool,
}

impl ScopeUse {
    fn add(&mut self, child: Self) {
        self.copies = (self.copies + child.copies).min(CTE_MAX_COPIES + 1);
        self.dimension |= child.dimension;
        self.fact |= child.fact;
        self.has_fact |= child.has_fact;
        self.paired |= child.paired;
    }
}

struct ScopeReaders<'a> {
    target: PgPtr,
    stack: Vec<PgPtr>,
    dimension_relids: &'a HashSet<u32>,
    memo: HashMap<PgPtr, ScopeUse>,
}

fn scope_rte_use<H: CteScopeHost>(
    h: &mut H,
    rte: PgPtr,
    w: &mut ScopeReaders<'_>,
) -> Result<ScopeUse, H::Error> {
    let ri = h.rte_info(rte);
    if ri.kind == PG_RTE_RELATION {
        let fact = !w.dimension_relids.contains(&ri.relid) && h.rel_scannable(ri.relid)?;
        return Ok(ScopeUse {
            fact,
            has_fact: fact,
            ..ScopeUse::default()
        });
    }
    if ri.kind == PG_RTE_SUBQUERY {
        return scope_query_use(h, ri.subquery, w);
    }
    if ri.kind != PG_RTE_CTE || (ri.flags & PG_RTE_SELF_REF) != 0 {
        return Ok(ScopeUse::default());
    }
    let level = ri.ctelevelsup as usize;
    if level >= w.stack.len() {
        return Ok(ScopeUse::default());
    }
    let owner = w.stack[level];
    let Some((cte, ci)) = find_cte_by_name(h, owner, &ri.ctename) else {
        return Ok(ScopeUse::default());
    };
    if cte == w.target {
        return Ok(ScopeUse {
            copies: 1,
            dimension: true,
            ..ScopeUse::default()
        });
    }
    if let Some(&cached) = w.memo.get(&cte) {
        return Ok(cached);
    }
    let saved = w.stack.clone();
    w.stack = saved[level..].to_vec();
    let mut u = scope_query_use(h, ci.ctequery, w)?;
    w.stack = saved;
    if !h.cte_inlined(cte)? {
        u.dimension = false;
        u.fact = false;
    }
    if ci.recursive && u.copies > 0 {
        u.copies = CTE_MAX_COPIES + 1;
    }
    w.memo.insert(cte, u);
    Ok(u)
}

fn scope_sublink_use<H: CteScopeHost>(
    h: &mut H,
    sl: PgPtr,
    w: &mut ScopeReaders<'_>,
    out: &mut ScopeUse,
) -> Result<(), H::Error> {
    let info = h.sublink_info(sl);
    let mut sub_use = scope_query_use(h, info.subselect, w)?;
    sub_use.dimension &= info.is_any_or_exists;
    sub_use.fact = false;
    out.add(sub_use);
    for nested in h.collect_sublinks(info.testexpr, false, false)? {
        scope_sublink_use(h, nested, w, out)?;
    }
    Ok(())
}

fn scope_query_use<H: CteScopeHost>(
    h: &mut H,
    q: PgPtr,
    w: &mut ScopeReaders<'_>,
) -> Result<ScopeUse, H::Error> {
    h.check_stack_and_int()?;
    let mut u = ScopeUse::default();
    if q.is_null() {
        return Ok(u);
    }
    let qi = h.query_info(q);
    w.stack.insert(0, q);
    for rte in list_ptrs(h, qi.rtable) {
        let ru = scope_rte_use(h, rte, w)?;
        u.add(ru);
        for sl in h.collect_sublinks(rte, false, true)? {
            scope_sublink_use(h, sl, w, &mut u)?;
        }
    }
    for sl in h.collect_sublinks(q, true, false)? {
        scope_sublink_use(h, sl, w, &mut u)?;
    }
    w.stack.remove(0);
    if !qi.setops.is_null() {
        u.dimension &= !u.has_fact && h.cte_union_all(qi.setops)?;
        u.fact = false;
    }
    u.paired |= u.dimension && u.fact;
    Ok(u)
}

fn reader_dimension_var<H: CteScopeHost>(
    h: &mut H,
    vp: PgPtr,
    queries: &[PgPtr],
    dimension: PgPtr,
) -> Result<bool, H::Error> {
    let v = h.var_info(vp);
    let mut level = v.levelsup as usize;
    // IS_SPECIAL_VARNO in PG is >= 65000 (INNER_VAR=65000, OUTER_VAR=65001, INDEX_VAR=65002, ROWID_VAR=65003).
    if level >= queries.len() || v.varno == 0 || v.varno >= 65000 {
        return Ok(true);
    }
    let Some(rte) = rte_at(h, queries[level], v.varno) else {
        return Ok(true);
    };
    let ri = h.rte_info(rte);
    if ri.kind == PG_RTE_RELATION {
        return Ok(false);
    }
    if v.varattno <= 0 {
        return Ok(true);
    }
    let mut sub = PgPtr::default();
    let mut input = PgPtr::default();
    if ri.kind == PG_RTE_CTE && (ri.flags & PG_RTE_SELF_REF) == 0 {
        level += ri.ctelevelsup as usize;
        if level >= queries.len() {
            return Ok(true);
        }
        if let Some((cte, ci)) = find_cte_by_name(h, queries[level], &ri.ctename) {
            if cte == dimension || ci.recursive {
                return Ok(true);
            }
            sub = ci.ctequery;
        }
    } else if ri.kind == PG_RTE_SUBQUERY {
        sub = ri.subquery;
    } else if ri.kind == PG_RTE_JOIN {
        if (v.varattno as usize) > h.list_len(ri.aux) {
            return Ok(true);
        }
        input = h.list_nth(ri.aux, (v.varattno - 1) as usize);
    } else if ri.kind == PG_RTE_FUNCTION {
        input = ri.aux;
    }
    if !sub.is_null() {
        let sqi = h.query_info(sub);
        if sqi.setops.is_null() {
            input = h.tle_expr_by_resno(sqi.tlist, v.varattno);
        }
    }
    if input.is_null() {
        return Ok(true);
    }
    let mut next_queries = Vec::with_capacity(queries.len() - level + usize::from(!sub.is_null()));
    if !sub.is_null() {
        next_queries.push(sub);
    }
    next_queries.extend_from_slice(&queries[level..]);
    reader_dimension_input(h, input, &next_queries, dimension)
}

fn reader_dimension_input<H: CteScopeHost>(
    h: &mut H,
    expr: PgPtr,
    queries: &[PgPtr],
    dimension: PgPtr,
) -> Result<bool, H::Error> {
    if expr.is_null() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let leaves = h.dim_input_leaves(expr)?;
    if leaves.opaque {
        return Ok(true);
    }
    for vp in leaves.vars {
        if reader_dimension_var(h, vp, queries, dimension)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reader_query_dimension_raises<H: CteScopeHost>(
    h: &mut H,
    q: PgPtr,
    queries: &mut Vec<PgPtr>,
    dimension: PgPtr,
    independent: &mut Vec<PgPtr>,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    let items = h.dim_query_check_items(q)?;
    let mut raises = items.sorts_or_derives_raise
        || (items.limit_count_raises
            && reader_dimension_input(h, items.limit_count, queries, dimension)?)
        || (items.limit_offset_raises
            && reader_dimension_input(h, items.limit_offset, queries, dimension)?);
    if !raises {
        for rte in items.rtes {
            if h.rte_raises_itself(rte)? {
                raises = true;
                break;
            }
        }
    }
    if !raises {
        for expr in items.leaf_exprs {
            if reader_dimension_input(h, expr, queries, dimension)?
                && h.query_qual_may_raise(q, expr)?
            {
                raises = true;
                break;
            }
        }
    }
    if !raises {
        for sub in items.subqueries {
            queries.insert(0, sub);
            let sub_raises =
                reader_query_dimension_raises(h, sub, queries, dimension, independent)?;
            queries.remove(0);
            if sub_raises {
                raises = true;
                break;
            }
        }
    }
    if !raises {
        independent.push(q);
    }
    Ok(raises)
}

fn quiet_dimension_readers<H: CteScopeHost>(
    h: &mut H,
    top: PgPtr,
    owner: PgPtr,
    cte: PgPtr,
    safe_queries: PgPtr,
    folded_cache: PgPtr,
) -> Result<bool, H::Error> {
    let mut independent = Vec::new();
    let mut seen = HashSet::new();
    for q in list_ptrs(h, safe_queries) {
        let mut queries = h.cte_ancestors(top, q)?;
        let mut local_indep = Vec::new();
        if !reader_query_dimension_raises(h, q, &mut queries, cte, &mut local_indep)? {
            for iq in local_indep {
                if seen.insert(iq) {
                    independent.push(iq);
                }
            }
        }
    }
    h.readers_raise_alike_dim(top, owner, cte, folded_cache, &independent)
}

/// Public entry for `sift_cte_scope_key`.
pub fn run_cte_scope_key<H: CteScopeHost>(
    h: &mut H,
    cte: PgPtr,
    owner: PgPtr,
    top: PgPtr,
    safe_queries: PgPtr,
    folded_cache: PgPtr,
) -> Result<bool, H::Error> {
    let ci = h.cte_info(cte);
    if ci.recursive
        || ci.mat != PG_CTE_MAT_DEFAULT
        || ci.refcount <= 1
        || ci.refcount > CTE_MAX_COPIES
    {
        return Ok(false);
    }
    let body = ci.ctequery;
    let bqi = h.query_info(body);
    if (bqi.flags & (PG_Q_HAS_SUBLINKS | PG_Q_HAS_SETOPS)) != 0 || !scope_body_shape(h, body) {
        return Ok(false);
    }
    if h.query_has_outer_refs(body)?
        || h.contain_volatile(body)?
        || h.query_expr_may_raise(owner, body)?
    {
        return Ok(false);
    }
    for rte in list_ptrs(h, bqi.rtable) {
        if h.rte_info(rte).kind != PG_RTE_RELATION || !h.plain_scope_rel(rte)? {
            return Ok(false);
        }
    }
    let mut walk = ScopeCteWalk {
        owner,
        name: &ci.name,
        stack: Vec::new(),
        cur_refs: 0,
        twice: false,
    };
    scope_cte_refs_query(h, top, &mut walk)?;
    if walk.twice {
        return Ok(false);
    }
    quiet_dimension_readers(h, top, owner, cte, safe_queries, folded_cache)
}

/// Public entry for `sift_cte_dimension_candidate`.
pub fn run_cte_dimension_candidate<H: CteScopeHost>(
    h: &mut H,
    cte: PgPtr,
    top: PgPtr,
) -> Result<u8, H::Error> {
    let ci = h.cte_info(cte);
    let body = ci.ctequery;
    let bqi = h.query_info(body);
    let mat_ok = ci.mat == PG_CTE_MAT_ALWAYS
        || (ci.mat == PG_CTE_MAT_DEFAULT
            && ci.refcount > 1
            && (bqi.flags & PG_Q_HAS_SUBLINKS) != 0);
    if ci.recursive || ci.refcount < 1 || ci.refcount > CTE_MAX_COPIES || !mat_ok {
        return Ok(CTE_DIMENSION_NONE);
    }
    let mut relids = HashSet::new();
    let mut has_union = false;
    if unsafe_scope_query(h, body, false, &mut relids, &mut has_union)?
        || h.contain_volatile(body)?
        || h.cte_query_may_raise(body)?
    {
        return Ok(CTE_DIMENSION_NONE);
    }
    let mut readers = ScopeReaders {
        target: cte,
        stack: Vec::new(),
        dimension_relids: &relids,
        memo: HashMap::new(),
    };
    let u = scope_query_use(h, top, &mut readers)?;
    if !u.paired || u.copies > CTE_MAX_COPIES {
        return Ok(CTE_DIMENSION_NONE);
    }
    Ok(if has_union {
        CTE_DIMENSION_UNION
    } else {
        CTE_DIMENSION_PLAIN
    })
}

/// Public entry for `sift_cte_quiet_dimension`.
pub fn run_cte_quiet_dimension<H: CteScopeHost>(
    h: &mut H,
    cte: PgPtr,
    top: PgPtr,
    owner: PgPtr,
    safe_queries: PgPtr,
    folded_cache: PgPtr,
) -> Result<u8, H::Error> {
    let kind = run_cte_dimension_candidate(h, cte, top)?;
    if kind != CTE_DIMENSION_NONE
        && quiet_dimension_readers(h, top, owner, cte, safe_queries, folded_cache)?
    {
        Ok(kind)
    } else {
        Ok(CTE_DIMENSION_NONE)
    }
}
