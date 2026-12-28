//! Consumer-proven `GROUPING SETS` simplification and pruning (`gsets.c`).
//!
//! Pure PostgreSQL-independent analysis:
//! - Single-set `GROUPING SETS ((a, b))` equivalence to plain `GROUP BY a, b`.
//! - Whole-query top-down non-NULL demand propagation through `WHERE`/`ON`
//!   predicates, `UNION ALL` branches, partition-preserving window queries,
//!   subqueries, and multi-reader CTEs, followed by sound grouping-set pruning.

use std::collections::{BTreeSet, HashMap, HashSet};

/// Maximum number of expanded grouping sets eligible for pruning.
pub(crate) const GSET_PRUNE_MAX_SETS: usize = 256;

/// Checks whether an expanded `GROUPING SETS` list represents a single
/// non-empty set identical (as a set of `tleSortGroupRef` IDs) to `group_refs`.
pub fn is_single_set_plain_group_by(n_sets: usize, first_set: &[u32], group_refs: &[u32]) -> bool {
    if n_sets != 1 || first_set.is_empty() {
        return false;
    }
    let set_refs: HashSet<u32> = first_set.iter().copied().collect();
    let grp_refs: HashSet<u32> = group_refs.iter().copied().collect();
    set_refs == grp_refs
}

/// Boolean operator kind in `GsetExprIr`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GsetBoolOp {
    And,
    Or,
    Not,
}

/// Join type in `GsetJoinNode`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GsetJoinKind {
    Inner,
    Left,
    Right,
    Other,
}

/// Compact expression IR for non-NULL demand extraction.
#[derive(Clone, Debug)]
pub enum GsetExprIr {
    /// Level-0 `Var(varno, varattno)` with `varattno > 0`.
    Var { rti: u32, attno: i16 },
    /// Strict operator/function call: NULL if any argument is NULL.
    StrictCall(Vec<u32>),
    /// `IS NULL` / `IS NOT NULL` (only non-row arguments are recorded).
    NullTest { is_not_null: bool, arg: u32 },
    /// `AND` / `OR` / `NOT` boolean expression.
    BoolOp { op: GsetBoolOp, args: Vec<u32> },
    /// `IS TRUE` or `IS FALSE` boolean test.
    BoolTestTrueFalse { arg: u32 },
    /// `lhs = ANY(arr)` with strict operator (`useOr == true`).
    SaopAnyStrict { lhs: u32 },
    /// `ANY_SUBLINK` with non-null `testexpr`.
    SubLinkAny { testexpr: u32 },
    /// Anything else (never proves non-NULL).
    Opaque,
}

/// Compact join-tree node for `collect_rti_quals`.
#[derive(Clone, Debug)]
pub enum GsetJoinNode {
    RangeTblRef {
        rti: u32,
    },
    From {
        children: Vec<u32>,
        qual: Option<u32>,
    },
    Join {
        kind: GsetJoinKind,
        larg: u32,
        rarg: u32,
        qual: Option<u32>,
    },
}

/// Compact set-operation node for `union_all_setop_has_rti`.
#[derive(Clone, Debug)]
pub enum GsetSetOpNode {
    RangeTblRef {
        rti: u32,
    },
    SetOp {
        is_union_all: bool,
        larg: u32,
        rarg: u32,
    },
}

/// RTE descriptor inside one `GsetQueryIr`.
#[derive(Clone, Debug)]
pub struct GsetRteIr {
    pub rti: u32,
    pub has_security_quals: bool,
    pub kind: GsetRteKind,
}

/// Relevant RTE kinds for demand propagation.
#[derive(Clone, Debug)]
pub enum GsetRteKind {
    Subquery {
        query_id: u32,
    },
    Cte {
        name: String,
        levelsup: u32,
        self_reference: bool,
    },
    Other,
}

/// Target entry metadata for passthrough and grouping-key mapping.
#[derive(Copy, Clone, Debug, Default)]
pub struct GsetTargetIr {
    pub resno: i16,
    pub resjunk: bool,
    /// Plain level-0 `Var(rti, attno)` for passthrough queries (`rti == 0` if none).
    pub plain_var_rti: u32,
    pub plain_var_attno: i16,
    /// Mapped `tleSortGroupRef` in `groupClause` (0 if unmapped or not window-isolated).
    pub group_ref: u32,
}

/// CTE definition owned by a query.
#[derive(Clone, Debug)]
pub struct GsetCteIr {
    pub name: String,
    pub recursive: bool,
    pub refcount: i32,
    pub body_query_id: Option<u32>,
}

