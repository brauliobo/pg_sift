//! In-place column delta planning, subtransaction-aware staging, and WAL flush
//! (`src/table/f2/col_delta/{io,flush,xlog,cddir_xlog}.c`).

use std::collections::HashSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_l0::Cell;
use sift_f2_manifest::{
    ColDeltaPatch, ColDeltaRecord, ColDeltaValue, SiftColDeltaAnchor, SiftColDeltaEntryHdr,
    append_col_delta_page,
};
use sift_granule::ColKind;
use sift_host::{Host, RelHandle, SiftError};

/// Maximum changed columns packed into one in-place column-delta record.
pub const SIFT_COL_DELTA_MAX_COLS_PER_REC: usize = 32;
/// Maximum payload bytes per column-delta record (`SIFT_COL_DELTA_MAX_PAYLOAD`).
pub const SIFT_COL_DELTA_MAX_PAYLOAD: usize = 3840;

/// Why an `UPDATE` either uses an in-place column delta or falls back to delete+insert.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColDeltaReason {
    Eligible,
    NoChange,
    TooManyCols,
    PayloadTooLarge,
    ProtectedAttr,
    HotBlockingIndexAttr,
    RowNotInPart,
}

/// Target location of an in-place column delta (`SiftColDeltaTarget`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColDeltaTarget {
    pub part_id: u64,
    pub part_gen: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub tid: u64,
}

/// Planned in-place column delta (`SiftColDeltaPlan`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColDeltaPlan {
    pub reason: ColDeltaReason,
    pub target: ColDeltaTarget,
    pub summarizing: bool,
    pub cols: Vec<ColDeltaPatch>,
}

/// Plans whether an `UPDATE` from `old_row` to `new_row` can execute as an
/// in-place column delta (`sift_col_delta_plan`).
pub fn plan_col_delta(
    target: ColDeltaTarget,
    kinds: &[ColKind],
    attnums: &[i16],
    old_row: &[Cell],
    new_row: &[Cell],
    protected_attrs: &HashSet<i16>,
    hot_blocking_attrs: &HashSet<i16>,
    summarized_attrs: &HashSet<i16>,
) -> ColDeltaPlan {
    let mut plan = ColDeltaPlan {
        reason: ColDeltaReason::NoChange,
        target,
        summarizing: false,
        cols: Vec::new(),
    };
    if target.part_gen == 0 {
        plan.reason = ColDeltaReason::RowNotInPart;
        return plan;
    }

    let mut payload = 0usize;
    let n = kinds
        .len()
        .min(attnums.len())
        .min(old_row.len())
        .min(new_row.len());
    for i in 0..n {
        if cells_equal(kinds[i], &old_row[i], &new_row[i]) {
            continue;
        }
        let attnum = attnums[i];
        if protected_attrs.contains(&attnum) {
            plan.reason = ColDeltaReason::ProtectedAttr;
            plan.cols.clear();
            return plan;
        }
        if hot_blocking_attrs.contains(&attnum) {
            plan.reason = ColDeltaReason::HotBlockingIndexAttr;
            plan.cols.clear();
            return plan;
        }
        if summarized_attrs.contains(&attnum) {
            plan.summarizing = true;
        }
        if plan.cols.len() >= SIFT_COL_DELTA_MAX_COLS_PER_REC {
            plan.reason = ColDeltaReason::TooManyCols;
            plan.cols.clear();
            return plan;
        }
        let (val, bytes) = cell_to_delta_value(kinds[i], &new_row[i]);
        payload += 4 + bytes;
        if payload > SIFT_COL_DELTA_MAX_PAYLOAD {
            plan.reason = ColDeltaReason::PayloadTooLarge;
            plan.cols.clear();
            return plan;
        }
        plan.cols.push(ColDeltaPatch {
            attnum,
            value: val,
            tag: new_row[i].tag,
            key_absent: false,
            group_replace: false,
        });
    }

    if !plan.cols.is_empty() {
        plan.reason = ColDeltaReason::Eligible;
    }
    plan
}

fn cells_equal(kind: ColKind, a: &Cell, b: &Cell) -> bool {
    if a.isnull != b.isnull || a.tag != b.tag {
        return false;
    }
    if a.isnull {
        return true;
    }
    match kind {
        ColKind::Int => a.i == b.i,
        ColKind::F8 => a.f.to_bits() == b.f.to_bits(),
        ColKind::Str => a.s == b.s,
    }
}

fn cell_to_delta_value(kind: ColKind, c: &Cell) -> (ColDeltaValue, usize) {
    if c.isnull {
        return (ColDeltaValue::Null, 0);
    }
    match kind {
        ColKind::Int => (ColDeltaValue::Int(c.i), 8),
        ColKind::F8 => (ColDeltaValue::Float(c.f), 8),
        ColKind::Str => (ColDeltaValue::Bytes(c.s.clone()), 2 + c.s.len()),
    }
}

