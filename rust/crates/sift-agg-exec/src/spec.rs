//! What an aggregation computes: its keys, calls and the columns they read.
//!
//! PostgreSQL expression trees stay with the node that owns them; the spec refers to them by position.

/// The number of an expression in the list the plan node keeps for it.
pub type ExprId = usize;

/// What is read of a JSON value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum JsonRead {
    /// `doc ->> 'key'`
    Text,
    /// `(doc ->> 'key')::float8`
    TextAsFloat,
    /// `(doc ->> 'key')::int8` and narrower; raises for text that is no integer.
    TextAsInteger,
    /// `(doc -> 'key')::float8`; raises for a value that is no number.
    ValueAsFloat,
    /// `jsonb_typeof(doc -> 'key')`
    TypeName,
    /// `doc ? 'key'`: a `bool`, true also for a JSON null and NULL only where the document is.
    HasKey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Origin {
    Attribute(i16),
    /// A stored leaf of a `jsonb` attribute.
    JsonLeaf {
        attribute: i16,
        leaf: u32,
        read: JsonRead,
    },
    /// A member found by path in each document; `member` numbers the paths of the spec.
    JsonMember {
        attribute: i16,
        leaf: u32,
        member: usize,
        read: JsonRead,
    },
    /// A payload column of a joined dimension.
    Dimension {
        dimension: usize,
        column: usize,
    },
    /// The element of an array the plan unnests.
    Element {
        attribute: i16,
        column: usize,
    },
    /// The relevance of the row to the text query of the scan, widened to `float8`; never NULL.
    Score,
}

/// Which form a `numeric` column is read in.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum NumericForm {
    /// An integer scaled by this power of ten.
    Scaled(i16),
    Datum,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ColumnRead {
    pub origin: Origin,
    pub type_oid: u32,
    pub collation: u32,
    /// `None` when the type is not `numeric`.
    pub numeric: Option<NumericForm>,
    /// The entry of [`AggSpec::derived`] computed from the column, which is then only its source.
    pub derived: Option<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Spread {
    StddevPop,
    StddevSamp,
    VarPop,
    VarSamp,
}

/// An aggregate with the columns it reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AggFunc {
    CountStar,
    Count(ColumnRead),
    /// `count(DISTINCT key)` where the key identifies a row of the scanned table: counts rows at their first pair.
    CountRows(ColumnRead),
    /// `count(DISTINCT (a, b, ..))`
    CountDistinct(Vec<ColumnRead>),
    Sum {
        arg: ColumnRead,
        distinct: bool,
    },
    Avg {
        arg: ColumnRead,
        distinct: bool,
    },
    Min(ColumnRead),
    Max(ColumnRead),
    /// The value of the row whose `order` is largest; the first such row on a tie.
    ArgMax {
        value: ColumnRead,
        order: ColumnRead,
    },
    ArgMin {
        value: ColumnRead,
        order: ColumnRead,
    },
    Spread {
        arg: ColumnRead,
        of: Spread,
    },
    BoolAnd(ColumnRead),
    BoolOr(ColumnRead),
    StringAgg {
        arg: ColumnRead,
        separator: Box<[u8]>,
    },
    /// `GROUPING(..)` of these keys.
    Grouping(Vec<usize>),
    /// Any other aggregate, run by its PostgreSQL functions.
    General {
        arg: Option<ColumnRead>,
        aggref: ExprId,
    },
    /// `WITHIN GROUP (ORDER BY ..)`
    OrderedSet {
        arg: ColumnRead,
        aggref: ExprId,
    },
}

