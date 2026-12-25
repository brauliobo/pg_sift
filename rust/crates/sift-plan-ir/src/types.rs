//! Core newtypes, bitsets, runtime capability flags, and PG cost parameters.

use std::fmt;

/// Opaque handle into `host_pg`'s `PgNodeTable` for verbatim PG AST splicing.
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct PgNodeId(pub u32);

impl PgNodeId {
    pub const NONE: Self = Self(0);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// Dense index into [`crate::QueryIr::rels`].
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct RelId(pub u32);

/// Dense index into [`crate::QueryIr::exprs`].
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct ExprId(pub u32);

/// Dense index into [`crate::QueryIr::quals`].
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct QualId(pub u32);

/// Dense index into [`crate::StoreCatalogSnapshot::indexes`].
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct IndexId(pub u32);

/// Compact set of small non-negative integer IDs (relation RTIs or attnums).
#[derive(Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct IdSet {
    words: Vec<u64>,
}

impl IdSet {
    pub const fn new() -> Self {
        Self { words: Vec::new() }
    }

    pub fn singleton(id: u32) -> Self {
        let mut s = Self::new();
        s.insert(id);
        s
    }

    pub fn insert(&mut self, id: u32) {
        let idx = (id / 64) as usize;
        if idx >= self.words.len() {
            self.words.resize(idx + 1, 0);
        }
        self.words[idx] |= 1u64 << (id % 64);
    }

    pub fn remove(&mut self, id: u32) {
        let idx = (id / 64) as usize;
        if idx < self.words.len() {
            self.words[idx] &= !(1u64 << (id % 64));
        }
    }

    pub fn contains(&self, id: u32) -> bool {
        let idx = (id / 64) as usize;
        idx < self.words.len() && (self.words[idx] & (1u64 << (id % 64))) != 0
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    pub fn len(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_subset(&self, other: &Self) -> bool {
        for (i, &w) in self.words.iter().enumerate() {
            let ow = other.words.get(i).copied().unwrap_or(0);
            if (w & !ow) != 0 {
                return false;
            }
        }
        true
    }

    pub fn intersects(&self, other: &Self) -> bool {
        self.words
            .iter()
            .zip(other.words.iter())
            .any(|(&a, &b)| (a & b) != 0)
    }

    pub fn union(&self, other: &Self) -> Self {
        let n = self.words.len().max(other.words.len());
        let mut words = Vec::with_capacity(n);
        for i in 0..n {
            let a = self.words.get(i).copied().unwrap_or(0);
            let b = other.words.get(i).copied().unwrap_or(0);
            words.push(a | b);
        }
        Self { words }
    }

    pub fn difference(&self, other: &Self) -> Self {
        let mut words = Vec::with_capacity(self.words.len());
        for (i, &a) in self.words.iter().enumerate() {
            let b = other.words.get(i).copied().unwrap_or(0);
            words.push(a & !b);
        }
        Self { words }
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(wi, &w)| {
            (0..64u32).filter_map(move |bit| {
                if (w & (1u64 << bit)) != 0 {
                    Some((wi as u32) * 64 + bit)
                } else {
                    None
                }
            })
        })
    }
}

/// Alias for relation ID sets.
pub type RelIdSet = IdSet;

/// Normalized comparison strategy (absorbs PG 17 `BT*StrategyNumber` vs PG 18+ `CompareType`).
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub enum CmpOp {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
    Ne,
    Contains,
    ContainedBy,
    Overlap,
    Like,
    ILike,
    Regex,
    Match,
}

impl CmpOp {
    pub const fn commute(self) -> Option<Self> {
        match self {
            Self::Lt => Some(Self::Gt),
            Self::Le => Some(Self::Ge),
            Self::Eq => Some(Self::Eq),
            Self::Ge => Some(Self::Le),
            Self::Gt => Some(Self::Lt),
            Self::Ne => Some(Self::Ne),
            Self::Contains => Some(Self::ContainedBy),
            Self::ContainedBy => Some(Self::Contains),
            Self::Overlap => Some(Self::Overlap),
            Self::Like | Self::ILike | Self::Regex | Self::Match => None,
        }
    }

    pub const fn negate(self) -> Option<Self> {
        match self {
            Self::Lt => Some(Self::Ge),
            Self::Le => Some(Self::Gt),
            Self::Eq => Some(Self::Ne),
            Self::Ge => Some(Self::Lt),
            Self::Gt => Some(Self::Le),
            Self::Ne => Some(Self::Eq),
            Self::Contains
            | Self::ContainedBy
            | Self::Overlap
            | Self::Like
            | Self::ILike
            | Self::Regex
            | Self::Match => None,
        }
    }

