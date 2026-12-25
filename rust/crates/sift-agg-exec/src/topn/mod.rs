//! Pollable `TopNEngine` wrapping [`SiftTournament`] (`src/agg/topn/node.c`).

pub mod tourn;

use std::collections::HashMap;

use sift_agg_group::{GroupRow, GroupVal};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{FilterClause, VEC_LEN};

use crate::explain::ExplainReport;
use crate::stats::ScanStats;
use crate::step::{ChildId, PollEngine, StepAction, TupleBatch};
use crate::topn::tourn::{
    SiftTournSpec, SiftTournament, TOURN_MAX_KEYS, TopNWinRow, f64_order_i64,
};

/// Plan specification for a pollable [`TopNEngine`].
#[derive(Clone, Debug)]
pub struct TopNEngineSpec {
    pub child_id: ChildId,
    pub tourn_spec: SiftTournSpec,
    /// Input column indices corresponding to each `ORDER BY` key (`len == tourn_spec.nkeys`).
    pub key_cols: Vec<usize>,
    /// Payload columns projected in emitted [`GroupRow::aggs`].
    pub payload_cols: Vec<usize>,
    /// Optional `WHERE` filter evaluated before offering rows to the tournament.
    pub where_clause: Option<FilterClause>,
    pub emit_chunk_rows: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TopNPhase {
    Scanning,
    Emitting { cursor: usize },
    Done,
}

/// Control-flow-inverted Top-N execution engine (`Sift Top-N`).
#[derive(Debug)]
pub struct TopNEngine {
    spec: TopNEngineSpec,
    phase: TopNPhase,
    tourn: SiftTournament,
    /// Stores payload rows keyed by assigned synthetic row ID (`tid`) for retained winners.
    payloads: HashMap<u64, (Vec<GroupVal>, Vec<GroupVal>)>,
    next_row_id: u64,
    pending: Option<TupleBatch>,
    emitted: Vec<GroupRow>,
    stats: ScanStats,
}

impl TopNEngine {
    pub fn new(spec: TopNEngineSpec) -> Self {
        let tourn = SiftTournament::new(spec.tourn_spec);
        Self {
            spec,
            phase: TopNPhase::Scanning,
            tourn,
            payloads: HashMap::new(),
            next_row_id: 1,
            pending: None,
            emitted: Vec::new(),
            stats: ScanStats::default(),
        }
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        &self.stats
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Top-N");
        r.prop("Limit", self.spec.tourn_spec.limit.to_string());
        if self.spec.tourn_spec.offset > 0 {
            r.prop("Offset", self.spec.tourn_spec.offset.to_string());
        }
        if self.spec.tourn_spec.with_ties {
            r.prop("With Ties", "true");
        }
        let ts = self.tourn.stats();
        if analyze {
            r.prop("Rows Offered", ts.rows_offered.to_string());
            r.prop_u64_nonzero("Rows Pruned", ts.rows_pruned);
            r.prop_u64_nonzero("Ties Retained", ts.ties_retained);
            r.prop_u64_nonzero("Granules Pruned", ts.granules_pruned);
        }
        r.add_scan_stats(&self.stats, analyze);
        r
    }

    fn consume_batch(&mut self, mut batch: TupleBatch) {
        if batch.is_empty() {
            return;
        }
        self.stats.batches_in += 1;
        self.stats.rows_scanned += u64::from(batch.n_active());

        if let Some(clause) = &self.spec.where_clause {
            let mask = batch.sel.mask;
            let kept_mask =
                batch.with_col_vecs(|cols| clause.eval(cols, batch.n_raw(), Some(&mask)));
            crate::step::apply_sel_mask(&mut batch.sel, kept_mask);
        }

        let nk = self.spec.key_cols.len().min(TOURN_MAX_KEYS);
        for r in batch.sel.iter() {
            let row_idx = usize::from(r);
            let mut key_arr = [0i64; TOURN_MAX_KEYS];
            let mut nulls = 0u8;
            let mut orig_keys = Vec::with_capacity(nk);
            for (k, &col) in self.spec.key_cols.iter().take(nk).enumerate() {
                let v = batch.value_at(col, row_idx);
                match &v {
                    GroupVal::I32(x) => key_arr[k] = i64::from(*x),
                    GroupVal::I64(x) => key_arr[k] = *x,
                    GroupVal::Bool(b) => key_arr[k] = i64::from(*b),
                    GroupVal::F64(f) => key_arr[k] = f64_order_i64(*f),
                    GroupVal::Nan => key_arr[k] = i64::MAX,
                    GroupVal::I128 { val, .. } => {
                        key_arr[k] = (*val).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
                    }
                    _ => nulls |= 1u8 << k,
                }
                orig_keys.push(v);
            }
            let rid = self.next_row_id;
            self.next_row_id = self.next_row_id.saturating_add(1);
            let win_row = TopNWinRow {
                key: key_arr,
                tid: rid,
                part_slot: 0,
                local_g: 0,
                row_ord: r,
                nulls,
            };
            if self.tourn.offer(win_row) {
                let mut pay = Vec::with_capacity(self.spec.payload_cols.len());
                for &pc in &self.spec.payload_cols {
                    pay.push(batch.value_at(pc, row_idx));
                }
                self.payloads.insert(rid, (orig_keys, pay));
            }
        }
    }
}

impl PollEngine for TopNEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        loop {
            match self.phase {
                TopNPhase::Scanning => {
                    if let Some(batch) = self.pending.take() {
                        if batch.eof {
                            let winners = self.tourn.finish();
                            self.emitted.clear();
                            for w in winners {
                                if let Some((keys, aggs)) = self.payloads.remove(&w.tid) {
                                    self.emitted.push(GroupRow {
                                        keys,
                                        aggs,
                                        set_idx: 0,
                                    });
                                }
                            }
                            self.payloads.clear();
                            self.phase = TopNPhase::Emitting { cursor: 0 };
                            continue;
                        }
                        self.consume_batch(batch);
                    }
                    return Ok(StepAction::NeedChildBatch {
                        child_id: self.spec.child_id,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                TopNPhase::Emitting { cursor } => {
                    let Some((batch, end)) = crate::step::next_emit_batch(
                        &self.emitted,
                        cursor,
                        self.spec.emit_chunk_rows,
                    ) else {
                        self.phase = TopNPhase::Done;
                        return Ok(StepAction::Done);
                    };
                    self.stats.rows_emitted += batch.rows.len() as u64;
                    self.phase = TopNPhase::Emitting { cursor: end };
                    return Ok(StepAction::EmitRows(batch));
                }
                TopNPhase::Done => return Ok(StepAction::Done),
            }
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        if child_id != self.spec.child_id {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "TopNEngine expected child {}, got {child_id}",
                    self.spec.child_id
                ),
            });
        }
        self.pending = Some(batch);
        Ok(())
    }
}