impl AggFunc {
    /// The columns the aggregate reads, in the order they are numbered.
    pub fn columns(&self) -> impl Iterator<Item = &ColumnRead> {
        let (first, second, rest): (Option<&ColumnRead>, Option<&ColumnRead>, &[ColumnRead]) = match self {
            Self::CountStar | Self::Grouping(_) => (None, None, &[]),
            Self::CountDistinct(columns) => (None, None, columns),
            Self::ArgMax { value, order } | Self::ArgMin { value, order } => (Some(value), Some(order), &[]),
            Self::General { arg, .. } => (arg.as_ref(), None, &[]),
            Self::Count(arg)
            | Self::CountRows(arg)
            | Self::Min(arg)
            | Self::Max(arg)
            | Self::BoolAnd(arg)
            | Self::BoolOr(arg)
            | Self::Sum { arg, .. }
            | Self::Avg { arg, .. }
            | Self::Spread { arg, .. }
            | Self::StringAgg { arg, .. }
            | Self::OrderedSet { arg, .. } => (Some(arg), None, &[]),
        };
        first.into_iter().chain(second).chain(rest)
    }

    /// Whether the fold accepts a `numeric` NaN; the scan sends the rows of other aggregates to be read again.
    pub fn takes_nan(&self) -> bool {
        match self {
            Self::Count(_) | Self::Sum { .. } | Self::Avg { .. } | Self::Min(_) | Self::Max(_) => true,
            Self::CountDistinct(columns) => columns.len() == 1,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AggCall {
    pub func: AggFunc,
    /// `FILTER (WHERE ..)`: the clause of [`AggSpec::filters`].
    pub filter: Option<usize>,
    pub result_type: u32,
}

/// `date_bin` or `date_trunc` applied to a key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyBin {
    pub key: usize,
    pub stride_us: i64,
    pub origin: i64,
    pub from_date: bool,
    pub gives_date: bool,
}

/// A value computed from columns before it is grouped or folded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Derived {
    /// `length(text)`, in characters of UTF-8 or in bytes.
    TextLength { source: ColumnRead, utf8: bool },
    /// The host part of a URL.
    UrlHost(ColumnRead),
    /// `extract(minute | hour FROM ..)`; the unit in microseconds.
    TimeField { source: ColumnRead, unit_us: i64 },
    /// `CASE WHEN a = 1 AND .. THEN source ELSE 'text' END`
    TextWhenEqual { source: ColumnRead, equals: Vec<(ColumnRead, i64)>, otherwise: Box<[u8]> },
    /// An expression evaluated by a program or by PostgreSQL.
    Expression { sources: Vec<ColumnRead>, expr: ExprId },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SortItem {
    /// A key, or a call counted after the keys.
    pub output: usize,
    pub sort_operator: u32,
    pub collation: u32,
    pub nulls_first: bool,
}

/// How many of the groups the node gives.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum GroupLimit {
    #[default]
    All,
    /// Any groups will do: no `ORDER BY`, `HAVING` or `DISTINCT` above.
    Any(u32),
    Best {
        count: u32,
        with_ties: bool,
        order: Vec<SortItem>,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AggSpec {
    pub keys: Vec<ColumnRead>,
    pub calls: Vec<AggCall>,
    /// The keys of each grouping set, one bit per key; empty for a plain `GROUP BY`.
    pub grouping_sets: Vec<u32>,
    /// The distinct `FILTER` clauses.
    pub filters: Vec<ExprId>,
    /// The columns the scan reads only to decide which rows count.
    pub filter_columns: Vec<ColumnRead>,
    /// The columns that find the row of a dimension.
    pub join_columns: Vec<ColumnRead>,
    pub bins: Vec<KeyBin>,
    pub derived: Vec<Derived>,
    pub limit: GroupLimit,
    pub expected_groups: Option<u32>,
}

/// When a scan needs a column, earliest first: a later one is read only for the rows that are left.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Stage {
    Filter,
    Join,
    Argument,
}

impl AggSpec {
    /// Every column read with the stage that needs it, in the order [`Columns`](sift_vec::Columns) numbers them.
    pub fn reads(&self) -> impl Iterator<Item = (&ColumnRead, Stage)> {
        let arguments = self.keys.iter().chain(self.calls.iter().flat_map(|call| call.func.columns()));
        let filters = self.filter_columns.iter().map(|column| (column, Stage::Filter));
        let joins = self.join_columns.iter().map(|column| (column, Stage::Join));
        filters.chain(joins).chain(arguments.map(|column| (column, Stage::Argument)))
    }
}
