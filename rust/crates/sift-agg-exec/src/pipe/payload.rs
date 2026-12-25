//! Payload gathering for star-join pipelines (`src/agg/pipe_payload.c`).
//!
//! Gathers fact columns and dimension payload columns for a sequence of matched
//! `(Option<fact_row>, Vec<Option<dim_row>>)` pairs into a flat, deformed [`TupleBatch`],
//! automatically filling `NULL`s for unmatched `LEFT`/`RIGHT`/`FULL` join sides.

use sift_agg_group::GroupVal;
use sift_host::SiftError;
use sift_vec::VecTag;

use crate::dim_cache::StarDimTable;
use crate::step::{TupleBatch, build_owned_col};

/// One joined output pair mapping back to its source fact row (`None` for unmatched `RIGHT`/`FULL`
/// dimension rows) and each dimension's matched row ID (`None` for unmatched `LEFT`/`FULL` rows).
#[derive(Clone, Debug)]
pub struct JoinedPair {
    pub fact_row: Option<u16>,
    pub dim_rows: Vec<Option<u32>>,
}

/// Payload column layout for a joined batch: fact slots first, then each dimension's payload slots.
#[derive(Clone, Debug)]
pub struct PayloadLayout {
    pub fact_tags: Vec<VecTag>,
    /// For each dimension `d`, the list of `(dim_col_idx, tag)` payload columns to project.
    pub dim_payloads: Vec<Vec<(usize, VecTag)>>,
}

impl PayloadLayout {
    pub fn total_cols(&self) -> usize {
        self.fact_tags.len() + self.dim_payloads.iter().map(Vec::len).sum::<usize>()
    }

    pub fn all_tags(&self) -> Vec<VecTag> {
        let mut out = self.fact_tags.clone();
        for dp in &self.dim_payloads {
            for &(_, tag) in dp {
                out.push(tag);
            }
        }
        out
    }

    /// Computes the output column slot index for `(dim_idx, payload_pos)`.
    pub fn dim_slot(&self, dim_idx: usize, payload_pos: usize) -> Option<usize> {
        let mut base = self.fact_tags.len();
        for (d, dp) in self.dim_payloads.iter().enumerate() {
            if d == dim_idx {
                return (payload_pos < dp.len()).then_some(base + payload_pos);
            }
            base += dp.len();
        }
        None
    }
}

/// Gathers `pairs` into a flat deformed [`TupleBatch`] with `fact` + `dims` payload columns.
pub fn gather_joined_batch(
    layout: &PayloadLayout,
    fact: Option<&TupleBatch>,
    dims: &[&StarDimTable],
    pairs: &[JoinedPair],
) -> Result<TupleBatch, SiftError> {
    let n = pairs.len();
    let total_cols = layout.total_cols();
    let mut rows = Vec::with_capacity(n);

    for pair in pairs {
        let mut row = Vec::with_capacity(total_cols);
        // 1. Fact columns (NULL if this is an unmatched RIGHT/FULL dim row).
        match (fact, pair.fact_row) {
            (Some(fb), Some(fr)) => {
                let r = usize::from(fr);
                for c in 0..layout.fact_tags.len() {
                    row.push(fb.value_at(c, r));
                }
            }
            _ => {
                for _ in 0..layout.fact_tags.len() {
                    row.push(GroupVal::Null);
                }
            }
        }
        // 2. Dimension payload columns (NULL if unmatched LEFT/FULL or SEMI/ANTI).
        for (d, dp) in layout.dim_payloads.iter().enumerate() {
            let dim_row_opt = pair
                .dim_rows
                .get(d)
                .copied()
                .flatten()
                .and_then(|rid| dims.get(d).and_then(|dt| dt.row(rid)));
            match dim_row_opt {
                Some(drow) => {
                    for &(col_idx, _) in dp {
                        row.push(drow.get(col_idx).cloned().unwrap_or(GroupVal::Null));
                    }
                }
                None => {
                    for _ in dp {
                        row.push(GroupVal::Null);
                    }
                }
            }
        }
        rows.push(row);
    }

    let tags = layout.all_tags();
    let mut cols = Vec::with_capacity(tags.len());
    for (c, &tag) in tags.iter().enumerate() {
        cols.push(build_owned_col(tag, &rows, c)?);
    }
    Ok(TupleBatch::new(cols, n as u16))
}
