//! Safe Rust driver for CTE scan discovery, reader moving, lateral-share eligibility,
//! and tuplestore cost modeling (`src/agg/plan/cte_scan.c`).

use std::collections::{HashMap, HashSet};

use crate::pg_ast::{
    AstResult, CTE_MAX_COPIES, Node, Nodes, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_NEVER, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_NODE_SETOP, PG_NODE_SUBLINK, PG_Q_HAS_AGGS, PG_Q_HAS_CTES, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS,
    PG_Q_HAS_LIMIT, PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_ROW_SEC, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS,
    PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_JOIN, PG_RTE_LATERAL,
    PG_RTE_OTHER, PG_RTE_RELATION, PG_RTE_SEC_BARRIER, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead,
    Predicate, find_cte_by_name, rte_at,
};

/// State read back from a `CteRead` entry in `ScanMemo`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScanCteReadSnap<N> {
    pub ptr: N,
    pub scannable: bool,
    pub mat_agg_producer: bool,
    pub inlined: bool,
    pub copies: i32,
    pub expanded_copies: i32,
    pub raises_below: bool,
    pub raises: bool,
    pub deps: N,
}

/// One event from scanning a `PlannedStmt` for repeated lateral work.
#[derive(Copy, Clone, Debug, Default)]
pub struct LateralWorkEvent {
    /// 1=func/tablefunc, 2=nl_inner_limit, 3=scannable_rel_scan.
    pub kind: u8,
    pub relid: u32,
}

/// One shared CTE subplan cost summary.
#[derive(Copy, Clone, Debug, Default)]
pub struct TuplestoreSubplanCostInput {
    pub plan_rows: f64,
    pub plan_width: i32,
    pub readers: i32,
}

/// Host callbacks required by `cte_scan_driver`.
pub trait CteScanHost: PgAstRead {
    fn rel_scannable_memo(&mut self, memo: Node<Self>, relid: u32) -> Predicate<Self>;
    fn register_ctes(&mut self, memo: Node<Self>, q: Node<Self>) -> AstResult<Self, ()>;
    fn cte_memo_enter(
        &mut self,
        memo: Node<Self>,
        owner: Node<Self>,
        cte: Node<Self>,
    ) -> AstResult<Self, (Node<Self>, bool)>;
    fn cte_memo_read_snap(&self, read: Node<Self>) -> ScanCteReadSnap<Node<Self>>;
    fn cte_memo_lookup(
        &self,
        memo: Node<Self>,
        owner: Node<Self>,
        name: &str,
    ) -> Option<(Node<Self>, bool, Node<Self>)>;
    fn add_cte_copies(&mut self, body_read: Node<Self>, target_read: Node<Self>, copies: i32) -> AstResult<Self, ()>;
    fn add_body_copies(&mut self, body_read: Node<Self>, src_read: Node<Self>) -> AstResult<Self, ()>;
    fn cte_hoist_quals(&mut self, owner: Node<Self>, cte: Node<Self>) -> AstResult<Self, Nodes<Self>>;
    fn cte_finish_and_mark(
        &mut self,
        walk: Node<Self>,
        owner: Node<Self>,
        cte: Node<Self>,
        read: Node<Self>,
        outer: &[Node<Self>],
        scannable: bool,
        mat_agg_producer: bool,
        copies: i32,
        raises_below: bool,
        deps: &[Node<Self>],
    ) -> AstResult<Self, ()>;
    fn collect_sublinks(&mut self, node: Node<Self>, is_query: bool, is_rte: bool) -> AstResult<Self, Nodes<Self>>;
    fn sublink_parts(&self, sl: Node<Self>) -> (Node<Self>, Node<Self>);
    fn query_has_recursive(&self, q: Node<Self>) -> bool;
    fn move_reader_inline_cte(&mut self, rte: Node<Self>, cte: Node<Self>) -> AstResult<Self, ()>;
    fn set_query_ctes(&mut self, q: Node<Self>, kept: &[Node<Self>]) -> AstResult<Self, ()>;
    fn rte_is_tablefunc(&self, rte: Node<Self>) -> bool;
    fn cte_targetlist_may_raise(&mut self, body: Node<Self>) -> Predicate<Self>;
    fn cte_read_max_steps(&self) -> u64;
}

