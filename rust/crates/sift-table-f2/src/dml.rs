//! Format 2 `sift_table` DML (`INSERT`, speculative `ON CONFLICT`, cold-tier
//! `bulk_insert`, `UPDATE` with `col_delta` vs row-move routing, `DELETE`),
//! online DDL helpers, `RPK2` v2 point fetch, and scans (`src/table/f2/{dml,bulk_ins,fetch}.c`).

use std::collections::BTreeSet;
use std::sync::Arc;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{Cell, DvMark, FROZEN_XID, MvccSnapshot, PendDelRec, XidOracle, tid_block};
use sift_f2_manifest::{ManifestEdit, ZERO_BOUND};
use sift_f2_part::open_part;
use sift_f2_wire::tags::SiftSectionTag;
use sift_granule::ColKind;
use sift_host::{Host, SiftError};

use crate::am::{F2TableRel, UpdateOutcome, row_matches_mode};
use crate::blob::{SIFT_COLTAG_WIDE_BLOB, read_blob};
use crate::col_delta::{ColDeltaReason, ColDeltaTarget, flush_col_delta_stage, plan_col_delta};
use crate::ddl::{F2ColMap, TableColSpec};
use crate::lock::{LockTupleMode, LockWaitPolicy, RowLockKey, SpecProbe};
use crate::mvcc::{GranuleVisInput, NoopSsiHook, SiftTblVis, SnapshotKind};
use crate::row::{TmFailureData, TmResult, read_row_pack_block};
use crate::scan::{F2TupleSlot, ScanMode, ScanPrunePred, prune_granule};

impl<'a, H: Host, L: BlockLifecycleHooks + Copy> F2TableRel<'a, H, L> {
    pub fn insert(&mut self, cells: Vec<Cell>, xmin: u32, cmin: u32) -> Result<u64, SiftError> {
        if cells.len() != self.schema.len() {
            return Err(crate::invalid(format!(
                "insert column count {} != schema {}",
                cells.len(),
                self.schema.len()
            )));
        }
        let tid =
            self.tid_pool
                .next_tid(&mut self.global_next_vblock, &self.leases, &self.recycler);
        self.staged_rows.insert(tid, (cells, xmin, cmin));
        let key = RowLockKey::new(self.locator, tid);
        let _ = self.locks.tier1.set_staged(key, u64::from(xmin), 0);
        Ok(tid)
    }

    /// Begins a speculative `ON CONFLICT` insert (`spec.c`).
    pub fn speculative_insert_begin(
        &mut self,
        cells: Vec<Cell>,
        xmin: u32,
        cmin: u32,
        spec_token: u32,
    ) -> Result<u64, SiftError> {
        let tid =
            self.tid_pool
                .next_tid(&mut self.global_next_vblock, &self.leases, &self.recycler);
        self.staged_rows.insert(tid, (cells, xmin, cmin));
        let key = RowLockKey::new(self.locator, tid);
        let _ = self
            .locks
            .tier1
            .set_staged(key, u64::from(xmin), spec_token);
        Ok(tid)
    }

    /// Completes or aborts a speculative insert, returning `true` if a concurrent
    /// dirty probe requested an immediate stage flush.
    pub fn speculative_insert_finish(&mut self, tid: u64, succeeded: bool) -> bool {
        let key = RowLockKey::new(self.locator, tid);
        if !succeeded {
            self.staged_rows.remove(&tid);
            self.orphans.note(self.rel_id);
        }
        self.locks.tier1.finish_staged(key, succeeded)
    }

    /// Probes whether `tid` is held by an in-flight staged/speculative insert.
    pub fn probe_staged<O: XidOracle + ?Sized>(&self, tid: u64, oracle: &O) -> SpecProbe {
        let key = RowLockKey::new(self.locator, tid);
        self.locks.tier1.probe_staged(key, oracle)
    }

