//! Outer `TwoFold` batch accumulator (`src/agg/two/fold.h`, `src/agg/two/fold.c`).
//!
//! Buffers projected `(cell, dim_rows)` tuples up to `VEC_LEN`, converts them into
//! flat deformed [`TupleBatch`]es, and folds them into an outer [`AggGroup`].

use sift_agg_exec::TupleBatch;
use sift_agg_group::{AggGroup, GroupRow, GroupSpec, GroupVal};
use sift_host::{Host, SiftError};
use sift_vec::{ColVec, VEC_LEN, VecTag};

/// Mapping of one outer aggregate input column from a joined `(cell, dims)` pair.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TwoInputSource {
    /// Column `col_idx` from the arm's cell tuple (NULL for unmatched `SpineLeft` rows).
    CellCol(usize),
    /// Column `col_idx` from dimension `dim_idx` (NULL for unmatched `DimLeft` rows).
    DimCol { dim_idx: usize, col_idx: usize },
    /// Constant value (e.g. arm label or literal).
    Const(GroupVal),
}

/// Configuration for [`TwoFold`].
#[derive(Clone, Debug)]
pub struct TwoFoldSpec {
    pub group_spec: GroupSpec,
    pub input_sources: Vec<TwoInputSource>,
    pub input_tags: Vec<VecTag>,
}

/// Outer two-level batch accumulator folding joined cells into [`AggGroup`].
#[derive(Debug)]
pub struct TwoFold {
    spec: TwoFoldSpec,
    group: AggGroup,
    pending_rows: Vec<Vec<GroupVal>>,
    cells_folded: u64,
}

impl TwoFold {
    pub fn new(spec: TwoFoldSpec) -> Result<Self, SiftError> {
        let group = AggGroup::new(spec.group_spec.clone())?;
        Ok(Self {
            spec,
            group,
            pending_rows: Vec::with_capacity(VEC_LEN),
            cells_folded: 0,
        })
    }

    #[inline]
    pub const fn cells_folded(&self) -> u64 {
        self.cells_folded
    }

    #[inline]
    pub fn group_stats(&self) -> sift_agg_group::AggGroupStats {
        self.group.stats()
    }

    /// Evaluates input mappings for one joined `(cell, dims)` pair and appends it to the
    /// batch buffer, flushing into [`AggGroup`] whenever `VEC_LEN` rows accumulate.
    pub fn fold_pair<H: Host>(
        &mut self,
        host: &H,
        cell: Option<&[GroupVal]>,
        dims: &[Option<&[GroupVal]>],
    ) -> Result<(), SiftError> {
        let mut row = Vec::with_capacity(self.spec.input_sources.len());
        for src in &self.spec.input_sources {
            let val = match src {
                TwoInputSource::CellCol(c) => cell
                    .and_then(|r| r.get(*c))
                    .cloned()
                    .unwrap_or(GroupVal::Null),
                TwoInputSource::DimCol { dim_idx, col_idx } => dims
                    .get(*dim_idx)
                    .copied()
                    .flatten()
                    .and_then(|r| r.get(*col_idx))
                    .cloned()
                    .unwrap_or(GroupVal::Null),
                TwoInputSource::Const(v) => v.clone(),
            };
            row.push(val);
        }
        self.pending_rows.push(row);
        self.cells_folded = self.cells_folded.saturating_add(1);
        if self.pending_rows.len() >= VEC_LEN {
            self.flush(host)?;
        }
        Ok(())
    }

    /// Flushes buffered rows into the underlying [`AggGroup`].
    pub fn flush<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        if self.pending_rows.is_empty() {
            return Ok(());
        }
        let batch = TupleBatch::from_rows(&self.spec.input_tags, &self.pending_rows)?;
        self.pending_rows.clear();
        batch.with_scan_batch(|sb| self.group.update(host, sb, two_no_elided))
    }

    /// Absorbs another [`TwoFold`]'s groups into `self`.
    pub fn absorb<H: Host>(&mut self, host: &H, mut other: Self) -> Result<(), SiftError> {
        self.flush(host)?;
        other.flush(host)?;
        self.cells_folded = self.cells_folded.saturating_add(other.cells_folded);
        self.group.absorb(host, other.group)
    }

    /// Flushes remaining buffered cells and finalizes all outer groups.
    pub fn finish<H: Host>(&mut self, host: &H) -> Result<Vec<GroupRow>, SiftError> {
        self.flush(host)?;
        self.group.finalize(host)
    }
}

fn two_no_elided<'a>(col_id: u16, tag: VecTag) -> Result<ColVec<'a>, SiftError> {
    Err(SiftError::Invariant {
        msg: format!("unexpected elided column {col_id} ({tag:?}) in TwoFold"),
    })
}