/// Evaluates `sift_cte_discover_scans` on a query tree.
pub fn run_discover_scans<H: CteScanHost>(
    h: &mut H,
    root: Node<H>,
    memo: Node<H>,
    has_cte: &mut bool,
    scannable: &mut bool,
) -> Predicate<H> {
    if root.is_none() || (*has_cte && *scannable) {
        return Ok(*has_cte && *scannable);
    }
    h.check_stack_and_int()?;
    if h.node_kind(root) != PG_NODE_QUERY {
        return Ok(false);
    }
    let qi = h.query_info(root);
    *has_cte |= (qi.flags & PG_Q_HAS_CTES) != 0;
    if *has_cte && *scannable {
        return Ok(true);
    }
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_RELATION && !*scannable {
            *scannable = h.rel_scannable_memo(memo, ri.relid)?;
            if *has_cte && *scannable {
                return Ok(true);
            }
        }
        if ri.kind == PG_RTE_SUBQUERY && run_discover_scans(h, ri.subquery, memo, has_cte, scannable)? {
            return Ok(true);
        }
        for sl in h.collect_sublinks(rte, false, true)? {
            if discover_sublink(h, sl, memo, has_cte, scannable)? {
                return Ok(true);
            }
        }
    }
    for cte in h.list_items(qi.ctes) {
        let cq = h.cte_info(cte).ctequery;
        if run_discover_scans(h, cq, memo, has_cte, scannable)? {
            return Ok(true);
        }
    }
    for sl in h.collect_sublinks(root, true, false)? {
        if discover_sublink(h, sl, memo, has_cte, scannable)? {
            return Ok(true);
        }
    }
    Ok(*has_cte && *scannable)
}

fn discover_sublink<H: CteScanHost>(
    h: &mut H,
    sl: Node<H>,
    memo: Node<H>,
    has_cte: &mut bool,
    scannable: &mut bool,
) -> Predicate<H> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        if discover_sublink(h, nested, memo, has_cte, scannable)? {
            return Ok(true);
        }
    }
    run_discover_scans(h, sub, memo, has_cte, scannable)
}

struct ScanState<N> {
    memo: N,
    walk: N,
    outer: Vec<N>,
    scannable: bool,
    mat_agg_producer: bool,
    copies: i32,
    body: N,
    raises: bool,
    deps: Vec<N>,
    deps_seen: HashSet<N>,
    hoist_quals: HashSet<N>,
    skip_copies: bool,
}

impl<N: Copy + Eq + core::hash::Hash + Default> ScanState<N> {
    fn add_dep(&mut self, cte: N) {
        if self.deps_seen.insert(cte) {
            self.deps.push(cte);
        }
    }
}

fn scan_cte_read<H: CteScanHost>(
    h: &mut H,
    parent: &ScanState<Node<H>>,
    owner: Node<H>,
    cte: Node<H>,
) -> AstResult<H, ScanCteReadSnap<Node<H>>> {
    let (read_ptr, existed) = h.cte_memo_enter(parent.memo, owner, cte)?;
    if existed {
        return Ok(h.cte_memo_read_snap(read_ptr));
    }
    let ci = h.cte_info(cte);
    let mut hoist_quals = HashSet::new();
    if h.node_kind(ci.ctequery) == PG_NODE_QUERY {
        let bqi = h.query_info(ci.ctequery);
        let check_hoist = bqi.jointree.is_some()
            && ((ci.mat != PG_CTE_MAT_NEVER && (ci.refcount > 1 || ci.mat == PG_CTE_MAT_ALWAYS))
                || (bqi.flags & PG_Q_HAS_CTES) == 0);
        if check_hoist {
            for q in h.cte_hoist_quals(owner, cte)? {
                hoist_quals.insert(q);
            }
        }
    }
    let mut child = ScanState {
        memo: parent.memo,
        walk: parent.walk,
        outer: parent.outer.clone(),
        scannable: false,
        mat_agg_producer: false,
        copies: 0,
        body: read_ptr,
        raises: false,
        deps: Vec::new(),
        deps_seen: HashSet::new(),
        hoist_quals,
        skip_copies: false,
    };
    scan_walk_node(h, ci.ctequery, &mut child)?;
    h.cte_finish_and_mark(
        parent.walk,
        owner,
        cte,
        read_ptr,
        &parent.outer,
        child.scannable,
        child.mat_agg_producer,
        child.copies.max(1),
        child.raises,
        &child.deps,
    )?;
    Ok(h.cte_memo_read_snap(read_ptr))
}

