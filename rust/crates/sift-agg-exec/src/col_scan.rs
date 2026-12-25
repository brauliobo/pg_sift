//! Base-relation columnar scan (`ColScanEngine`) with vectorized `FilterClause`
//! and `VexprProg` predicate evaluation, `SipFilter` pruning, and `VetState`.
//!
//! Mirrors `src/agg/col_scan.h` and `src/agg/col_scan.c`.

use sift_agg_group::GroupRow;
use sift_agg_vexpr::{NoopPgExprHost, VexprCtx, VexprIn, VexprProg};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{FilterClause, VEC_LEN};

use crate::explain::ExplainReport;
use crate::sip::{SipFilter, SipProbeState};
use crate::stats::{ScanStats, VetWhy};
use crate::step::{ChildId, EmitBatch, PgRaisedError, PollEngine, StepAction, TupleBatch};
use crate::vet::{HeapVisibility, VetState};

/// Plan specification for [`ColScanEngine`].
#[derive(Clone, Debug)]
pub struct ColScanSpec {
    pub child_id: ChildId,
    /// Projected output columns (indices into input batch).
    pub proj_cols: Vec<usize>,
    /// Vectorized `WHERE` clauses (`FilterClause`).
    pub filters: Vec<FilterClause>,
    /// Optional compiled `VexprProg` boolean predicate (evaluated on surviving rows).
    pub vexpr_pred: Option<(VexprProg, usize)>,
    /// Optional SIP probe column index.
    pub sip_col: Option<usize>,
    pub has_heap: bool,
    pub vet_why: VetWhy,
}

impl ColScanSpec {
    pub fn new(child_id: ChildId, proj_cols: Vec<usize>) -> Self {
        Self {
            child_id,
            proj_cols,
            filters: Vec::new(),
            vexpr_pred: None,
            sip_col: None,
            has_heap: false,
            vet_why: VetWhy::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ColScanPhase {
    Scanning,
    Done,
}

/// Pollable base-relation columnar scan (`Sift Scan`).
#[derive(Debug)]
pub struct ColScanEngine {
    spec: ColScanSpec,
    phase: ColScanPhase,
    vet: VetState,
    sip: Option<SipFilter>,
    sip_state: SipProbeState,
    pending: Option<TupleBatch>,
    stats: ScanStats,
}

impl ColScanEngine {
    pub fn new(spec: ColScanSpec) -> Self {
        let vet = VetState::new(spec.has_heap);
        Self {
            spec,
            phase: ColScanPhase::Scanning,
            vet,
            sip: None,
            sip_state: SipProbeState::new(),
            pending: None,
            stats: ScanStats::default(),
        }
    }

    pub fn set_sip_filter(&mut self, sip: SipFilter) {
        self.sip = Some(sip);
    }

    pub fn vet_batch<V: HeapVisibility>(&mut self, vis: &V, batch: &mut TupleBatch) -> u16 {
        self.vet
            .vet_tuple_batch(vis, batch, self.spec.vet_why, &mut self.stats)
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        &self.stats
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Scan");
        r.prop("Projected Cols", self.spec.proj_cols.len().to_string());
        if self.sip.is_some() {
            r.prop("SIP Filter", "active");
        }
        r.add_scan_stats(&self.stats, analyze);
        r
    }

    fn filter_and_project(&mut self, mut batch: TupleBatch) -> Result<StepAction, SiftError> {
        self.stats.batches_in += 1;
        let in_rows = u64::from(batch.n_active());
        self.stats.rows_scanned += in_rows;

        if let (Some(sip), Some(scol)) = (&self.sip, self.spec.sip_col)
            && !batch.is_empty()
            && scol < batch.cols.len()
        {
            let mut mask = batch.sel.mask;
            let kept = batch
                .with_col_vecs(|cols| self.sip_state.probe_vec_adapt(sip, &cols[scol], &mut mask));
            batch.sel.mask = mask;
            batch.sel.n_active = kept;
            batch.sel.all_active = kept == batch.n_raw();
            batch.sel.has_sel = false;
        }

        for clause in &self.spec.filters {
            if batch.is_empty() {
                break;
            }
            let mask = batch.sel.mask;
            let kept_mask =
                batch.with_col_vecs(|cols| clause.eval(cols, batch.n_raw(), Some(&mask)));
            crate::step::apply_sel_mask(&mut batch.sel, kept_mask);
        }

        if let Some((prog, _out_mask_reg)) = &self.spec.vexpr_pred
            && !batch.is_empty()
        {
            let mut ctx = VexprCtx::new();
            let noop = NoopPgExprHost;
            let mut active = batch.sel.mask;
            let eval_res = batch.with_col_vecs(|cols| {
                let vin = VexprIn::cols_only(cols);
                ctx.filter(prog, &vin, &mut active, batch.n_raw(), Some(&noop))
            });
            match eval_res {
                Ok(_kept) => {
                    crate::step::apply_sel_mask(&mut batch.sel, active);
                }
                Err(vbe) => {
                    self.phase = ColScanPhase::Done;
                    return Ok(StepAction::RaiseError(PgRaisedError {
                        row: vbe.row,
                        sqlstate: vbe.kind.sqlstate().to_owned(),
                        msg: vbe.kind.message().to_owned(),
                    }));
                }
            }
        }

        let kept_rows = u64::from(batch.n_active());
        self.stats.rows_filtered += in_rows.saturating_sub(kept_rows);
        if batch.is_empty() {
            return Ok(StepAction::NeedChildBatch {
                child_id: self.spec.child_id,
                max_rows: VEC_LEN as u16,
                reset_child: false,
            });
        }

        let mut rows = Vec::with_capacity(usize::from(batch.n_active()));
        for r in batch.sel.iter() {
            let row_idx = usize::from(r);
            let mut vals = Vec::with_capacity(self.spec.proj_cols.len());
            for &pc in &self.spec.proj_cols {
                vals.push(batch.value_at(pc, row_idx));
            }
            rows.push(GroupRow {
                keys: vals,
                aggs: Vec::new(),
                set_idx: 0,
            });
        }
        self.stats.rows_emitted += rows.len() as u64;
        Ok(StepAction::EmitRows(EmitBatch::new(rows)))
    }
}

impl PollEngine for ColScanEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        match self.phase {
            ColScanPhase::Scanning => {
                if let Some(batch) = self.pending.take() {
                    if batch.eof {
                        self.phase = ColScanPhase::Done;
                        return Ok(StepAction::Done);
                    }
                    return self.filter_and_project(batch);
                }
                Ok(StepAction::NeedChildBatch {
                    child_id: self.spec.child_id,
                    max_rows: VEC_LEN as u16,
                    reset_child: false,
                })
            }
            ColScanPhase::Done => Ok(StepAction::Done),
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        if child_id != self.spec.child_id {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "ColScanEngine expected child {}, got {child_id}",
                    self.spec.child_id
                ),
            });
        }
        self.pending = Some(batch);
        Ok(())
    }
}
