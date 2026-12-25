//! Multi-dimension join loop (`TwoJoinLoop`) for `TwoLevelEngine`
//! (`src/agg/two/exec_join.c`).
//!
//! Handles arbitrary sequences of `Inner`, `SpineLeft`, `DimLeft`, `Semi`, and `Anti`
//! dimensions, optional post-join `WHERE` (`FilterClause`) above `LEFT JOIN`,
//! unmatched `SpineLeft` emission, and spilled `TwoHash` replay.

use sift_agg_exec::TupleBatch;
use sift_agg_group::GroupVal;
use sift_host::{Host, SiftError};
use sift_vec::{FilterClause, VecTag};

use crate::fold::TwoFold;
use crate::hash::{TwoDimKind, TwoHash};

/// Post-join predicate evaluated over concatenated `[cell_cols..., dim0_cols..., dim1_cols...]`.
#[derive(Clone, Debug)]
pub struct PostJoinFilter {
    pub clause: FilterClause,
    pub combined_tags: Vec<VecTag>,
}

/// Multi-dimension join executor over `0..N` [`TwoHash`] tables.
#[derive(Debug)]
pub struct TwoJoinLoop {
    pub dims: Vec<TwoHash>,
    pub post_filter: Option<PostJoinFilter>,
    pub cell_tags: Vec<VecTag>,
    pub cells_joined: u64,
    pub unmatched_spine_emitted: u64,
}

impl TwoJoinLoop {
    pub fn new(
        dims: Vec<TwoHash>,
        cell_tags: Vec<VecTag>,
        post_filter: Option<PostJoinFilter>,
    ) -> Self {
        Self {
            dims,
            post_filter,
            cell_tags,
            cells_joined: 0,
            unmatched_spine_emitted: 0,
        }
    }

    /// Returns `true` if any dimension spilled to temp files.
    #[inline]
    pub fn any_spilled(&self) -> bool {
        self.dims.iter().any(TwoHash::is_spilled)
    }