fn scan_cte_reference<H: CteScanHost>(h: &mut H, w: &mut ScanState<Node<H>>, rte: Node<H>) -> AstResult<H, ()> {
    let ri = h.rte_info(rte);
    let at = w.outer.len() as isize - 1 - (ri.ctelevelsup as isize);
    if at < 0 || (ri.flags & PG_RTE_SELF_REF) != 0 {
        return Ok(());
    }
    let owner = w.outer[at as usize];
    let Some((cte_ptr, recursive, read_ptr)) = h.cte_memo_lookup(w.memo, owner, &ri.ctename) else {
        return Ok(());
    };
    if recursive || read_ptr.is_none() {
        return Ok(());
    }
    let snap = h.cte_memo_read_snap(read_ptr);
    w.raises |= snap.raises_below || snap.raises;
    w.add_dep(cte_ptr);
    for d in h.list_items(snap.deps) {
        w.add_dep(d);
    }
    if w.body.is_some() && snap.inlined {
        if snap.expanded_copies > 0 {
            h.add_cte_copies(w.body, read_ptr, 1)?;
        }
        h.add_body_copies(w.body, read_ptr)?;
    }
    if snap.mat_agg_producer {
        w.mat_agg_producer = true;
    }
    if (snap.scannable || snap.mat_agg_producer) && snap.inlined {
        if snap.scannable {
            w.scannable = true;
        }
        if !w.skip_copies {
            w.copies = (w.copies + snap.copies).min(CTE_MAX_COPIES + 1);
        }
    }
    Ok(())
}

fn scan_walk_sublink<H: CteScanHost>(h: &mut H, sl: Node<H>, w: &mut ScanState<Node<H>>) -> AstResult<H, ()> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        scan_walk_sublink(h, nested, w)?;
    }
    let prev_skip = w.skip_copies;
    if w.hoist_quals.contains(&sl) {
        w.skip_copies = true;
    }
    scan_walk_node(h, sub, w)?;
    w.skip_copies = prev_skip;
    Ok(())
}

fn scan_walk_node<H: CteScanHost>(h: &mut H, n: Node<H>, w: &mut ScanState<Node<H>>) -> AstResult<H, ()> {
    if n.is_none() {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let kind = h.node_kind(n);
    if kind == PG_NODE_SUBLINK {
        return scan_walk_sublink(h, n, w);
    }
    if kind != PG_NODE_QUERY {
        return Ok(());
    }
    let qi = h.query_info(n);
    w.outer.push(n);
    if (qi.flags & PG_Q_HAS_CTES) != 0 {
        h.register_ctes(w.memo, n)?;
        for cte in h.list_items(qi.ctes) {
            let snap = scan_cte_read(h, w, n, cte)?;
            let ci = h.cte_info(cte);
            if !snap.inlined && ci.refcount > 0 && w.body.is_some() {
                h.add_body_copies(w.body, snap.ptr)?;
            }
        }
    }
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_CTE {
            scan_cte_reference(h, w, rte)?;
        } else if ri.kind == PG_RTE_RELATION {
            w.scannable |= h.rel_scannable_memo(w.memo, ri.relid)?;
        } else if ri.kind == PG_RTE_SUBQUERY && ri.subquery.is_some() {
            scan_walk_node(h, ri.subquery, w)?;
        }
        for sl in h.collect_sublinks(rte, false, true)? {
            scan_walk_sublink(h, sl, w)?;
        }
    }
    for sl in h.collect_sublinks(n, true, false)? {
        scan_walk_sublink(h, sl, w)?;
    }
    w.outer.pop();
    Ok(())
}

/// Public entry for `sift_cte_reads_scannable_walker`.
pub fn run_reads_scannable_walk<H: CteScanHost>(
    h: &mut H,
    root: Node<H>,
    memo: Node<H>,
    walk: Node<H>,
) -> AstResult<H, (bool, bool, i32, bool)> {
    let mut state = ScanState {
        memo,
        walk,
        outer: Vec::new(),
        scannable: false,
        mat_agg_producer: false,
        copies: 0,
        body: None,
        raises: false,
        deps: Vec::new(),
        deps_seen: HashSet::new(),
        hoist_quals: HashSet::new(),
        skip_copies: false,
    };
    scan_walk_node(h, root, &mut state)?;
    Ok((state.scannable, state.mat_agg_producer, state.copies, state.raises))
}

