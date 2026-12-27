//! Sorted projection selection and cost model (`src/col/f2/agg/proj/proj.{h,c}`).

/// Predicate shape seen by the sorted projection chooser (`SiftAggPredOp`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ProjPredOp {
    Eq = 0,
    Range = 1,
    In = 2,
    Ne = 3,
}
