//! Three-valued predicate results on the rows of a granule.

mod predicate;
mod verdict;

pub use predicate::{Cell, Compare, LeafKind, NullTest, retain_ints};
pub use verdict::Verdict;