fn collect_readers_walk<H: CteScanHost>(
    h: &mut H,
    q: Node<H>,
    depth: u32,
    readers: &mut HashMap<sift_host::SmallStr, (Node<H>, i32)>,
) -> AstResult<H, ()> {
    if q.is_none() || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_CTE && ri.ctelevelsup == depth {
            if let Some(entry) = readers.get_mut(ri.ctename.as_str()) {
                entry.0 = rte;
                entry.1 += 1;
            }
        } else if ri.kind == PG_RTE_SUBQUERY && ri.subquery.is_some() {
            collect_readers_walk(h, ri.subquery, depth + 1, readers)?;
        }
        for sl in h.collect_sublinks(rte, false, true)? {
            collect_readers_sublink(h, sl, depth, readers)?;
        }
    }
    for cte in h.list_items(qi.ctes) {
        let cq = h.cte_info(cte).ctequery;
        collect_readers_walk(h, cq, depth + 1, readers)?;
    }
    for sl in h.collect_sublinks(q, true, false)? {
        collect_readers_sublink(h, sl, depth, readers)?;
    }
    Ok(())
}

fn collect_readers_sublink<H: CteScanHost>(
    h: &mut H,
    sl: Node<H>,
    depth: u32,
    readers: &mut HashMap<sift_host::SmallStr, (Node<H>, i32)>,
) -> AstResult<H, ()> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        collect_readers_sublink(h, nested, depth, readers)?;
    }
    collect_readers_walk(h, sub, depth + 1, readers)
}

/// Public entry for `sift_cte_move_readers`.
pub fn run_move_readers<H: CteScanHost>(h: &mut H, q: Node<H>) -> AstResult<H, ()> {
    let qi = h.query_info(q);
    const BAD: u32 = PG_Q_HAS_MOD_CTE | PG_Q_HAS_ROW_SEC | PG_Q_HAS_ROWMARKS;
    if (qi.flags & PG_Q_HAS_CTES) == 0
        || (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags & BAD) != 0
        || h.query_has_recursive(q)
    {
        return Ok(());
    }
    let ctes = h.list_items(qi.ctes);
    let mut readers: HashMap<sift_host::SmallStr, (Node<H>, i32)> = HashMap::new();
    for &cte in &ctes {
        let ci = h.cte_info(cte);
        if ci.refcount == 1 && h.cte_inlined(cte)? {
            readers.insert(ci.name, (None, 0));
        }
    }
    if readers.is_empty() {
        return Ok(());
    }
    collect_readers_walk(h, q, 0, &mut readers)?;
    for &cte in ctes.iter().rev() {
        let ci = h.cte_info(cte);
        if let Some(&(rte, refs)) = readers.get(ci.name.as_str())
            && refs == 1
        {
            h.move_reader_inline_cte(rte, cte)?;
        }
    }
    let mut kept = Vec::new();
    for &cte in &ctes {
        let ci = h.cte_info(cte);
        let moved = readers.get(ci.name.as_str()).is_some_and(|&(_, refs)| refs == 1);
        if !moved {
            kept.push(cte);
        }
    }
    h.set_query_ctes(q, &kept)
}

/// Evaluates repeated lateral work from collected plan events.
pub fn eval_repeated_lateral_work(events: &[LateralWorkEvent]) -> bool {
    let mut func_scans = 0i32;
    let mut lateral_limits = 0i32;
    let mut seen_rels = HashSet::new();
    let mut repeated_scannable_rel = false;
    for ev in events {
        match ev.kind {
            1 => func_scans += 1,
            2 => lateral_limits += 1,
            3 if !seen_rels.insert(ev.relid) => repeated_scannable_rel = true,
            _ => {}
        }
        if func_scans >= 2
            || lateral_limits >= 2
            || ((func_scans >= 1 || lateral_limits >= 1) && repeated_scannable_rel)
        {
            return true;
        }
    }
    false
}

