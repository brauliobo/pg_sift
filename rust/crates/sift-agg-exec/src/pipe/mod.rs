//! Vectorized star-join fact-to-dimension pipeline (`AggPipe`).
//!
//! Mirrors `src/agg/accumulator.h`, `src/agg/pipe.c`, `src/agg/pipe_gate.c`, and
//! `src/agg/pipe_payload.c`. Supports multi-dimension `INNER`, `LEFT`, `SEMI`,
//! `ANTI`, `RIGHT`, and `FULL` joins, 1:N expansion chunked at `VEC_LEN`,
//! residual `FilterClause` predicates, lazy `raise_jexpr` 3VL gating, and
//! unmatched `RIGHT`/`FULL` tail emission.

pub mod gate;
pub mod payload;

use sift_agg_group::GroupVal;
use sift_host::SiftError;
use sift_vec::{BitMask2048, FilterClause, VEC_LEN, VecTag};

use crate::dim_cache::{DimJoinKind, StarDimTable};
use crate::pipe::gate::{BatchRaiseMasks, PipeGate, PipeGateOutcome};
use crate::pipe::payload::{JoinedPair, PayloadLayout, gather_joined_batch};
use crate::step::{ChildId, ExprId, PgRaisedError, TupleBatch};

/// Plan specification for one dimension stage in [`AggPipe`].
#[derive(Clone, Debug)]
pub struct PipeDimSpec {
    pub child_id: ChildId,
    pub join_kind: DimJoinKind,
    /// Fact-side column indices forming the join key (referencing fact slots or earlier dim payloads).
    pub probe_cols: Vec<usize>,
    /// Dimension-side column indices forming the join key.
    pub dim_key_cols: Vec<usize>,
    /// Null-safe (`IS NOT DISTINCT FROM`) flags per key column.
    pub null_safe: Vec<bool>,
    /// Dimension schema tags.
    pub dim_col_tags: Vec<VecTag>,
    /// Dimension columns to project into the joined batch payload.
    pub payload_cols: Vec<usize>,
    /// Optional cache identity for `UnkeyedDimCache`.
    pub cache_identity: Option<String>,
}

impl PipeDimSpec {
    pub fn inner(
        child_id: ChildId,
        probe_cols: Vec<usize>,
        dim_key_cols: Vec<usize>,
        dim_col_tags: Vec<VecTag>,
        payload_cols: Vec<usize>,
    ) -> Self {
        let nk = probe_cols.len();
        Self {
            child_id,
            join_kind: DimJoinKind::Inner,
            probe_cols,
            dim_key_cols,
            null_safe: vec![false; nk],
            dim_col_tags,
            payload_cols,
            cache_identity: None,
        }
    }

    pub fn left(
        child_id: ChildId,
        probe_cols: Vec<usize>,
        dim_key_cols: Vec<usize>,
        dim_col_tags: Vec<VecTag>,
        payload_cols: Vec<usize>,
    ) -> Self {
        let mut s = Self::inner(
            child_id,
            probe_cols,
            dim_key_cols,
            dim_col_tags,
            payload_cols,
        );
        s.join_kind = DimJoinKind::Left;
        s
    }

    pub fn with_join_kind(mut self, kind: DimJoinKind) -> Self {
        self.join_kind = kind;
        self
    }

    pub fn with_null_safe(mut self, null_safe: Vec<bool>) -> Self {
        self.null_safe = null_safe;
        self
    }
}

/// Output of one [`AggPipe::run_batch`] call.
#[derive(Clone, Debug)]
pub struct PipeBatchOutput {
    pub batches: Vec<TupleBatch>,
    pub need_jexpr: Option<(ExprId, BitMask2048, usize)>,
    pub raised: Option<PgRaisedError>,
    pub probes: u64,
    pub rows_out: u64,
}

/// Vectorized star-join pipeline connecting fact batches to 1..N [`StarDimTable`]s.
#[derive(Clone, Debug)]
pub struct AggPipe {
    pub fact_tags: Vec<VecTag>,
    pub dim_specs: Vec<PipeDimSpec>,
    pub dims: Vec<StarDimTable>,
    pub layout: PayloadLayout,
    pub residual: Option<FilterClause>,
    pub gate: PipeGate,
    pub dim_probes: u64,
    pub rows_out: u64,
}

