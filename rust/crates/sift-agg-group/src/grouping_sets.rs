//! `GROUPING SETS` / `ROLLUP` / `CUBE` single-set fold selection and rollup planner.
//!
//! Mirrors `src/agg/group/sets.c`: when one grouping set is a superset of all
//! others (as in `ROLLUP` and `CUBE`) and every aggregate combines associatively
//! without order sensitivity, input rows fold into that finest set alone and all
//! coarser sets are rolled up from the smallest already-computed superset.

use sift_vec::VecTag;

use crate::spec::{AggCallSpec, AggKind};

/// Returns `true` if `agg` can be rolled up cleanly from a finer grouping set
/// (`fold_agg` in `src/agg/group/sets.c`).
pub const fn is_rollable_agg(agg: &AggCallSpec) -> bool {
    match agg.kind {
        AggKind::CountStar
        | AggKind::Count
        | AggKind::CountRows
        | AggKind::Grouping
        | AggKind::BoolAnd
        | AggKind::BoolOr => true,
        AggKind::Sum | AggKind::Avg => matches!(
            agg.arg_type,
            VecTag::Bool
                | VecTag::I32
                | VecTag::I64
                | VecTag::Num64
                | VecTag::Num128
                | VecTag::Num256
        ),
        AggKind::Min | AggKind::Max => matches!(
            agg.arg_type,
            VecTag::Bool
                | VecTag::I32
                | VecTag::I64
                | VecTag::F64
                | VecTag::Num64
                | VecTag::Num128
                | VecTag::Str
                | VecTag::Dict32
        ),
        _ => false,
    }
}
