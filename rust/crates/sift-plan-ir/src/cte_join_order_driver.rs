//! Safe Rust driver for FULL JOIN plan-order verification (`src/agg/plan/cte_join_order.c`).

use std::collections::BTreeSet;

use crate::pg_ast::{
    PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PgAstRead, PgPtr, list_ptrs,
};

pub(crate) const JO_PLAN_HASH_JOIN: u8 = 1;
pub(crate) const JO_PLAN_MERGE_JOIN: u8 = 2;
pub(crate) const JO_PLAN_NEST_LOOP: u8 = 3;
pub(crate) const JO_PLAN_HASH: u8 = 4;
pub(crate) const JO_PLAN_SORT: u8 = 5;
pub(crate) const JO_PLAN_INC_SORT: u8 = 6;
pub(crate) const JO_PLAN_SUBQUERY_SCAN: u8 = 7;
pub(crate) const JO_PLAN_RESULT: u8 = 8;
pub(crate) const JO_PLAN_CTE_SCAN: u8 = 9;
pub(crate) const JO_PLAN_AGG: u8 = 10;
pub(crate) const JO_PLAN_WINDOW_AGG: u8 = 11;
pub(crate) const JO_PLAN_MATERIAL: u8 = 12;
pub(crate) const JO_PLAN_GATHER: u8 = 13;
pub(crate) const JO_PLAN_GATHER_MERGE: u8 = 14;
pub(crate) const JO_PLAN_WORKTABLE_SCAN: u8 = 15;
pub(crate) const JO_PLAN_FOREIGN_SCAN: u8 = 16;
pub(crate) const JO_PLAN_SEQ_SCAN: u8 = 17;
pub(crate) const JO_PLAN_INDEX_SCAN: u8 = 18;
pub(crate) const JO_PLAN_INDEX_ONLY_SCAN: u8 = 19;
pub(crate) const JO_PLAN_CUSTOM_SCAN: u8 = 20;

/// Plan-node flag bits returned by `sift_pg_jo_plan_info`.
pub(crate) const JO_F_PARALLEL: u32 = 1 << 0;
pub(crate) const JO_F_ASYNC: u32 = 1 << 1;
pub(crate) const JO_F_HAS_INITPLAN: u32 = 1 << 2;
pub(crate) const JO_F_HAS_EXTPARAM: u32 = 1 << 3;
pub(crate) const JO_F_HAS_QUAL: u32 = 1 << 4;
pub(crate) const JO_F_AGG_PLAIN_NO_GSETS: u32 = 1 << 5;
pub(crate) const JO_F_RESULT_CONSTQUAL: u32 = 1 << 6;
pub(crate) const JO_F_WIN_HAS_OFFSETS: u32 = 1 << 7;
pub(crate) const JO_F_IDX_HAS_QUAL_ORDER: u32 = 1 << 8;
pub(crate) const JO_F_INIT_ALL_CTE_OR_ANY: u32 = 1 << 9;
pub(crate) const JO_F_INIT_ALL_CTE: u32 = 1 << 10;

/// Snapshot of a PostgreSQL `Plan` node.
#[derive(Copy, Clone, Debug, Default)]
pub struct JoPlanInfo {
    pub kind: u8,
    pub jointype: u8,
    pub raw_tag: i32,
    pub flags: u32,
    pub scanrelid: u32,
    pub cte_plan_id: i32,
    pub index_oid: u32,
    pub lefttree: PgPtr,
    pub righttree: PgPtr,
    pub subplan: PgPtr,
    pub children: PgPtr,
    pub custom_relids: PgPtr,
    pub init_plan: PgPtr,
}

/// Snapshot of one `ScanOrigin` lookup from `SiftJoinOrigins`.
#[derive(Copy, Clone, Debug, Default)]
pub struct JoOriginInfo {
    pub valid: bool,
    pub has_cte: bool,
    pub cte_id: i32,
    pub rte: PgPtr,
    pub in_raising: bool,
    pub in_nonempty_quiet: bool,
    pub in_quiet_lookups: bool,
}

/// Snapshot of `PlannedStmt` pointers.
#[derive(Copy, Clone, Debug, Default)]
pub struct JoStmtInfo {
    pub plan_tree: PgPtr,
    pub rtable: PgPtr,
    pub subplans: PgPtr,
}