    /// Joins every active cell in `batch` through all dimensions and folds surviving
    /// `(cell, dim_rows)` tuples into `fold`.
    ///
    /// When a single-dimension `TwoHash` spilled, cells are buffered via
    /// [`TwoHash::put_cell_spilled`] and replayed at end-of-arms in [`Self::finish_and_replay`].
    pub fn join_cell_batch<H: Host>(
        &mut self,
        host: &H,
        batch: &TupleBatch,
        fold: &mut TwoFold,
    ) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }

        // Fast path: zero dimensions — fold cells directly.
        if self.dims.is_empty() {
            for cell in batch.to_rows() {
                if self.passes_post_filter(Some(&cell), &[])? {
                    fold.fold_pair(host, Some(&cell), &[])?;
                    self.cells_joined += 1;
                }
            }
            return Ok(());
        }

        // Single spilled dimension path: partition cells into spill files for partition-wise replay.
        if self.dims.len() == 1 && self.dims[0].is_spilled() {
            for cell in batch.to_rows() {
                self.dims[0].put_cell_spilled(&cell)?;
            }
            return Ok(());
        }

        // General multi-dim resident join loop (recursive expansion across 0..ndims).
        let ndims = self.dims.len();
        let mut key_scratch = Vec::with_capacity(32);

        for cell in batch.to_rows() {
            let mut active: Vec<Vec<Option<u32>>> = vec![vec![None; ndims]];
            for d in 0..ndims {
                if active.is_empty() {
                    break;
                }
                let kind = self.dims[d].spec.kind;
                let matched_ids: Option<Vec<u32>> = self.dims[d]
                    .probe_resident(&cell, &mut key_scratch)
                    .map(<[u32]>::to_vec);

                let mut next = Vec::with_capacity(active.len());
                for cur in active {
                    match (kind, &matched_ids) {
                        (
                            TwoDimKind::Inner | TwoDimKind::SpineLeft | TwoDimKind::DimLeft,
                            Some(ids),
                        ) => {
                            for &rid in ids {
                                self.dims[d].mark_matched(rid);
                                let mut c = cur.clone();
                                c[d] = Some(rid);
                                next.push(c);
                            }
                        }
                        (TwoDimKind::DimLeft | TwoDimKind::Anti, None) => {
                            next.push(cur);
                        }
                        (TwoDimKind::Semi, Some(ids)) => {
                            if let Some(&first) = ids.first() {
                                self.dims[d].mark_matched(first);
                                let mut c = cur.clone();
                                c[d] = Some(first);
                                next.push(c);
                            }
                        }
                        (TwoDimKind::Inner | TwoDimKind::SpineLeft | TwoDimKind::Semi, None)
                        | (TwoDimKind::Anti, Some(_)) => {}
                    }
                }
                active = next;
            }

            for matched_vec in active {
                let dim_refs: Vec<Option<&[GroupVal]>> = matched_vec
                    .iter()
                    .enumerate()
                    .map(|(d, rid)| rid.and_then(|id| self.dims[d].row(id)))
                    .collect();
                if self.passes_post_filter(Some(&cell), &dim_refs)? {
                    fold.fold_pair(host, Some(&cell), &dim_refs)?;
                    self.cells_joined += 1;
                }
            }
        }
        Ok(())
    }

    /// Replays any spilled `TwoHash` partitions and emits unmatched `SpineLeft` rows
    /// into `fold` after all arms have finished scanning.
    pub fn finish_and_replay<H: Host>(
        &mut self,
        host: &H,
        fold: &mut TwoFold,
    ) -> Result<(), SiftError> {
        if self.dims.len() == 1 && self.dims[0].is_spilled() {
            let post = self.post_filter.clone();
            let cell_tags = self.cell_tags.clone();
            let dim_tags = vec![self.dims[0].spec.dim_col_tags.clone()];
            let mut joined_cnt = 0u64;
            let mut unmatched_cnt = 0u64;

            self.dims[0].replay_spilled_join(|cell_opt, dim_opt| {
                let dim_refs = [dim_opt];
                if eval_post_filter(post.as_ref(), &cell_tags, &dim_tags, cell_opt, &dim_refs)? {
                    fold.fold_pair(host, cell_opt, &dim_refs)?;
                    if cell_opt.is_none() {
                        unmatched_cnt += 1;
                    } else {
                        joined_cnt += 1;
                    }
                }
                Ok(())
            })?;
            self.cells_joined += joined_cnt;
            self.unmatched_spine_emitted += unmatched_cnt;
            return Ok(());
        }

        // Resident unmatched SpineLeft emission (always at dim 0 per planner contract).
        if let Some(d0) = self.dims.first()
            && d0.is_left_spine()
        {
            let ndims = self.dims.len();
            let unmatched: Vec<Vec<GroupVal>> = d0
                .unmatched_resident_rows()
                .into_iter()
                .map(<[GroupVal]>::to_vec)
                .collect();
            for sp_row in &unmatched {
                let mut dim_refs: Vec<Option<&[GroupVal]>> = vec![None; ndims];
                dim_refs[0] = Some(sp_row.as_slice());
                if self.passes_post_filter(None, &dim_refs)? {
                    fold.fold_pair(host, None, &dim_refs)?;
                    self.unmatched_spine_emitted += 1;
                }
            }
        }
        Ok(())
    }

    fn passes_post_filter(
        &self,
        cell: Option<&[GroupVal]>,
        dims: &[Option<&[GroupVal]>],
    ) -> Result<bool, SiftError> {
        let dim_tags: Vec<Vec<VecTag>> = self
            .dims
            .iter()
            .map(|d| d.spec.dim_col_tags.clone())
            .collect();
        eval_post_filter(
            self.post_filter.as_ref(),
            &self.cell_tags,
            &dim_tags,
            cell,
            dims,
        )
    }
}

fn eval_post_filter(
    post: Option<&PostJoinFilter>,
    cell_tags: &[VecTag],
    dim_tags: &[Vec<VecTag>],
    cell: Option<&[GroupVal]>,
    dims: &[Option<&[GroupVal]>],
) -> Result<bool, SiftError> {
    let Some(pf) = post else {
        return Ok(true);
    };
    let mut combined = Vec::with_capacity(pf.combined_tags.len());
    match cell {
        Some(c) => {
            for i in 0..cell_tags.len() {
                combined.push(c.get(i).cloned().unwrap_or(GroupVal::Null));
            }
        }
        None => {
            for _ in 0..cell_tags.len() {
                combined.push(GroupVal::Null);
            }
        }
    }
    for (d, dtags) in dim_tags.iter().enumerate() {
        match dims.get(d).copied().flatten() {
            Some(dr) => {
                for i in 0..dtags.len() {
                    combined.push(dr.get(i).cloned().unwrap_or(GroupVal::Null));
                }
            }
            None => {
                for _ in 0..dtags.len() {
                    combined.push(GroupVal::Null);
                }
            }
        }
    }
    let batch = TupleBatch::from_rows(&pf.combined_tags, &[combined])?;
    let mask = batch.sel.mask;
    let kept_mask = batch.with_col_vecs(|cols| pf.clause.eval(cols, 1, Some(&mask)));
    Ok(kept_mask.popcount_prefix(1) > 0)
}
