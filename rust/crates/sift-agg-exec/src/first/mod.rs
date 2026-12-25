//! Spillable hash-based `DISTINCT ON` without pre-sort (`AggFirstEngine`).
//!
//! Mirrors `src/agg/first/{first.h,first.c,node.c}`:
//! - Hashes `DISTINCT ON` keys (SQL `NULL == NULL` equality) and retains the strictly best
//!   whole tuple per group under `ORDER BY` (first-seen row wins ties).
//! - When resident memory exceeds `budget_bytes`, unseen groups are hash-partitioned into
//!   spill `MemBufFile`s (`16` partitions per pass). Each spilled partition is solved in
//!   subsequent passes using a salted hash until all groups are emitted.

use core::cmp::Ordering;
use std::collections::HashMap;

use sift_agg_group::{GroupRow, GroupVal};
use sift_host::{Host, SiftError, check_interrupts};
use sift_ht::{MemBufFile, MemSpillStore, SpillFile, hash_bytes, remix_level};
use sift_vec::VEC_LEN;

use crate::dim_cache::encode_single_val;
use crate::explain::ExplainReport;
use crate::par::radix::{ParWireRecord, decode_group_row_record, encode_group_row_record};
use crate::step::{ChildId, PollEngine, StepAction, TupleBatch};
use crate::win::partsort::{WinSortKey, cmp_row_by_keys};

const FIRST_SPILL_PARTS: usize = 16;
const FIRST_MAX_PASSES: u32 = 6;

/// Specification for [`AggFirstEngine`].
#[derive(Clone, Debug)]
pub struct FirstSpec {
    pub child_id: ChildId,
    /// Column indices forming the `DISTINCT ON (...)` key.
    pub key_cols: Vec<usize>,
    /// `ORDER BY` comparison keys deciding which row wins per group (first-seen wins ties).
    pub order_keys: Vec<WinSortKey>,
    /// Resident memory cap before unseen groups spill to partitioned temp files.
    pub budget_bytes: usize,
    pub emit_chunk_rows: usize,
}

impl FirstSpec {
    pub fn new(child_id: ChildId, key_cols: Vec<usize>, order_keys: Vec<WinSortKey>) -> Self {
        Self {
            child_id,
            key_cols,
            order_keys,
            budget_bytes: 4 * 1024 * 1024,
            emit_chunk_rows: VEC_LEN,
        }
    }

    pub const fn with_budget(mut self, budget_bytes: usize) -> Self {
        self.budget_bytes = budget_bytes;
        self
    }
}

/// Telemetry counters reported by [`AggFirstEngine`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FirstStats {
    pub rows_in: u64,
    pub groups_out: u64,
    pub spilled_rows: u64,
    pub passes: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum FirstPhase {
    Ingesting,
    SolvingSpill,
    Emitting { cursor: usize },
    Done,
}

#[derive(Debug)]
struct SpillWorkItem {
    level: u32,
    file: MemBufFile,
}

/// Control-flow-inverted spillable hash-based `DISTINCT ON` engine (`Sift First`).
#[derive(Debug)]
pub struct AggFirstEngine {
    spec: FirstSpec,
    phase: FirstPhase,
    /// Resident winners for the active pass: canonical key bytes -> `(seq_no, whole_row)`.
    winners: HashMap<Vec<u8>, (u64, Vec<GroupVal>)>,
    mem_bytes: usize,
    frozen: bool,
    spill_parts: Vec<Option<MemBufFile>>,
    spill_queue: Vec<SpillWorkItem>,
    store: MemSpillStore,
    seq: u64,
    pending: Option<TupleBatch>,
    ready: Vec<GroupRow>,
    stats: FirstStats,
}

impl AggFirstEngine {
    pub fn new(spec: FirstSpec) -> Self {
        Self {
            spec,
            phase: FirstPhase::Ingesting,
            winners: HashMap::new(),
            mem_bytes: 0,
            frozen: false,
            spill_parts: Vec::new(),
            spill_queue: Vec::new(),
            store: MemSpillStore::new(),
            seq: 0,
            pending: None,
            ready: Vec::new(),
            stats: FirstStats {
                passes: 1,
                ..FirstStats::default()
            },
        }
    }

    #[inline]
    pub const fn stats(&self) -> FirstStats {
        self.stats
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift First");
        if analyze {
            r.prop("Rows", self.stats.rows_in.to_string());
            r.prop("Groups", self.stats.groups_out.to_string());
            r.prop("Passes", self.stats.passes.to_string());
            r.prop_u64_nonzero("Spilled Rows", self.stats.spilled_rows);
        }
        r
    }