    /// Direct cold-tier bulk insert (`sift_tbl_f2_bulk_insert`), bypassing stage
    /// buffering and writing an immutable `PHD2` part with `GRN2` granules,
    /// `SEC_TID_HASH`, and `RPK2` v2 `SEC_ROW_PACK` directly to disk & manifest.
    pub fn bulk_insert(
        &mut self,
        rows: Vec<Vec<Cell>>,
        xmin: u32,
        cmin: u32,
        frozen: bool,
        horizons: &FsmHorizons,
    ) -> Result<(u64, Vec<u64>), SiftError> {
        if rows.is_empty() {
            return Ok((0, Vec::new()));
        }
        self.tid_pool.ensure_rows(
            rows.len() as u64,
            &mut self.global_next_vblock,
            &self.leases,
            &self.recycler,
        );
        let mut tids = Vec::with_capacity(rows.len());
        let mut staged = Vec::with_capacity(rows.len());
        let eff_xmin = if frozen { FROZEN_XID } else { xmin };
        for r in rows {
            if r.len() != self.schema.len() {
                return Err(crate::invalid("bulk_insert row width mismatch"));
            }
            let tid =
                self.tid_pool
                    .next_tid(&mut self.global_next_vblock, &self.leases, &self.recycler);
            tids.push(tid);
            staged.push((tid, r, eff_xmin, cmin));
        }
        let part_gen = self.write_part_from_rows(staged, 1, frozen, horizons)?;
        Ok((part_gen, tids))
    }

    /// Flushes all staged inserts and staged column deltas to disk & commits
    /// their manifest edits atomically.
    pub fn flush_stage(&mut self, horizons: &FsmHorizons) -> Result<Option<u64>, SiftError> {
        let mut new_gen = None;
        if !self.staged_rows.is_empty() {
            let drained: Vec<(u64, Vec<Cell>, u32, u32)> = core::mem::take(&mut self.staged_rows)
                .into_iter()
                .map(|(tid, (cells, xmin, cmin))| (tid, cells, xmin, cmin))
                .collect();
            let tids: Vec<u64> = drained.iter().map(|(t, _, _, _)| *t).collect();
            let pg = self.write_part_from_rows(drained, 0, false, horizons)?;
            for tid in tids {
                self.locks
                    .tier1
                    .mark_staged_flushed(RowLockKey::new(self.locator, tid));
            }
            new_gen = Some(pg);
        }

        if !self.col_delta_stage.is_empty() {
            let part_ids: Vec<u32> = self
                .col_delta_stage
                .entries()
                .iter()
                .map(|e| e.part_id as u32)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            for pid in part_ids {
                let mut anchor = self
                    .col_delta_anchors
                    .get(&pid)
                    .copied()
                    .unwrap_or_default();
                let lifecycle = self.manifest.lifecycle();
                let (flushed, _created) = flush_col_delta_stage(
                    self.host,
                    self.rel,
                    self.manifest.fsm(),
                    &lifecycle,
                    horizons,
                    pid,
                    &mut anchor,
                    &mut self.next_gen,
                    &mut self.col_delta_stage,
                )?;
                if flushed > 0 {
                    self.col_delta_anchors.insert(pid, anchor);
                    let edit = ManifestEdit {
                        part_id: u64::from(pid),
                        key_lo: ZERO_BOUND,
                        set_col_delta: Some(anchor),
                        ..ManifestEdit::default()
                    };
                    let _ = self.manifest.commit_edit(&edit, horizons)?;
                }
            }
        }
        Ok(new_gen)
    }

