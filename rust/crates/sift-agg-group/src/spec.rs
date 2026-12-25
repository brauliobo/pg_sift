//! Group aggregation specifications (`GroupSpec`, `KeySpec`, `AggCallSpec`),
//! aggregate kinds, sorting specs, and emitted output values (`GroupVal`, `GroupRow`).

use std::cmp::Ordering;

use sift_vec::{
    FilterClause, FloatSumMode, Interval16, Num256, PgDatum, Uuid16, VecTag, f8_total_cmp,
};

/// Supported aggregate function kinds in `sift-agg-group`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AggKind {
    CountStar = 0,
    Count = 1,
    CountRows = 2,
    Sum = 3,
    Avg = 4,
    Min = 5,
    Max = 6,
    BoolAnd = 7,
    BoolOr = 8,
    VarPop = 9,
    VarSamp = 10,
    StddevPop = 11,
    StddevSamp = 12,
    StringAgg = 13,
    ArgMin = 14,
    ArgMax = 15,
    CountDistinct = 16,
    SumDistinct = 17,
    AvgDistinct = 18,
    Grouping = 19,
    Mode = 20,
    PercentileDisc = 21,
    PercentileCont = 22,
    Rank = 23,
    DenseRank = 24,
    ApproxPercentileCont = 25,
    ApproxPercentileDisc = 26,
}

impl AggKind {
    #[inline]
    pub const fn is_distinct(self) -> bool {
        matches!(
            self,
            Self::CountDistinct | Self::SumDistinct | Self::AvgDistinct
        )
    }

    #[inline]
    pub const fn is_osa(self) -> bool {
        matches!(
            self,
            Self::Mode
                | Self::PercentileDisc
                | Self::PercentileCont
                | Self::Rank
                | Self::DenseRank
                | Self::ApproxPercentileCont
                | Self::ApproxPercentileDisc
        )
    }
}

/// One GROUP BY key column specification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeySpec {
    pub col_idx: usize,
    pub tag: VecTag,
    /// Fixed byte width for inline packing (`1`, `2`, `4`, or `8`), `0` for non-packable types.
    pub width: u8,
    pub signed: bool,
    pub nullable: bool,
}

impl KeySpec {
    pub const fn i32_col(col_idx: usize) -> Self {
        Self {
            col_idx,
            tag: VecTag::I32,
            width: 4,
            signed: true,
            nullable: true,
        }
    }

    pub const fn i64_col(col_idx: usize) -> Self {
        Self {
            col_idx,
            tag: VecTag::I64,
            width: 8,
            signed: true,
            nullable: true,
        }
    }

    pub const fn bool_col(col_idx: usize) -> Self {
        Self {
            col_idx,
            tag: VecTag::Bool,
            width: 1,
            signed: false,
            nullable: true,
        }
    }

    pub const fn str_col(col_idx: usize) -> Self {
        Self {
            col_idx,
            tag: VecTag::Str,
            width: 0,
            signed: false,
            nullable: true,
        }
    }
}

/// One aggregate call specification inside a [`GroupSpec`].
#[derive(Clone, Debug)]
pub struct AggCallSpec {
    pub kind: AggKind,
    /// Primary input column index (`None` for `COUNT(*)` / `SAGG_COUNT_ROWS` / `GROUPING`).
    pub arg_col: Option<usize>,
    /// Secondary input column index (`ArgMin`/`ArgMax` comparison key or `STRING_AGG` delimiter col).
    pub arg2_col: Option<usize>,
    pub arg_type: VecTag,
    pub scale: i16,
    /// Index into [`GroupSpec::filters`] if gated by `FILTER (WHERE ...)`.
    pub filter_idx: Option<usize>,
    pub float_mode: FloatSumMode,
    pub is_float4: bool,
    /// Constant delimiter for `STRING_AGG(col, delim)`.
    pub delimiter: Option<Vec<u8>>,
    /// Percentile fraction `0.0..=1.0` for `percentile_cont`/`percentile_disc`/approx percentiles.
    pub osa_fraction: Option<f64>,
    /// Ordering direction for OSA (`mode`/`percentile`/`rank`).
    pub osa_desc: bool,
    /// Hypothetical argument value for `rank(val)` / `dense_rank(val)`.
    pub hypothetical_arg: Option<GroupVal>,
    /// Key bitmask for `GROUPING(k1, k2, ...)`.
    pub grouping_cols: Vec<usize>,
    /// T-Digest compression parameter for approximate percentiles.
    pub tdigest_compression: f64,
}

impl AggCallSpec {
    pub fn count_star() -> Self {
        Self::base(AggKind::CountStar, None, VecTag::I64)
    }

