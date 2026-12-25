//! Safe Rust driver for CTE scan discovery, reader moving, lateral-share eligibility,
//! and tuplestore cost modeling (`src/agg/plan/cte_scan.c`).

use std::collections::{HashMap, HashSet};

use crate::pg_ast::{
    CTE_MAX_COPIES, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_NEVER, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_NODE_SETOP, PG_NODE_SUBLINK, PG_Q_HAS_AGGS, PG_Q_HAS_CTES, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_GSETS, PG_Q_HAS_LIMIT, PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_ROW_SEC,
    PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_SELECT, PG_RTE_CTE,
    PG_RTE_FUNCTION, PG_RTE_JOIN, PG_RTE_LATERAL, PG_RTE_OTHER, PG_RTE_RELATION,
    PG_RTE_SEC_BARRIER, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr,
    find_cte_by_name, list_ptrs, rte_at,
};

/// State read back from a `CteRead` entry in `ScanMemo`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScanCteReadSnap {
    pub ptr: PgPtr,
    pub scannable: bool,
    pub mat_agg_producer: bool,
    pub inlined: bool,
    pub copies: i32,
    pub expanded_copies: i32,
    pub raises_below: bool,
    pub raises: bool,
    pub deps: PgPtr,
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
    fn rel_scannable_memo(&mut self, memo: PgPtr, relid: u32) -> Result<bool, Self::Error>;
    fn register_ctes(&mut self, memo: PgPtr, q: PgPtr) -> Result<(), Self::Error>;
    fn cte_memo_enter(
        &mut self,
        memo: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
    ) -> Result<(PgPtr, bool), Self::Error>;
    fn cte_memo_read_snap(&self, read: PgPtr) -> ScanCteReadSnap;
    fn cte_memo_lookup(
        &self,
        memo: PgPtr,
        owner: PgPtr,
        name: &str,
    ) -> Option<(PgPtr, bool, PgPtr)>;
    fn add_cte_copies(
        &mut self,
        body_read: PgPtr,
        target_read: PgPtr,
        copies: i32,
    ) -> Result<(), Self::Error>;
    fn add_body_copies(&mut self, body_read: PgPtr, src_read: PgPtr) -> Result<(), Self::Error>;
    fn cte_hoist_quals(&mut self, owner: PgPtr, cte: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    #[allow(clippy::too_many_arguments)]
    fn cte_finish_and_mark(
        &mut self,
        walk: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
        read: PgPtr,
        outer: &[PgPtr],
        scannable: bool,
        mat_agg_producer: bool,
        copies: i32,
        raises_below: bool,
        deps: &[PgPtr],
    ) -> Result<(), Self::Error>;
    fn collect_sublinks(
        &mut self,
        node: PgPtr,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<PgPtr>, Self::Error>;
    fn sublink_parts(&self, sl: PgPtr) -> (PgPtr, PgPtr);
    fn query_has_recursive(&self, q: PgPtr) -> bool;
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, Self::Error>;
    fn move_reader_inline_cte(&mut self, rte: PgPtr, cte: PgPtr) -> Result<(), Self::Error>;
    fn set_query_ctes(&mut self, q: PgPtr, kept: &[PgPtr]) -> Result<(), Self::Error>;
    fn rte_is_tablefunc(&self, rte: PgPtr) -> bool;
    fn cte_targetlist_may_raise(&mut self, body: PgPtr) -> Result<bool, Self::Error>;
    fn cte_read_max_steps(&self) -> u64;
}

/// Evaluates `sift_cte_discover_scans` on a query tree.
pub fn run_discover_scans<H: CteScanHost>(
    h: &mut H,
    root: PgPtr,
    memo: PgPtr,
    has_cte: &mut bool,
    scannable: &mut bool,
) -> Result<bool, H::Error> {
    if root.is_null() || (*has_cte && *scannable) {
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
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_RELATION && !*scannable {
            *scannable = h.rel_scannable_memo(memo, ri.relid)?;
            if *has_cte && *scannable {
                return Ok(true);
            }
        }
        if ri.kind == PG_RTE_SUBQUERY
            && run_discover_scans(h, ri.subquery, memo, has_cte, scannable)?
        {
            return Ok(true);
        }
        for sl in h.collect_sublinks(rte, false, true)? {
            if discover_sublink(h, sl, memo, has_cte, scannable)? {
                return Ok(true);
            }
        }
    }
    for cte in list_ptrs(h, qi.ctes) {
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
    sl: PgPtr,
    memo: PgPtr,
    has_cte: &mut bool,
    scannable: &mut bool,
) -> Result<bool, H::Error> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        if discover_sublink(h, nested, memo, has_cte, scannable)? {
            return Ok(true);
        }
    }
    run_discover_scans(h, sub, memo, has_cte, scannable)
}