    /// Updates `tid` to `new_cells`, acquiring row lock, clearing VM first, and
    /// routing eligible updates to in-place `col_delta` or falling back to
    /// delete + insert (`sift_tbl_f2_tuple_update`).
    #[allow(clippy::too_many_arguments)]
    pub fn update<O: XidOracle + ?Sized>(
        &mut self,
        tid: u64,
        new_cells: Vec<Cell>,
        xid: u32,
        subxid: u32,
        cid: u32,
        snap: &MvccSnapshot,
        oracle: &O,
    ) -> Result<UpdateOutcome, SiftError> {
        if new_cells.len() != self.schema.len() {
            return Err(crate::invalid("update row width mismatch"));
        }
        self.vm.clear(tid_block(tid));

        let Some((part_gen, row_idx)) = self.locate_in_parts(tid) else {
            return Ok(UpdateOutcome::Failed {
                result: TmResult::Invisible,
                tmfd: TmFailureData {
                    ctid: tid,
                    ..TmFailureData::default()
                },
            });
        };
        let part_id = u64::from(self.parts[&part_gen].part_id);

        let (lock_res, lock_tmfd) = self.locks.lock_row(
            self.locator,
            part_id,
            tid,
            xid,
            subxid,
            LockTupleMode::NoKeyExclusive,
            LockWaitPolicy::Error,
            oracle,
        );
        if lock_res != TmResult::Ok {
            return Ok(UpdateOutcome::Failed {
                result: lock_res,
                tmfd: lock_tmfd,
            });
        }

        let Some(old_cells) = self.point_fetch(tid, SnapshotKind::Mvcc, snap, oracle)? else {
            return Ok(UpdateOutcome::Failed {
                result: TmResult::Invisible,
                tmfd: TmFailureData {
                    ctid: tid,
                    ..TmFailureData::default()
                },
            });
        };

        let kinds: Vec<ColKind> = self.schema.iter().map(|c| c.id.kind).collect();
        let attnums: Vec<i16> = self.schema.iter().map(|c| c.id.attnum).collect();
        let target = ColDeltaTarget {
            part_id,
            part_gen,
            granule_id: 0,
            row_ordinal: row_idx as u16,
            tid,
        };
        let plan = plan_col_delta(
            target,
            &kinds,
            &attnums,
            &old_cells,
            &new_cells,
            &self.protected_attrs,
            &self.hot_blocking_attrs,
            &self.summarized_attrs,
        );

        if plan.reason == ColDeltaReason::NoChange {
            return Ok(UpdateOutcome::ColDelta { tid });
        }
        if plan.reason == ColDeltaReason::Eligible {
            self.col_delta_stage.stage_plan(&plan, xid, subxid, cid)?;
            self.locks.tier1.mark_col_delta(
                RowLockKey::new(self.locator, tid),
                u64::from(xid),
                cid,
            );
            return Ok(UpdateOutcome::ColDelta { tid });
        }

        let new_tid = self.insert(new_cells, xid, cid)?;
        self.record_pending_delete(part_id as u32, tid, xid, cid, Some(new_tid));
        self.locks.tier1.mark_updated(
            RowLockKey::new(self.locator, tid),
            new_tid,
            u64::from(xid),
            cid,
            false,
            false,
        );
        Ok(UpdateOutcome::RowMove {
            old_tid: tid,
            new_tid,
        })
    }

    /// Deletes `tid`, clearing VM first, acquiring `Exclusive` lock, and recording
    /// a pending delete + deletion vector mark + rowlock delete mark.
    pub fn delete<O: XidOracle + ?Sized>(
        &mut self,
        tid: u64,
        xid: u32,
        subxid: u32,
        cid: u32,
        oracle: &O,
    ) -> Result<(TmResult, TmFailureData), SiftError> {
        self.vm.clear(tid_block(tid));
        if self.staged_rows.remove(&tid).is_some() {
            self.orphans.note(self.rel_id);
            return Ok((TmResult::Ok, TmFailureData::default()));
        }
        let Some((part_gen, row_idx)) = self.locate_in_parts(tid) else {
            return Ok((
                TmResult::Invisible,
                TmFailureData {
                    ctid: tid,
                    ..TmFailureData::default()
                },
            ));
        };
        let part_id = self.parts[&part_gen].part_id;
        let (lock_res, tmfd) = self.locks.lock_row(
            self.locator,
            u64::from(part_id),
            tid,
            xid,
            subxid,
            LockTupleMode::Exclusive,
            LockWaitPolicy::Error,
            oracle,
        );
        if lock_res != TmResult::Ok {
            return Ok((lock_res, tmfd));
        }

        self.record_pending_delete(part_id, tid, xid, cid, None);
        if let Some(p) = self.parts.get_mut(&part_gen) {
            let mark = DvMark {
                granule: 0,
                row: row_idx as u16,
                xmax: xid,
                cmax: cid,
            };
            let new_dv_gen = p.delvec.dv_gen + 1;
            let nrows = p.rowbuf.len() as u16;
            p.delvec = p
                .delvec
                .merge_marks(&[mark], new_dv_gen, &[nrows], oracle)?;
        }
        self.locks.tier1.mark_updated(
            RowLockKey::new(self.locator, tid),
            0,
            u64::from(xid),
            cid,
            true,
            false,
        );
        Ok((TmResult::Ok, TmFailureData::default()))
    }

    fn record_pending_delete(
        &mut self,
        part_id: u32,
        tid: u64,
        xmax: u32,
        cmax: u32,
        succ: Option<u64>,
    ) {
        let list = self.pending_deletes.entry(part_id).or_default();
        match succ {
            Some(s) => {
                let pair = PendDelRec::update_pair(tid, s, xmax, cmax);
                list.extend_from_slice(&pair);
            }
            None => list.push(PendDelRec::plain(tid, xmax, cmax)),
        }
    }

