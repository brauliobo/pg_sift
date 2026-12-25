//! Arena-indexed `QueryIr`, `RelIr`, `QualIr`, `SpecialJoinIr`, `EquivClassIr`,
//! `PlaceHolderIr`, `CteIr`, and `SetOpIr`.

use crate::expr::{ExprIr, SortGroupIr};
use crate::types::{
    AdaptiveBranch, ExprId, HookStage, IdSet, IndexId, JoinType, PathCost, PgCostParams, PgNodeId,
    PgRuntimeCaps, QualId, QueryFlags, RelId, RelIdSet, RteKind, UpperKind,
};

/// Unique key / unique index metadata extracted from PG catalogs.
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct UniqueKeyIr {
    pub index_oid: u32,
    pub attnums: Vec<i16>,
    pub is_primary: bool,
    pub is_partial: bool,
    pub nulls_not_distinct: bool,
    pub enforced: bool,
}

/// Foreign-key constraint metadata extracted from PG catalogs.
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct FkConstraintIr {
    pub con_oid: u32,
    pub fk_attnums: Vec<i16>,
    pub ref_rel_oid: u32,
    pub ref_attnums: Vec<i16>,
    pub enforced: bool,
}

/// Pre-extracted `pg_statistic` summary for a single column (zero syscache in Rust).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PgColStatIr {
    pub attno: i16,
    pub is_default: bool,
    pub is_unique: bool,
    pub null_frac: f64,
    pub ndistinct: f64,
    pub correlation: f64,
    pub avg_width: i32,
    pub mcv_freqs: Vec<f64>,
    pub mcv_i64: Vec<i64>,
    pub hist_min: Option<i64>,
    pub hist_max: Option<i64>,
}

/// Reference to a Sift columnar index or `sift_table` backing a relation.
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct SiftSourceRef {
    pub is_table: bool,
    pub source_oid: u32,
    pub index_ids: Vec<IndexId>,
}

/// Reference to a Sift BM25 text index on a relation.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Bm25IndexRef {
    pub index_oid: u32,
    pub text_attno: i16,
    pub postings_est: f64,
    pub sel_bm25: f64,
    pub dict_cost: f64,
    pub heap_blocks: f64,
}

/// Relation descriptor (`RelOptInfo` + `RangeTblEntry`) extracted once.
#[derive(Clone, PartialEq, Debug)]
pub struct RelIr {
    pub rti: u32,
    pub rte_kind: RteKind,
    pub rel_oid: u32,
    pub name: String,
    pub alias: String,
    pub is_partitioned: bool,
    pub is_inh_parent: bool,
    pub parent_rti: Option<u32>,
    pub partition_rtis: Vec<u32>,
    pub pg_rows: f64,
    pub pg_tuples: f64,
    pub pg_pages: f64,
    pub allvis_frac: f64,
    pub reltarget_width: i32,
    pub notnull_attnums: IdSet,
    pub unique_key_sets: Vec<UniqueKeyIr>,
    pub fk_constraints: Vec<FkConstraintIr>,
    pub sift_source: Option<SiftSourceRef>,
    pub bm25_indexes: Vec<Bm25IndexRef>,
    pub pg_stats: Vec<PgColStatIr>,
    pub cheapest_cost: PathCost,
    pub cheapest_path_node: PgNodeId,
    pub has_security_barrier: bool,
    pub has_tablesample: bool,
    pub lateral_relids: RelIdSet,
    pub cte_name: Option<String>,
    pub cte_levelsup: u16,
    pub subquery_limit: Option<i64>,
    pub values_rows: Vec<Vec<ExprId>>,
    pub func_expr: Option<ExprId>,
    pub adaptive_branch: AdaptiveBranch,
}

impl RelIr {
    pub fn table(rti: u32, rel_oid: u32, name: impl Into<String>, rows: f64) -> Self {
        let name = name.into();
        Self {
            rti,
            rte_kind: RteKind::Relation,
            rel_oid,
            alias: name.clone(),
            name,
            is_partitioned: false,
            is_inh_parent: false,
            parent_rti: None,
            partition_rtis: Vec::new(),
            pg_rows: rows,
            pg_tuples: rows,
            pg_pages: (rows / 100.0).max(1.0),
            allvis_frac: 1.0,
            reltarget_width: 32,
            notnull_attnums: IdSet::new(),
            unique_key_sets: Vec::new(),
            fk_constraints: Vec::new(),
            sift_source: None,
            bm25_indexes: Vec::new(),
            pg_stats: Vec::new(),
            cheapest_cost: PathCost::new(0.0, rows * 0.02 + 10.0),
            cheapest_path_node: PgNodeId::NONE,
            has_security_barrier: false,
            has_tablesample: false,
            lateral_relids: RelIdSet::new(),
            cte_name: None,
            cte_levelsup: 0,
            subquery_limit: None,
            values_rows: Vec::new(),
            func_expr: None,
            adaptive_branch: AdaptiveBranch::None,
        }
    }

