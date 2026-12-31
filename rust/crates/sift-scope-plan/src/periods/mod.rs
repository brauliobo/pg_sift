//! Periods of a scope summary query: time windows, listed in the query or written as `OR` arms, and their labels.
//!
//! Works on interned expressions. What needs PostgreSQL goes through [`PlanHost`].

mod bound;
mod grain;
mod label;
mod plan;
mod series;
mod span;
mod time;

pub use bound::{Bound, TimeBounds};
pub use grain::{GroupShift, TimeGroup};
pub use label::{CaseLabel, PeriodLabel, Scope};
pub use plan::{Period, PeriodPlan, PeriodQuery, PeriodRows, PeriodShift};
pub use series::{MAX_LISTED, month_series, time_groups};
use sift_plan_ir::query::{ExprId, Exprs};
pub use span::{Bounds, Span, Window, split_by_arms};
pub use time::{TimeType, date_literal, shift_time};

/// A comparison of a btree operator family.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Cmp {
    Less = 1,
    LessEqual,
    Equal,
    GreaterEqual,
    Greater,
}

impl Cmp {
    pub const fn from_strategy(strategy: i32) -> Option<Self> {
        match strategy {
            1 => Some(Self::Less),
            2 => Some(Self::LessEqual),
            3 => Some(Self::Equal),
            4 => Some(Self::GreaterEqual),
            5 => Some(Self::Greater),
            _ => None,
        }
    }

    pub const fn strategy(self) -> i32 {
        self as i32
    }
}

/// What matching asks PostgreSQL.
pub trait PlanHost {
    type Error;

    /// The comparison `operator` stands for in the default btree family of type `left`.
    fn comparison(&mut self, operator: u32, left: u32) -> Result<Option<Cmp>, Self::Error>;

    /// The comparison `operator` stands for in the family of the summary index's time column.
    fn index_comparison(&mut self, operator: u32) -> Result<Option<Cmp>, Self::Error>;

    fn commutator(&mut self, operator: u32) -> Result<Option<u32>, Self::Error>;

    /// Evaluating `expr` can raise an error.
    fn may_raise(&mut self, exprs: &Exprs, expr: ExprId) -> Result<bool, Self::Error>;

    /// The constant `expr` evaluates to, `None` when it does not fold to one.
    fn fold(&mut self, exprs: &mut Exprs, expr: ExprId) -> Result<Option<ExprId>, Self::Error>;

    /// SQL equality of two non-null `jsonb` payloads.
    fn jsonb_equal(&mut self, a: &[u8], b: &[u8]) -> Result<bool, Self::Error>;
}
