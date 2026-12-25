#![forbid(unsafe_code)]

//! Format 1 Column Scan & `ColSource` implementation (`src/col/f1/scan/*`).
//!
//! Scans immutable `sift-f1-store` segments (`F1SegmentReader`), open/sealed write
//! buffers (`wbuf`), `Live1` liveness bitmaps, and `TombLog`/`DVEC` deletion overlays
//! with zone/keyrange/point pruning and MVCC vetting.

use std::collections::{BTreeMap, HashMap, HashSet};

use sift_col_api::{
    ColCounters, ColDict, ColGroupPred, ColOp, ColPred, ColPrune, ColRow, ColSchema, ColSel,
    ColSource, ColStore, ColTest, ColUnit, ColVec, ColVisibility, ColZone, SIFT_COLO_NOWBUF,
    SIFT_COLO_SCOPE,
};
use sift_f1_store::enc::{F1UnitRecord, parse_f1_chunk};
use sift_f1_store::f1_preagg::F1CubeBlob;
use sift_f1_store::live::live1_bits;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::{DirSnapshot, read_dir};
use sift_f1_store::tomb::{SiftTomb, SiftTombKind, TombLog, TombVerdict, XidState, tomb_verdict};
use sift_f1_store::wire::{
    SiftKey, SiftKeyRange, SiftSegKind, sift_block_sb, sift_key_block, sift_key_offset,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::scan_decode::{
    OpenedImmSeg, compile_seg_tests, compute_wbuf_unit_zones, czone_to_col_zone,
    decode_chunk_to_vec, eval_col_vec_slot, eval_prune_imm, filter_chunk, key_range_to_wbuf_keys,
    open_imm_segment, read_wbuf_col,
};
use crate::wbuf::wbuf_read_records;

/// Snapshot MVCC context for filtering `TombLog` / `DVEC` deletions during scan.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanSnapshot {
    pub xmin: u32,
    pub xmax: u32,
    pub cur_xid: Option<u32>,
    pub cur_cid: u32,
    pub running_xids: Vec<u32>,
    pub aborted_xids: HashSet<u32>,
}

impl ScanSnapshot {
    pub fn xid_state(&self, xid: u32) -> XidState {
        if xid == 0 {
            return XidState::Committed;
        }
        if self.aborted_xids.contains(&xid) {
            return XidState::Aborted;
        }
        if self.running_xids.contains(&xid) {
            return XidState::Open;
        }
        XidState::Committed
    }

    pub fn deletes_entry(&self, ent: &SiftTomb) -> bool {
        tomb_verdict(
            ent,
            self.xid_state(ent.xid),
            self.xmax,
            &self.running_xids,
            self.cur_xid,
            self.cur_cid,
        ) == TombVerdict::Deletes
    }
}

#[derive(Clone, Debug)]
struct WbufUnitData {
    seg_gen: u64,
    sb: u32,
    rows: Vec<ColRow>,
    zones: Vec<ColZone>,
}

#[derive(Clone, Debug)]
enum CandidateUnit {
    Imm { seg_idx: usize, unit_idx: usize },
    Wbuf { wbuf_idx: usize },
}

/// Complete Format 1 [`ColSource`] over immutable segments, write buffers, and tombstones.
#[derive(Debug)]
pub struct F1ColSource<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    schema: ColSchema,
    flags: u32,
    snap: ScanSnapshot,
    dir: DirSnapshot,
    imm_segs: Vec<OpenedImmSeg>,
    wbuf_units: Vec<WbufUnitData>,
    tomb_log: Option<TombLog>,
    candidates: Vec<CandidateUnit>,
    cursor: usize,
    active_preds: Vec<ColPred>,
    counters: ColCounters,
    all_visible_hint: bool,
}

