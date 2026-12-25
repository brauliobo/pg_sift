//! Sorted-stream group aggregation (`SiftStreamEngine`) in O(1) group memory.
//!
//! Mirrors `src/agg/stream.h` and `src/agg/stream_exec.h`:
//! - Input arrives ordered by the group keys (or monotonically binned timestamps via `DateBin`).
//! - Accumulates strictly the current group in place and emits immediately on key change.
//! - Zero hash table, zero spill, preserves key order.

use sift_agg_group::{AggCallSpec, GroupAggState, GroupRow, GroupVal, TextArena};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{FilterClause, VEC_LEN};

use crate::explain::ExplainReport;
use crate::stats::ScanStats;
use crate::step::{ChildId, EmitBatch, PollEngine, StepAction, TupleBatch};
use crate::win::datebin::DateBin;

/// Monotonic timestamp bucketing applied to one key column of [`SiftStreamSpec`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamKeyBin {
    pub key_pos: usize,
    pub date_bin: DateBin,
}

/// Plan specification for [`SiftStreamEngine`].
#[derive(Clone, Debug)]
pub struct SiftStreamSpec {
    pub child_id: ChildId,
    pub key_cols: Vec<usize>,
    pub key_bins: Vec<StreamKeyBin>,
    pub aggs: Vec<AggCallSpec>,
    pub filters: Vec<FilterClause>,
    pub emit_chunk_rows: usize,
}

impl SiftStreamSpec {
    pub fn new(child_id: ChildId, key_cols: Vec<usize>, aggs: Vec<AggCallSpec>) -> Self {
        Self {
            child_id,
            key_cols,
            key_bins: Vec::new(),
            aggs,
            filters: Vec::new(),
            emit_chunk_rows: VEC_LEN,
        }
    }

    pub fn with_bins(mut self, bins: Vec<StreamKeyBin>) -> Self {
        self.key_bins = bins;
        self
    }

    pub fn with_filters(mut self, filters: Vec<FilterClause>) -> Self {
        self.filters = filters;
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamPhase {
    Running,
    Done,
}

/// Pollable sorted-stream group aggregation engine (`Sift Streaming Aggregate`).
#[derive(Debug)]
pub struct SiftStreamEngine {
    spec: SiftStreamSpec,
    phase: StreamPhase,
    cur_keys: Option<Vec<GroupVal>>,
    cur_states: Vec<GroupAggState>,
    text_arena: TextArena,
    pending: Option<TupleBatch>,
    ready: Vec<GroupRow>,
    out_cursor: usize,
    stats: ScanStats,
}

impl SiftStreamEngine {
    pub fn new(spec: SiftStreamSpec) -> Self {
        Self {
            spec,
            phase: StreamPhase::Running,
            cur_keys: None,
            cur_states: Vec::new(),
            text_arena: TextArena::new(),
            pending: None,
            ready: Vec::new(),
            out_cursor: 0,
            stats: ScanStats::default(),
        }
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        &self.stats
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Streaming Aggregate");
        r.prop("Group Keys", self.spec.key_cols.len().to_string());
        r.add_scan_stats(&self.stats, analyze);
        r
    }

    fn init_group_states(&mut self) -> Result<(), SiftError> {
        self.cur_states.clear();
        self.text_arena = TextArena::new();
        for a in &self.spec.aggs {
            self.cur_states.push(GroupAggState::new(a, 0, 0)?);
        }
        Ok(())
    }

    fn flush_current_group(&mut self) -> Result<(), SiftError> {
        let Some(keys) = self.cur_keys.take() else {
            return Ok(());
        };
        let mut aggs = Vec::with_capacity(self.cur_states.len());
        for (st, sp) in self.cur_states.iter_mut().zip(self.spec.aggs.iter()) {
            aggs.push(st.finalize(sp)?);
        }
        self.ready.push(GroupRow {
            keys,
            aggs,
            set_idx: 0,
        });
        self.stats.groups_emitted += 1;
        self.cur_states.clear();
        Ok(())
    }

    fn extract_row_keys(&self, batch: &TupleBatch, row: usize) -> Result<Vec<GroupVal>, SiftError> {
        let mut out = Vec::with_capacity(self.spec.key_cols.len());
        for (k_pos, &col) in self.spec.key_cols.iter().enumerate() {
            let mut val = batch.value_at(col, row);
            if let Some(bin) = self.spec.key_bins.iter().find(|b| b.key_pos == k_pos)
                && let Some(ts) = val.as_i64()
            {
                let bts = bin.date_bin.eval_one(ts).map_err(|st| SiftError::Range {
                    msg: st.message().to_owned(),
                })?;
                val = GroupVal::I64(bts);
            }
            out.push(val);
        }
        Ok(out)
    }

    fn process_batch(&mut self, batch: &TupleBatch) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }
        self.stats.batches_in += 1;
        self.stats.rows_scanned += u64::from(batch.n_active());

        // Pre-evaluate FILTER clauses for the batch.
        let mut filter_masks = Vec::with_capacity(self.spec.filters.len());
        if !self.spec.filters.is_empty() {
            let active = batch.sel.mask;
            batch.with_col_vecs(|cols| {
                for f in &self.spec.filters {
                    let m = f.eval(cols, batch.n_raw(), Some(&active));
                    filter_masks.push(m);
                }
            });
        }

        batch.with_col_vecs(|cols| -> Result<(), SiftError> {
            for r in batch.sel.iter() {
                let row = usize::from(r);
                let row_keys = self.extract_row_keys(batch, row)?;
                if self.cur_keys.as_ref() != Some(&row_keys) {
                    self.flush_current_group()?;
                    self.cur_keys = Some(row_keys);
                    self.init_group_states()?;
                }
                for (ai, a) in self.spec.aggs.iter().enumerate() {
                    if let Some(fi) = a.filter_idx
                        && let Some(fm) = filter_masks.get(fi)
                        && !fm.get(row)
                    {
                        continue;
                    }
                    self.cur_states[ai].fold_row(a, cols, row, &mut self.text_arena)?;
                }
            }
            Ok(())
        })
    }

    fn take_chunk(&mut self) -> Option<EmitBatch> {
        crate::step::take_emit_chunk(
            &mut self.ready,
            &mut self.out_cursor,
            self.spec.emit_chunk_rows,
            &mut self.stats.rows_emitted,
        )
    }
}

impl PollEngine for SiftStreamEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        if let Some(eb) = self.take_chunk() {
            return Ok(StepAction::EmitRows(eb));
        }
        match self.phase {
            StreamPhase::Running => {
                if let Some(batch) = self.pending.take() {
                    if batch.eof {
                        self.flush_current_group()?;
                        self.phase = StreamPhase::Done;
                        if let Some(eb) = self.take_chunk() {
                            return Ok(StepAction::EmitRows(eb));
                        }
                        return Ok(StepAction::Done);
                    }
                    self.process_batch(&batch)?;
                    if let Some(eb) = self.take_chunk() {
                        return Ok(StepAction::EmitRows(eb));
                    }
                }
                Ok(StepAction::NeedChildBatch {
                    child_id: self.spec.child_id,
                    max_rows: VEC_LEN as u16,
                    reset_child: false,
                })
            }
            StreamPhase::Done => Ok(StepAction::Done),
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        if child_id != self.spec.child_id {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "SiftStreamEngine expected child {}, got {child_id}",
                    self.spec.child_id
                ),
            });
        }
        self.pending = Some(batch);
        Ok(())
    }
}