    /// Online schema evolution: `ALTER TABLE ADD COLUMN` with fast default (zero part rewrite!).
    pub fn add_column(&mut self, spec: TableColSpec) -> Result<(), SiftError> {
        self.paths.check_ncols(self.schema.len() + 1)?;
        self.schema.push(spec);
        Ok(())
    }

    /// Online schema evolution: `ALTER TABLE DROP COLUMN`.
    pub fn drop_column(&mut self, attnum: i16) -> Result<(), SiftError> {
        let col = self
            .schema
            .iter_mut()
            .find(|c| c.id.attnum == attnum)
            .ok_or_else(|| crate::invalid(format!("column attnum {attnum} not found")))?;
        col.dropped = true;
        Ok(())
    }

    /// Online schema evolution: `ALTER TABLE ALTER COLUMN TYPE` (`WidenN64` or `Recast`).
    pub fn alter_column_type(
        &mut self,
        attnum: i16,
        new_kind: ColKind,
        new_scale: u8,
    ) -> Result<(), SiftError> {
        let col = self
            .schema
            .iter_mut()
            .find(|c| c.id.attnum == attnum)
            .ok_or_else(|| crate::invalid(format!("column attnum {attnum} not found")))?;
        col.id.kind = new_kind;
        col.id.scale = new_scale;
        Ok(())
    }

    /// Point fetch by TID using `SEC_TID_HASH` + `RPK2` v2 `SEC_ROW_PACK` fast path
    /// (with `GCache` block caching), MVCC visibility, `col_delta` overlay, wide
    /// blob hydration, and `F2ColMap` schema evolution.
    pub fn point_fetch<O: XidOracle + ?Sized>(
        &mut self,
        tid: u64,
        kind: SnapshotKind,
        snap: &MvccSnapshot,
        oracle: &O,
    ) -> Result<Option<Vec<Cell>>, SiftError> {
        let mut vis = SiftTblVis::new(self.rel_id, kind, snap.clone(), false);
        let mut ssi = NoopSsiHook;

        if let Some((cells, xmin, cmin)) = self.staged_rows.get(&tid) {
            if vis.insert_visible(*xmin, *cmin, oracle, None) {
                return Ok(Some(cells.clone()));
            }
            return Ok(None);
        }

        let Some((part_gen, row_idx)) = self.locate_in_parts(tid) else {
            return Ok(None);
        };
        let part_meta = self.parts[&part_gen].clone();
        let pdel_idx = self.build_pdel_index(part_meta.part_id, snap, oracle);

        let g_input = GranuleVisInput {
            granule_id: 0,
            nrows: part_meta.rowbuf.len() as u16,
            all_frozen: part_meta.all_frozen,
            single_xact: None,
            tids: &part_meta.rowbuf.tid,
            xmins: &part_meta.xmins,
            cmins: &part_meta.cmins,
            delvec: Some(&part_meta.delvec),
        };
        if !vis.vis_point(
            &g_input,
            row_idx as u16,
            pdel_idx.as_ref(),
            oracle,
            &mut ssi,
            None,
        ) {
            return Ok(None);
        }

        let overlay = self.build_overlay_for_part(part_meta.part_id, part_gen, &mut vis, oracle)?;
        let col_map = F2ColMap::build(&self.schema, &part_meta.schema, part_meta.defaults.as_ref());
        let attnums: Vec<i16> = self.schema.iter().map(|c| c.id.attnum).collect();
        let mut slot = F2TupleSlot::new(attnums);

        let mut used_rpack = false;
        if part_meta.has_row_pack {
            let blk_idx = (row_idx / crate::row::SIFT_ROW_PACK_ROWS) as u32;
            let row_in_blk = (row_idx % crate::row::SIFT_ROW_PACK_ROWS) as u32;
            let blk = match self
                .gcache
                .get_row_pack_block(self.locator, part_gen, blk_idx)
            {
                Some(b) => b,
                None => {
                    let opened = open_part(
                        self.host,
                        self.rel,
                        part_meta.header_blk,
                        part_meta.part_gen,
                        part_meta.part_id,
                    )?;
                    if let Some(sec_bytes) = opened.read_section(
                        self.host,
                        self.rel,
                        SiftSectionTag::SecRowPack as u16,
                    )? {
                        let decoded =
                            Arc::new(read_row_pack_block(self.host, &sec_bytes, blk_idx)?);
                        self.gcache.put_row_pack_block(
                            self.locator,
                            part_gen,
                            blk_idx,
                            Arc::clone(&decoded),
                        );
                        decoded
                    } else {
                        Arc::new(crate::row::RowPackBlock {
                            nrows: 0,
                            cols: Vec::new(),
                            raw: Vec::new(),
                        })
                    }
                }
            };
            if blk.holds_tid(row_in_blk, tid) {
                let rp_row = blk.extract_row(row_in_blk)?;
                slot.bind_rowpack(
                    0,
                    row_idx as u16,
                    rp_row,
                    Some((Arc::clone(&part_meta.rowbuf), row_idx)),
                    col_map.clone(),
                    Some(&overlay),
                );
                used_rpack = true;
            }
        }
        if !used_rpack {
            slot.bind_rowbuf(
                tid,
                0,
                row_idx as u16,
                Arc::clone(&part_meta.rowbuf),
                row_idx,
                col_map,
                Some(&overlay),
            );
        }

        let mut cells = slot.materialize()?.to_vec();
        for c in &mut cells {
            if !c.isnull && c.tag == SIFT_COLTAG_WIDE_BLOB {
                let raw = read_blob(self.host, self.rel, &c.s)?;
                c.s = raw;
                c.tag = 0;
            }
        }
        Ok(Some(cells))
    }