impl<'a, H: Host> F1ColSource<'a, H> {
    /// Opens an F1 source from Block 0/1 directory (or a pre-exported `DirSnapshot` view).
    pub fn open(
        host: &'a H,
        rel: RelHandle,
        schema: ColSchema,
        flags: u32,
        snap: ScanSnapshot,
        view: Option<DirSnapshot>,
        keys: Option<&SiftKeyRange>,
    ) -> Result<Self, SiftError> {
        let dir = match view {
            Some(v) => v,
            None => read_dir(host, rel, keys)?,
        };
        let want_scope = (flags & SIFT_COLO_SCOPE) != 0;
        let skip_wbuf = (flags & SIFT_COLO_NOWBUF) != 0 || want_scope;

        let mut imm_segs = Vec::new();
        let mut wbuf_units = Vec::new();
        let mut tomb_log = None;

        for &entry in &dir.segs {
            match entry.seg_kind() {
                Some(SiftSegKind::Tomb) => {
                    if tomb_log.is_none() {
                        tomb_log = Some(TombLog::load(
                            host,
                            rel,
                            entry.generation,
                            BlockNo::new(entry.header_blk),
                        )?);
                    }
                }
                Some(SiftSegKind::Immutable) => {
                    if entry.is_scope() != want_scope {
                        continue;
                    }
                    imm_segs.push(open_imm_segment(host, rel, entry, &schema)?);
                }
                Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed) if !skip_wbuf => {
                    let wkeys = key_range_to_wbuf_keys(keys);
                    let (recs, _) = wbuf_read_records(
                        host,
                        rel,
                        &entry,
                        &schema,
                        wkeys.as_ref(),
                        0,
                        None,
                        |_, _| None,
                    )?;
                    let mut by_sb: BTreeMap<u32, Vec<ColRow>> = BTreeMap::new();
                    for rec in recs {
                        if rec.deleted
                            || (rec.xmin != 0 && snap.xid_state(rec.xmin) == XidState::Aborted)
                        {
                            continue;
                        }
                        let sb = sift_block_sb(sift_key_block(rec.row.tid));
                        by_sb.entry(sb).or_default().push(rec.row);
                    }
                    for (sb, mut rows) in by_sb {
                        rows.sort_by_key(|r| r.tid);
                        let zones = compute_wbuf_unit_zones(&schema, &rows);
                        wbuf_units.push(WbufUnitData {
                            seg_gen: entry.generation,
                            sb,
                            rows,
                            zones,
                        });
                    }
                }
                _ => {}
            }
        }

