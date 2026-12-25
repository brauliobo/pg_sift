//! Format 2 `VACUUM` (`vac_order`, `vac_runs`, `vac_stage`, `vacuum_fold`,
//! `vacuum_index`, `vacuum.c`) and F1→F2 `upgrade_table` state machine
//! (`upgrade.c`, zero `sift-f1-*` imports!).

use std::collections::{BTreeMap, BTreeSet};

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{Cell, FROZEN_XID, XidOracle, XidStatus, tid_block};
use sift_f2_manifest::{
    ColDeltaPrune, ManifestEdit, SiftColDeltaAnchor, ZERO_BOUND, read_col_delta_chain,
};
use sift_f2_part::SiftExtent;
use sift_granule::ColKind;
use sift_host::{Host, SiftError};

use crate::am::F2TableRel;
use crate::blob::reclaim_dead_blobs;
use crate::col_delta::{FoldRowBuf, TypedCell};
use crate::ddl::TableColSpec;
use crate::vm::{OrphanPrep, VmVacuumInput, VmVacuumPass, VmVacuumReport};

/// Sorted dead-TID run stage for bounded-memory `VACUUM` (`vac_order.c`, `vac_runs.c`).
#[derive(Clone, Debug)]
pub struct DeadTidRunStage {
    max_run_tids: usize,
    current: Vec<u64>,
    runs: Vec<Vec<u64>>,
}

impl Default for DeadTidRunStage {
    fn default() -> Self {
        Self::new(4096)
    }
}

impl DeadTidRunStage {
    pub fn new(max_run_tids: usize) -> Self {
        Self {
            max_run_tids: max_run_tids.max(16),
            current: Vec::new(),
            runs: Vec::new(),
        }
    }

    pub fn push(&mut self, tid: u64) {
        self.current.push(tid);
        if self.current.len() >= self.max_run_tids {
            self.seal_run();
        }
    }

    fn seal_run(&mut self) {
        if self.current.is_empty() {
            return;
        }
        let mut run = core::mem::take(&mut self.current);
        run.sort_unstable();
        run.dedup();
        self.runs.push(run);
    }

    /// K-way merges all staged runs into a globally sorted, deduplicated dead-TID list.
    pub fn finish_sorted(&mut self) -> Vec<u64> {
        self.seal_run();
        let mut all = Vec::new();
        for mut r in self.runs.drain(..) {
            all.append(&mut r);
        }
        all.sort_unstable();
        all.dedup();
        all
    }
}

/// Parameters controlling [`vacuum_table`] (`VacuumParams`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VacuumParams {
    pub oldest_fxid: u64,
    pub freeze_fxid: u64,
    pub freeze: bool,
    pub fold_col_deltas: bool,
    pub skip_indexes: bool,
}

impl Default for VacuumParams {
    fn default() -> Self {
        Self {
            oldest_fxid: 0,
            freeze_fxid: 0,
            freeze: false,
            fold_col_deltas: true,
            skip_indexes: false,
        }
    }
}

/// Summary report returned by [`vacuum_table`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VacuumReport {
    pub dead_tids_reaped: usize,
    pub parts_rewritten: usize,
    pub deltas_folded: usize,
    pub blobs_reclaimed: usize,
    pub frozen_parts: usize,
    pub min_mxid: u32,
    pub vm_report: VmVacuumReport,
}