/// Per-query metadata extracted from PostgreSQL `Query`.
#[derive(Clone, Debug, Default)]
pub struct GsetQueryIr {
    pub is_select: bool,
    pub has_setops: bool,
    pub has_window_funcs: bool,
    pub union_all_passthrough_ok: bool,
    pub quals_safe: bool,
    pub passthrough_safe: bool,
    pub prune_eligible: bool,
    pub n_rtes: u32,
    pub jointree_root: Option<u32>,
    pub setop_root: Option<u32>,
    pub rtes: Vec<GsetRteIr>,
    pub targets: Vec<GsetTargetIr>,
    /// Partition keys per `WindowClause`: each clause holds plain `(rti, attno)` pairs.
    pub window_partitions: Vec<Vec<(u32, i16)>>,
    pub sublink_queries: Vec<u32>,
    pub ctes: Vec<GsetCteIr>,
    /// Expanded grouping sets (populated when `prune_eligible` and `< GSET_PRUNE_MAX_SETS`).
    pub expanded_sets: Vec<Vec<u32>>,
    /// `tleSortGroupRef` values from `q->groupClause`.
    pub group_clause_refs: Vec<u32>,
}

/// Result of pruning one query's grouping sets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GsetPruneAction {
    pub query_id: u32,
    /// Indices into `expanded_sets` to retain (in original order).
    pub kept_set_indices: Vec<u32>,
}

/// Whole-query graph for consumer-proven `GROUPING SETS` pruning.
#[derive(Clone, Debug, Default)]
pub struct GsetPruneGraph {
    pub queries: Vec<GsetQueryIr>,
    pub exprs: Vec<GsetExprIr>,
    pub join_nodes: Vec<GsetJoinNode>,
    pub setop_nodes: Vec<GsetSetOpNode>,
}

struct FindCteReadersArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    demands: &'a0 HashMap<u32, BTreeSet<i16>>,
    qid: u32,
    cte_name: &'a1 str,
    depth: u32,
    walk_ctes: bool,
    found: &'a2 mut i32,
    aborted: &'a3 mut bool,
    demand: &'a4 mut Option<BTreeSet<i16>>,
}
impl GsetPruneGraph {
    pub fn push_query(&mut self, q: GsetQueryIr) -> u32 {
        let id = self.queries.len() as u32;
        self.queries.push(q);
        id
    }

    pub fn push_expr(&mut self, e: GsetExprIr) -> u32 {
        let id = self.exprs.len() as u32;
        self.exprs.push(e);
        id
    }

    pub fn push_join_node(&mut self, n: GsetJoinNode) -> u32 {
        let id = self.join_nodes.len() as u32;
        self.join_nodes.push(n);
        id
    }

    pub fn push_setop_node(&mut self, n: GsetSetOpNode) -> u32 {
        let id = self.setop_nodes.len() as u32;
        self.setop_nodes.push(n);
        id
    }

    /// Runs top-down demand propagation and returns all sound pruning actions.
    pub fn solve(&self, root_query_id: u32) -> Vec<GsetPruneAction> {
        let mut demands: HashMap<u32, BTreeSet<i16>> = HashMap::new();
        let mut actions = Vec::new();
        self.walk_query(root_query_id, None, &mut demands, &mut actions);
        actions
    }

    fn expr_null_if_var_null(&self, expr_id: u32, rti: u32, out: &mut BTreeSet<i16>) {
        let Some(expr) = self.exprs.get(expr_id as usize) else {
            return;
        };
        match expr {
            GsetExprIr::Var { rti: v_rti, attno } => {
                if *v_rti == rti && *attno > 0 {
                    out.insert(*attno);
                }
            }
            GsetExprIr::StrictCall(args) => {
                for &arg in args {
                    self.expr_null_if_var_null(arg, rti, out);
                }
            }
            GsetExprIr::NullTest { .. }
            | GsetExprIr::BoolOp { .. }
            | GsetExprIr::BoolTestTrueFalse { .. }
            | GsetExprIr::SaopAnyStrict { .. }
            | GsetExprIr::SubLinkAny { .. }
            | GsetExprIr::Opaque => {}
        }
    }