    pub fn col_stat(&self, attno: i16) -> Option<&PgColStatIr> {
        self.pg_stats.iter().find(|s| s.attno == attno)
    }

    pub fn is_col_not_null(&self, attno: i16) -> bool {
        attno > 0 && self.notnull_attnums.contains(attno as u32)
    }

    pub fn has_unique_key(&self, atts: &[i16]) -> bool {
        self.unique_key_sets.iter().any(|u| {
            u.enforced
                && !u.is_partial
                && !u.attnums.is_empty()
                && u.attnums.iter().all(|a| atts.contains(a))
                && (u.nulls_not_distinct || u.attnums.iter().all(|&a| self.is_col_not_null(a)))
        })
    }
}

/// Restriction or join clause (`RestrictInfo`).
#[derive(Clone, PartialEq, Debug)]
pub struct QualIr {
    pub pg_node: PgNodeId,
    pub expr: ExprId,
    pub required_relids: RelIdSet,
    pub is_join_clause: bool,
    pub is_pushed_down: bool,
    pub norm_selec: Option<f64>,
    pub outer_selec: Option<f64>,
    pub position: u32,
}

/// Non-inner join descriptor (`SpecialJoinInfo`).
#[derive(Clone, PartialEq, Debug)]
pub struct SpecialJoinIr {
    pub join_type: JoinType,
    pub min_lefthand: RelIdSet,
    pub min_righthand: RelIdSet,
    pub syn_lefthand: RelIdSet,
    pub syn_righthand: RelIdSet,
    pub delay_upper_joins: bool,
    pub lhs_strict: bool,
    pub on_quals: Vec<QualId>,
}

/// Member of an [`EquivClassIr`].
#[derive(Clone, PartialEq, Debug)]
pub struct EquivMemberIr {
    pub expr: ExprId,
    pub relids: RelIdSet,
    pub is_const: bool,
    pub is_child: bool,
}

/// Equivalence class (`EquivalenceClass`).
#[derive(Clone, PartialEq, Debug)]
pub struct EquivClassIr {
    pub ec_id: u32,
    pub opfamilies: Vec<u32>,
    pub has_const: bool,
    pub has_volatile: bool,
    pub members: Vec<EquivMemberIr>,
}

/// Placeholder variable (`PlaceHolderInfo`).
#[derive(Clone, PartialEq, Debug)]
pub struct PlaceHolderIr {
    pub phid: u32,
    pub expr: ExprId,
    pub eval_at: RelIdSet,
    pub needed_at: RelIdSet,
    pub lateral: bool,
}

/// Output target list entry (`TargetEntry`).
#[derive(Clone, PartialEq, Debug)]
pub struct TargetEntryIr {
    pub resno: i16,
    pub name: String,
    pub expr: ExprId,
    pub resjunk: bool,
    pub sort_group_ref: u32,
}

/// Window clause descriptor (`WindowClause`).
#[derive(Clone, PartialEq, Debug)]
pub struct WindowClauseIr {
    pub winref: u32,
    pub partition_by: Vec<SortGroupIr>,
    pub order_by: Vec<SortGroupIr>,
    pub frame_from_start_to_current: bool,
    pub has_exclude: bool,
    pub has_offsets: bool,
    pub run_cond_limit: Option<i64>,
}

/// Materialization hint on a CTE (`CTEMaterialize`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum CteMaterialize {
    Default,
    Always,
    Never,
}

/// Common Table Expression descriptor (`CommonTableExpr`).
#[derive(Clone, PartialEq, Debug)]
pub struct CteIr {
    pub name: String,
    pub recursive: bool,
    pub materialize: CteMaterialize,
    pub ref_count: u32,
    pub is_dimension_like: bool,
    pub is_scope_pairs: bool,
    pub has_sift_scan: bool,
    pub has_raising_expr: bool,
    pub has_lateral_ref: bool,
    pub est_rows: f64,
    pub body: Option<Box<QueryIr>>,
}

/// Set operation kind (`SetOperation`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum SetOpKind {
    Union,
    UnionAll,
    Intersect,
    IntersectAll,
    Except,
    ExceptAll,
}

/// Set operation tree (`SetOperationStmt`).
#[derive(Clone, PartialEq, Debug)]
pub struct SetOpIr {
    pub kind: SetOpKind,
    pub arms: Vec<QueryIr>,
}