/// Host callbacks required by `cte_join_order_driver`.
pub trait CteJoinOrderHost: PgAstRead {
    fn stmt_info(&self, stmt: PgPtr) -> JoStmtInfo;
    fn plan_info(&self, plan: PgPtr) -> JoPlanInfo;
    fn quiet_plan(&mut self, plan: PgPtr) -> Result<bool, Self::Error>;
    fn quiet_sort(&mut self, plan: PgPtr) -> Result<bool, Self::Error>;
    fn agg_sorted_drains_ok(&mut self, plan: PgPtr) -> Result<bool, Self::Error>;
    fn join_extra_quiet(&mut self, join: PgPtr, hash_inner: PgPtr) -> Result<bool, Self::Error>;
    fn merge_outer_keys_nonnull(&mut self, merge: PgPtr, outer: PgPtr)
    -> Result<bool, Self::Error>;
    fn root_outer_exprs_ok(
        &mut self,
        plan: PgPtr,
        check_joinqual: bool,
    ) -> Result<bool, Self::Error>;
    fn plan_subplan_ids(
        &mut self,
        plan: PgPtr,
        include_initplan: bool,
    ) -> Result<Vec<i32>, Self::Error>;
    fn initplan_ids(&self, init_plan: PgPtr) -> Vec<i32>;
    fn lookup_rel_ok(
        &mut self,
        rtable: PgPtr,
        rti: u32,
        index_oid: u32,
    ) -> Result<bool, Self::Error>;
    fn rte_raises_itself(&mut self, rte: PgPtr) -> Result<bool, Self::Error>;
    fn subplan_is_quiet(&mut self, stmt: PgPtr, subplan: PgPtr) -> Result<bool, Self::Error>;
    fn scan_origin_id(&self, rtable: PgPtr, rti: u32) -> i32;
    fn origin_info(&self, origins: PgPtr, scan_id: i32) -> JoOriginInfo;
}

#[derive(Clone, Debug, Default)]
struct JoinInput {
    scans: BTreeSet<i32>,
    subplans: BTreeSet<i32>,
    raising_ctes: BTreeSet<i32>,
}

struct JoinOrder {
    stmt: PgPtr,
    stmt_info: JoStmtInfo,
    origins: PgPtr,
    n_joins: usize,
    inputs: Vec<JoinInput>,
    outer_joins: Vec<(i32, u8, i32)>,
    root_subplans: BTreeSet<i32>,
    allow_quiet_gather: bool,
}

impl JoinOrder {
    fn new<H: CteJoinOrderHost>(
        h: &H,
        stmt: PgPtr,
        origins: PgPtr,
        allow_quiet_gather: bool,
    ) -> Self {
        Self {
            stmt,
            stmt_info: h.stmt_info(stmt),
            origins,
            n_joins: 0,
            inputs: Vec::new(),
            outer_joins: Vec::new(),
            root_subplans: BTreeSet::new(),
            allow_quiet_gather,
        }
    }

    fn subplan_at<H: CteJoinOrderHost>(&self, h: &H, plan_id: i32) -> Option<PgPtr> {
        let n = h.list_len(self.stmt_info.subplans);
        if plan_id >= 1 && (plan_id as usize) <= n {
            Some(h.list_nth(self.stmt_info.subplans, (plan_id - 1) as usize))
        } else {
            None
        }
    }
}

#[inline]
fn is_join_kind(k: u8) -> bool {
    matches!(
        k,
        JO_PLAN_HASH_JOIN | JO_PLAN_MERGE_JOIN | JO_PLAN_NEST_LOOP
    )
}

#[inline]
fn is_full_join(pi: &JoPlanInfo) -> bool {
    is_join_kind(pi.kind) && pi.jointype == PG_JOIN_FULL
}

#[inline]
fn is_serial(pi: &JoPlanInfo) -> bool {
    (pi.flags & (JO_F_PARALLEL | JO_F_ASYNC)) == 0
        && !matches!(
            pi.kind,
            JO_PLAN_GATHER | JO_PLAN_GATHER_MERGE | JO_PLAN_WORKTABLE_SCAN | JO_PLAN_FOREIGN_SCAN
        )
        && (pi.flags & JO_F_INIT_ALL_CTE_OR_ANY) != 0
}