    fn qual_demands_notnull(&self, expr_id: u32, rti: u32) -> BTreeSet<i16> {
        let mut out = BTreeSet::new();
        let Some(expr) = self.exprs.get(expr_id as usize) else {
            return out;
        };
        match expr {
            GsetExprIr::NullTest { is_not_null, arg } => {
                if *is_not_null {
                    self.expr_null_if_var_null(*arg, rti, &mut out);
                }
            }
            GsetExprIr::BoolOp { op, args } => match op {
                GsetBoolOp::And => {
                    for &arg in args {
                        let sub = self.qual_demands_notnull(arg, rti);
                        out.extend(sub);
                    }
                }
                GsetBoolOp::Or => {
                    let mut first = true;
                    for &arg in args {
                        let sub = self.qual_demands_notnull(arg, rti);
                        if first {
                            out = sub;
                            first = false;
                        } else {
                            out.retain(|a| sub.contains(a));
                        }
                        if out.is_empty() {
                            break;
                        }
                    }
                }
                GsetBoolOp::Not => {
                    if let [arg_id] = args.as_slice()
                        && let Some(GsetExprIr::NullTest {
                            is_not_null: false,
                            arg,
                        }) = self.exprs.get(*arg_id as usize)
                    {
                        self.expr_null_if_var_null(*arg, rti, &mut out);
                    }
                }
            },
            GsetExprIr::BoolTestTrueFalse { arg }
            | GsetExprIr::SaopAnyStrict { lhs: arg }
            | GsetExprIr::SubLinkAny { testexpr: arg } => {
                self.expr_null_if_var_null(*arg, rti, &mut out);
            }
            GsetExprIr::Var { .. } | GsetExprIr::StrictCall(_) => {
                self.expr_null_if_var_null(expr_id, rti, &mut out);
            }
            GsetExprIr::Opaque => {}
        }
        out
    }

    fn collect_rti_quals(&self, node_id: u32, rti: u32, quals_out: &mut Vec<u32>) -> bool {
        let Some(node) = self.join_nodes.get(node_id as usize) else {
            return false;
        };
        match node {
            GsetJoinNode::RangeTblRef { rti: ref_rti } => *ref_rti == rti,
            GsetJoinNode::From { children, qual } => {
                for &child in children {
                    if self.collect_rti_quals(child, rti, quals_out) {
                        if let Some(q) = qual {
                            quals_out.push(*q);
                        }
                        return true;
                    }
                }
                false
            }
            GsetJoinNode::Join {
                kind,
                larg,
                rarg,
                qual,
            } => {
                if self.collect_rti_quals(*larg, rti, quals_out) {
                    if let Some(q) = qual
                        && matches!(kind, GsetJoinKind::Inner | GsetJoinKind::Right)
                    {
                        quals_out.push(*q);
                    }
                    return true;
                }
                if self.collect_rti_quals(*rarg, rti, quals_out) {
                    if let Some(q) = qual
                        && matches!(kind, GsetJoinKind::Inner | GsetJoinKind::Left)
                    {
                        quals_out.push(*q);
                    }
                    return true;
                }
                false
            }
        }
    }

    fn union_all_setop_has_rti(&self, node_id: u32, rti: u32, found: &mut bool) -> bool {
        let Some(node) = self.setop_nodes.get(node_id as usize) else {
            return false;
        };
        match node {
            GsetSetOpNode::RangeTblRef { rti: ref_rti } => {
                if *ref_rti == rti {
                    *found = true;
                }
                true
            }
            GsetSetOpNode::SetOp {
                is_union_all,
                larg,
                rarg,
            } => {
                *is_union_all
                    && self.union_all_setop_has_rti(*larg, rti, found)
                    && self.union_all_setop_has_rti(*rarg, rti, found)
            }
        }
    }

    fn window_isolates_var(q: &GsetQueryIr, rti: u32, attno: i16) -> bool {
        if q.window_partitions.is_empty() {
            return false;
        }
        q.window_partitions
            .iter()
            .all(|parts| !parts.is_empty() && parts.contains(&(rti, attno)))
    }