    pub fn count_rows() -> Self {
        Self::base(AggKind::CountRows, None, VecTag::I64)
    }

    pub fn count(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::Count, Some(col), arg_type)
    }

    pub fn sum(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::Sum, Some(col), arg_type)
    }

    pub fn avg(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::Avg, Some(col), arg_type)
    }

    pub fn min(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::Min, Some(col), arg_type)
    }

    pub fn max(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::Max, Some(col), arg_type)
    }

    pub fn count_distinct(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::CountDistinct, Some(col), arg_type)
    }

    pub fn sum_distinct(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::SumDistinct, Some(col), arg_type)
    }

    pub fn avg_distinct(col: usize, arg_type: VecTag) -> Self {
        Self::base(AggKind::AvgDistinct, Some(col), arg_type)
    }

    pub fn string_agg(col: usize, delimiter: impl Into<Vec<u8>>) -> Self {
        let mut s = Self::base(AggKind::StringAgg, Some(col), VecTag::Str);
        s.delimiter = Some(delimiter.into());
        s
    }

    pub fn arg_ext(kind: AggKind, val_col: usize, cmp_col: usize, val_type: VecTag) -> Self {
        let mut s = Self::base(kind, Some(val_col), val_type);
        s.arg2_col = Some(cmp_col);
        s
    }

    pub fn grouping(cols: Vec<usize>) -> Self {
        let mut s = Self::base(AggKind::Grouping, None, VecTag::I64);
        s.grouping_cols = cols;
        s
    }

    pub fn osa(kind: AggKind, col: usize, arg_type: VecTag) -> Self {
        Self::base(kind, Some(col), arg_type)
    }

    pub fn base(kind: AggKind, arg_col: Option<usize>, arg_type: VecTag) -> Self {
        Self {
            kind,
            arg_col,
            arg2_col: None,
            arg_type,
            scale: 0,
            filter_idx: None,
            float_mode: FloatSumMode::FSumGrid,
            is_float4: false,
            delimiter: None,
            osa_fraction: None,
            osa_desc: false,
            hypothetical_arg: None,
            grouping_cols: Vec::new(),
            tdigest_compression: 200.0,
        }
    }

    pub const fn with_filter(mut self, filter_idx: usize) -> Self {
        self.filter_idx = Some(filter_idx);
        self
    }

    pub const fn with_scale(mut self, scale: i16) -> Self {
        self.scale = scale;
        self
    }

    pub const fn with_fraction(mut self, q: f64) -> Self {
        self.osa_fraction = Some(q);
        self
    }

    pub const fn with_desc(mut self, desc: bool) -> Self {
        self.osa_desc = desc;
        self
    }

    pub fn with_hypothetical(mut self, val: GroupVal) -> Self {
        self.hypothetical_arg = Some(val);
        self
    }
}

/// Sort key target inside a [`GroupRow`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SortTarget {
    Key(usize),
    Agg(usize),
    SetIdx,
}

/// Ordering specification for emitted groups (`order.rs` / `topk.rs`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SortKeySpec {
    pub target: SortTarget,
    pub desc: bool,
    pub nulls_first: bool,
}

impl SortKeySpec {
    pub const fn asc_key(idx: usize) -> Self {
        Self {
            target: SortTarget::Key(idx),
            desc: false,
            nulls_first: false,
        }
    }

    pub const fn desc_agg(idx: usize) -> Self {
        Self {
            target: SortTarget::Agg(idx),
            desc: true,
            nulls_first: true,
        }
    }
}

/// Top-level plan configuration for [`crate::group::AggGroup`].
#[derive(Clone, Debug)]
pub struct GroupSpec {
    pub keys: Vec<KeySpec>,
    pub aggs: Vec<AggCallSpec>,
    pub filters: Vec<FilterClause>,
    /// Bitmasks of key indices for `GROUPING SETS` / `ROLLUP` / `CUBE`.
    /// Empty means one default set containing all keys `(1 << keys.len()) - 1`.
    pub grouping_sets: Vec<u64>,
    /// Resident memory budget in bytes before spilling/freezing.
    pub budget_bytes: usize,
    /// Group count threshold for escalating `SaltedHt` -> 256-bucket `TwoLevelHt`.
    pub twolevel_threshold: usize,
    /// `LIMIT K` without `ORDER BY` / `HAVING` / `DISTINCT`.
    pub lock_k: Option<usize>,
    /// Optional final sort specification.
    pub order_by: Vec<SortKeySpec>,
    /// Optional bounded Top-K output limit.
    pub topk: Option<usize>,
    /// Enable cache-line `CompactTable` fast path when eligible.
    pub enable_compact: bool,
    /// Spill raw rows (`FrozenRowSpill`) instead of partial states when budget is exceeded.
    pub prefer_frozen_rows: bool,
}