fn record_scan<H: CteJoinOrderHost>(
    h: &H,
    order: &JoinOrder,
    input: &mut JoinInput,
    rti: u32,
) -> i32 {
    let id = h.scan_origin_id(order.stmt_info.rtable, rti);
    if id >= 0 {
        input.scans.insert(id);
    }
    id
}

fn quiet_lookup_plan<H: CteJoinOrderHost>(
    h: &mut H,
    plan: PgPtr,
    order: &JoinOrder,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    let pi = h.plan_info(plan);
    if !is_serial(&pi)
        || (pi.flags & (JO_F_HAS_INITPLAN | JO_F_HAS_EXTPARAM)) != 0
        || !h.quiet_plan(plan)?
    {
        return Ok(false);
    }
    if pi.kind == JO_PLAN_MATERIAL {
        return quiet_lookup_plan(h, pi.lefttree, order);
    }
    let index_oid = match pi.kind {
        JO_PLAN_INDEX_SCAN | JO_PLAN_INDEX_ONLY_SCAN => {
            if (pi.flags & JO_F_IDX_HAS_QUAL_ORDER) != 0 {
                return Ok(false);
            }
            pi.index_oid
        }
        JO_PLAN_SEQ_SCAN => 0,
        _ => return Ok(false),
    };
    let id = h.scan_origin_id(order.stmt_info.rtable, pi.scanrelid);
    if id < 0 {
        return Ok(false);
    }
    let oi = h.origin_info(order.origins, id);
    Ok(oi.in_quiet_lookups && h.lookup_rel_ok(order.stmt_info.rtable, pi.scanrelid, index_oid)?)
}

fn quiet_wrapper_child<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    pi: &JoPlanInfo,
) -> Result<PgPtr, H::Error> {
    if pi.kind == JO_PLAN_SORT && h.quiet_sort(p)? {
        return Ok(pi.lefttree);
    }
    if pi.kind == JO_PLAN_SUBQUERY_SCAN && (pi.flags & JO_F_HAS_QUAL) == 0 && h.quiet_plan(p)? {
        return Ok(pi.subplan);
    }
    Ok(PgPtr::default())
}