    /// Scans visible rows matching `mode` and optional zone-map `preds`, returning
    /// `(tid, materialized_cells)` tuples.
    pub fn scan<O: XidOracle + ?Sized>(
        &mut self,
        mode: &ScanMode,
        preds: &[ScanPrunePred],
        kind: SnapshotKind,
        snap: &MvccSnapshot,
        oracle: &O,
    ) -> Result<Vec<(u64, Vec<Cell>)>, SiftError> {
        let mut vis = SiftTblVis::new(self.rel_id, kind, snap.clone(), false);
        let mut out = Vec::new();
        let part_gens: Vec<u64> = self.parts.keys().copied().collect();

        for part_gen in part_gens {
            let part_meta = self.parts[&part_gen].clone();
            if part_meta.rowbuf.is_empty() {
                continue;
            }
            if prune_granule(
                mode,
                part_meta.tid_min,
                part_meta.tid_max,
                part_meta.rowbuf.len() as u32,
                &[],
                preds,
            ) {
                continue;
            }
            let pdel_idx = self.build_pdel_index(part_meta.part_id, snap, oracle);
            let g_input = GranuleVisInput {
                granule_id: 0,
                nrows: part_meta.rowbuf.len() as u16,
                all_frozen: part_meta.all_frozen,
                single_xact: None,
                tids: &part_meta.rowbuf.tid,
                xmins: &part_meta.xmins,
                cmins: &part_meta.cmins,
                delvec: Some(&part_meta.delvec),
            };
            let mut sel = Vec::new();
            let live = vis.vis_granule(&g_input, pdel_idx.as_ref(), oracle, &mut sel);
            if live == 0 {
                continue;
            }
            let overlay =
                self.build_overlay_for_part(part_meta.part_id, part_gen, &mut vis, oracle)?;
            let col_map =
                F2ColMap::build(&self.schema, &part_meta.schema, part_meta.defaults.as_ref());
            let attnums: Vec<i16> = self.schema.iter().map(|c| c.id.attnum).collect();
            let mut slot = F2TupleSlot::new(attnums);

            for (widx, &word) in sel.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    let r = widx * 64 + tz;
                    bits &= bits - 1;
                    let tid = part_meta.rowbuf.tid[r];
                    if !row_matches_mode(mode, tid) {
                        continue;
                    }
                    slot.bind_rowbuf(
                        tid,
                        0,
                        r as u16,
                        Arc::clone(&part_meta.rowbuf),
                        r,
                        col_map.clone(),
                        Some(&overlay),
                    );
                    let mut cells = slot.materialize()?.to_vec();
                    for c in &mut cells {
                        if !c.isnull && c.tag == SIFT_COLTAG_WIDE_BLOB {
                            c.s = read_blob(self.host, self.rel, &c.s)?;
                            c.tag = 0;
                        }
                    }
                    out.push((tid, cells));
                }
            }
        }

        for (&tid, (cells, xmin, cmin)) in &self.staged_rows {
            if !row_matches_mode(mode, tid) {
                continue;
            }
            if vis.insert_visible(*xmin, *cmin, oracle, None) {
                out.push((tid, cells.clone()));
            }
        }
        Ok(out)
    }
}