impl AggPipe {
    pub fn new(
        fact_tags: Vec<VecTag>,
        dim_specs: Vec<PipeDimSpec>,
        residual: Option<FilterClause>,
        gate: PipeGate,
    ) -> Self {
        let mut dim_payloads = Vec::with_capacity(dim_specs.len());
        let mut dims = Vec::with_capacity(dim_specs.len());
        for ds in &dim_specs {
            let mut dp = Vec::with_capacity(ds.payload_cols.len());
            for &pc in &ds.payload_cols {
                let tag = ds.dim_col_tags.get(pc).copied().unwrap_or(VecTag::I64);
                dp.push((pc, tag));
            }
            dim_payloads.push(dp);
            dims.push(StarDimTable::new(
                ds.dim_col_tags.clone(),
                ds.dim_key_cols.clone(),
                ds.null_safe.clone(),
            ));
        }
        let layout = PayloadLayout {
            fact_tags: fact_tags.clone(),
            dim_payloads,
        };
        Self {
            fact_tags,
            dim_specs,
            dims,
            layout,
            residual,
            gate,
            dim_probes: 0,
            rows_out: 0,
        }
    }

    /// Inserts a child dimension batch into dimension stage `dim_idx`.
    pub fn push_dim_batch(&mut self, dim_idx: usize, batch: &TupleBatch) -> Result<(), SiftError> {
        let Some(dim) = self.dims.get_mut(dim_idx) else {
            return Err(SiftError::InvalidParam {
                msg: format!("AggPipe dim_idx {dim_idx} out of range"),
            });
        };
        dim.insert_batch(batch)
    }

    /// Replaces dimension stage `dim_idx` with a prebuilt cached [`StarDimTable`].
    pub fn set_dim_table(&mut self, dim_idx: usize, table: StarDimTable) -> Result<(), SiftError> {
        let Some(slot) = self.dims.get_mut(dim_idx) else {
            return Err(SiftError::InvalidParam {
                msg: format!("AggPipe dim_idx {dim_idx} out of range"),
            });
        };
        *slot = table;
        Ok(())
    }

    /// Resets match bitmaps on all dimensions for a rescan.
    pub fn reset_matched(&mut self) {
        for d in &mut self.dims {
            d.reset_matched();
        }
    }