/// One staged column-delta record belonging to `(xid, subxid, cid)`.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedColDelta {
    pub part_id: u64,
    pub subxid: u32,
    pub record: ColDeltaRecord,
}

/// Per-transaction column-delta staging buffer supporting savepoint rollback and
/// subtransaction promotion (`sift_col_delta_stage_event`).
#[derive(Clone, Debug, Default)]
pub struct ColDeltaStage {
    entries: Vec<StagedColDelta>,
}

impl ColDeltaStage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stage_plan(
        &mut self,
        plan: &ColDeltaPlan,
        xmin: u32,
        subxid: u32,
        cid: u32,
    ) -> Result<(), SiftError> {
        if plan.reason != ColDeltaReason::Eligible {
            return Err(crate::invalid("cannot stage ineligible ColDeltaPlan"));
        }
        let rec = ColDeltaRecord {
            hdr: SiftColDeltaEntryHdr {
                part_gen: plan.target.part_gen,
                granule_id: plan.target.granule_id,
                tid_blk: (plan.target.tid >> 16) as u32,
                tid_off: (plan.target.tid & 0xFFFF) as u16,
                row_ordinal: plan.target.row_ordinal,
                rec_bytes: 0,
                ncols: plan.cols.len() as u8,
                flags: 0,
                xmin,
                cid,
            },
            cols: plan.cols.clone(),
        };
        // Validate wire encoding limits at staging time so flush cannot fail on size.
        let _ = rec.encode()?;
        self.entries.push(StagedColDelta {
            part_id: plan.target.part_id,
            subxid,
            record: rec,
        });
        Ok(())
    }

    /// Drops staged deltas created by an aborted subtransaction.
    pub fn abort_subxact(&mut self, subxid: u32) {
        self.entries.retain(|e| e.subxid != subxid);
    }

    /// Reassigns staged deltas from a committed subtransaction to `parent_subxid`.
    pub fn promote_subxact(&mut self, subxid: u32, parent_subxid: u32) {
        for e in &mut self.entries {
            if e.subxid == subxid {
                e.subxid = parent_subxid;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn entries(&self) -> &[StagedColDelta] {
        &self.entries
    }

    pub fn drain_for_part(&mut self, part_id: u64) -> Vec<ColDeltaRecord> {
        let mut out = Vec::new();
        let mut keep = Vec::new();
        for e in self.entries.drain(..) {
            if e.part_id == part_id {
                out.push(e.record);
            } else {
                keep.push(e);
            }
        }
        self.entries = keep;
        out
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Flushes staged column-delta records for `part_id` onto WAL-logged `CDLT` pages
/// (and automatically promotes to indexed `CDDR` v2 when the chain exceeds
/// `SIFT_CDDIR_FLAT_PAGES`), updating `anchor` via `sift-f2-manifest`.
#[allow(clippy::too_many_arguments)]
pub fn flush_col_delta_stage<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    part_id: u32,
    anchor: &mut SiftColDeltaAnchor,
    generation: &mut u64,
    stage: &mut ColDeltaStage,
) -> Result<(usize, Vec<sift_host::BlockNo>), SiftError> {
    let records = stage.drain_for_part(u64::from(part_id));
    if records.is_empty() {
        return Ok((0, Vec::new()));
    }
    let count = records.len();
    let mut batch: Vec<ColDeltaRecord> = Vec::new();
    let mut batch_bytes = 0usize;
    let mut retired = Vec::new();

    for rec in records {
        let enc_len = rec.encode()?.len();
        if !batch.is_empty()
            && batch_bytes + enc_len > sift_f2_manifest::col_delta::SIFT_COL_DELTA_PAGE_ROOM
        {
            let data_gen = *generation;
            let dir_gen = data_gen.saturating_add(1);
            *generation = dir_gen.saturating_add(1);
            let (new_anchor, old_blks) = append_col_delta_page(
                host, rel, fsm, lifecycle, horizons, part_id, anchor, &batch, data_gen, dir_gen,
            )?;
            *anchor = new_anchor;
            retired.extend(old_blks);
            batch.clear();
            batch_bytes = 0;
        }
        batch_bytes += enc_len;
        batch.push(rec);
    }
    if !batch.is_empty() {
        let data_gen = *generation;
        let dir_gen = data_gen.saturating_add(1);
        *generation = dir_gen.saturating_add(1);
        let (new_anchor, old_blks) = append_col_delta_page(
            host, rel, fsm, lifecycle, horizons, part_id, anchor, &batch, data_gen, dir_gen,
        )?;
        *anchor = new_anchor;
        retired.extend(old_blks);
    }
    Ok((count, retired))
}