impl GroupSpec {
    pub fn new(keys: Vec<KeySpec>, aggs: Vec<AggCallSpec>) -> Self {
        Self {
            keys,
            aggs,
            filters: Vec::new(),
            grouping_sets: Vec::new(),
            budget_bytes: 4 * 1024 * 1024,
            twolevel_threshold: sift_ht::TWOLEVEL_THRESHOLD,
            lock_k: None,
            order_by: Vec::new(),
            topk: None,
            enable_compact: true,
            prefer_frozen_rows: false,
        }
    }

    /// Returns the effective list of grouping-set key bitmasks.
    pub fn effective_sets(&self) -> Vec<u64> {
        if !self.grouping_sets.is_empty() {
            return self.grouping_sets.clone();
        }
        let all_mask = if self.keys.len() >= 64 {
            u64::MAX
        } else if self.keys.is_empty() {
            0
        } else {
            (1u64 << self.keys.len()) - 1
        };
        vec![all_mask]
    }
}

/// Typed scalar value emitted in a [`GroupRow`].
#[derive(Clone, Debug)]
pub enum GroupVal {
    Null,
    Bool(bool),
    I32(i32),
    I64(i64),
    I128 { val: i128, scale: i16 },
    Num256 { val: Num256, scale: i16 },
    Nan,
    F64(f64),
    Bytes(Vec<u8>),
    Uuid(Uuid16),
    Interval(Interval16),
    Datum(PgDatum),
}

impl GroupVal {
    #[inline]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I64(v) => Some(v),
            Self::I32(v) => Some(i64::from(v)),
            Self::Bool(b) => Some(i64::from(b)),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F64(v) => Some(v),
            Self::I64(v) => Some(v as f64),
            Self::I32(v) => Some(f64::from(v)),
            Self::Nan => Some(f64::NAN),
            _ => None,
        }
    }

    /// Total ordering matching PostgreSQL value comparison (`NaN == NaN > +Inf`, `-0.0 == +0.0`).
    pub fn cmp_non_null(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::I32(a), Self::I32(b)) => a.cmp(b),
            (Self::I64(a), Self::I64(b)) => a.cmp(b),
            (Self::I32(a), Self::I64(b)) => i64::from(*a).cmp(b),
            (Self::I64(a), Self::I32(b)) => a.cmp(&i64::from(*b)),
            (Self::I128 { val: a, .. }, Self::I128 { val: b, .. }) => a.cmp(b),
            (Self::Num256 { val: a, .. }, Self::Num256 { val: b, .. }) => a.cmp(b),
            (Self::F64(a), Self::F64(b)) => f8_total_cmp(*a, *b),
            (Self::Nan, Self::Nan) => Ordering::Equal,
            (Self::Nan, _) => Ordering::Greater,
            (_, Self::Nan) => Ordering::Less,
            (Self::Bytes(a), Self::Bytes(b)) => a.cmp(b),
            (Self::Uuid(a), Self::Uuid(b)) => a.cmp(b),
            (Self::Interval(a), Self::Interval(b)) => a
                .month
                .cmp(&b.month)
                .then_with(|| a.day.cmp(&b.day))
                .then_with(|| a.time.cmp(&b.time)),
            (Self::Datum(a), Self::Datum(b)) => a.0.cmp(&b.0),
            _ => self.variant_rank().cmp(&other.variant_rank()),
        }
    }

    const fn variant_rank(&self) -> u8 {
        match self {
            Self::Null => 0,
            Self::Bool(_) => 1,
            Self::I32(_) => 2,
            Self::I64(_) => 3,
            Self::I128 { .. } => 4,
            Self::Num256 { .. } => 5,
            Self::F64(_) => 6,
            Self::Nan => 7,
            Self::Bytes(_) => 8,
            Self::Uuid(_) => 9,
            Self::Interval(_) => 10,
            Self::Datum(_) => 11,
        }
    }
}

impl PartialEq for GroupVal {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Null, _) | (_, Self::Null) => false,
            _ => self.cmp_non_null(other) == Ordering::Equal,
        }
    }
}

impl Eq for GroupVal {}

/// One finalized output group row emitted by [`crate::group::AggGroup`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupRow {
    pub keys: Vec<GroupVal>,
    pub aggs: Vec<GroupVal>,
    pub set_idx: usize,
}
