//! PG-version-independent expression IR (`ExprIr`, `ExprKind`, `ExprProps`).

use std::fmt;
use std::sync::Arc;

use crate::types::{
    BoolOpKind, CmpOp, CoercionKind, ExprId, ParamKind, PgNodeId, RelIdSet, SubLinkType,
};

/// Pre-computed expression properties extracted once from PostgreSQL.
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash)]
pub struct ExprProps(u32);

impl ExprProps {
    pub const EMPTY: Self = Self(0);
    pub const VOLATILE: Self = Self(1 << 0);
    pub const STRICT: Self = Self(1 << 1);
    pub const MAY_RAISE: Self = Self(1 << 2);
    pub const SHORT_CIRCUITS: Self = Self(1 << 3);
    pub const HAS_AGG: Self = Self(1 << 4);
    pub const SESSION_DEP: Self = Self(1 << 11);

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

impl fmt::Debug for ExprProps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExprProps(0x{:04x})", self.0)
    }
}

/// PostgreSQL `Interval` representation (months, days, microseconds).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct Interval16 {
    pub months: i32,
    pub days: i32,
    pub time_us: i64,
}

/// Inclusive/exclusive integer-encoded range constant (e.g. `daterange`, `tsrange`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct RangeConst {
    pub empty: bool,
    pub lo_inf: bool,
    pub hi_inf: bool,
    pub lo_inc: bool,
    pub hi_inc: bool,
    pub lo: i64,
    pub hi: i64,
}

/// Constant value lowered from a PG `Const`.
#[derive(Clone, PartialEq, Debug)]
pub enum ConstVal {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    Text(Arc<str>),
    Interval(Interval16),
    IntArray(Vec<i64>),
    TextArray(Vec<Arc<str>>),
    Range(RangeConst),
    OpaqueBytes(Vec<u8>),
}

impl ConstVal {
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int64(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// Fast-path recognized built-in / extension functions.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum BuiltinFunc {
    Unknown,
    DateTrunc,
    DateBin,
    JsonbExtractText,
    JsonbExtract,
    JsonbTypeof,
    JsonbExists,
    JsonbArrayLength,
    JsonbEach,
    JsonbEachText,
    JsonbToRecordset,
    Unnest,
    GenerateSeries,
    SiftScore,
    SiftMatch,
    JsonBuildObject,
    Lower,
    Upper,
    Coalesce,
    NullIf,
    Abs,
}

/// Aggregates supported directly by SiftAgg kernels.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum KnownAggKind {
    CountStar,
    CountCol,
    CountDistinct,
    Sum,
    SumDistinct,
    Avg,
    Min,
    Max,
    BoolAnd,
    BoolOr,
    ArrayAgg,
    StringAgg,
    PercentileCont,
    Generic,
}

impl KnownAggKind {
    pub const fn reads_column(self) -> bool {
        !matches!(self, Self::CountStar)
    }

    pub const fn is_distinct(self) -> bool {
        matches!(self, Self::CountDistinct | Self::SumDistinct)
    }

    pub const fn is_cube_summable(self) -> bool {
        matches!(
            self,
            Self::CountStar | Self::CountCol | Self::Sum | Self::Avg | Self::Min | Self::Max
        )
    }
}

/// Operator family interpretation (`opfamily` + normalized [`CmpOp`]).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct OpStrat {
    pub opfamily: u32,
    pub cmp: CmpOp,
}

/// Sort/group/distinct specification item (`SortGroupClause`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct SortGroupIr {
    pub tle_sort_group_ref: u32,
    pub expr: Option<ExprId>,
    pub eqop: u32,
    pub sortop: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub hashable: bool,
}

/// Expression node payload inside [`ExprIr`].
#[derive(Clone, PartialEq, Debug)]
pub enum ExprKind {
    Var {
        rti: u32,
        attno: i16,
        levelsup: u16,
        nulling_rels: RelIdSet,
    },
    Const(ConstVal),
    Param {
        kind: ParamKind,
        id: i32,
    },
    Relabel {
        arg: ExprId,
    },
    Op {
        opno: u32,
        funcid: u32,
        cmp: Option<CmpOp>,
        opfamily_strats: Vec<OpStrat>,
        negator_cmp: Option<CmpOp>,
        hashable: bool,
        args: Vec<ExprId>,
    },
    Func {
        funcid: u32,
        builtin: BuiltinFunc,
        args: Vec<ExprId>,
    },
    ScalarArrayOp {
        opno: u32,
        cmp: Option<CmpOp>,
        use_or: bool,
        lhs: ExprId,
        rhs: ExprId,
    },
    BoolOp {
        op: BoolOpKind,
        args: Vec<ExprId>,
    },
    NullTest {
        is_null: bool,
        arg_is_row: bool,
        arg: ExprId,
    },
    AggRef {
        aggfnoid: u32,
        kind: Option<KnownAggKind>,
        args: Vec<ExprId>,
        distinct: Vec<SortGroupIr>,
        order: Vec<SortGroupIr>,
        filter: Option<ExprId>,
        star: bool,
        trantype_fixed: bool,
        transfn_cost: f64,
    },
    WindowFunc {
        winfnoid: u32,
        winref: u32,
        args: Vec<ExprId>,
        filter: Option<ExprId>,
    },
    PlaceHolderVar {
        phid: u32,
        inner: ExprId,
        outer_nulling_rels: RelIdSet,
    },
    Case {
        arg: Option<ExprId>,
        whens: Vec<(ExprId, ExprId)>,
        default: Option<ExprId>,
    },
    Coalesce {
        args: Vec<ExprId>,
    },
    Row {
        args: Vec<ExprId>,
    },
    RowCompare {
        cmp: CmpOp,
        largs: Vec<ExprId>,
        rargs: Vec<ExprId>,
    },
    SubLink {
        sublink_type: SubLinkType,
        subplan_id: Option<u32>,
        testexpr: Option<ExprId>,
    },
    Cast {
        arg: ExprId,
        funcid: u32,
        coercion: CoercionKind,
        target_typid: u32,
    },
    /// Escape hatch for unknown/future PG nodes: Rust sees vars, props, cost, and `PgNodeId`.
    Opaque {
        var_refs: Vec<(u32, i16)>,
    },
}