fn quiet_nonempty_spine<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &JoinOrder,
    input: &mut JoinInput,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    if p.is_null() {
        return Ok(false);
    }
    let pi = h.plan_info(p);
    if !is_serial(&pi) || !h.quiet_plan(p)? {
        return Ok(false);
    }
    match pi.kind {
        JO_PLAN_SORT if h.quiet_sort(p)? => quiet_nonempty_spine(h, pi.lefttree, order, input),
        JO_PLAN_SUBQUERY_SCAN => quiet_nonempty_spine(h, pi.subplan, order, input),
        JO_PLAN_RESULT if (pi.flags & JO_F_RESULT_CONSTQUAL) == 0 => {
            quiet_nonempty_spine(h, pi.lefttree, order, input)
        }
        JO_PLAN_CTE_SCAN => {
            let id = h.scan_origin_id(order.stmt_info.rtable, pi.scanrelid);
            let oi = h.origin_info(order.origins, id);
            if !oi.valid || !oi.has_cte || !oi.in_nonempty_quiet {
                return Ok(false);
            }
            record_scan(h, order, input, pi.scanrelid);
            input.subplans.insert(pi.cte_plan_id);
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn incremental_merge_drains<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &mut JoinOrder,
    input: &mut JoinInput,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    if p.is_null() {
        return Ok(false);
    }
    let pi = h.plan_info(p);
    if !is_serial(&pi) {
        return Ok(false);
    }
    if pi.kind == JO_PLAN_AGG {
        return Ok(
            h.agg_sorted_drains_ok(p)? && incremental_merge_drains(h, pi.lefttree, order, input)?
        );
    }
    if !h.quiet_plan(p)? {
        return Ok(false);
    }
    if pi.kind == JO_PLAN_INC_SORT && h.quiet_sort(p)? {
        return incremental_merge_drains(h, pi.lefttree, order, input);
    }
    if pi.kind == JO_PLAN_SUBQUERY_SCAN {
        return incremental_merge_drains(h, pi.subplan, order, input);
    }
    if pi.kind == JO_PLAN_RESULT && (pi.flags & JO_F_RESULT_CONSTQUAL) == 0 {
        return incremental_merge_drains(h, pi.lefttree, order, input);
    }
    if pi.kind == JO_PLAN_MERGE_JOIN && pi.jointype == PG_JOIN_LEFT {
        let right = pi.righttree;
        let mut blocking = right;
        while !blocking.is_null() {
            let bi = h.plan_info(blocking);
            if bi.kind == JO_PLAN_MATERIAL && is_serial(&bi) && h.quiet_plan(blocking)? {
                blocking = bi.lefttree;
            } else {
                break;
            }
        }
        if !h.join_extra_quiet(p, PgPtr::default())?
            || !quiet_nonempty_spine(h, pi.lefttree, order, input)?
            || blocking.is_null()
        {
            return Ok(false);
        }
        let bi = h.plan_info(blocking);
        let blk_ok = is_serial(&bi)
            && ((bi.kind == JO_PLAN_SORT && h.quiet_sort(blocking)?)
                || (bi.kind == JO_PLAN_AGG && (bi.flags & JO_F_AGG_PLAIN_NO_GSETS) != 0));
        return Ok(blk_ok && inspect_plan_walk(h, right, order, Some(input), false)?);
    }
    Ok(false)
}

fn inspect_join<H: CteJoinOrderHost>(
    h: &mut H,
    join: PgPtr,
    pi: &JoPlanInfo,
    order: &mut JoinOrder,
) -> Result<Option<bool>, H::Error> {
    let outer = pi.lefttree;
    let inner = pi.righttree;
    if !h.quiet_plan(join)? || !h.join_extra_quiet(join, PgPtr::default())? {
        return Ok(None);
    }
    order.n_joins += 1;
    if pi.kind == JO_PLAN_HASH_JOIN {
        let ii = h.plan_info(inner);
        if ii.kind != JO_PLAN_HASH
            || !is_serial(&ii)
            || (ii.flags & JO_F_HAS_INITPLAN) != 0
            || !h.quiet_plan(inner)?
            || !h.join_extra_quiet(join, inner)?
        {
            return Ok(None);
        }
        let Some(_inner_drains) = inspect_tree(h, ii.lefttree, order)? else {
            return Ok(None);
        };
        let Some(outer_drains) = inspect_tree(h, outer, order)? else {
            return Ok(None);
        };
        return Ok(Some(outer_drains));
    }
    if pi.kind == JO_PLAN_MERGE_JOIN {
        let Some(outer_drains) = inspect_tree(h, outer, order)? else {
            return Ok(None);
        };
        if !outer_drains {
            return Ok(None);
        }
        let Some(inner_drains) = inspect_tree(h, inner, order)? else {
            return Ok(None);
        };
        return Ok(Some(
            inner_drains && h.merge_outer_keys_nonnull(join, outer)?,
        ));
    }
    Ok(None)
}

fn inspect_tree<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &mut JoinOrder,
) -> Result<Option<bool>, H::Error> {
    h.check_stack_and_int()?;
    let pi = h.plan_info(p);
    if !is_serial(&pi) {
        return Ok(None);
    }
    if is_full_join(&pi) {
        return inspect_join(h, p, &pi, order);
    }
    let child = quiet_wrapper_child(h, p, &pi)?;
    if !child.is_null() {
        let before = order.inputs.len();
        let Some(mut drains) = inspect_tree(h, child, order)? else {
            return Ok(None);
        };
        if pi.kind == JO_PLAN_SORT {
            drains = true;
        } else if order.inputs.len() == before + 1
            && let Some(last) = order.inputs.last_mut()
        {
            let id = h.scan_origin_id(order.stmt_info.rtable, pi.scanrelid);
            if id >= 0 {
                last.scans.insert(id);
            }
        }
        return Ok(Some(drains));
    }
    if pi.kind == JO_PLAN_INC_SORT && h.quiet_sort(p)? {
        let mut input = JoinInput::default();
        if !incremental_merge_drains(h, p, order, &mut input)? {
            return Ok(None);
        }
        order.inputs.push(input);
        return Ok(Some(true));
    }
    let drains = pi.kind == JO_PLAN_AGG && (pi.flags & JO_F_AGG_PLAIN_NO_GSETS) != 0;
    let mut input = JoinInput::default();
    if !inspect_plan_walk(h, p, order, Some(&mut input), false)? {
        return Ok(None);
    }
    order.inputs.push(input);
    Ok(Some(drains))
}