/// Summary of an existing PG candidate path on the target relation.
#[derive(Clone, PartialEq, Debug)]
pub struct ExistingPathSummary {
    pub pg_node: PgNodeId,
    pub is_sift_path: bool,
    pub is_ordered: bool,
    pub is_native_index_lookup: bool,
    pub cost: PathCost,
    pub rows: f64,
}

/// Complete PG-version-independent planner query IR.
#[derive(Clone, PartialEq, Debug)]
pub struct QueryIr {
    pub hook_stage: HookStage,
    pub query_level: u16,
    pub flags: QueryFlags,
    pub pg_caps: PgRuntimeCaps,
    pub cost_params: PgCostParams,
    pub rels: Vec<RelIr>,
    pub joins: Vec<SpecialJoinIr>,
    pub equiv_classes: Vec<EquivClassIr>,
    pub placeholders: Vec<PlaceHolderIr>,
    pub exprs: Vec<ExprIr>,
    pub quals: Vec<QualIr>,
    pub targets: Vec<TargetEntryIr>,
    pub group_clause: Vec<SortGroupIr>,
    pub grouping_sets: Vec<Vec<u32>>,
    pub having_quals: Vec<QualId>,
    pub sort_clause: Vec<SortGroupIr>,
    pub distinct_clause: Vec<SortGroupIr>,
    pub window_clauses: Vec<WindowClauseIr>,
    pub limit_count: Option<ExprId>,
    pub limit_offset: Option<ExprId>,
    pub ctes: Vec<CteIr>,
    pub set_op: Option<Box<SetOpIr>>,
    pub existing_paths: Vec<ExistingPathSummary>,
    pub output_rel_node: PgNodeId,
}

impl QueryIr {
    pub fn new(hook_stage: HookStage) -> Self {
        Self {
            hook_stage,
            query_level: 1,
            flags: QueryFlags::EMPTY,
            pg_caps: PgRuntimeCaps::default(),
            cost_params: PgCostParams::default(),
            rels: Vec::new(),
            joins: Vec::new(),
            equiv_classes: Vec::new(),
            placeholders: Vec::new(),
            exprs: Vec::new(),
            quals: Vec::new(),
            targets: Vec::new(),
            group_clause: Vec::new(),
            grouping_sets: Vec::new(),
            having_quals: Vec::new(),
            sort_clause: Vec::new(),
            distinct_clause: Vec::new(),
            window_clauses: Vec::new(),
            limit_count: None,
            limit_offset: None,
            ctes: Vec::new(),
            set_op: None,
            existing_paths: Vec::new(),
            output_rel_node: PgNodeId::NONE,
        }
    }

    pub fn upper_agg() -> Self {
        Self::new(HookStage::UpperPaths(UpperKind::GroupAgg))
    }

    pub fn push_rel(&mut self, rel: RelIr) -> RelId {
        let id = RelId(self.rels.len() as u32);
        self.rels.push(rel);
        id
    }

    pub fn push_expr(&mut self, expr: ExprIr) -> ExprId {
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(expr);
        id
    }

    pub fn push_qual(&mut self, qual: QualIr) -> QualId {
        let id = QualId(self.quals.len() as u32);
        self.quals.push(qual);
        id
    }

    pub fn rel(&self, id: RelId) -> Option<&RelIr> {
        self.rels.get(id.0 as usize)
    }

    pub fn rel_by_rti(&self, rti: u32) -> Option<(RelId, &RelIr)> {
        self.rels
            .iter()
            .enumerate()
            .find(|(_, r)| r.rti == rti)
            .map(|(i, r)| (RelId(i as u32), r))
    }

    pub fn expr(&self, id: ExprId) -> Option<&ExprIr> {
        self.exprs.get(id.0 as usize)
    }

    pub fn qual(&self, id: QualId) -> Option<&QualIr> {
        self.quals.get(id.0 as usize)
    }

    /// Returns the cheapest non-Sift normal path total cost, if any.
    pub fn cheapest_normal_cost(&self) -> Option<f64> {
        self.existing_paths
            .iter()
            .filter(|p| !p.is_sift_path)
            .map(|p| p.cost.total)
            .reduce(f64::min)
    }

    /// Resolves a constant integer `LIMIT` count if present.
    pub fn const_limit(&self) -> Option<i64> {
        let id = self.limit_count?;
        let e = self.expr(id)?;
        match &e.kind {
            crate::expr::ExprKind::Const(c) => c.as_i64(),
            _ => None,
        }
    }

    /// Resolves a constant integer `OFFSET` count if present.
    pub fn const_offset(&self) -> Option<i64> {
        let id = self.limit_offset?;
        let e = self.expr(id)?;
        match &e.kind {
            crate::expr::ExprKind::Const(c) => c.as_i64(),
            _ => None,
        }
    }
}