/// Executes Format 2 `VACUUM` (`table/f2/vacuum*.c`):
/// 1. Collects dead TIDs older than `oldest_fxid` into sorted runs.
/// 2. Folds eligible committed column deltas into rewritten parts via safe [`FoldRowBuf`].
/// 3. Rewrites parts with dead rows / folded deltas, reclaiming dead wide-blob extents.
/// 4. Runs single-pass [`OrphanPrep`] + [`VmVacuumPass`] (V1–V5) + closed-vblock recycle.
/// 5. On `VACUUM FREEZE`, clears `LAST_LOCKER` entries and prunes `MultiXactId`s.
pub fn vacuum_table<H, L, O>(
    table: &mut F2TableRel<'_, H, L>,
    params: &VacuumParams,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<VacuumReport, SiftError>
where
    H: Host,
    L: BlockLifecycleHooks + Copy,
    O: XidOracle + ?Sized,
{
    let mut report = VacuumReport::default();
    let mut dead_stage = DeadTidRunStage::default();

    let _ = table.flush_stage(horizons)?;

    let part_gens: Vec<u64> = table.parts.keys().copied().collect();
    let mut live_tids_all = Vec::new();
    let mut vblock_max_xmin: BTreeMap<u32, u64> = BTreeMap::new();
    let mut dirty_del_vblocks: BTreeSet<u32> = BTreeSet::new();
    let mut col_delta_vblocks: BTreeSet<u32> = BTreeSet::new();

    for part_gen in part_gens {
        let part = table.parts[&part_gen].clone();
        let nrows = part.rowbuf.len();
        let mut dead_mask = vec![0u64; nrows.div_ceil(64)];
        let mut dead_count = 0usize;

        for r in 0..nrows {
            let tid = part.rowbuf.tid[r];
            let xmin = part.xmins[r];
            let mut is_dead = oracle.status(xmin) == XidStatus::Aborted;
            if !is_dead {
                let mut xmax_opt = part
                    .delvec
                    .granule(0)
                    .and_then(|g| g.find(r as u16))
                    .map(|x| x.xmax);
                if xmax_opt.is_none()
                    && let Some(pds) = table.pending_deletes.get(&part.part_id)
                    && let Some(rec) = pds
                        .iter()
                        .rev()
                        .find(|p| !p.is_succ() && p.raw_tid() == tid)
                {
                    xmax_opt = Some(rec.xmax);
                }
                if let Some(xmax) = xmax_opt {
                    if oracle.is_committed(xmax) && oracle.full_xid(xmax) < params.oldest_fxid {
                        is_dead = true;
                    } else if oracle.status(xmax) != XidStatus::Aborted {
                        dirty_del_vblocks.insert(tid_block(tid));
                    }
                }
            }
            if is_dead {
                dead_mask[r / 64] |= 1u64 << (r % 64);
                dead_stage.push(tid);
                dead_count += 1;
            }
        }

        let mut folded_patches = Vec::new();
        let mut has_unfolded_deltas = false;
        if params.fold_col_deltas
            && let Some(&anchor) = table.col_delta_anchors.get(&part.part_id)
        {
            let chain = read_col_delta_chain(
                table.host,
                table.rel,
                part.part_id,
                &anchor,
                Some(&ColDeltaPrune {
                    part_gen,
                    granule_range: None,
                    attnum_bloom: 0,
                }),
                1024,
            )?;
            for page in &chain.pages {
                for rec in &page.records {
                    if rec.hdr.part_gen != part_gen {
                        continue;
                    }
                    if oracle.is_committed(rec.hdr.xmin)
                        && oracle.full_xid(rec.hdr.xmin) < params.oldest_fxid
                    {
                        folded_patches.push(rec.clone());
                    } else if oracle.status(rec.hdr.xmin) != XidStatus::Aborted {
                        col_delta_vblocks.insert(tid_block(rec.hdr.tid()));
                        has_unfolded_deltas = true;
                    }
                }
            }
        }

        let needs_rewrite = dead_count > 0 || !folded_patches.is_empty() || params.freeze;
        if needs_rewrite {
            let mut blob_release: Vec<SiftExtent> = Vec::new();
            let reclaimed = reclaim_dead_blobs(&part.rowbuf, &dead_mask, &mut blob_release)?;
            report.blobs_reclaimed += reclaimed;

            let kinds: Vec<ColKind> = table.schema.iter().map(|c| c.id.kind).collect();
            let mut fold_buf =
                FoldRowBuf::new_all_null(part.rowbuf.tid.clone(), &kinds, Vec::new());
            for (c_idx, col) in part.rowbuf.cols.iter().enumerate() {
                if c_idx >= fold_buf.scalars.len() {
                    break;
                }
                let kind = col.values.kind();
                for r in 0..nrows {
                    let cell = col.cell(r);
                    let tc = cell_to_typed(kind, &cell);
                    fold_buf.scalars[c_idx].set(r, tc)?;
                }
            }
            for rec in &folded_patches {
                for patch in &rec.cols {
                    if let Some(leaf_idx) = table
                        .schema
                        .iter()
                        .position(|c| c.id.attnum == patch.attnum)
                    {
                        fold_buf.apply_scalar_patch(rec.hdr.row_ordinal, leaf_idx, patch)?;
                        report.deltas_folded += 1;
                    }
                }
            }
            fold_buf.assert_invariants();

            let mut surviving_rows = Vec::new();
            for r in 0..nrows {
                if (dead_mask[r / 64] & (1u64 << (r % 64))) != 0 {
                    continue;
                }
                let tid = part.rowbuf.tid[r];
                let mut cells = Vec::with_capacity(table.schema.len());
                for s in &fold_buf.scalars {
                    cells.push(typed_to_cell(&s.get(r)?));
                }
                let xmin = if params.freeze || oracle.full_xid(part.xmins[r]) < params.freeze_fxid {
                    FROZEN_XID
                } else {
                    part.xmins[r]
                };
                surviving_rows.push((tid, cells, xmin, part.cmins[r]));
                live_tids_all.push(tid);
                let vb = tid_block(tid);
                let fx = if xmin == FROZEN_XID {
                    0
                } else {
                    oracle.full_xid(xmin)
                };
                vblock_max_xmin
                    .entry(vb)
                    .and_modify(|cur| *cur = (*cur).max(fx))
                    .or_insert(fx);
            }

            let mut rem_edit = ManifestEdit {
                part_id: u64::from(part.part_id),
                key_lo: ZERO_BOUND,
                drop_gens: vec![part_gen],
                ..ManifestEdit::default()
            };
            if !folded_patches.is_empty() && !has_unfolded_deltas {
                rem_edit.set_col_delta = Some(SiftColDeltaAnchor::default());
                table.col_delta_anchors.remove(&part.part_id);
            }
            let _ = table.manifest.commit_edit(&rem_edit, horizons)?;
            table.parts.remove(&part_gen);
            table.map_cache.invalidate_part(part.part_id, part_gen);

            if !surviving_rows.is_empty() {
                let all_froz = surviving_rows.iter().all(|(_, _, x, _)| *x == FROZEN_XID);
                let _ = table.write_part_from_rows(
                    surviving_rows,
                    part.level.max(1),
                    all_froz,
                    horizons,
                )?;
                if all_froz {
                    report.frozen_parts += 1;
                }
            }
            report.parts_rewritten += 1;
        } else {
            for r in 0..nrows {
                let tid = part.rowbuf.tid[r];
                live_tids_all.push(tid);
                let vb = tid_block(tid);
                let fx = if part.xmins[r] == FROZEN_XID {
                    0
                } else {
                    oracle.full_xid(part.xmins[r])
                };
                vblock_max_xmin
                    .entry(vb)
                    .and_modify(|cur| *cur = (*cur).max(fx))
                    .or_insert(fx);
            }
        }
    }

    let dead_sorted = dead_stage.finish_sorted();
    report.dead_tids_reaped = dead_sorted.len();
    let dead_set: BTreeSet<u64> = dead_sorted.iter().copied().collect();
    for recs in table.pending_deletes.values_mut() {
        recs.retain(|r| r.is_succ() || !dead_set.contains(&r.raw_tid()));
    }

    let closed_limit = table.leases.closed_limit(table.global_next_vblock);
    let prep = OrphanPrep::build(closed_limit as u32, &live_tids_all, &dead_sorted);
    let vm_input = VmVacuumInput {
        rel_id: table.rel_id,
        reserved_vblocks: table.global_next_vblock,
        oldest_fxid: params.oldest_fxid,
        freeze_fxid: params.freeze_fxid,
        slab_vblocks: BTreeSet::new(),
        dirty_del_vblocks,
        col_delta_vblocks,
        vblock_max_xmin,
    };
    report.vm_report = VmVacuumPass::run(
        &vm_input,
        &table.leases,
        &table.orphans,
        &table.recycler,
        &mut table.vm,
        prep.complete && !params.skip_indexes,
    );

    if params.freeze {
        table.locks.tier1.clear_lockers(table.locator);
    }
    report.min_mxid = table
        .locks
        .tier1
        .vacuum_mxid(table.locator, u32::MAX, oracle);
    let _ = table.locks.tier1.sweep_committed(params.oldest_fxid);

    Ok(report)
}

fn cell_to_typed(kind: ColKind, c: &Cell) -> TypedCell {
    if c.isnull {
        return TypedCell::Null {
            tag: c.tag,
            xpay: c.xp.clone().map(Vec::into_boxed_slice),
        };
    }
    match kind {
        ColKind::Int => TypedCell::Int {
            val: c.i,
            tag: c.tag,
            xpay: c.xp.clone().map(Vec::into_boxed_slice),
        },
        ColKind::F8 => TypedCell::Float {
            val: c.f,
            tag: c.tag,
            xpay: c.xp.clone().map(Vec::into_boxed_slice),
        },
        ColKind::Str => TypedCell::Bytes {
            val: c.s.clone().into_boxed_slice(),
            tag: c.tag,
            xpay: c.xp.clone().map(Vec::into_boxed_slice),
        },
    }
}

fn typed_to_cell(tc: &TypedCell) -> Cell {
    match tc {
        TypedCell::Null { tag, xpay } => Cell::null_tagged(*tag, xpay.as_ref().map(|b| b.to_vec())),
        TypedCell::Int { val, tag, xpay } => Cell {
            isnull: false,
            tag: *tag,
            i: *val,
            f: 0.0,
            s: Vec::new(),
            xp: xpay.as_ref().map(|b| b.to_vec()),
        },
        TypedCell::Float { val, tag, xpay } => Cell {
            isnull: false,
            tag: *tag,
            i: 0,
            f: *val,
            s: Vec::new(),
            xp: xpay.as_ref().map(|b| b.to_vec()),
        },
        TypedCell::Bytes { val, tag, xpay } => Cell {
            isnull: false,
            tag: *tag,
            i: 0,
            f: 0.0,
            s: val.to_vec(),
            xp: xpay.as_ref().map(|b| b.to_vec()),
        },
    }
}

// ---------------------------------------------------------------------------
// Format 1 -> Format 2 `upgrade_table` State Machine (`src/table/f2/upgrade.c`)
// Zero `sift-f1-*` imports: reads the source purely through neutral `SourceTableScan`!
// ---------------------------------------------------------------------------

/// Format major detected on Block 0 of a table prior to upgrade (`SiftMetaPeek`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SourceFormatStatus {
    Format1,
    Format2,
    UnsupportedMajor(u16),
    Corrupt,
}

