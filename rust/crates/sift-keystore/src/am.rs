#![forbid(unsafe_code)]

//! `sift_values` Table AM behavioral policy (`src/col/keystore/am.c`).
//!
//! A scope key store has no user-visible rows: scans yield 0 rows, DML / index
//! creation / `TRUNCATE` are refused, and rewrites (`VACUUM FULL` / `CLUSTER` /
//! `SET TABLESPACE`) copy raw pages verbatim so directory block numbers stay valid.

use sift_host::SiftError;

/// Operations routed to the `sift_values` Table AM (`vs_methods`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ValuesAmOp {
    Scan,
    Analyze,
    Sample,
    Vacuum,
    EstimateSize,
    CopyForCluster,
    Insert,
    SpeculativeInsert,
    MultiInsert,
    Update,
    Delete,
    Truncate,
    IndexBuild,
    IndexValidate,
}

/// Estimated relation size reported by `vs_relation_estimate_size`.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ValuesSizeEstimate {
    pub pages: u32,
    pub tuples: f64,
    pub allvis_frac: f64,
}

/// Constructs the canonical refusal error matching `vs_refuse` in `col/keystore/am.c`.
pub fn refuse_keystore_op(rel_name: &str) -> SiftError {
    SiftError::unsupported(
        format!("\"{rel_name}\" is a scope key store, managed by sift"),
        "Create or drop the scope indexes of its table instead.",
    )
}

/// Validates whether `op` is permitted on a `sift_values` relation.
pub fn check_values_am_op(rel_name: &str, op: ValuesAmOp) -> Result<(), SiftError> {
    match op {
        ValuesAmOp::Scan
        | ValuesAmOp::Analyze
        | ValuesAmOp::Sample
        | ValuesAmOp::Vacuum
        | ValuesAmOp::EstimateSize
        | ValuesAmOp::CopyForCluster => Ok(()),
        ValuesAmOp::Insert
        | ValuesAmOp::SpeculativeInsert
        | ValuesAmOp::MultiInsert
        | ValuesAmOp::Update
        | ValuesAmOp::Delete
        | ValuesAmOp::Truncate
        | ValuesAmOp::IndexBuild
        | ValuesAmOp::IndexValidate => Err(refuse_keystore_op(rel_name)),
    }
}

/// Validates `relation_set_new_filelocator`: allowed only when the file locator is
/// unchanged or the relation currently has 0 blocks (restored dump pre-COPY truncate).
pub fn check_set_new_filelocator(
    rel_name: &str,
    same_locator: bool,
    current_blocks: u32,
) -> Result<(), SiftError> {
    if !same_locator && current_blocks > 0 {
        return Err(refuse_keystore_op(rel_name));
    }
    Ok(())
}

/// Returns the `vs_relation_estimate_size` response for `pages` blocks.
#[inline]
pub const fn estimate_values_size(pages: u32) -> ValuesSizeEstimate {
    ValuesSizeEstimate {
        pages,
        tuples: 0.0,
        allvis_frac: 0.0,
    }
}