    /// Runs one fact [`TupleBatch`] through every dimension stage, applies any residual
    /// join predicate, and checks the lazy `raise_jexpr` 3VL [`PipeGate`].
    pub fn run_batch(
        &mut self,
        fact: &TupleBatch,
        raises: &BatchRaiseMasks,
    ) -> Result<PipeBatchOutput, SiftError> {
        if fact.is_empty() {
            return Ok(PipeBatchOutput {
                batches: Vec::new(),
                need_jexpr: None,
                raised: None,
                probes: 0,
                rows_out: 0,
            });
        }

        let ndims = self.dim_specs.len();
        let mut pairs: Vec<JoinedPair> = fact
            .sel
            .iter()
            .map(|r| JoinedPair {
                fact_row: Some(r),
                dim_rows: vec![None; ndims],
            })
            .collect();

        let mut key_vals = Vec::new();
        let mut key_scratch = Vec::with_capacity(32);
        let mut probes = 0u64;

        for d in 0..ndims {
            if pairs.is_empty() {
                break;
            }
            let kind = self.dim_specs[d].join_kind;
            let probe_cols = &self.dim_specs[d].probe_cols;
            let mut next_pairs = Vec::with_capacity(pairs.len());

            for pair in &pairs {
                probes += 1;
                key_vals.clear();
                for &pcol in probe_cols {
                    key_vals.push(self.resolve_probe_val(fact, pair, d, pcol));
                }

                let matched_ids: Option<Vec<u32>> = self.dims[d]
                    .probe_key(&key_vals, &mut key_scratch)
                    .map(<[u32]>::to_vec);

                match (kind, matched_ids) {
                    (
                        DimJoinKind::Inner
                        | DimJoinKind::Right
                        | DimJoinKind::Left
                        | DimJoinKind::Full,
                        Some(ids),
                    ) => {
                        for rid in ids {
                            self.dims[d].mark_matched(rid);
                            let mut np = pair.clone();
                            np.dim_rows[d] = Some(rid);
                            next_pairs.push(np);
                        }
                    }
                    (DimJoinKind::Left | DimJoinKind::Full | DimJoinKind::Anti, None) => {
                        next_pairs.push(pair.clone());
                    }
                    (DimJoinKind::Semi, Some(ids)) => {
                        if let Some(&first) = ids.first() {
                            self.dims[d].mark_matched(first);
                            let mut np = pair.clone();
                            np.dim_rows[d] = Some(first);
                            next_pairs.push(np);
                        }
                    }
                    (DimJoinKind::Inner | DimJoinKind::Right | DimJoinKind::Semi, None)
                    | (DimJoinKind::Anti, Some(_)) => {}
                }
            }
            pairs = next_pairs;
        }

        self.dim_probes = self.dim_probes.saturating_add(probes);
        let dim_refs: Vec<&StarDimTable> = self.dims.iter().collect();

        let mut out_batches = Vec::new();
        let mut need_jexpr = None;
        let mut raised = None;
        let mut rows_out = 0u64;

        for chunk in pairs.chunks(VEC_LEN) {
            let mut jb = gather_joined_batch(&self.layout, Some(fact), &dim_refs, chunk)?;
            if let Some(resid) = &self.residual {
                let mask = jb.sel.mask;
                let kept_mask = jb.with_col_vecs(|cols| resid.eval(cols, jb.n_raw(), Some(&mask)));
                crate::step::apply_sel_mask(&mut jb.sel, kept_mask);
            }
            if jb.is_empty() {
                continue;
            }

            let fact_rows: Vec<Option<u16>> = chunk.iter().map(|p| p.fact_row).collect();
            match self.gate.evaluate(&jb, &fact_rows, raises) {
                PipeGateOutcome::Clean => {}
                PipeGateOutcome::NeedEvalJexpr {
                    expr_id,
                    active_mask,
                } => {
                    let batch_idx = out_batches.len();
                    need_jexpr = Some((expr_id, *active_mask, batch_idx));
                }
                PipeGateOutcome::Raise(err) => {
                    raised = Some(err);
                    break;
                }
            }

            rows_out = rows_out.saturating_add(u64::from(jb.n_active()));
            out_batches.push(jb);
            if need_jexpr.is_some() {
                break;
            }
        }

        self.rows_out = self.rows_out.saturating_add(rows_out);
        Ok(PipeBatchOutput {
            batches: out_batches,
            need_jexpr,
            raised,
            probes,
            rows_out,
        })
    }

    /// Emits unmatched rows from any `RIGHT` or `FULL` dimension after the fact side ends
    /// (`sift_agg_pipe_finish`).
    pub fn finish_unmatched(&mut self) -> Result<Vec<TupleBatch>, SiftError> {
        let ndims = self.dim_specs.len();
        let mut pairs = Vec::new();
        for d in 0..ndims {
            if !self.dim_specs[d].join_kind.preserves_unmatched_dim() {
                continue;
            }
            for rid in self.dims[d].unmatched_row_ids() {
                let mut dim_rows = vec![None; ndims];
                dim_rows[d] = Some(rid);
                pairs.push(JoinedPair {
                    fact_row: None,
                    dim_rows,
                });
            }
        }
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        let dim_refs: Vec<&StarDimTable> = self.dims.iter().collect();
        let mut out = Vec::new();
        for chunk in pairs.chunks(VEC_LEN) {
            let jb = gather_joined_batch(&self.layout, None, &dim_refs, chunk)?;
            self.rows_out = self.rows_out.saturating_add(u64::from(jb.n_active()));
            out.push(jb);
        }
        Ok(out)
    }

    fn resolve_probe_val(
        &self,
        fact: &TupleBatch,
        pair: &JoinedPair,
        cur_dim: usize,
        slot: usize,
    ) -> GroupVal {
        let nfact = self.fact_tags.len();
        if slot < nfact {
            return match pair.fact_row {
                Some(fr) => fact.value_at(slot, usize::from(fr)),
                None => GroupVal::Null,
            };
        }
        let mut base = nfact;
        for d in 0..cur_dim {
            let dp = &self.layout.dim_payloads[d];
            if slot < base + dp.len() {
                let (dim_col, _) = dp[slot - base];
                return pair.dim_rows[d]
                    .and_then(|rid| self.dims[d].row(rid))
                    .and_then(|row| row.get(dim_col))
                    .cloned()
                    .unwrap_or(GroupVal::Null);
            }
            base += dp.len();
        }
        GroupVal::Null
    }
}