fn expensive_non_agg_body<H: CteScanHost>(h: &H, body: Node<H>) -> bool {
    let qi = h.query_info(body);
    const BAD: u32 = PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_MOD_CTE
        | PG_Q_HAS_ROW_SEC
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS;
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & BAD) != 0 {
        return false;
    }
    if (qi.flags & (PG_Q_HAS_SUBLINKS | PG_Q_HAS_SRFS)) != 0 {
        return true;
    }
    let mut nrels = 0usize;
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if (ri.flags & PG_RTE_LATERAL) != 0
            || ri.kind == PG_RTE_FUNCTION
            || (ri.kind == PG_RTE_OTHER && h.rte_is_tablefunc(rte))
        {
            return true;
        }
        if ri.kind != PG_RTE_JOIN {
            nrels += 1;
        }
    }
    nrels > 1
}

fn lateral_body_unsafe<H: CteScanHost>(h: &mut H, q: Node<H>) -> Predicate<H> {
    if q.is_none() || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    const BAD: u32 = PG_Q_HAS_ROWMARKS | PG_Q_HAS_MOD_CTE | PG_Q_HAS_ROW_SEC;
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & BAD) != 0 {
        return Ok(true);
    }
    for rte in h.list_items(qi.rtable) {
        let ri = h.rte_info(rte);
        if (ri.flags & (PG_RTE_SEC_BARRIER | PG_RTE_SEC_QUALS)) != 0 {
            return Ok(true);
        }
        if ri.kind == PG_RTE_SUBQUERY && lateral_body_unsafe(h, ri.subquery)? {
            return Ok(true);
        }
        for sl in h.collect_sublinks(rte, false, true)? {
            if lateral_sublink_unsafe(h, sl)? {
                return Ok(true);
            }
        }
    }
    for cte in h.list_items(qi.ctes) {
        if lateral_body_unsafe(h, h.cte_info(cte).ctequery)? {
            return Ok(true);
        }
    }
    for sl in h.collect_sublinks(q, true, false)? {
        if lateral_sublink_unsafe(h, sl)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn lateral_sublink_unsafe<H: CteScanHost>(h: &mut H, sl: Node<H>) -> Predicate<H> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        if lateral_sublink_unsafe(h, nested)? {
            return Ok(true);
        }
    }
    lateral_body_unsafe(h, sub)
}

fn uncond_whole_setop<H: CteScanHost>(
    h: &mut H,
    node: Node<H>,
    q: Node<H>,
    owner: Node<H>,
    cte_name: &str,
    outer: &mut Nodes<H>,
    visited: &mut HashSet<Node<H>>,
    steps: &mut u64,
    max_steps: u64,
) -> Predicate<H> {
    if node.is_none() || *steps >= max_steps {
        return Ok(false);
    }
    let ji = h.join_info(node);
    if ji.kind == PG_NODE_SETOP {
        if ji.jtype != 1 {
            return Ok(false);
        }
        return Ok(uncond_whole_setop(h, ji.a, q, owner, cte_name, outer, visited, steps, max_steps)?
            || uncond_whole_setop(h, ji.b, q, owner, cte_name, outer, visited, steps, max_steps)?);
    }
    if ji.kind == PG_NODE_RANGE_TBL_REF
        && ji.rti > 0
        && let Some(rte) = rte_at(h, q, ji.rti as u32)
    {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY && (ri.flags & (PG_RTE_SEC_BARRIER | PG_RTE_SEC_QUALS)) == 0 {
            return uncond_whole_reader(h, ri.subquery, owner, cte_name, outer, visited, steps, max_steps);
        }
    }
    Ok(false)
}