    fn rti_demanded_notnull(
        &self,
        demands: &HashMap<u32, BTreeSet<i16>>,
        reader_id: u32,
        rti: u32,
    ) -> BTreeSet<i16> {
        let mut demanded = BTreeSet::new();
        let Some(reader) = self.queries.get(reader_id as usize) else {
            return demanded;
        };
        if !reader.is_select || rti < 1 || rti > reader.n_rtes {
            return demanded;
        }
        if reader
            .rtes
            .iter()
            .find(|r| r.rti == rti)
            .is_some_and(|r| r.has_security_quals)
        {
            return demanded;
        }

        let parent_demand = demands.get(&reader_id);
        if reader.has_setops {
            if let (Some(pd), Some(setop_root)) = (parent_demand, reader.setop_root)
                && reader.union_all_passthrough_ok
            {
                let mut found = false;
                if self.union_all_setop_has_rti(setop_root, rti, &mut found) && found {
                    return pd.clone();
                }
            }
            return demanded;
        }

        if !reader.quals_safe {
            return demanded;
        }

        if let Some(jt_root) = reader.jointree_root {
            let mut quals = Vec::new();
            if self.collect_rti_quals(jt_root, rti, &mut quals) {
                for qexpr in quals {
                    demanded.extend(self.qual_demands_notnull(qexpr, rti));
                }
            }
        }

        if let Some(pd) = parent_demand
            && reader.passthrough_safe
        {
            for &out_resno in pd {
                if out_resno < 1 {
                    continue;
                }
                let Some(te) = reader.targets.get((out_resno - 1) as usize) else {
                    continue;
                };
                if te.resjunk {
                    continue;
                }
                if te.plain_var_rti == rti
                    && te.plain_var_attno > 0
                    && (!reader.has_window_funcs
                        || Self::window_isolates_var(reader, rti, te.plain_var_attno))
                {
                    demanded.insert(te.plain_var_attno);
                }
            }
        }
        demanded
    }

    fn prune_query_gsets(&self, qid: u32, demanded: &BTreeSet<i16>) -> Option<GsetPruneAction> {
        let q = self.queries.get(qid as usize)?;
        if !q.prune_eligible || demanded.is_empty() || q.expanded_sets.is_empty() {
            return None;
        }
        if q.expanded_sets.len() >= GSET_PRUNE_MAX_SETS {
            return None;
        }

        let mut req_refs = Vec::new();
        for &out_resno in demanded {
            if out_resno < 1 {
                continue;
            }
            let Some(te) = q.targets.get((out_resno - 1) as usize) else {
                continue;
            };
            if te.resjunk || te.group_ref == 0 {
                continue;
            }
            if !req_refs.contains(&te.group_ref) {
                req_refs.push(te.group_ref);
            }
        }
        if req_refs.is_empty() {
            return None;
        }

        let mut kept_indices = Vec::new();
        for (idx, set) in q.expanded_sets.iter().enumerate() {
            if req_refs.iter().all(|r| set.contains(r)) {
                kept_indices.push(idx as u32);
            }
        }
        if kept_indices.is_empty() || kept_indices.len() == q.expanded_sets.len() {
            return None;
        }

        // Preserve PostgreSQL's parser invariant: every groupClause ref must appear in some kept set.
        for &gref in &q.group_clause_refs {
            let covered = kept_indices
                .iter()
                .any(|&idx| q.expanded_sets[idx as usize].contains(&gref));
            if !covered {
                return None;
            }
        }

        Some(GsetPruneAction {
            query_id: qid,
            kept_set_indices: kept_indices,
        })
    }

    fn scan_rtable_for_cte(
        &self,
        demands: &HashMap<u32, BTreeSet<i16>>,
        qid: u32,
        cte_name: &str,
        depth: u32,
        found: &mut i32,
        aborted: &mut bool,
        demand: &mut Option<BTreeSet<i16>>,
    ) {
        let Some(q) = self.queries.get(qid as usize) else {
            return;
        };
        for rte in &q.rtes {
            let GsetRteKind::Cte {
                name,
                levelsup,
                self_reference,
            } = &rte.kind
            else {
                continue;
            };
            if *self_reference || *levelsup != depth || name != cte_name {
                continue;
            }
            let rd = self.rti_demanded_notnull(demands, qid, rte.rti);
            if *found == 0 {
                *demand = Some(rd);
            } else if let Some(cur) = demand.as_mut() {
                cur.retain(|a| rd.contains(a));
            }
            *found += 1;
            if demand.as_ref().is_none_or(BTreeSet::is_empty) {
                *aborted = true;
                return;
            }
        }
    }

