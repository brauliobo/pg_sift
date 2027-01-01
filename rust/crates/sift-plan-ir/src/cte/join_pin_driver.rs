//! Safe Rust driver for FULL JOIN input origin pinning (`src/agg/plan/cte_join_pin.c`).

use crate::pg_ast::{
    AstResult, Node, Nodes, PG_JOIN_FULL, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_QUERY, PG_RTE_CTE,
    PG_RTE_LATERAL, PG_RTE_RELATION, PG_RTE_SEC_BARRIER, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead,
    Predicate, find_cte_by_name, sub_queries,
};

/// Prefix stored in planner-only `Alias.aliasname` tags (`ORIGIN_PREFIX` in `cte_join_pin.c`).
pub const ORIGIN_PREFIX: &str = "pg_sift full join input origin (planner metadata, never an SQL identifier) ";

/// Parses a tagged `Alias.aliasname` into its scan origin ID, or `-1` if untagged.
pub fn parse_scan_origin_id(aliasname: &str) -> i32 {
    let Some(rest) = aliasname.strip_prefix(ORIGIN_PREFIX) else {
        return -1;
    };
    let s = rest.trim_start();
    let (neg, digits) = if let Some(d) = s.strip_prefix('-') {
        (true, d)
    } else if let Some(d) = s.strip_prefix('+') {
        (false, d)
    } else {
        (false, s)
    };
    let mut val: i64 = 0;
    for b in digits.bytes() {
        if !b.is_ascii_digit() {
            break;
        }
        val = val.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    let signed = if neg { -val } else { val };
    signed.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Formats a scan origin tag name for `id`.
pub fn format_scan_origin_tag(id: i32) -> String {
    format!("{ORIGIN_PREFIX}{id}")
}

/// `SubLink` fields extracted for origin discovery.
#[derive(Copy, Clone, Debug, Default)]
pub struct PinSublinkInfo<N> {
    pub is_any: bool,
    pub subselect: N,
    pub testexpr: N,
}

/// Fields extracted from an existing `ScanOrigin` for `same_rte`.
#[derive(Clone, Debug, Default)]
pub struct PinOriginSnap<N> {
    pub id: i32,
    pub rte: N,
    pub cte_owner: N,
    pub ancestors_len: usize,
}

/// Alias fields extracted from a `RangeTblEntry`.
#[derive(Clone, Debug, Default)]
pub struct PinRteAliasInfo<N> {
    pub eref_aliasname: String,
    pub alias_ptr: N,
    pub alias_name: String,
}

/// Host callbacks required by `cte_join_pin_driver`.
pub trait CteJoinPinHost: PgAstRead {
    fn alloc_origins(&mut self) -> AstResult<Self, Node<Self>>;
    fn query_id(&self, q: Node<Self>) -> i64;
    fn set_query_id(&mut self, q: Node<Self>, qid: i64) -> AstResult<Self, ()>;
    fn body_raises_non_union(&mut self, q: Node<Self>, ancestors: &[Node<Self>]) -> Predicate<Self>;
    fn union_shell_raises(&mut self, q: Node<Self>) -> Predicate<Self>;
    fn body_exact_bounded(&mut self, top: Node<Self>, parents_top: &[Node<Self>], cte: Node<Self>) -> Predicate<Self>;
    fn series_nonempty(&mut self, body: Node<Self>, outer: &[Node<Self>]) -> Predicate<Self>;
    fn origins_find_or_add_cte(&mut self, origins: Node<Self>, cte: Node<Self>) -> AstResult<Self, (i32, bool)>;
    fn origins_mark_cte_flag(&mut self, origins: Node<Self>, id: i32, raising: bool) -> AstResult<Self, ()>;
    fn origins_add_scan(
        &mut self,
        origins: Node<Self>,
        rte: Node<Self>,
        cte: Node<Self>,
        cte_id: i32,
    ) -> AstResult<Self, i32>;
    fn origins_reserve_query(&mut self, origins: Node<Self>) -> AstResult<Self, i32>;
    fn origins_set_query_scans(
        &mut self,
        origins: Node<Self>,
        id: i32,
        scans: Vec<PinOriginSnap<Node<Self>>>,
    ) -> AstResult<Self, ()>;
    fn origins_query_scans(&self, origins: Node<Self>, id: i32) -> Vec<PinOriginSnap<Node<Self>>>;
    fn origins_mark_quiet_lookup(&mut self, origins: Node<Self>, scan_id: i32) -> AstResult<Self, ()>;
    fn sublink_info(&self, sl: Node<Self>) -> PinSublinkInfo<Node<Self>>;
    fn collect_sublinks(&mut self, node: Node<Self>, is_query: bool) -> AstResult<Self, Nodes<Self>>;
    fn sublink_is_quiet_lookup(&mut self, sl: Node<Self>, stack: &[Node<Self>]) -> Predicate<Self>;
    fn rte_alias_info(&self, rte: Node<Self>) -> PinRteAliasInfo<Node<Self>>;
    fn set_rte_origin_tag(&mut self, rte: Node<Self>, tag: &str) -> AstResult<Self, ()>;
    fn stmt_rtable(&self, stmt: Node<Self>) -> Node<Self>;
    fn restore_rte_from_origin(&mut self, rte: Node<Self>, origins: Node<Self>, id: i32) -> AstResult<Self, ()>;
}

fn from_has_full_join<H: CteJoinPinHost>(h: &mut H, node: Node<H>) -> Predicate<H> {
    if node.is_none() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let ji = h.join_info(node);
    if ji.kind == PG_NODE_JOIN_EXPR {
        if ji.jtype == PG_JOIN_FULL {
            return Ok(true);
        }
        return Ok(from_has_full_join(h, ji.a)? || from_has_full_join(h, ji.b)?);
    }
    if ji.kind == PG_NODE_FROM_EXPR {
        for item in h.list_items(ji.a) {
            if from_has_full_join(h, item)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn query_has_full_join<H: CteJoinPinHost>(h: &mut H, q: Node<H>) -> Predicate<H> {
    if q.is_none() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    if from_has_full_join(h, qi.jointree)? {
        return Ok(true);
    }
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY && query_has_full_join(h, ri.subquery)? {
            return Ok(true);
        }
    }
    for cte in h.list_items(qi.ctes) {
        let cq = h.cte_info(cte).ctequery;
        if h.node_kind(cq) == PG_NODE_QUERY && query_has_full_join(h, cq)? {
            return Ok(true);
        }
    }
    for sl in h.collect_sublinks(q, true)? {
        if sublink_has_full_join(h, sl)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sublink_has_full_join<H: CteJoinPinHost>(h: &mut H, sl: Node<H>) -> Predicate<H> {
    let info = h.sublink_info(sl);
    if h.node_kind(info.subselect) == PG_NODE_QUERY && query_has_full_join(h, info.subselect)? {
        return Ok(true);
    }
    for nested in h.collect_sublinks(info.testexpr, false)? {
        if sublink_has_full_join(h, nested)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn cte_body_raises<H: CteJoinPinHost>(h: &mut H, q: Node<H>, ancestors: &[Node<H>]) -> Predicate<H> {
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    if qi.setops.is_none() || !crate::cte::read_eval_driver::run_cte_union_all(h, qi.setops)? {
        return h.body_raises_non_union(q, ancestors);
    }
    if h.union_shell_raises(q)? {
        return Ok(true);
    }
    let mut outer = Vec::with_capacity(ancestors.len() + 1);
    outer.push(q);
    outer.extend_from_slice(ancestors);
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind != PG_RTE_SUBQUERY
            || (ri.flags & (PG_RTE_SEC_BARRIER | PG_RTE_SEC_QUALS)) != 0
            || cte_body_raises(h, ri.subquery, &outer)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn cte_origin<H: CteJoinPinHost>(
    h: &mut H,
    origins: Node<H>,
    cte: Node<H>,
    owner_index: usize,
    stack: &[Node<H>],
) -> AstResult<H, i32> {
    let (id, existed) = h.origins_find_or_add_cte(origins, cte)?;
    if existed {
        return Ok(id);
    }
    let body = h.cte_info(cte).ctequery;
    let outer: Nodes<H> = stack[..=owner_index].iter().rev().copied().collect();
    if cte_body_raises(h, body, &outer)? {
        let top = stack.first().copied().unwrap_or_default();
        let parents_top = &stack[..owner_index];
        if top.is_none() || !h.body_exact_bounded(top, parents_top, cte)? {
            h.origins_mark_cte_flag(origins, id, true)?;
        }
    } else if h.series_nonempty(body, &outer)? {
        h.origins_mark_cte_flag(origins, id, false)?;
    }
    Ok(id)
}

fn scan_description<H: CteJoinPinHost>(
    h: &mut H,
    rte: Node<H>,
    origins: Node<H>,
    stack: &[Node<H>],
) -> AstResult<H, PinOriginSnap<Node<H>>> {
    let ri = h.rte_info(rte);
    let mut cte_ptr = None;
    let mut cte_owner = None;
    let mut ancestors_len = 0;
    let mut cte_id = 0i32;

    if ri.kind == PG_RTE_CTE && (ri.flags & PG_RTE_SELF_REF) == 0 {
        let at = stack.len() as isize - 1 - (ri.ctelevelsup as isize);
        if at >= 0 {
            let atu = at as usize;
            let owner = stack[atu];
            if let Some((cte, _)) = find_cte_by_name(h, owner, &ri.ctename) {
                cte_ptr = cte;
                cte_owner = owner;
                ancestors_len = atu + 1;
                cte_id = cte_origin(h, origins, cte, atu, stack)?;
            }
        }
    }
    let id = h.origins_add_scan(origins, rte, cte_ptr, cte_id)?;
    Ok(PinOriginSnap { id, rte, cte_owner, ancestors_len })
}

fn describe_sublink<H: CteJoinPinHost>(
    h: &mut H,
    sl: Node<H>,
    origins: Node<H>,
    stack: &mut Nodes<H>,
    next_qid: &mut i32,
) -> AstResult<H, ()> {
    let info = h.sublink_info(sl);
    for nested in h.collect_sublinks(info.testexpr, false)? {
        describe_sublink(h, nested, origins, stack, next_qid)?;
    }
    let sub_id = *next_qid;
    if h.node_kind(info.subselect) == PG_NODE_QUERY {
        describe_query(h, info.subselect, origins, stack, next_qid)?;
    }
    if info.is_any && h.sublink_is_quiet_lookup(sl, stack)? {
        for snap in h.origins_query_scans(origins, sub_id) {
            h.origins_mark_quiet_lookup(origins, snap.id)?;
        }
    }
    Ok(())
}

fn describe_query<H: CteJoinPinHost>(
    h: &mut H,
    q: Node<H>,
    origins: Node<H>,
    stack: &mut Nodes<H>,
    next_qid: &mut i32,
) -> AstResult<H, ()> {
    if q.is_none() {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let id = h.origins_reserve_query(origins)?;
    *next_qid = id + 1;
    if !stack.is_empty() {
        h.set_query_id(q, -i64::from(id + 1))?;
    }
    stack.push(q);
    let qi = h.query_info(q);
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY && ri.subquery.is_some() {
            describe_query(h, ri.subquery, origins, stack, next_qid)?;
        }
    }
    for cte in h.list_items(qi.ctes) {
        let cq = h.cte_info(cte).ctequery;
        if h.node_kind(cq) == PG_NODE_QUERY {
            describe_query(h, cq, origins, stack, next_qid)?;
        }
    }
    for sl in h.collect_sublinks(q, true)? {
        describe_sublink(h, sl, origins, stack, next_qid)?;
    }
    let mut scans = Vec::new();
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if (ri.flags & PG_RTE_LATERAL) == 0 && matches!(ri.kind, PG_RTE_CTE | PG_RTE_SUBQUERY | PG_RTE_RELATION) {
            scans.push(scan_description(h, rte, origins, stack)?);
        }
    }
    stack.pop();
    h.origins_set_query_scans(origins, id, scans)
}

/// Public entry for `sift_cte_mark_join_origins`.
pub fn run_mark_join_origins<H: CteJoinPinHost>(h: &mut H, query: Node<H>) -> AstResult<H, Node<H>> {
    if !query_has_full_join(h, query)? {
        return Ok(None);
    }
    let origins = h.alloc_origins()?;
    let mut stack = Vec::new();
    let mut next_qid = 0i32;
    describe_query(h, query, origins, &mut stack, &mut next_qid)?;
    Ok(origins)
}

fn same_rte<H: CteJoinPinHost>(
    h: &mut H,
    a: Node<H>,
    origin: &PinOriginSnap<Node<H>>,
    stack: &[Node<H>],
) -> Predicate<H> {
    let ai = h.rte_info(a);
    let bi = h.rte_info(origin.rte);
    if ai.kind != bi.kind || ai.relid != bi.relid || (ai.flags & PG_RTE_LATERAL) != (bi.flags & PG_RTE_LATERAL) {
        return Ok(false);
    }
    let aa = h.rte_alias_info(a);
    let ba = h.rte_alias_info(origin.rte);
    if aa.eref_aliasname != ba.eref_aliasname || !h.equal(aa.alias_ptr, ba.alias_ptr)? {
        return Ok(false);
    }
    if ai.kind == PG_RTE_CTE {
        let level = stack.len() as isize - 1 - (ai.ctelevelsup as isize);
        if origin.cte_owner.is_none() || level < 0 || ai.ctename != bi.ctename {
            return Ok(false);
        }
        return Ok(if origin.ancestors_len == 1 {
            level == 0
        } else {
            h.query_id(stack[level as usize]) == h.query_id(origin.cte_owner)
        });
    }
    if ai.kind == PG_RTE_SUBQUERY {
        return Ok(h.query_id(ai.subquery) == h.query_id(bi.subquery));
    }
    Ok(true)
}

fn tag_sublink<H: CteJoinPinHost>(h: &mut H, sl: Node<H>, origins: Node<H>, stack: &mut Nodes<H>) -> AstResult<H, ()> {
    let info = h.sublink_info(sl);
    for nested in h.collect_sublinks(info.testexpr, false)? {
        tag_sublink(h, nested, origins, stack)?;
    }
    if h.node_kind(info.subselect) == PG_NODE_QUERY {
        tag_query(h, info.subselect, origins, stack)?;
    }
    Ok(())
}

fn tag_query<H: CteJoinPinHost>(h: &mut H, q: Node<H>, origins: Node<H>, stack: &mut Nodes<H>) -> AstResult<H, ()> {
    if q.is_none() {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let qid = h.query_id(q);
    let id = if stack.is_empty() {
        0i64
    } else if qid < 0 {
        -(qid + 1)
    } else {
        -1i64
    };
    let scans = if id >= 0 { h.origins_query_scans(origins, id as i32) } else { Vec::new() };
    stack.push(q);
    let qi = h.query_info(q);
    for rte in h.list_items(qi.rtable) {
        let mut matched: Option<i32> = None;
        for snap in &scans {
            if same_rte(h, rte, snap, stack)? {
                if matched.is_some() {
                    matched = None;
                    break;
                }
                matched = Some(snap.id);
            }
        }
        if let Some(mid) = matched {
            let tag = format_scan_origin_tag(mid);
            h.set_rte_origin_tag(rte, &tag)?;
        }
    }
    for child in sub_queries(h, q, true) {
        tag_query(h, child, origins, stack)?;
    }
    for sl in h.collect_sublinks(q, true)? {
        tag_sublink(h, sl, origins, stack)?;
    }
    stack.pop();
    Ok(())
}

/// Public entry for `sift_cte_tag_join_inputs`.
pub fn run_tag_join_inputs<H: CteJoinPinHost>(h: &mut H, query: Node<H>, origins: Node<H>) -> AstResult<H, ()> {
    let mut stack = Vec::new();
    tag_query(h, query, origins, &mut stack)
}

/// Public entry for `sift_cte_restore_join_origins`.
pub fn run_restore_join_origins<H: CteJoinPinHost>(h: &mut H, stmt: Node<H>, origins: Node<H>) -> AstResult<H, ()> {
    for rte in h.list_items(h.stmt_rtable(stmt)) {
        let info = h.rte_alias_info(rte);
        let id = parse_scan_origin_id(&info.alias_name);
        if id >= 0 {
            h.restore_rte_from_origin(rte, origins, id)?;
        }
    }
    Ok(())
}