fn walk_subplan_ids<H: CteJoinOrderHost>(
    h: &mut H,
    ids: &[i32],
    order: &mut JoinOrder,
    mut input: Option<&mut JoinInput>,
    quiet_only: bool,
) -> Result<bool, H::Error> {
    for &id in ids {
        if let Some(inp) = input.as_deref_mut() {
            if let Some(sub) = order.subplan_at(h, id)
                && inp.subplans.insert(id)
                && !inspect_plan_walk(h, sub, order, Some(inp), quiet_only)?
            {
                return Ok(false);
            }
        } else if !order.root_subplans.contains(&id) {
            let Some(sub) = order.subplan_at(h, id) else {
                return Ok(false);
            };
            if !inspect_plan_walk(h, sub, order, None, true)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn inspect_plan_walk<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &mut JoinOrder,
    mut input: Option<&mut JoinInput>,
    quiet_only: bool,
) -> Result<bool, H::Error> {
    if p.is_null() {
        return Ok(true);
    }
    h.check_stack_and_int()?;
    let pi = h.plan_info(p);
    if matches!(pi.kind, JO_PLAN_GATHER | JO_PLAN_GATHER_MERGE)
        && order.allow_quiet_gather
        && (pi.flags & JO_F_HAS_INITPLAN) == 0
        && h.quiet_plan(p)?
    {
        return inspect_plan_walk(h, pi.lefttree, order, input, true);
    }
    if quiet_only {
        if is_full_join(&pi)
            || matches!(pi.kind, JO_PLAN_WORKTABLE_SCAN | JO_PLAN_FOREIGN_SCAN)
            || !h.quiet_plan(p)?
        {
            return Ok(false);
        }
        let gather_ok = order.allow_quiet_gather
            && (matches!(pi.kind, JO_PLAN_GATHER | JO_PLAN_GATHER_MERGE)
                || (pi.flags & JO_F_PARALLEL) != 0);
        if (!is_serial(&pi) && !gather_ok) || (pi.flags & JO_F_INIT_ALL_CTE) == 0 {
            return Ok(false);
        }
    } else if !is_serial(&pi) || is_full_join(&pi) {
        return Ok(false);
    }

    if pi.kind == JO_PLAN_CTE_SCAN {
        let plan_id = pi.cte_plan_id;
        let id = if let Some(inp) = input.as_deref_mut() {
            record_scan(h, order, inp, pi.scanrelid)
        } else {
            h.scan_origin_id(order.stmt_info.rtable, pi.scanrelid)
        };
        if input.is_none() && order.root_subplans.contains(&plan_id) {
            return Ok(true);
        }
        let oi = h.origin_info(order.origins, id);
        let Some(subplan) = order.subplan_at(h, plan_id) else {
            return Ok(false);
        };
        if !oi.valid || !oi.has_cte {
            return Ok(false);
        }
        let cte_raises = oi.in_raising && !h.subplan_is_quiet(order.stmt, subplan)?;
        if quiet_only && cte_raises {
            return Ok(false);
        }
        if let Some(inp) = input {
            if inp.subplans.insert(plan_id) {
                if cte_raises {
                    inp.raising_ctes.insert(oi.cte_id);
                }
                return inspect_plan_walk(h, subplan, order, Some(inp), quiet_only);
            }
            return Ok(true);
        }
        return inspect_plan_walk(h, subplan, order, None, true);
    }
    if pi.scanrelid > 0 {
        let id = if let Some(inp) = input.as_deref_mut() {
            record_scan(h, order, inp, pi.scanrelid)
        } else {
            h.scan_origin_id(order.stmt_info.rtable, pi.scanrelid)
        };
        if quiet_only {
            let oi = h.origin_info(order.origins, id);
            if oi.valid && h.rte_raises_itself(oi.rte)? {
                return Ok(false);
            }
        }
    }
    if pi.kind == JO_PLAN_SUBQUERY_SCAN {
        return inspect_plan_walk(h, pi.subplan, order, input, quiet_only);
    }
    if pi.kind == JO_PLAN_CUSTOM_SCAN
        && let Some(inp) = input.as_deref_mut()
    {
        for r in h.bms_members(pi.custom_relids) {
            record_scan(h, order, inp, r);
        }
    }
    let init_ids = h.initplan_ids(pi.init_plan);
    if !walk_subplan_ids(h, &init_ids, order, input.as_deref_mut(), quiet_only)? {
        return Ok(false);
    }
    let expr_ids = h.plan_subplan_ids(p, false)?;
    if !walk_subplan_ids(h, &expr_ids, order, input.as_deref_mut(), quiet_only)? {
        return Ok(false);
    }
    for child in list_ptrs(h, pi.children) {
        if !inspect_plan_walk(h, child, order, input.as_deref_mut(), quiet_only)? {
            return Ok(false);
        }
    }
    Ok(
        inspect_plan_walk(h, pi.lefttree, order, input.as_deref_mut(), quiet_only)?
            && inspect_plan_walk(h, pi.righttree, order, input, quiet_only)?,
    )
}

fn root_side_uses_root_ctes<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &mut JoinOrder,
    allow_cte_raises: bool,
) -> Result<bool, H::Error> {
    if p.is_null() {
        return Ok(true);
    }
    h.check_stack_and_int()?;
    let pi = h.plan_info(p);
    let node_ok = if allow_cte_raises {
        is_serial(&pi) && h.root_outer_exprs_ok(p, false)?
    } else {
        is_serial(&pi) && h.quiet_plan(p)?
    };
    if is_full_join(&pi) || !node_ok {
        return Ok(false);
    }
    if pi.kind == JO_PLAN_CTE_SCAN {
        let plan_id = pi.cte_plan_id;
        if order.root_subplans.contains(&plan_id) {
            return Ok(true);
        }
        let id = h.scan_origin_id(order.stmt_info.rtable, pi.scanrelid);
        let oi = h.origin_info(order.origins, id);
        let Some(sub) = order.subplan_at(h, plan_id) else {
            return Ok(false);
        };
        if !oi.valid || !oi.has_cte {
            return Ok(false);
        }
        if !oi.in_raising {
            return inspect_plan_walk(h, sub, order, None, true);
        }
        return Ok(allow_cte_raises && root_side_uses_root_ctes(h, sub, order, true)?);
    }
    if pi.kind == JO_PLAN_SUBQUERY_SCAN {
        return root_side_uses_root_ctes(h, pi.subplan, order, allow_cte_raises);
    }
    if pi.kind == JO_PLAN_RESULT && (pi.flags & JO_F_RESULT_CONSTQUAL) != 0 {
        return Ok(false);
    }
    if matches!(
        pi.kind,
        JO_PLAN_HASH
            | JO_PLAN_SORT
            | JO_PLAN_INC_SORT
            | JO_PLAN_MATERIAL
            | JO_PLAN_AGG
            | JO_PLAN_WINDOW_AGG
            | JO_PLAN_RESULT
            | JO_PLAN_HASH_JOIN
            | JO_PLAN_MERGE_JOIN
            | JO_PLAN_NEST_LOOP
    ) {
        return Ok(
            root_side_uses_root_ctes(h, pi.lefttree, order, allow_cte_raises)?
                && root_side_uses_root_ctes(h, pi.righttree, order, allow_cte_raises)?,
        );
    }
    Ok(false)
}

fn inspect_outer_join<H: CteJoinOrderHost>(
    h: &mut H,
    join: PgPtr,
    pi: &JoPlanInfo,
    order: &mut JoinOrder,
) -> Result<Option<bool>, H::Error> {
    let is_hash = pi.kind == JO_PLAN_HASH_JOIN;
    let right_hash = !pi.righttree.is_null() && h.plan_info(pi.righttree).kind == JO_PLAN_HASH;
    let left = pi.lefttree;
    let right = if right_hash {
        h.plan_info(pi.righttree).lefttree
    } else {
        pi.righttree
    };
    let jt = pi.jointype;
    let raises = !h.quiet_plan(join)? || !h.join_extra_quiet(join, PgPtr::default())?;
    let n_joins = order.n_joins;
    let n_inputs = order.inputs.len();
    let n_outer = order.outer_joins.len();
    let saved_root = order.root_subplans.clone();

    if jt == PG_JOIN_FULL {
        if inspect_join(h, join, pi, order)?.is_some() {
            return Ok(Some(false));
        }
        order.n_joins = n_joins;
        order.inputs.truncate(n_inputs);
    }
    if is_serial(pi) && h.root_outer_exprs_ok(join, true)? {
        for side in 0..2i32 {
            let sibling = if side == 0 { pi.righttree } else { left };
            let side_ok = if side == 0 {
                matches!(jt, PG_JOIN_LEFT | PG_JOIN_INNER | PG_JOIN_FULL)
            } else {
                matches!(jt, PG_JOIN_RIGHT | PG_JOIN_INNER | PG_JOIN_FULL)
                    && (!is_hash || right_hash)
            };
            if !side_ok {
                continue;
            }
            let target = if side == 0 { left } else { right };
            if let Some(via_cte) = inspect_root(h, target, order, false)?
                && (!raises || via_cte)
                && root_side_uses_root_ctes(h, sibling, order, via_cte)?
            {
                if raises || !root_side_uses_root_ctes(h, sibling, order, false)? {
                    order.outer_joins.push((pi.raw_tag, jt, side));
                }
                return Ok(Some(via_cte));
            }
            order.n_joins = n_joins;
            order.inputs.truncate(n_inputs);
            order.outer_joins.truncate(n_outer);
            order.root_subplans = saved_root.clone();
        }
    }
    Ok(None)
}

fn inspect_root<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &mut JoinOrder,
    needs_sort: bool,
) -> Result<Option<bool>, H::Error> {
    h.check_stack_and_int()?;
    if p.is_null() {
        return Ok(None);
    }
    let pi = h.plan_info(p);
    if !is_serial(&pi) {
        return Ok(None);
    }
    if is_join_kind(pi.kind) {
        return if needs_sort {
            Ok(None)
        } else {
            inspect_outer_join(h, p, &pi, order)
        };
    }
    if pi.kind == JO_PLAN_CTE_SCAN {
        let plan_id = pi.cte_plan_id;
        if !needs_sort
            && let Some(sub) = order.subplan_at(h, plan_id)
            && order.root_subplans.insert(plan_id)
            && inspect_root(h, sub, order, false)?.is_some()
        {
            return Ok(Some(true));
        }
        return Ok(None);
    }
    if pi.kind == JO_PLAN_SORT && h.quiet_sort(p)? {
        return inspect_root(h, pi.lefttree, order, false);
    }
    if pi.kind == JO_PLAN_INC_SORT && h.quiet_sort(p)? {
        return inspect_root(h, pi.lefttree, order, true);
    }
    if pi.kind == JO_PLAN_SUBQUERY_SCAN {
        let need = needs_sort || (pi.flags & JO_F_HAS_QUAL) != 0 || !h.quiet_plan(p)?;
        return inspect_root(h, pi.subplan, order, need);
    }
    if pi.kind == JO_PLAN_RESULT && (pi.flags & JO_F_RESULT_CONSTQUAL) == 0 {
        let need = needs_sort || (pi.flags & JO_F_HAS_QUAL) != 0 || !h.quiet_plan(p)?;
        return inspect_root(h, pi.lefttree, order, need);
    }
    if pi.kind == JO_PLAN_WINDOW_AGG {
        if (pi.flags & JO_F_WIN_HAS_OFFSETS) == 0
            && inspect_root(h, pi.lefttree, order, true)?.is_some()
        {
            return Ok(Some(false));
        }
        return Ok(None);
    }
    Ok(None)
}