/// Neutral scan trait abstracting any source table (e.g., Format 1 `sift_table`
/// via PostgreSQL `TableAmRoutine`) with zero `sift-f1-*` dependency.
pub trait SourceTableScan {
    fn format_status(&self) -> SourceFormatStatus;
    fn rel_name(&self) -> &str;
    fn schema(&self) -> Vec<TableColSpec>;
    fn next_live_row(&mut self) -> Result<Option<(Vec<Cell>, u32, u32)>, SiftError>;
}

/// Lifecycle state of an F1 -> F2 table upgrade (`sift.upgrade_table`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UpgradeState {
    Pending,
    AlreadyFormat2,
    Streaming,
    Swapped,
    Failed,
}

/// Result summary returned by [`upgrade_table`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradeReport {
    pub state: UpgradeState,
    pub upgraded: bool,
    pub rows_copied: u64,
    pub notice: String,
}

/// Executes the F1→F2 online rewrite state machine (`sift.upgrade_table`).
pub fn upgrade_table<H, L, S>(
    source: &mut S,
    target: &mut F2TableRel<'_, H, L>,
    batch_rows: usize,
    horizons: &FsmHorizons,
) -> Result<UpgradeReport, SiftError>
where
    H: Host,
    L: BlockLifecycleHooks + Copy,
    S: SourceTableScan,
{
    let name = source.rel_name().to_owned();
    match source.format_status() {
        SourceFormatStatus::Format2 => {
            return Ok(UpgradeReport {
                state: UpgradeState::AlreadyFormat2,
                upgraded: false,
                rows_copied: 0,
                notice: format!("sift_table \"{name}\" is already on Format 2.0"),
            });
        }
        SourceFormatStatus::Corrupt => {
            return Err(crate::corrupt_data("Block 0 is not a metapage."));
        }
        SourceFormatStatus::UnsupportedMajor(m) => {
            return Err(SiftError::unsupported(
                format!(
                    "sift_table \"{name}\" has format major {m}, which this build does not upgrade"
                ),
                "Dump and restore the table with the pg_sift release that wrote it.",
            ));
        }
        SourceFormatStatus::Format1 => {}
    }

    let chunk_cap = batch_rows.max(1);
    let mut batch = Vec::with_capacity(chunk_cap);
    let mut total_rows = 0u64;

    while let Some((cells, xmin, cmin)) = source.next_live_row()? {
        batch.push((cells, xmin, cmin));
        if batch.len() >= chunk_cap {
            let drained = core::mem::take(&mut batch);
            let rows_only: Vec<Vec<Cell>> = drained.into_iter().map(|(c, _, _)| c).collect();
            let (_, tids) = target.bulk_insert(rows_only, FROZEN_XID, 0, true, horizons)?;
            total_rows += tids.len() as u64;
        }
    }
    if !batch.is_empty() {
        let rows_only: Vec<Vec<Cell>> = batch.into_iter().map(|(c, _, _)| c).collect();
        let (_, tids) = target.bulk_insert(rows_only, FROZEN_XID, 0, true, horizons)?;
        total_rows += tids.len() as u64;
    }

    Ok(UpgradeReport {
        state: UpgradeState::Swapped,
        upgraded: true,
        rows_copied: total_rows,
        notice: format!("sift_table \"{name}\" upgraded to Format 2.0 ({total_rows} rows)"),
    })
}

/// Computes the budgeted dead-TID limit for a maintenance vacuum step (`vacuum_index.c`).
pub const fn tbl_vacuum_tid_limit(
    step_active: bool,
    step_spent: bool,
    used_bytes: u64,
    cap: u64,
    nindexes: i32,
) -> u64 {
    if !step_active {
        return u64::MAX;
    }
    if step_spent {
        return 0;
    }
    let remaining = cap.saturating_sub(used_bytes);
    let idx = if nindexes < 1 { 1u64 } else { nindexes as u64 };
    let tid_cost = 2u64 * (sift_abi::SIFT_RS_BLCKSZ as u64) * idx;
    remaining / tid_cost
}