    pub const fn is_ordering(self) -> bool {
        matches!(self, Self::Lt | Self::Le | Self::Eq | Self::Ge | Self::Gt)
    }

    /// Maps a planner comparison strategy to the format-neutral `sift_col_api::ColOp`.
    pub const fn to_col_op(self) -> Option<sift_col_api::ColOp> {
        match self {
            Self::Lt => Some(sift_col_api::ColOp::Lt),
            Self::Le => Some(sift_col_api::ColOp::Le),
            Self::Eq => Some(sift_col_api::ColOp::Eq),
            Self::Ge => Some(sift_col_api::ColOp::Ge),
            Self::Gt => Some(sift_col_api::ColOp::Gt),
            Self::Ne => Some(sift_col_api::ColOp::Ne),
            Self::Contains => Some(sift_col_api::ColOp::ArrContains),
            Self::Overlap => Some(sift_col_api::ColOp::ArrOverlap),
            Self::Like => Some(sift_col_api::ColOp::Prefix),
            Self::ILike => Some(sift_col_api::ColOp::IPrefix),
            Self::ContainedBy | Self::Regex | Self::Match => None,
        }
    }
}

/// SQL join semantics.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
    RightAnti,
    Other,
}

/// Boolean connective.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum BoolOpKind {
    And,
    Or,
    Not,
}

/// PG `ParamKind`.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum ParamKind {
    Extern,
    Exec,
    Sublink,
    MultiExpr,
}

/// Cast / coercion classification.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum CoercionKind {
    Func,
    Relabel,
    ViaIo,
    ArrayCoerce,
    JsonCast,
}

/// PG `SubLinkType`.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum SubLinkType {
    Exists,
    All,
    Any,
    RowCompare,
    Expr,
    MultiExpr,
    Array,
    Cte,
}

/// PG `RTEKind`.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum RteKind {
    Relation,
    Subquery,
    Join,
    Function,
    TableFunc,
    Values,
    Cte,
    NamedTupleStore,
    Result,
}

/// Adaptive key-route branch marker (`SiftAdaptiveBranch`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum AdaptiveBranch {
    #[default]
    None,
    Small,
    Large,
}

/// Upper-planner stage kind.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum UpperKind {
    GroupAgg,
    Window,
    Distinct,
    Order,
    Limit,
    Final,
}

/// Which PostgreSQL planner hook invoked `sift-planner`.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum HookStage {
    PlannerTop,
    RelPaths,
    JoinPaths,
    UpperPaths(UpperKind),
}

/// Query-level flags bitmask.
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash)]
pub struct QueryFlags(u32);

impl QueryFlags {
    pub const EMPTY: Self = Self(0);
    pub const HAS_AGGS: Self = Self(1 << 0);
    pub const HAS_WINDOWS: Self = Self(1 << 1);
    pub const HAS_SRFS: Self = Self(1 << 2);
    pub const HAS_RLS: Self = Self(1 << 3);
    pub const HAS_ROW_MARKS: Self = Self(1 << 4);
    pub const HAS_MODIFYING_CTE: Self = Self(1 << 5);
    pub const HAS_DISTINCT_ON: Self = Self(1 << 6);
    pub const SERIALIZABLE: Self = Self(1 << 8);
    pub const FORCE_AGG: Self = Self(1 << 9);
    pub const EXPLAIN_SIFT: Self = Self(1 << 10);
    pub const IS_UTILITY: Self = Self(1 << 12);
    pub const HAS_BOUND_PARAMS: Self = Self(1 << 14);
    pub const SESSION_DEP: Self = Self(1 << 15);

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl fmt::Debug for QueryFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QueryFlags(0x{:04x})", self.0)
    }
}

/// PG 17 / 18 / 19 / 20-dev semantic differences captured once at extraction.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct PgRuntimeCaps {
    pub pg_major: u16,
    /// PG 17 raises on casting JSON `null` (`'null'::jsonb::float8`); PG 18+ returns SQL NULL.
    pub json_null_cast_raises: bool,
    /// PG 17–18 have 4-arg `create_unique_path` for semi-join outer dedup; PG 19+ removed it.
    pub supports_semi_unique_path: bool,
    /// PG 18+ supports row-compare index quals and `CompareType`.
    pub rowcompare_index_quals: bool,
    /// PG 18+ tracks `disabled_nodes` separately from `disable_cost`.
    pub tracks_disabled_nodes: bool,
    /// PG 18+ supports `NOT ENFORCED` constraints and `NULLS NOT DISTINCT`.
    pub supports_not_enforced: bool,
    /// PG 18+ exposes `EXPLAIN (SIFT)` extension option.
    pub supports_explain_sift: bool,
}