    fn find_cte_readers(
        &self,
        FindCteReadersArgs {
            demands,
            qid,
            cte_name,
            depth,
            walk_ctes,
            found,
            aborted,
            demand,
        }: FindCteReadersArgs<'_, '_, '_, '_, '_>,
    ) {
        if *aborted {
            return;
        }
        let Some(q) = self.queries.get(qid as usize) else {
            return;
        };
        for rte in &q.rtes {
            if let GsetRteKind::Subquery { query_id } = rte.kind {
                self.visit_cte_reader_subquery(
                    demands,
                    query_id,
                    cte_name,
                    depth + 1,
                    found,
                    aborted,
                    demand,
                );
                if *aborted {
                    return;
                }
            }
        }
        for &sub_qid in &q.sublink_queries {
            self.visit_cte_reader_subquery(
                demands,
                sub_qid,
                cte_name,
                depth + 1,
                found,
                aborted,
                demand,
            );
            if *aborted {
                return;
            }
        }
        if walk_ctes {
            for cte in &q.ctes {
                if let Some(body_qid) = cte.body_query_id {
                    self.visit_cte_reader_subquery(
                        demands,
                        body_qid,
                        cte_name,
                        depth + 1,
                        found,
                        aborted,
                        demand,
                    );
                    if *aborted {
                        return;
                    }
                }
            }
        }
    }

    fn visit_cte_reader_subquery(
        &self,
        demands: &HashMap<u32, BTreeSet<i16>>,
        qid: u32,
        cte_name: &str,
        depth: u32,
        found: &mut i32,
        aborted: &mut bool,
        demand: &mut Option<BTreeSet<i16>>,
    ) {
        if *aborted {
            return;
        }
        self.scan_rtable_for_cte(demands, qid, cte_name, depth, found, aborted, demand);
        if !*aborted {
            self.find_cte_readers(FindCteReadersArgs {
                demands,
                qid,
                cte_name,
                depth,
                walk_ctes: true,
                found,
                aborted,
                demand,
            });
        }
    }

    fn cte_demanded_notnull(
        &self,
        demands: &HashMap<u32, BTreeSet<i16>>,
        owner_id: u32,
        cte_idx: usize,
    ) -> Option<BTreeSet<i16>> {
        let owner = self.queries.get(owner_id as usize)?;
        let cte = owner.ctes.get(cte_idx)?;
        if cte.recursive || cte.refcount <= 0 || cte.body_query_id.is_none() {
            return None;
        }
        let mut found = 0i32;
        let mut aborted = false;
        let mut demand: Option<BTreeSet<i16>> = None;

        self.scan_rtable_for_cte(
            demands,
            owner_id,
            &cte.name,
            0,
            &mut found,
            &mut aborted,
            &mut demand,
        );
        if !aborted {
            self.find_cte_readers(FindCteReadersArgs {
                demands,
                qid: owner_id,
                cte_name: &cte.name,
                depth: 0,
                walk_ctes: false,
                found: &mut found,
                aborted: &mut aborted,
                demand: &mut demand,
            });
        }
        for later in &owner.ctes[cte_idx + 1..] {
            if aborted {
                break;
            }
            if let Some(body_qid) = later.body_query_id {
                self.visit_cte_reader_subquery(
                    demands,
                    body_qid,
                    &cte.name,
                    1,
                    &mut found,
                    &mut aborted,
                    &mut demand,
                );
            }
        }
        if aborted || found == 0 || found != cte.refcount {
            return None;
        }
        demand.filter(|d| !d.is_empty())
    }

    fn walk_query(
        &self,
        qid: u32,
        demanded: Option<BTreeSet<i16>>,
        demands: &mut HashMap<u32, BTreeSet<i16>>,
        actions: &mut Vec<GsetPruneAction>,
    ) {
        let Some(q) = self.queries.get(qid as usize) else {
            return;
        };
        if let Some(ref d) = demanded {
            demands.insert(qid, d.clone());
            if let Some(act) = self.prune_query_gsets(qid, d) {
                actions.push(act);
            }
        }

        // Propagate top-down to RTE_SUBQUERY children before walking CTEs in reverse.
        for rte in &q.rtes {
            if let GsetRteKind::Subquery { query_id } = rte.kind {
                let child_demand = self.rti_demanded_notnull(demands, qid, rte.rti);
                let opt = (!child_demand.is_empty()).then_some(child_demand);
                self.walk_query(query_id, opt, demands, actions);
            }
        }
        for &sub_qid in &q.sublink_queries {
            self.walk_query(sub_qid, None, demands, actions);
        }

        // Reverse CTE order ensures all consumers of cte[i] are already recorded.
        for i in (0..q.ctes.len()).rev() {
            if let Some(body_qid) = q.ctes[i].body_query_id {
                let cte_demand = self.cte_demanded_notnull(demands, qid, i);
                self.walk_query(body_qid, cte_demand, demands, actions);
            }
        }
    }
}