fn uncond_whole_reader<H: CteScanHost>(
    h: &mut H,
    q: Node<H>,
    owner: Node<H>,
    cte_name: &str,
    outer: &mut Nodes<H>,
    visited: &mut HashSet<Node<H>>,
    steps: &mut u64,
    max_steps: u64,
) -> Predicate<H> {
    h.check_stack_and_int()?;
    if q.is_none() || *steps >= max_steps {
        return Ok(false);
    }
    let qi = h.query_info(q);
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0 || !visited.insert(q) {
        return Ok(false);
    }
    *steps += 1;
    outer.push(q);
    let mut found = false;
    let jt_quals = if qi.jointree.is_none() { None } else { h.join_info(qi.jointree).quals };
    if qi.setops.is_some() {
        if jt_quals.is_none() {
            found = uncond_whole_setop(h, qi.setops, q, owner, cte_name, outer, visited, steps, max_steps)?;
        }
    } else if qi.jointree.is_some() && jt_quals.is_none() {
        let jinfo = h.join_info(qi.jointree);
        if let Some(a0) = h.list_single(jinfo.a) {
            let first = h.join_info(a0);
            if first.kind == PG_NODE_RANGE_TBL_REF
                && first.rti > 0
                && let Some(rte) = rte_at(h, q, first.rti as u32)
            {
                let ri = h.rte_info(rte);
                if (ri.flags & (PG_RTE_SEC_BARRIER | PG_RTE_SEC_QUALS)) == 0 {
                    if ri.kind == PG_RTE_CTE && (ri.flags & PG_RTE_SELF_REF) == 0 {
                        let at = outer.len() as isize - 1 - (ri.ctelevelsup as isize);
                        if at >= 0 {
                            let atu = at as usize;
                            let ref_owner = outer[atu];
                            if ref_owner == owner && ri.ctename == cte_name {
                                found = true;
                            } else if let Some((_, rci)) = find_cte_by_name(h, ref_owner, &ri.ctename)
                                && !rci.recursive
                                && h.node_kind(rci.ctequery) == PG_NODE_QUERY
                            {
                                let mut sub_outer = outer[..=atu].to_vec();
                                found = uncond_whole_reader(
                                    h,
                                    rci.ctequery,
                                    owner,
                                    cte_name,
                                    &mut sub_outer,
                                    visited,
                                    steps,
                                    max_steps,
                                )?;
                            }
                        }
                    } else if ri.kind == PG_RTE_SUBQUERY {
                        found = uncond_whole_reader(h, ri.subquery, owner, cte_name, outer, visited, steps, max_steps)?;
                    }
                }
            }
        }
    }
    outer.pop();
    Ok(found)
}

/// Public entry for `sift_cte_lateral_share_eligible`.
pub fn run_lateral_share_eligible<H: CteScanHost>(
    h: &mut H,
    cte: Node<H>,
    owner: Node<H>,
    top: Node<H>,
    raises: bool,
    raises_below: bool,
) -> Predicate<H> {
    let ci = h.cte_info(cte);
    if ci.recursive || ci.mat != PG_CTE_MAT_NEVER || ci.refcount <= 1 || h.node_kind(ci.ctequery) != PG_NODE_QUERY {
        return Ok(false);
    }
    let body = ci.ctequery;
    if !expensive_non_agg_body(h, body)
        || !h.cte_inlined(cte)?
        || lateral_body_unsafe(h, body)?
        || h.contain_volatile(body)?
    {
        return Ok(false);
    }
    if raises || raises_below {
        if h.cte_targetlist_may_raise(body)? {
            return Ok(false);
        }
        let mut outer = Vec::new();
        let mut visited = HashSet::new();
        let mut steps = 0u64;
        let max_steps = h.cte_read_max_steps();
        if !uncond_whole_reader(h, top, owner, &ci.name, &mut outer, &mut visited, &mut steps, max_steps)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Computes unmodeled tuplestore write/read/spill cost for shared CTE subplans.
pub fn compute_tuplestore_cost(
    subplans: &[TuplestoreSubplanCostInput],
    cpu_tuple_cost: f64,
    seq_page_cost: f64,
    work_mem_kb: f64,
    blcksz: f64,
) -> f64 {
    let mut extra = 0.0f64;
    let work_mem_bytes = work_mem_kb * 1024.0;
    for sp in subplans {
        if sp.readers <= 0 {
            continue;
        }
        let rows = sp.plan_rows.max(1.0);
        let tup_bytes = f64::from(sp.plan_width.max(1)) + 32.0;
        let bytes = rows * tup_bytes;
        let rf = f64::from(sp.readers);
        let mut cost = 10.0 + rows * cpu_tuple_cost * (1.0 + (1.0 + rf) * (tup_bytes / 64.0));
        if bytes > work_mem_bytes {
            cost += (1.0 + rf) * (bytes / blcksz) * seq_page_cost * 2.0;
        }
        extra += cost;
    }
    extra
}