    fn offer_row(&mut self, seq: u64, row: Vec<GroupVal>, level: u32) -> Result<(), SiftError> {
        let key = encode_distinct_key(&row, &self.spec.key_cols);
        if let Some((best_seq, best_row)) = self.winners.get_mut(&key) {
            let ord = cmp_row_by_keys(&row, best_row, &self.spec.order_keys)
                .then_with(|| seq.cmp(best_seq));
            if ord == Ordering::Less {
                *best_seq = seq;
                *best_row = row;
            }
            return Ok(());
        }

        let est = 64usize
            .saturating_add(key.len())
            .saturating_add(row.len().saturating_mul(24));
        if !self.frozen
            && self.mem_bytes.saturating_add(est) > self.spec.budget_bytes
            && !self.winners.is_empty()
            && level < FIRST_MAX_PASSES
        {
            self.frozen = true;
            self.spill_parts = (0..FIRST_SPILL_PARTS).map(|_| None).collect();
        }

        if self.frozen && level < FIRST_MAX_PASSES {
            let h = remix_level(hash_bytes(&key), level);
            let file = sift_agg_group::spill_part_file(
                &mut self.spill_parts,
                &mut self.store,
                h,
                "AggFirst spill partition missing",
            )?;
            let gr = GroupRow {
                keys: vec![GroupVal::I64(seq as i64)],
                aggs: row,
                set_idx: 0,
            };
            let wire = encode_group_row_record(&gr);
            let plen = wire.payload.len() as u32;
            file.write_all(&plen.to_le_bytes())?;
            file.write_all(&wire.payload)?;
            self.stats.spilled_rows += 1;
            return Ok(());
        }

        self.mem_bytes = self.mem_bytes.saturating_add(est);
        self.winners.insert(key, (seq, row));
        Ok(())
    }

    fn flush_pass_winners(&mut self, next_level: u32) {
        let mut pass_rows: Vec<(u64, Vec<GroupVal>)> =
            self.winners.drain().map(|(_, v)| v).collect();
        // Deterministic emission order within each pass (by sequence number).
        pass_rows.sort_by_key(|(seq, _)| *seq);
        for (_, row) in pass_rows {
            self.ready.push(GroupRow {
                keys: self
                    .spec
                    .key_cols
                    .iter()
                    .map(|&c| row.get(c).cloned().unwrap_or(GroupVal::Null))
                    .collect(),
                aggs: row,
                set_idx: 0,
            });
            self.stats.groups_out += 1;
        }
        self.mem_bytes = 0;
        self.frozen = false;

        for f in self.spill_parts.drain(..).flatten() {
            self.spill_queue.push(SpillWorkItem {
                level: next_level,
                file: f,
            });
        }
    }

    fn solve_next_spill(&mut self) -> Result<bool, SiftError> {
        let Some(mut item) = self.spill_queue.pop() else {
            return Ok(false);
        };
        self.stats.passes = self.stats.passes.saturating_add(1);
        item.file.seek(0)?;
        let mut len_buf = [0u8; 4];
        while item.file.read_maybe_eof(&mut len_buf)? > 0 {
            let plen = u32::from_le_bytes(len_buf) as usize;
            let mut payload = vec![0u8; plen];
            item.file.read_exact(&mut payload)?;
            let wire = ParWireRecord {
                hdr: crate::par::dsm::ParRecHdr::default(),
                payload,
            };
            let gr = decode_group_row_record(&wire)?;
            let seq = gr.keys.first().and_then(GroupVal::as_i64).unwrap_or(0) as u64;
            self.offer_row(seq, gr.aggs, item.level)?;
        }
        self.flush_pass_winners(item.level + 1);
        Ok(true)
    }
}

impl PollEngine for AggFirstEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        loop {
            match self.phase {
                FirstPhase::Ingesting => {
                    if let Some(batch) = self.pending.take() {
                        if batch.eof {
                            self.flush_pass_winners(1);
                            self.phase = if !self.ready.is_empty() {
                                FirstPhase::Emitting { cursor: 0 }
                            } else {
                                FirstPhase::SolvingSpill
                            };
                            continue;
                        }
                        self.stats.rows_in += u64::from(batch.n_active());
                        for row in batch.to_rows() {
                            self.seq += 1;
                            self.offer_row(self.seq, row, 0)?;
                        }
                    }
                    return Ok(StepAction::NeedChildBatch {
                        child_id: self.spec.child_id,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                FirstPhase::SolvingSpill => {
                    if self.solve_next_spill()? {
                        if !self.ready.is_empty() {
                            self.phase = FirstPhase::Emitting { cursor: 0 };
                        }
                    } else {
                        self.phase = FirstPhase::Done;
                        return Ok(StepAction::Done);
                    }
                }
                FirstPhase::Emitting { cursor } => {
                    let Some((batch, end)) = crate::step::next_emit_batch(
                        &self.ready,
                        cursor,
                        self.spec.emit_chunk_rows,
                    ) else {
                        self.ready.clear();
                        self.phase = FirstPhase::SolvingSpill;
                        continue;
                    };
                    self.phase = FirstPhase::Emitting { cursor: end };
                    return Ok(StepAction::EmitRows(batch));
                }
                FirstPhase::Done => return Ok(StepAction::Done),
            }
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        if child_id != self.spec.child_id {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "AggFirstEngine expected child {}, got {child_id}",
                    self.spec.child_id
                ),
            });
        }
        self.pending = Some(batch);
        Ok(())
    }
}

fn encode_distinct_key(row: &[GroupVal], key_cols: &[usize]) -> Vec<u8> {
    let mut out = Vec::with_capacity(key_cols.len() * 12);
    for &c in key_cols {
        let v = row.get(c).unwrap_or(&GroupVal::Null);
        encode_single_val(v, &mut out);
    }
    out
}