fn collect_used_subplans_plan<H: CteJoinOrderHost>(
    h: &mut H,
    p: PgPtr,
    order: &JoinOrder,
    used: &mut BTreeSet<i32>,
) -> Result<(), H::Error> {
    if p.is_null() {
        return Ok(());
    }
    h.check_stack_and_int()?;
    let pi = h.plan_info(p);
    let mut ids = h.plan_subplan_ids(p, true)?;
    if pi.kind == JO_PLAN_CTE_SCAN {
        ids.push(pi.cte_plan_id);
    }
    if pi.kind == JO_PLAN_SUBQUERY_SCAN {
        collect_used_subplans_plan(h, pi.subplan, order, used)?;
    }
    for id in ids {
        if let Some(sub) = order.subplan_at(h, id)
            && used.insert(id)
        {
            collect_used_subplans_plan(h, sub, order, used)?;
        }
    }
    for child in list_ptrs(h, pi.children) {
        collect_used_subplans_plan(h, child, order, used)?;
    }
    collect_used_subplans_plan(h, pi.lefttree, order, used)?;
    collect_used_subplans_plan(h, pi.righttree, order, used)?;
    Ok(())
}

fn inspect_order<H: CteJoinOrderHost>(h: &mut H, order: &mut JoinOrder) -> Result<bool, H::Error> {
    let Some(via_cte) = inspect_root(h, order.stmt_info.plan_tree, order, false)? else {
        return Ok(false);
    };
    if order.n_joins < 1 || order.inputs.len() != order.n_joins + 1 {
        return Ok(false);
    }
    let mut raising_ctes: BTreeSet<i32> = BTreeSet::new();
    let mut subplans = order.root_subplans.clone();
    for inp in &order.inputs {
        if inp.raising_ctes.iter().any(|x| raising_ctes.contains(x)) {
            return Ok(false);
        }
        raising_ctes.extend(&inp.raising_ctes);
        subplans.extend(&inp.subplans);
    }
    let mut used = BTreeSet::new();
    collect_used_subplans_plan(h, order.stmt_info.plan_tree, order, &mut used)?;
    for (idx, sub) in list_ptrs(h, order.stmt_info.subplans)
        .into_iter()
        .enumerate()
    {
        let id = (idx + 1) as i32;
        if used.contains(&id)
            && !subplans.contains(&id)
            && !quiet_lookup_plan(h, sub, order)?
            && !root_side_uses_root_ctes(h, sub, order, via_cte)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn orders_match_sets(a: &JoinOrder, b: &JoinOrder, swapped: bool) -> bool {
    let n = a.inputs.len();
    if n == 0 || n != b.inputs.len() || a.outer_joins != b.outer_joins || (swapped && n != 2) {
        return false;
    }
    for i in 0..n {
        let bi = if swapped { 1 - i } else { i };
        let mut a_other: BTreeSet<i32> = BTreeSet::new();
        let mut b_other: BTreeSet<i32> = BTreeSet::new();
        let mut b_other_raising: BTreeSet<i32> = BTreeSet::new();
        for j in 0..n {
            if j == i {
                continue;
            }
            let bj = if swapped { 1 - j } else { j };
            a_other.extend(&a.inputs[j].scans);
            b_other.extend(&b.inputs[bj].scans);
            b_other_raising.extend(&b.inputs[bj].raising_ctes);
        }
        let mut overlaps_rew = false;
        for &s in &a.inputs[i].scans {
            if a_other.contains(&s) {
                continue;
            }
            if b_other.contains(&s) {
                return false;
            }
            if b.inputs[bi].scans.contains(&s) {
                overlaps_rew = true;
            }
        }
        if !overlaps_rew
            || a.inputs[i]
                .raising_ctes
                .iter()
                .any(|c| b_other_raising.contains(c))
        {
            return false;
        }
    }
    true
}

/// Public entry for `sift_cte_same_join_order` / `sift_cte_swapped_join_order`.
pub fn run_join_orders_match<H: CteJoinOrderHost>(
    h: &mut H,
    plain: PgPtr,
    rewritten: PgPtr,
    origins: PgPtr,
    swapped: bool,
) -> Result<bool, H::Error> {
    if origins.is_null() {
        return Ok(false);
    }
    let mut a = JoinOrder::new(h, plain, origins, true);
    let mut b = JoinOrder::new(h, rewritten, origins, false);
    if !inspect_order(h, &mut a)? || !inspect_order(h, &mut b)? {
        return Ok(false);
    }
    Ok(orders_match_sets(&a, &b, swapped))
}

/// Test entrypoint backing `sift_test_unmapped_cte_scan`.
pub fn run_test_unmapped_cte_scan<H: CteJoinOrderHost>(
    h: &mut H,
    scan: PgPtr,
    stmt: PgPtr,
    origins: PgPtr,
) -> Result<bool, H::Error> {
    let mut order = JoinOrder::new(h, stmt, origins, false);
    Ok(!inspect_plan_walk(h, scan, &mut order, None, true)?)
}
