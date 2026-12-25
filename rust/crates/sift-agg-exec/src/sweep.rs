//! Zone-ordered band sweep aggregation (`SiftSweepEngine`).
//!
//! Mirrors `src/agg/sweep.h`, `src/agg/sweep.c`, and `src/agg/sweep_dist.c`:
//! - Storage units are scheduled in order of their lead-column zone minimum (`zmin`).
//! - Each incoming row is routed to a band keyed by its lead-column value (or bucket).
//! - Once all units with `zmin <= band_upper` have been scanned, every band strictly below
//!   the lowest remaining unit's `zmin` is finalized, sorted, and emitted immediately—keeping
//!   resident group-table memory bounded without spilling!

use std::collections::BTreeMap;

use sift_agg_group::{AggGroup, GroupRow, GroupSpec};
use sift_host::{Host, SiftError, check_interrupts};
use sift_vec::{BatchSel, ColVec, VEC_LEN, VecTag};

use crate::explain::ExplainReport;
use crate::stats::ScanStats;
use crate::step::{ChildId, EmitBatch, PollEngine, StepAction, TupleBatch};

/// One zone-bounded input unit scheduled for sweep aggregation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SweepUnit {
    pub child_id: ChildId,
    pub zmin: i64,
    pub zmax: i64,
}

/// Plan specification for [`SiftSweepEngine`].
#[derive(Clone, Debug)]
pub struct SiftSweepSpec {
    pub units: Vec<SweepUnit>,
    pub lead_col: usize,
    pub desc: bool,
    pub band_width: i64,
    pub group_spec: GroupSpec,
    pub emit_chunk_rows: usize,
}

impl SiftSweepSpec {
    pub fn new(units: Vec<SweepUnit>, lead_col: usize, group_spec: GroupSpec) -> Self {
        Self {
            units,
            lead_col,
            desc: false,
            band_width: 1,
            group_spec,
            emit_chunk_rows: VEC_LEN,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SweepPhase {
    Scanning,
    Done,
}

/// Pollable zone-ordered sweep aggregation engine (`Sift Sweep`).
#[derive(Debug)]
pub struct SiftSweepEngine {
    spec: SiftSweepSpec,
    ordered_units: Vec<SweepUnit>,
    unit_cursor: usize,
    phase: SweepPhase,
    /// Open band tables keyed by band key (ascending or negated when `desc`).
    bands: BTreeMap<i64, AggGroup>,
    pending: Option<TupleBatch>,
    ready: Vec<GroupRow>,
    out_cursor: usize,
    stats: ScanStats,
    pub units_read: u32,
    pub bands_flushed: u32,
}

impl SiftSweepEngine {
    pub fn new(spec: SiftSweepSpec) -> Self {
        let mut ordered = spec.units.clone();
        if spec.desc {
            ordered.sort_by_key(|b| core::cmp::Reverse(b.zmax));
        } else {
            ordered.sort_by_key(|a| a.zmin);
        }
        Self {
            spec,
            ordered_units: ordered,
            unit_cursor: 0,
            phase: SweepPhase::Scanning,
            bands: BTreeMap::new(),
            pending: None,
            ready: Vec::new(),
            out_cursor: 0,
            stats: ScanStats::default(),
            units_read: 0,
            bands_flushed: 0,
        }
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        &self.stats
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Sweep");
        r.prop("Units", self.ordered_units.len().to_string());
        if analyze {
            r.prop("Units Read", self.units_read.to_string());
            r.prop("Bands Flushed", self.bands_flushed.to_string());
        }
        r.add_scan_stats(&self.stats, analyze);
        r
    }

    #[inline]
    fn band_of(&self, val: i64) -> i64 {
        let w = self.spec.band_width.max(1);
        let b = val.div_euclid(w);
        if self.spec.desc { -b } else { b }
    }

    fn ingest_batch<H: Host>(&mut self, host: &H, batch: &TupleBatch) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }
        self.stats.batches_in += 1;
        self.stats.rows_scanned += u64::from(batch.n_active());

        // Group active rows in this batch by band so each band receives a masked ScanBatch.
        let mut by_band: BTreeMap<i64, Vec<u16>> = BTreeMap::new();
        for r in batch.sel.iter() {
            let v = batch
                .value_at(self.spec.lead_col, usize::from(r))
                .as_i64()
                .unwrap_or(i64::MIN);
            by_band.entry(self.band_of(v)).or_default().push(r);
        }

        for (band_key, rows) in by_band {
            let grp = match self.bands.get_mut(&band_key) {
                Some(g) => g,
                None => {
                    let g = AggGroup::new(self.spec.group_spec.clone())?;
                    self.bands.insert(band_key, g);
                    self.bands
                        .get_mut(&band_key)
                        .ok_or_else(|| SiftError::Invariant {
                            msg: "sweep band missing after insert".to_owned(),
                        })?
                }
            };
            let mut sel = BatchSel::empty(batch.n_raw());
            for r in rows {
                sel.mask.set(usize::from(r));
            }
            let mask = sel.mask;
            crate::step::apply_sel_mask(&mut sel, mask);
            let mut sub = batch.clone();
            sub.sel = sel;
            sub.with_scan_batch(|sb| grp.update(host, sb, sweep_no_elided))?;
        }
        Ok(())
    }

    fn flush_finalized_bands<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        // Compute lowest band key that any remaining unread unit can still touch.
        let next_frontier = self.ordered_units.get(self.unit_cursor).map(|u| {
            let edge = if self.spec.desc { u.zmax } else { u.zmin };
            self.band_of(edge)
        });

        let ready_keys: Vec<i64> = self
            .bands
            .keys()
            .copied()
            .filter(|&bk| next_frontier.is_none_or(|f| bk < f))
            .collect();

        for bk in ready_keys {
            if let Some(mut grp) = self.bands.remove(&bk) {
                let rows = grp.finalize(host)?;
                self.stats.groups_emitted += rows.len() as u64;
                self.ready.extend(rows);
                self.bands_flushed += 1;
            }
        }
        Ok(())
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

impl PollEngine for SiftSweepEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        if let Some(eb) = self.take_chunk() {
            return Ok(StepAction::EmitRows(eb));
        }
        match self.phase {
            SweepPhase::Scanning => {
                if let Some(batch) = self.pending.take() {
                    if batch.eof {
                        self.units_read += 1;
                        self.unit_cursor += 1;
                        self.flush_finalized_bands(host)?;
                        if let Some(eb) = self.take_chunk() {
                            return Ok(StepAction::EmitRows(eb));
                        }
                    } else {
                        self.ingest_batch(host, &batch)?;
                    }
                }

                if let Some(u) = self.ordered_units.get(self.unit_cursor) {
                    return Ok(StepAction::NeedChildBatch {
                        child_id: u.child_id,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                self.flush_finalized_bands(host)?;
                self.phase = SweepPhase::Done;
                if let Some(eb) = self.take_chunk() {
                    return Ok(StepAction::EmitRows(eb));
                }
                Ok(StepAction::Done)
            }
            SweepPhase::Done => Ok(StepAction::Done),
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        if let Some(u) = self.ordered_units.get(self.unit_cursor)
            && u.child_id != child_id
        {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "SiftSweepEngine expected unit child {}, got {child_id}",
                    u.child_id
                ),
            });
        }
        self.pending = Some(batch);
        Ok(())
    }
}

fn sweep_no_elided<'a>(col_id: u16, tag: VecTag) -> Result<ColVec<'a>, SiftError> {
    Err(SiftError::Invariant {
        msg: format!("unexpected elided column {col_id} ({tag:?}) in SiftSweepEngine"),
    })
}