impl PgRuntimeCaps {
    pub const fn pg17() -> Self {
        Self {
            pg_major: 17,
            json_null_cast_raises: true,
            supports_semi_unique_path: true,
            rowcompare_index_quals: false,
            tracks_disabled_nodes: false,
            supports_not_enforced: false,
            supports_explain_sift: false,
        }
    }

    pub const fn pg18() -> Self {
        Self {
            pg_major: 18,
            json_null_cast_raises: false,
            supports_semi_unique_path: true,
            rowcompare_index_quals: true,
            tracks_disabled_nodes: true,
            supports_not_enforced: true,
            supports_explain_sift: true,
        }
    }

    pub const fn pg19() -> Self {
        Self {
            pg_major: 19,
            json_null_cast_raises: false,
            supports_semi_unique_path: false,
            rowcompare_index_quals: true,
            tracks_disabled_nodes: true,
            supports_not_enforced: true,
            supports_explain_sift: true,
        }
    }

    pub const fn pg20_dev() -> Self {
        Self {
            pg_major: 20,
            ..Self::pg19()
        }
    }
}

impl Default for PgRuntimeCaps {
    fn default() -> Self {
        Self::pg18()
    }
}

/// PostgreSQL planner GUC cost parameters snapshot.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct PgCostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
    pub work_mem_bytes: u64,
    pub hash_mem_multiplier: f64,
    pub effective_cache_pages: f64,
    pub shared_buffers_pages: f64,
    pub max_parallel_workers_per_gather: i32,
    pub granule_rows: u32,
    pub enable_hashagg: bool,
    pub enable_hashjoin: bool,
    pub enable_nestloop: bool,
    pub enable_indexscan: bool,
    pub enable_seqscan: bool,
}

impl PgCostParams {
    #[inline]
    pub fn hash_memory_limit(&self) -> f64 {
        (self.work_mem_bytes as f64) * self.hash_mem_multiplier.max(1.0)
    }
}

impl Default for PgCostParams {
    fn default() -> Self {
        Self {
            seq_page_cost: 1.0,
            random_page_cost: 4.0,
            cpu_tuple_cost: 0.01,
            cpu_index_tuple_cost: 0.005,
            cpu_operator_cost: 0.0025,
            parallel_setup_cost: 1000.0,
            parallel_tuple_cost: 0.1,
            work_mem_bytes: 4 * 1024 * 1024,
            hash_mem_multiplier: 2.0,
            effective_cache_pages: 524_288.0,
            shared_buffers_pages: 16_384.0,
            max_parallel_workers_per_gather: 2,
            granule_rows: 8192,
            enable_hashagg: true,
            enable_hashjoin: true,
            enable_nestloop: true,
            enable_indexscan: true,
            enable_seqscan: true,
        }
    }
}

/// Normalized path cost (absorbs PG 17 `disable_cost` vs PG 18+ `disabled_nodes`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct PathCost {
    pub disabled_nodes: i32,
    pub startup: f64,
    pub total: f64,
}

impl PathCost {
    pub const fn new(startup: f64, total: f64) -> Self {
        Self {
            disabled_nodes: 0,
            startup,
            total,
        }
    }
}

/// Common PostgreSQL built-in type OIDs referenced in planner rules.
pub mod pg_oid {
    pub const INVALID: u32 = 0;
    pub const BOOL: u32 = 16;
    pub const INT8: u32 = 20;
    pub const INT2: u32 = 21;
    pub const INT4: u32 = 23;
    pub const TEXT: u32 = 25;
    pub const FLOAT4: u32 = 700;
    pub const FLOAT8: u32 = 701;
    pub const VARCHAR: u32 = 1043;
    pub const DATE: u32 = 1082;
    pub const TIMESTAMP: u32 = 1114;
    pub const TIMESTAMPTZ: u32 = 1184;
    pub const INTERVAL: u32 = 1186;
    pub const NUMERIC: u32 = 1700;
    pub const UUID: u32 = 2950;
    pub const JSONB: u32 = 3802;

    pub const fn is_int_leaf_type(typid: u32) -> bool {
        matches!(typid, INT2 | INT4 | INT8 | DATE | TIMESTAMP | TIMESTAMPTZ)
    }

    pub const fn is_time_type(typid: u32) -> bool {
        matches!(typid, DATE | TIMESTAMP | TIMESTAMPTZ)
    }
}
