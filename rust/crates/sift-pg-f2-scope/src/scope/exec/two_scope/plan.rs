//! What a two-level aggregate reads from a scope summary.
use sift_f2_agg::two_scope::TwoScopeDimFilter;

/// The stored measures that the outer aggregates are made from.
pub(super) struct Measures {
    pub(super) value: usize,
    pub(super) count: Option<usize>,
    /// Which sum of a group each enumerated text fills, and the measure it comes from.
    pub(super) enums: Vec<(usize, usize)>,
    pub(super) bins: bool,
    pub(super) minmax: bool,
}

pub(super) struct CollectPlan {
    pub(super) measures: Measures,
    /// Every dimension that a key or a filter needs.
    pub(super) dims: u32,
    pub(super) out_dims: u32,
    pub(super) text_dims: u32,
    pub(super) filters: Vec<TwoScopeDimFilter>,
    /// Whether an aggregate counts distinct members.
    pub(super) members: bool,
    pub(super) by_month: bool,
    /// The units in a day of the time column; `None` without one.
    pub(super) day_unit: Option<i64>,
    /// Whether rows that the summary leaves out count too.
    pub(super) all_rows: bool,
}