/// Arena-owned expression node.
#[derive(Clone, PartialEq, Debug)]
pub struct ExprIr {
    pub pg_node: PgNodeId,
    pub typid: u32,
    pub typmod: i32,
    pub collid: u32,
    pub props: ExprProps,
    pub eval_cost_per_tuple: f64,
    pub kind: ExprKind,
}

impl ExprIr {
    pub fn new(typid: u32, kind: ExprKind) -> Self {
        Self {
            pg_node: PgNodeId::NONE,
            typid,
            typmod: -1,
            collid: 0,
            props: ExprProps::EMPTY,
            eval_cost_per_tuple: 0.0,
            kind,
        }
    }

    pub fn with_node(mut self, node: PgNodeId) -> Self {
        self.pg_node = node;
        self
    }

    pub fn with_props(mut self, props: ExprProps) -> Self {
        self.props = props;
        self
    }

    pub fn with_cost(mut self, eval_cost_per_tuple: f64) -> Self {
        self.eval_cost_per_tuple = eval_cost_per_tuple;
        self
    }
}

/// Follows any wrapping `Relabel` nodes and returns the inner expression ID.
pub fn strip_relabel(exprs: &[ExprIr], mut id: ExprId) -> ExprId {
    let mut hops = 0usize;
    while let Some(e) = exprs.get(id.0 as usize) {
        if hops > exprs.len() {
            break;
        }
        if let ExprKind::Relabel { arg } = e.kind {
            id = arg;
            hops += 1;
        } else {
            break;
        }
    }
    id
}

fn walk_exprs(exprs: &[ExprIr], root: ExprId, mut visit: impl FnMut(&ExprIr) -> bool) {
    let mut stack = vec![root];
    let mut visited = 0usize;
    let max_steps = exprs.len().saturating_mul(4).max(64);
    while let Some(id) = stack.pop() {
        if visited >= max_steps {
            break;
        }
        visited += 1;
        let Some(e) = exprs.get(id.0 as usize) else {
            continue;
        };
        if !visit(e) {
            return;
        }
        match &e.kind {
            ExprKind::Var { .. }
            | ExprKind::Const(_)
            | ExprKind::Param { .. }
            | ExprKind::Opaque { .. } => {}
            ExprKind::Relabel { arg }
            | ExprKind::NullTest { arg, .. }
            | ExprKind::Cast { arg, .. } => stack.push(*arg),
            ExprKind::PlaceHolderVar { inner, .. } => stack.push(*inner),
            ExprKind::Op { args, .. }
            | ExprKind::Func { args, .. }
            | ExprKind::BoolOp { args, .. }
            | ExprKind::Coalesce { args }
            | ExprKind::Row { args } => stack.extend(args.iter().copied()),
            ExprKind::ScalarArrayOp { lhs, rhs, .. } => {
                stack.push(*lhs);
                stack.push(*rhs);
            }
            ExprKind::AggRef { args, filter, .. } | ExprKind::WindowFunc { args, filter, .. } => {
                stack.extend(args.iter().copied());
                if let Some(f) = filter {
                    stack.push(*f);
                }
            }
            ExprKind::Case {
                arg,
                whens,
                default,
            } => {
                if let Some(a) = arg {
                    stack.push(*a);
                }
                for &(w, r) in whens {
                    stack.push(w);
                    stack.push(r);
                }
                if let Some(d) = default {
                    stack.push(*d);
                }
            }
            ExprKind::RowCompare { largs, rargs, .. } => {
                stack.extend(largs.iter().copied());
                stack.extend(rargs.iter().copied());
            }
            ExprKind::SubLink { testexpr, .. } => {
                if let Some(t) = testexpr {
                    stack.push(*t);
                }
            }
        }
    }
}

/// Collects distinct `(rti, attno)` variable references reachable from `root`.
pub fn collect_var_refs(exprs: &[ExprIr], root: ExprId, out: &mut Vec<(u32, i16)>) {
    walk_exprs(exprs, root, |e| {
        match &e.kind {
            ExprKind::Var {
                rti,
                attno,
                levelsup,
                ..
            } => {
                if *levelsup == 0 && !out.contains(&(*rti, *attno)) {
                    out.push((*rti, *attno));
                }
            }
            ExprKind::Opaque { var_refs } => {
                for &vr in var_refs {
                    if !out.contains(&vr) {
                        out.push(vr);
                    }
                }
            }
            _ => {}
        }
        true
    });
}

/// Returns `true` if `root` or any sub-expression carries any of `flag`.
pub fn expr_has_prop(exprs: &[ExprIr], root: ExprId, flag: ExprProps) -> bool {
    let mut found = false;
    walk_exprs(exprs, root, |e| {
        if (e.props.bits() & flag.bits()) != 0 {
            found = true;
            false
        } else {
            true
        }
    });
    found
}