        let counters = ColCounters {
            segments: imm_segs.len() as i64,
            ..ColCounters::default()
        };
        Ok(Self {
            host,
            rel,
            schema,
            flags,
            snap,
            dir,
            imm_segs,
            wbuf_units,
            tomb_log,
            candidates: Vec::new(),
            cursor: 0,
            active_preds: Vec::new(),
            counters,
            all_visible_hint: true,
        })
    }

    pub fn export_view(&self) -> DirSnapshot {
        self.dir.clone()
    }

    pub fn set_all_visible(&mut self, all_visible: bool) {
        self.all_visible_hint = all_visible;
    }

    pub fn tomb_log(&self) -> Option<&TombLog> {
        self.tomb_log.as_ref()
    }

    pub fn segment_dict(&self, seg_gen: u64, col: usize) -> Option<&ColDict> {
        self.imm_segs
            .iter()
            .find(|s| s.entry.generation == seg_gen)
            .and_then(|s| s.dicts.get(col))
            .and_then(Option::as_ref)
    }

    pub fn unit_cube(&self, seg_gen: u64, unit_idx: usize) -> Option<&F1CubeBlob> {
        self.imm_segs
            .iter()
            .find(|s| s.entry.generation == seg_gen)
            .and_then(|s| s.colp.as_ref())
            .and_then(|(_, cubes, _)| cubes.get(unit_idx))
    }

    /// Starts iteration with additional recursive [`ColPrune`] zone filters (`sift_col_begin_zones`).
    pub fn begin_with_zones(
        &mut self,
        preds: &[ColPred],
        prunes: &[ColPrune],
        sb_lo: u32,
        sb_hi: u32,
    ) -> Result<(), SiftError> {
        self.active_preds = preds.to_vec();
        self.candidates.clear();
        self.cursor = 0;

        for (seg_idx, seg) in self.imm_segs.iter().enumerate() {
            let nunits = seg.zones.first().map_or(0, Vec::len);
            let tests = compile_seg_tests(&self.schema, &seg.dicts, preds);
            for unit_idx in 0..nunits {
                let sb = seg.entry.sb_lo.saturating_add(unit_idx as u32);
                if sb < sb_lo || sb >= sb_hi {
                    continue;
                }
                let pass_preds = tests.iter().enumerate().all(|(i, t)| {
                    let col = preds[i].col;
                    let cz = &seg.zones[col][unit_idx];
                    let zone = czone_to_col_zone(cz);
                    let zset = (self.schema.cols[col].store == ColStore::Str).then_some(&cz.set);
                    t.zone_may_pass(&zone, zset)
                });
                let pass_prunes = prunes
                    .iter()
                    .all(|pr| eval_prune_imm(&self.schema, &seg.dicts, &seg.zones, unit_idx, pr));
                if pass_preds && pass_prunes {
                    self.candidates
                        .push(CandidateUnit::Imm { seg_idx, unit_idx });
                } else {
                    self.counters.units_pruned += 1;
                }
            }
        }

        let wbuf_tests: Vec<ColTest> = preds
            .iter()
            .map(|p| ColTest::compile(&self.schema.cols[p.col], None, p))
            .collect();
        for (wbuf_idx, wu) in self.wbuf_units.iter().enumerate() {
            if wu.sb < sb_lo || wu.sb >= sb_hi {
                continue;
            }
            if wbuf_tests
                .iter()
                .enumerate()
                .all(|(i, t)| t.zone_may_pass(&wu.zones[preds[i].col], None))
            {
                self.candidates.push(CandidateUnit::Wbuf { wbuf_idx });
            } else {
                self.counters.units_pruned += 1;
            }
        }
        Ok(())
    }

    fn ensure_imm_unit(
        &mut self,
        seg_idx: usize,
        unit_idx: usize,
    ) -> Result<F1UnitRecord, SiftError> {
        if let Some(cached) = self.imm_segs[seg_idx].units_cache.get(&unit_idx) {
            return Ok(cached.clone());
        }
        let entry = self.imm_segs[seg_idx].entry;
        let mut reader = F1SegmentReader::open(self.host, self.rel, entry)?;
        let unit = reader.read_unit(unit_idx)?;
        self.imm_segs[seg_idx]
            .units_cache
            .insert(unit_idx, unit.clone());
        Ok(unit)
    }

    fn apply_tomb_and_dvec_overlay(
        &self,
        unit: &ColUnit,
        keys: &[SiftKey],
        sel: &mut ColSel,
    ) -> Result<(), SiftError> {
        let Some(tlog) = &self.tomb_log else {
            return Ok(());
        };
        if !unit.in_wbuf {
            for dv in tlog.dvec_records(unit.seg_gen, unit.unit_idx)? {
                let synth = SiftTomb {
                    xid: dv.xid,
                    cid: dv.cid,
                    kind: SiftTombKind::Delete as u16,
                    ..SiftTomb::default()
                };
                if self.snap.deletes_entry(&synth) {
                    for row in dv.rows()? {
                        sel.clear(row);
                    }
                }
            }
        }
        for (ord, &tid) in keys.iter().enumerate() {
            if !sel.test(ord as u32) {
                continue;
            }
            for ent in tlog.find(tid) {
                if matches!(
                    ent.tomb_kind(),
                    Some(SiftTombKind::Delete | SiftTombKind::Update)
                ) && self.snap.deletes_entry(ent)
                {
                    sel.clear(ord as u32);
                    break;
                }
            }
        }
        Ok(())
    }

    fn unit_has_tomb_deletes(&self, unit: &ColUnit) -> bool {
        let Some(tlog) = &self.tomb_log else {
            return false;
        };
        if !unit.in_wbuf
            && let Ok(dvecs) = tlog.dvec_records(unit.seg_gen, unit.unit_idx)
            && !dvecs.is_empty()
        {
            return true;
        }
        !tlog.entries().is_empty()
    }
}