struct ScanState {
    memo: PgPtr,
    walk: PgPtr,
    outer: Vec<PgPtr>,
    scannable: bool,
    mat_agg_producer: bool,
    copies: i32,
    body: PgPtr,
    raises: bool,
    deps: Vec<PgPtr>,
    deps_seen: HashSet<PgPtr>,
    hoist_quals: HashSet<PgPtr>,
    skip_copies: bool,
}

impl ScanState {
    fn add_dep(&mut self, cte: PgPtr) {
        if self.deps_seen.insert(cte) {
            self.deps.push(cte);
        }
    }
}

fn scan_cte_read<H: CteScanHost>(
    h: &mut H,
    parent: &ScanState,
    owner: PgPtr,
    cte: PgPtr,
) -> Result<ScanCteReadSnap, H::Error> {
    let (read_ptr, existed) = h.cte_memo_enter(parent.memo, owner, cte)?;
    if existed {
        return Ok(h.cte_memo_read_snap(read_ptr));
    }
    let ci = h.cte_info(cte);
    let mut hoist_quals = HashSet::new();
    if h.node_kind(ci.ctequery) == PG_NODE_QUERY {
        let bqi = h.query_info(ci.ctequery);
        let check_hoist = !bqi.jointree.is_null()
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

fn scan_cte_reference<H: CteScanHost>(
    h: &mut H,
    w: &mut ScanState,
    rte: PgPtr,
) -> Result<(), H::Error> {
    let ri = h.rte_info(rte);
    let at = w.outer.len() as isize - 1 - (ri.ctelevelsup as isize);
    if at < 0 || (ri.flags & PG_RTE_SELF_REF) != 0 {
        return Ok(());
    }
    let owner = w.outer[at as usize];
    let Some((cte_ptr, recursive, read_ptr)) = h.cte_memo_lookup(w.memo, owner, &ri.ctename) else {
        return Ok(());
    };
    if recursive || read_ptr.is_null() {
        return Ok(());
    }
    let snap = h.cte_memo_read_snap(read_ptr);
    w.raises |= snap.raises_below || snap.raises;
    w.add_dep(cte_ptr);
    for d in list_ptrs(h, snap.deps) {
        w.add_dep(d);
    }
    if !w.body.is_null() && snap.inlined {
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

fn scan_walk_sublink<H: CteScanHost>(
    h: &mut H,
    sl: PgPtr,
    w: &mut ScanState,
) -> Result<(), H::Error> {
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

fn scan_walk_node<H: CteScanHost>(h: &mut H, n: PgPtr, w: &mut ScanState) -> Result<(), H::Error> {
    if n.is_null() {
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
        for cte in list_ptrs(h, qi.ctes) {
            let snap = scan_cte_read(h, w, n, cte)?;
            let ci = h.cte_info(cte);
            if !snap.inlined && ci.refcount > 0 && !w.body.is_null() {
                h.add_body_copies(w.body, snap.ptr)?;
            }
        }
    }
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_CTE {
            scan_cte_reference(h, w, rte)?;
        } else if ri.kind == PG_RTE_RELATION {
            w.scannable |= h.rel_scannable_memo(w.memo, ri.relid)?;
        } else if ri.kind == PG_RTE_SUBQUERY && !ri.subquery.is_null() {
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
    root: PgPtr,
    memo: PgPtr,
    walk: PgPtr,
) -> Result<(bool, bool, i32, bool), H::Error> {
    let mut state = ScanState {
        memo,
        walk,
        outer: Vec::new(),
        scannable: false,
        mat_agg_producer: false,
        copies: 0,
        body: PgPtr::default(),
        raises: false,
        deps: Vec::new(),
        deps_seen: HashSet::new(),
        hoist_quals: HashSet::new(),
        skip_copies: false,
    };
    scan_walk_node(h, root, &mut state)?;
    Ok((
        state.scannable,
        state.mat_agg_producer,
        state.copies,
        state.raises,
    ))
}

fn collect_readers_walk<H: CteScanHost>(
    h: &mut H,
    q: PgPtr,
    depth: u32,
    readers: &mut HashMap<String, (PgPtr, i32)>,
) -> Result<(), H::Error> {
    if q.is_null() || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_CTE && ri.ctelevelsup == depth {
            if let Some(entry) = readers.get_mut(&ri.ctename) {
                entry.0 = rte;
                entry.1 += 1;
            }
        } else if ri.kind == PG_RTE_SUBQUERY && !ri.subquery.is_null() {
            collect_readers_walk(h, ri.subquery, depth + 1, readers)?;
        }
        for sl in h.collect_sublinks(rte, false, true)? {
            collect_readers_sublink(h, sl, depth, readers)?;
        }
    }
    for cte in list_ptrs(h, qi.ctes) {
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
    sl: PgPtr,
    depth: u32,
    readers: &mut HashMap<String, (PgPtr, i32)>,
) -> Result<(), H::Error> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        collect_readers_sublink(h, nested, depth, readers)?;
    }
    collect_readers_walk(h, sub, depth + 1, readers)
}

/// Public entry for `sift_cte_move_readers`.
pub fn run_move_readers<H: CteScanHost>(h: &mut H, q: PgPtr) -> Result<(), H::Error> {
    let qi = h.query_info(q);
    const BAD: u32 = PG_Q_HAS_MOD_CTE | PG_Q_HAS_ROW_SEC | PG_Q_HAS_ROWMARKS;
    if (qi.flags & PG_Q_HAS_CTES) == 0
        || (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags & BAD) != 0
        || h.query_has_recursive(q)
    {
        return Ok(());
    }
    let ctes = list_ptrs(h, qi.ctes);
    let mut readers: HashMap<String, (PgPtr, i32)> = HashMap::new();
    for &cte in &ctes {
        let ci = h.cte_info(cte);
        if ci.refcount == 1 && h.cte_inlined(cte)? {
            readers.insert(ci.name, (PgPtr::default(), 0));
        }
    }
    if readers.is_empty() {
        return Ok(());
    }
    collect_readers_walk(h, q, 0, &mut readers)?;
    for &cte in ctes.iter().rev() {
        let ci = h.cte_info(cte);
        if let Some(&(rte, refs)) = readers.get(&ci.name)
            && refs == 1
        {
            h.move_reader_inline_cte(rte, cte)?;
        }
    }
    let mut kept = Vec::new();
    for &cte in &ctes {
        let ci = h.cte_info(cte);
        let moved = readers.get(&ci.name).is_some_and(|&(_, refs)| refs == 1);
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

fn expensive_non_agg_body<H: CteScanHost>(h: &H, body: PgPtr) -> bool {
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
    for rte in list_ptrs(h, qi.rtable) {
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

fn lateral_body_unsafe<H: CteScanHost>(h: &mut H, q: PgPtr) -> Result<bool, H::Error> {
    if q.is_null() || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    const BAD: u32 = PG_Q_HAS_ROWMARKS | PG_Q_HAS_MOD_CTE | PG_Q_HAS_ROW_SEC;
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & BAD) != 0 {
        return Ok(true);
    }
    for rte in list_ptrs(h, qi.rtable) {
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
    for cte in list_ptrs(h, qi.ctes) {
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

fn lateral_sublink_unsafe<H: CteScanHost>(h: &mut H, sl: PgPtr) -> Result<bool, H::Error> {
    let (sub, test) = h.sublink_parts(sl);
    for nested in h.collect_sublinks(test, false, false)? {
        if lateral_sublink_unsafe(h, nested)? {
            return Ok(true);
        }
    }
    lateral_body_unsafe(h, sub)
}

#[allow(clippy::too_many_arguments)]
fn uncond_whole_setop<H: CteScanHost>(
    h: &mut H,
    node: PgPtr,
    q: PgPtr,
    owner: PgPtr,
    cte_name: &str,
    outer: &mut Vec<PgPtr>,
    visited: &mut HashSet<PgPtr>,
    steps: &mut u64,
    max_steps: u64,
) -> Result<bool, H::Error> {
    if node.is_null() || *steps >= max_steps {
        return Ok(false);
    }
    let ji = h.join_info(node);
    if ji.kind == PG_NODE_SETOP {
        if ji.jtype != 1 {
            return Ok(false);
        }
        return Ok(uncond_whole_setop(
            h, ji.a, q, owner, cte_name, outer, visited, steps, max_steps,
        )? || uncond_whole_setop(
            h, ji.b, q, owner, cte_name, outer, visited, steps, max_steps,
        )?);
    }
    if ji.kind == PG_NODE_RANGE_TBL_REF
        && ji.rti > 0
        && let Some(rte) = rte_at(h, q, ji.rti as u32)
    {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY && (ri.flags & (PG_RTE_SEC_BARRIER | PG_RTE_SEC_QUALS)) == 0 {
            return uncond_whole_reader(
                h,
                ri.subquery,
                owner,
                cte_name,
                outer,
                visited,
                steps,
                max_steps,
            );
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn uncond_whole_reader<H: CteScanHost>(
    h: &mut H,
    q: PgPtr,
    owner: PgPtr,
    cte_name: &str,
    outer: &mut Vec<PgPtr>,
    visited: &mut HashSet<PgPtr>,
    steps: &mut u64,
    max_steps: u64,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    if q.is_null() || *steps >= max_steps {
        return Ok(false);
    }
    let qi = h.query_info(q);
    if (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0
        || !visited.insert(q)
    {
        return Ok(false);
    }
    *steps += 1;
    outer.push(q);
    let mut found = false;
    let jt_quals = if qi.jointree.is_null() {
        PgPtr::default()
    } else {
        h.join_info(qi.jointree).quals
    };
    if !qi.setops.is_null() {
        if jt_quals.is_null() {
            found = uncond_whole_setop(
                h, qi.setops, q, owner, cte_name, outer, visited, steps, max_steps,
            )?;
        }
    } else if !qi.jointree.is_null() && jt_quals.is_null() {
        let jinfo = h.join_info(qi.jointree);
        if h.list_len(jinfo.a) == 1 {
            let first = h.join_info(h.list_nth(jinfo.a, 0));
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
                            } else if let Some((_, rci)) =
                                find_cte_by_name(h, ref_owner, &ri.ctename)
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
                        found = uncond_whole_reader(
                            h,
                            ri.subquery,
                            owner,
                            cte_name,
                            outer,
                            visited,
                            steps,
                            max_steps,
                        )?;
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
    cte: PgPtr,
    owner: PgPtr,
    top: PgPtr,
    raises: bool,
    raises_below: bool,
) -> Result<bool, H::Error> {
    let ci = h.cte_info(cte);
    if ci.recursive
        || ci.mat != PG_CTE_MAT_NEVER
        || ci.refcount <= 1
        || h.node_kind(ci.ctequery) != PG_NODE_QUERY
    {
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
        if !uncond_whole_reader(
            h,
            top,
            owner,
            &ci.name,
            &mut outer,
            &mut visited,
            &mut steps,
            max_steps,
        )? {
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