impl<H: Host> ColSource for F1ColSource<'_, H> {
    fn schema(&self) -> &ColSchema {
        &self.schema
    }

    fn open_flags(&self) -> u32 {
        self.flags
    }

    fn begin(&mut self, preds: &[ColPred], sb_lo: u32, sb_hi: u32) -> Result<(), SiftError> {
        self.begin_with_zones(preds, &[], sb_lo, sb_hi)
    }

    fn next_unit(&mut self) -> Result<Option<ColUnit>, SiftError> {
        let Some(cand) = self.candidates.get(self.cursor).cloned() else {
            return Ok(None);
        };
        self.cursor += 1;
        match cand {
            CandidateUnit::Imm { seg_idx, unit_idx } => {
                let entry = self.imm_segs[seg_idx].entry;
                let reader = F1SegmentReader::open(self.host, self.rel, entry)?;
                let sbref = reader.sbdir[unit_idx];
                self.counters.units += 1;
                self.counters.rows_scanned += i64::from(sbref.nrows);
                if self.imm_segs[seg_idx].unit_dirty[unit_idx] {
                    self.counters.dirty_rows += i64::from(sbref.nrows);
                }
                Ok(Some(ColUnit {
                    seg_gen: entry.generation,
                    unit_idx: unit_idx as u32,
                    sb: sbref.id,
                    nrows: sbref.nrows,
                    in_wbuf: false,
                    nsu: 0,
                    except_leaf: None,
                }))
            }
            CandidateUnit::Wbuf { wbuf_idx } => {
                let wu = &self.wbuf_units[wbuf_idx];
                Ok(Some(take_wbuf_col_unit(
                    &mut self.counters,
                    wu.seg_gen,
                    wbuf_idx,
                    wu.sb,
                    wu.rows.len(),
                )))
            }
        }
    }

    fn zone(&self, unit: &ColUnit, col: usize) -> Result<ColZone, SiftError> {
        if col >= self.schema.ncols() {
            return Err(SiftError::InvalidParam {
                msg: format!("zone column {col} out of range"),
            });
        }
        if unit.in_wbuf {
            let wu = self.wbuf_units.get(unit.unit_idx as usize).ok_or_else(|| {
                SiftError::InvalidParam {
                    msg: "wbuf unit index out of range".to_owned(),
                }
            })?;
            return Ok(wu.zones[col]);
        }
        let seg = self
            .imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("segment gen {} not open in source", unit.seg_gen),
            })?;
        Ok(czone_to_col_zone(&seg.zones[col][unit.unit_idx as usize]))
    }

    fn unit_exact(&self, unit: &ColUnit) -> bool {
        if unit.in_wbuf || !self.all_visible_hint {
            return false;
        }
        let Some(seg) = self
            .imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
        else {
            return false;
        };
        let dirty = seg
            .unit_dirty
            .get(unit.unit_idx as usize)
            .copied()
            .unwrap_or(true);
        !dirty && !self.unit_has_tomb_deletes(unit)
    }

    fn unit_allvisible(&self, unit: &ColUnit) -> bool {
        !unit.in_wbuf && self.all_visible_hint
    }

    fn sel_all(&mut self, unit: &ColUnit) -> Result<ColSel, SiftError> {
        let mut sel = ColSel::all(unit.nrows);
        if unit.in_wbuf {
            let keys: Vec<SiftKey> = self.wbuf_units[unit.unit_idx as usize]
                .rows
                .iter()
                .map(|r| r.tid)
                .collect();
            self.apply_tomb_and_dvec_overlay(unit, &keys, &mut sel)?;
            return Ok(sel);
        }
        let seg_idx = self
            .imm_segs
            .iter()
            .position(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "segment not found in source".to_owned(),
            })?;
        let entry = self.imm_segs[seg_idx].entry;
        let reader = F1SegmentReader::open(self.host, self.rel, entry)?;
        let sbref = reader.sbdir[unit.unit_idx as usize];
        let live_bm = live1_bits(
            self.host,
            self.rel,
            &reader.live,
            sbref.rank_base,
            sbref.nrows,
        )?;
        sel.and_words(&live_bm);
        let urec = self.ensure_imm_unit(seg_idx, unit.unit_idx as usize)?;
        self.apply_tomb_and_dvec_overlay(unit, &urec.keys, &mut sel)?;
        Ok(sel)
    }

    fn filter(
        &mut self,
        unit: &ColUnit,
        preds: &[ColPred],
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        for pred in preds {
            if sel.is_empty() {
                return Ok(false);
            }
            if pred.col >= self.schema.ncols() {
                return Err(SiftError::InvalidParam {
                    msg: format!("filter column {} out of range", pred.col),
                });
            }
            let def = self.schema.cols[pred.col].clone();
            if unit.in_wbuf {
                let test = ColTest::compile(&def, None, pred);
                let rows = &self.wbuf_units[unit.unit_idx as usize].rows;
                for (i, row) in rows.iter().enumerate() {
                    if sel.test(i as u32)
                        && !crate::wbuf_read::match_col_value(&row.vals[pred.col], &test, pred.op)
                    {
                        sel.clear(i as u32);
                    }
                }
                continue;
            }

            let seg_idx = self
                .imm_segs
                .iter()
                .position(|s| s.entry.generation == unit.seg_gen)
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: "segment not found".to_owned(),
                })?;
            let dict = self.imm_segs[seg_idx].dicts[pred.col].clone();
            let test = ColTest::compile(&def, dict.as_ref(), pred);
            self.counters.tests_made += 1;
            let urec = self.ensure_imm_unit(seg_idx, unit.unit_idx as usize)?;
            let Some(raw_ch) = &urec.chunks[pred.col] else {
                if pred.op != ColOp::IsNull {
                    *sel = ColSel::empty(unit.nrows);
                }
                continue;
            };
            let ch = parse_f1_chunk(raw_ch)?;
            filter_chunk(self.host, &ch, &def, &test, pred, sel)?;
        }
        Ok(!sel.is_empty())
    }

    fn filter_group(
        &mut self,
        unit: &ColUnit,
        gp: &ColGroupPred,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        let gvec = self.read_col(unit, gp.group, None)?;
        let mut child_vecs = Vec::with_capacity(gp.preds.len());
        for p in &gp.preds {
            child_vecs.push((p, self.read_col(unit, p.col, None)?));
        }
        let mut elem_off = 0usize;
        for row in 0..unit.nrows as usize {
            let cnt = if gvec.is_null(row) {
                0usize
            } else {
                gvec.ints.get(row).copied().unwrap_or(0).max(0) as usize
            };
            if sel.test(row as u32) {
                let any_match = (elem_off..elem_off + cnt)
                    .any(|e| child_vecs.iter().all(|(p, cv)| eval_col_vec_slot(cv, e, p)));
                let keep = if gp.negate { !any_match } else { any_match };
                if !keep {
                    sel.clear(row as u32);
                }
            }
            elem_off += cnt;
        }
        Ok(!sel.is_empty())
    }

    fn vet(
        &mut self,
        unit: &ColUnit,
        vis: &mut dyn ColVisibility,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        if sel.is_empty() || self.unit_allvisible(unit) {
            return Ok(!sel.is_empty());
        }
        let tids = self.tids(unit, sel)?;
        let indices = sel.to_indices();
        let mut pagemask = [0u64; 4];
        vis.sb_mask(unit.sb, &mut pagemask);

        let mut by_blk: HashMap<u32, Vec<(u32, u16)>> = HashMap::new();
        for (&ord, &tid) in indices.iter().zip(tids.iter()) {
            let blk = sift_key_block(tid);
            let pg = (blk & 0xFF) as usize;
            if ((pagemask[pg / 64] >> (pg % 64)) & 1) == 0 {
                by_blk
                    .entry(blk)
                    .or_default()
                    .push((ord, sift_key_offset(tid)));
            }
        }
        for (blk, items) in by_blk {
            let mut offmask = [0u64; 8];
            for &(_, off) in &items {
                if off > 0 && usize::from(off - 1) < 512 {
                    let b = usize::from(off - 1);
                    offmask[b / 64] |= 1u64 << (b % 64);
                }
            }
            self.counters.rows_vetted += items.len() as i64;
            let _kept = vis.filter_page(blk, &mut offmask);
            for (ord, off) in items {
                let visible = off > 0
                    && usize::from(off - 1) < 512
                    && ((offmask[usize::from(off - 1) / 64] >> (usize::from(off - 1) % 64)) & 1)
                        != 0;
                if !visible {
                    sel.clear(ord);
                }
            }
        }
        self.counters.heap_pages += vis.take_heap_pages();
        Ok(!sel.is_empty())
    }

    fn read_col(
        &mut self,
        unit: &ColUnit,
        col: usize,
        sel: Option<&ColSel>,
    ) -> Result<ColVec, SiftError> {
        if col >= self.schema.ncols() {
            return Err(SiftError::InvalidParam {
                msg: format!("read_col {col} out of range"),
            });
        }
        let def = self.schema.cols[col].clone();
        if unit.in_wbuf {
            return read_wbuf_col(
                &def,
                &self.wbuf_units[unit.unit_idx as usize].rows,
                col,
                sel,
            );
        }

        let seg_idx = self
            .imm_segs
            .iter()
            .position(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "segment not found".to_owned(),
            })?;
        let dict = self.imm_segs[seg_idx].dicts[col].clone();
        let urec = self.ensure_imm_unit(seg_idx, unit.unit_idx as usize)?;
        let Some(raw_ch) = &urec.chunks[col] else {
            let n = sel.map_or(unit.nrows, |s| s.count);
            return Ok(ColVec {
                store: def.store,
                n,
                nulls: Some(vec![u64::MAX; (n as usize).div_ceil(64)]),
                ..ColVec::default()
            });
        };
        let ch = parse_f1_chunk(raw_ch)?;
        self.counters.bytes_decoded += raw_ch.len() as i64;
        decode_chunk_to_vec(self.host, &ch, &def, dict, sel)
    }

    fn tids(&mut self, unit: &ColUnit, sel: &ColSel) -> Result<Vec<u64>, SiftError> {
        let indices = sel.to_indices();
        if unit.in_wbuf {
            let rows = &self.wbuf_units[unit.unit_idx as usize].rows;
            return Ok(indices.into_iter().map(|i| rows[i as usize].tid).collect());
        }
        let seg_idx = self
            .imm_segs
            .iter()
            .position(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "segment not found".to_owned(),
            })?;
        let urec = self.ensure_imm_unit(seg_idx, unit.unit_idx as usize)?;
        Ok(indices.into_iter().map(|i| urec.keys[i as usize]).collect())
    }

    fn counters(&self) -> &ColCounters {
        &self.counters
    }
}

/// Accounts for and builds a `ColUnit` descriptor for a write-buffer scan unit.
pub fn take_wbuf_col_unit(
    counters: &mut ColCounters,
    seg_gen: u64,
    unit_idx: usize,
    sb: u32,
    nrows: usize,
) -> ColUnit {
    counters.units += 1;
    counters.wbuf_rows += nrows as i64;
    counters.rows_scanned += nrows as i64;
    ColUnit {
        seg_gen,
        unit_idx: unit_idx as u32,
        sb,
        nrows: nrows as u32,
        in_wbuf: true,
        nsu: 0,
        except_leaf: None,
    }
}
