#![forbid(unsafe_code)]

//! Format 1 `sift_table` analytical reader (`F1TableReader` / `SiftF1ReaderOps`)
//! bridging `sift-table-f1` into `sift-f1-col::engine` (`F1UnitSinkChain`,
//! `DictCountSink`, `RangeCountSink`, `KtabSink`, `CubeSink`, `GOrderWalk`,
//! `TidBridge`, `CardStatsView`).
//!
//! Mirrors `src/table/f1/{reader.c, reader.h, reader_meta.c, reader_read.c}`.

use std::collections::{BTreeMap, HashMap};

use sift_col_api::{
    ColCounters, ColDict, ColGroupPred, ColIndexStats, ColLeafStats, ColOp, ColPred, ColSchema,
    ColSel, ColSource, ColStore, ColTest, ColUnit, ColValue, ColVec, ColVisibility, ColZone,
    SIFT_COLO_NOWBUF, f8_from_key, f8_to_key, str_matches_op,
};
use sift_f1_col::engine::{
    CardStatsView, F1AggKind, F1AggQuery, F1AggResult, F1SegmentPreaggCache, F1UnitSinkChain,
    TidBridge,
};
use sift_f1_col::scan::{F1ColSource, ScanSnapshot};
use sift_f1_store::enc::{SiftCZone, parse_f1_chunk};
use sift_f1_store::live::live1_bits;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::DirSnapshot;
use sift_f1_store::tomb::TombLog;
use sift_f1_store::wire::{SiftKey, SiftSegEntry, SiftSegKind};
use sift_host::{Host, RelHandle, SiftError};

use crate::am::F1TableRel;
use crate::gscan::{WbufFeedRow, decode_unit_col, wbuf_all_by_sb};
use crate::mvcc::{F1RowVer, F1Snapshot, F1TblVers, F1XidOracle, VerState, is_visible};
use crate::options::seg_is_unfrozen;

/// `SiftF1ReaderOps` capability interface over a Format 1 `sift_table`.
pub trait SiftF1ReaderOps {
    fn layout_schema(&self) -> &ColSchema;
    fn table_stats(&self) -> (ColIndexStats, Vec<ColLeafStats>);
    fn card_stats_view(&self) -> CardStatsView;
    fn dict_match(&self, unit: &ColUnit, leaf: usize, op: ColOp, vals: &[ColValue]) -> Vec<u64>;
    fn filter_text(
        &mut self,
        unit: &ColUnit,
        leaf: usize,
        op: ColOp,
        vals: &[ColValue],
        negate: bool,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError>;
}

#[derive(Clone, Debug)]
struct ReaderImmSeg {
    entry: SiftSegEntry,
    zones: Vec<Vec<ColZone>>,
    dicts: Vec<Option<ColDict>>,
    sb_ids: Vec<u32>,
    nrows: Vec<u32>,
    unfrozen: bool,
}

#[derive(Clone, Debug)]
struct ReaderWbufUnit {
    sb: u32,
    rows: Vec<WbufFeedRow>,
    zones: Vec<ColZone>,
}

#[derive(Copy, Clone, Debug)]
enum ReaderCand {
    Imm { seg_idx: usize, unit_idx: usize },
    Wbuf { wbuf_idx: usize },
}

/// Format 1 `sift_table` analytical reader (`SiftF1Tbl` in `reader.h`), implementing
/// [`ColSource`] and [`SiftF1ReaderOps`] and feeding `sift-f1-col::engine` directly.
#[derive(Debug)]
pub struct F1TableReader<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    schema: ColSchema,
    dir: DirSnapshot,
    vers: F1TblVers,
    tomb: Option<TombLog>,
    imm_segs: Vec<ReaderImmSeg>,
    wbuf_units: Vec<ReaderWbufUnit>,
    cands: Vec<ReaderCand>,
    cursor: usize,
    counters: ColCounters,
    snap: F1Snapshot,
}

impl<'a, H: Host> F1TableReader<'a, H> {
    /// Opens an analytical reader over `tbl` at `snap`.
    pub fn open(host: &'a H, tbl: &mut F1TableRel, snap: F1Snapshot) -> Result<Self, SiftError> {
        tbl.refresh(host)?;
        tbl.sync_tomb(host)?;
        let dir = tbl.dir.clone().unwrap_or(DirSnapshot {
            meta: sift_f1_store::wire::SiftMetaPage::default(),
            version: 0,
            segs: Vec::new(),
            partial: false,
            chain: None,
        });
        let vers = F1TblVers::build(host, tbl.rel, &dir)?;
        let ncols = tbl.schema.ncols();

        let mut imm_segs = Vec::new();
        for &e in &dir.segs {
            if e.seg_kind() != Some(SiftSegKind::Immutable) {
                continue;
            }
            let mut reader = F1SegmentReader::open(host, tbl.rel, e)?;
            let nsb = reader.sbdir.len();
            let mut dicts = Vec::with_capacity(ncols);
            for c in 0..ncols {
                let d = reader.read_dict(host, c)?.map(|fd| ColDict {
                    id: (e.generation << 16) | c as u64,
                    offsets: fd.offsets,
                    bytes: fd.bytes,
                    sorted: fd.sorted,
                    row_counts: fd.rows,
                });
                dicts.push(d);
            }
            let mut zones = vec![vec![ColZone::default(); nsb]; ncols];
            for u in 0..nsb {
                let urec = reader.read_unit(u)?;
                for (c, zc) in zones.iter_mut().enumerate().take(ncols) {
                    if let Some(raw_ch) = &urec.chunks[c] {
                        let ch = parse_f1_chunk(raw_ch)?;
                        let st = sift_f1_col::to_store_col(tbl.schema.cols[c].store);
                        let cz = if st == sift_f1_store::enc::ColStore::Var {
                            let nnull = ch
                                .nulls
                                .as_ref()
                                .map_or(0u32, |bm| bm.iter().map(|w| w.count_ones()).sum());
                            SiftCZone {
                                nvals: ch.n,
                                nnull,
                                ..SiftCZone::default()
                            }
                        } else {
                            let vals = ch.decode_i64(host)?;
                            SiftCZone::from_i64(&vals, ch.nulls.as_deref(), ch.ovf.as_deref(), st)
                        };
                        zc[u] = to_col_zone(&cz);
                    }
                }
            }
            let sb_ids = reader.sbdir.iter().map(|r| r.id).collect();
            let nrows = reader.sbdir.iter().map(|r| r.nrows).collect();
            imm_segs.push(ReaderImmSeg {
                entry: e,
                zones,
                dicts,
                sb_ids,
                nrows,
                unfrozen: seg_is_unfrozen(&e),
            });
        }

        let by_sb = wbuf_all_by_sb(host, tbl.rel, &mut tbl.wbufs)?;
        let mut wbuf_units = Vec::with_capacity(by_sb.len());
        for (sb, rows) in by_sb {
            let zones = compute_feed_zones(&tbl.schema, &rows);
            wbuf_units.push(ReaderWbufUnit { sb, rows, zones });
        }

        let counters = ColCounters {
            segments: imm_segs.len() as i64,
            ..ColCounters::default()
        };

        Ok(Self {
            host,
            rel: tbl.rel,
            schema: tbl.schema.clone(),
            dir,
            vers,
            tomb: tbl.tomb.clone(),
            imm_segs,
            wbuf_units,
            cands: Vec::new(),
            cursor: 0,
            counters,
            snap,
        })
    }

    /// Executes an analytical [`F1AggQuery`] through `sift-f1-col::engine::F1UnitSinkChain`
    /// for frozen immutable segments (activating `DictCountSink`, `RangeCountSink`, `KtabSink`,
    /// `CubeSink`) and folds any unfrozen group rows and `DLTA` write-buffer rows under exact
    /// MVCC visibility (`snap`, `oracle`).
    pub fn execute_engine_agg<O: F1XidOracle>(
        &mut self,
        query: &F1AggQuery,
        cache: &F1SegmentPreaggCache,
        oracle: &O,
    ) -> Result<F1AggResult, SiftError> {
        // 1. Build a frozen-only DirSnapshot view for `F1ColSource` + `F1UnitSinkChain`.
        let frozen_segs: Vec<SiftSegEntry> = self
            .dir
            .segs
            .iter()
            .copied()
            .filter(|s| {
                s.seg_kind() == Some(SiftSegKind::Tomb)
                    || (s.seg_kind() == Some(SiftSegKind::Immutable) && !seg_is_unfrozen(s))
            })
            .collect();
        let frozen_view = DirSnapshot {
            segs: frozen_segs,
            ..self.dir.clone()
        };
        let scan_snap = to_scan_snapshot(&self.snap);
        let mut f1_src = F1ColSource::open(
            self.host,
            self.rel,
            self.schema.clone(),
            SIFT_COLO_NOWBUF,
            scan_snap,
            Some(frozen_view),
            None,
        )?;
        let mut chain = F1UnitSinkChain::new();
        let mut res = chain.execute(&mut f1_src, query, cache)?;

        // 2. Fold any unfrozen immutable segments with exact `COLV` + `TombLog` MVCC.
        for seg in &self.imm_segs {
            if !seg.unfrozen {
                continue;
            }
            let mut reader = F1SegmentReader::open(self.host, self.rel, seg.entry)?;
            for u in 0..reader.sbdir.len() {
                let sb = seg.sb_ids[u];
                if self.vers.sb_state(&self.snap, oracle, sb) == VerState::None {
                    continue;
                }
                let sbref = reader.sbdir[u];
                let live_bm = live1_bits(
                    self.host,
                    self.rel,
                    &reader.live,
                    sbref.rank_base,
                    sbref.nrows,
                )?;
                let urec = reader.read_unit(u)?;
                let mut dcols = Vec::with_capacity(self.schema.ncols());
                for c in 0..self.schema.ncols() {
                    dcols.push(decode_unit_col(
                        self.host,
                        self.rel,
                        seg.entry,
                        &self.schema,
                        u,
                        c,
                    )?);
                }
                let uvers = self.vers.unit_vers(seg.entry.generation, u);
                for (ord, &tid) in urec.keys.iter().enumerate() {
                    if ((live_bm[ord / 64] >> (ord % 64)) & 1) == 0 {
                        continue;
                    }
                    let (xm, cm) = uvers.map_or((0, 0), |(x, c, _)| (x[ord], c[ord]));
                    let rv = F1RowVer {
                        key: tid,
                        xmin: xm,
                        cmin: cm,
                        ..F1RowVer::default()
                    };
                    if !is_visible(&self.snap, oracle, self.tomb.as_ref(), &rv) {
                        continue;
                    }
                    let vals: Vec<ColValue> = dcols.iter().map(|d| d.value_at(ord)).collect();
                    fold_row_into_agg(&self.schema, &vals, query, &mut res);
                }
                res.stats.fallback_units += 1;
            }
        }

        // 3. Fold live `DLTA` write-buffer rows under exact MVCC visibility.
        for wu in &self.wbuf_units {
            let mut touched = false;
            for r in &wu.rows {
                let rv = F1RowVer {
                    key: r.tid,
                    in_wbuf: true,
                    xmin: r.xmin,
                    cmin: r.cmin,
                    flags: r.flags,
                    ..F1RowVer::default()
                };
                if !is_visible(&self.snap, oracle, self.tomb.as_ref(), &rv) {
                    continue;
                }
                touched = true;
                fold_row_into_agg(&self.schema, &r.row.vals, query, &mut res);
            }
            if touched {
                res.stats.fallback_units += 1;
            }
        }

        Ok(res)
    }

    /// Narrows visible table TIDs against a BM25 [`TidBridge`], resolving HOT chain roots
    /// through the table's [`TombLog`].
    pub fn narrow_with_bridge(
        &self,
        tids: &[SiftKey],
        bridge: &TidBridge,
    ) -> (Vec<usize>, Vec<f64>) {
        bridge.narrow_batch(tids, self.tomb.as_ref())
    }
}

impl<H: Host> SiftF1ReaderOps for F1TableReader<'_, H> {
    fn layout_schema(&self) -> &ColSchema {
        &self.schema
    }

    fn table_stats(&self) -> (ColIndexStats, Vec<ColLeafStats>) {
        let ncols = self.schema.ncols();
        let mut idx = ColIndexStats {
            nsegments: self.imm_segs.len() as u32,
            ..ColIndexStats::default()
        };
        let mut leaves = vec![ColLeafStats::default(); ncols];
        for seg in &self.imm_segs {
            idx.nrows += seg.entry.ndocs;
            idx.bytes += seg.entry.bytes;
            for (c, ls) in leaves.iter_mut().enumerate().take(ncols) {
                if let Some(d) = &seg.dicts[c] {
                    ls.dict_n = ls.dict_n.max(d.len() as u32);
                }
                for z in &seg.zones[c] {
                    ls.nvals += f64::from(z.nvals);
                    ls.nnull += f64::from(z.nnull);
                    ls.nzone += 1.0;
                    if z.nnull < z.nvals {
                        if !ls.has_range {
                            ls.min = z.min;
                            ls.max = z.max;
                            ls.has_range = true;
                        } else {
                            ls.min = ls.min.min(z.min);
                            ls.max = ls.max.max(z.max);
                        }
                        ls.span += (z.max as f64 - z.min as f64).max(0.0);
                    }
                }
            }
        }
        (idx, leaves)
    }

    fn card_stats_view(&self) -> CardStatsView {
        let (idx, leaves) = self.table_stats();
        CardStatsView::from_f1_stats(&self.schema, &idx, &leaves)
    }

    fn dict_match(&self, unit: &ColUnit, leaf: usize, op: ColOp, vals: &[ColValue]) -> Vec<u64> {
        let Some(seg) = self
            .imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
        else {
            return Vec::new();
        };
        let Some(dict) = seg.dicts.get(leaf).and_then(Option::as_ref) else {
            return Vec::new();
        };
        let mut lut = vec![0u64; dict.len().div_ceil(64)];
        let _ = dict.match_op(op, vals, &mut lut);
        lut
    }

    fn filter_text(
        &mut self,
        unit: &ColUnit,
        leaf: usize,
        op: ColOp,
        vals: &[ColValue],
        negate: bool,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        let vec = self.read_col(unit, leaf, None)?;
        for idx in sel.to_indices() {
            let keep = match vec.str_at(idx as usize) {
                Some(s) => {
                    let m = str_matches_op(op, s, vals);
                    if negate { !m } else { m }
                }
                None => false,
            };
            if !keep {
                sel.clear(idx);
            }
        }
        Ok(!sel.is_empty())
    }
}

impl<H: Host> ColSource for F1TableReader<'_, H> {
    fn schema(&self) -> &ColSchema {
        &self.schema
    }

    fn open_flags(&self) -> u32 {
        0
    }

    fn begin(&mut self, preds: &[ColPred], sb_lo: u32, sb_hi: u32) -> Result<(), SiftError> {
        self.cands.clear();
        self.cursor = 0;
        for (seg_idx, seg) in self.imm_segs.iter().enumerate() {
            for (unit_idx, &sb) in seg.sb_ids.iter().enumerate() {
                if sb < sb_lo || sb >= sb_hi {
                    continue;
                }
                let pass = preds.iter().all(|p| {
                    let t =
                        ColTest::compile(&self.schema.cols[p.col], seg.dicts[p.col].as_ref(), p);
                    t.zone_may_pass(&seg.zones[p.col][unit_idx], None)
                });
                if pass {
                    self.cands.push(ReaderCand::Imm { seg_idx, unit_idx });
                } else {
                    self.counters.units_pruned += 1;
                }
            }
        }
        for (wbuf_idx, wu) in self.wbuf_units.iter().enumerate() {
            if wu.sb < sb_lo || wu.sb >= sb_hi {
                continue;
            }
            let pass = preds.iter().all(|p| {
                let t = ColTest::compile(&self.schema.cols[p.col], None, p);
                t.zone_may_pass(&wu.zones[p.col], None)
            });
            if pass {
                self.cands.push(ReaderCand::Wbuf { wbuf_idx });
            } else {
                self.counters.units_pruned += 1;
            }
        }
        Ok(())
    }

    fn next_unit(&mut self) -> Result<Option<ColUnit>, SiftError> {
        let Some(cand) = self.cands.get(self.cursor).copied() else {
            return Ok(None);
        };
        self.cursor += 1;
        match cand {
            ReaderCand::Imm { seg_idx, unit_idx } => {
                let seg = &self.imm_segs[seg_idx];
                self.counters.units += 1;
                self.counters.rows_scanned += i64::from(seg.nrows[unit_idx]);
                Ok(Some(ColUnit {
                    seg_gen: seg.entry.generation,
                    unit_idx: unit_idx as u32,
                    sb: seg.sb_ids[unit_idx],
                    nrows: seg.nrows[unit_idx],
                    in_wbuf: false,
                    nsu: 0,
                    except_leaf: None,
                }))
            }
            ReaderCand::Wbuf { wbuf_idx } => {
                let wu = &self.wbuf_units[wbuf_idx];
                Ok(Some(sift_f1_col::scan::take_wbuf_col_unit(
                    &mut self.counters,
                    0,
                    wbuf_idx,
                    wu.sb,
                    wu.rows.len(),
                )))
            }
        }
    }

    fn zone(&self, unit: &ColUnit, col: usize) -> Result<ColZone, SiftError> {
        if unit.in_wbuf {
            return Ok(self.wbuf_units[unit.unit_idx as usize].zones[col]);
        }
        let seg = self
            .imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("segment gen {} not open", unit.seg_gen),
            })?;
        Ok(seg.zones[col][unit.unit_idx as usize])
    }

    fn unit_exact(&self, unit: &ColUnit) -> bool {
        if unit.in_wbuf || self.tomb.as_ref().is_some_and(|t| !t.entries().is_empty()) {
            return false;
        }
        self.imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
            .is_some_and(|s| {
                !s.unfrozen && (s.entry.flags & sift_f1_store::wire::SIFT_SEG_DIRTY) == 0
            })
    }

    fn unit_allvisible(&self, unit: &ColUnit) -> bool {
        self.unit_exact(unit)
    }

    fn sel_all(&mut self, unit: &ColUnit) -> Result<ColSel, SiftError> {
        if unit.in_wbuf {
            return Ok(ColSel::all(unit.nrows));
        }
        let seg = self
            .imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "segment not found".to_owned(),
            })?;
        let reader = F1SegmentReader::open(self.host, self.rel, seg.entry)?;
        let sbref = reader.sbdir[unit.unit_idx as usize];
        let bm = live1_bits(
            self.host,
            self.rel,
            &reader.live,
            sbref.rank_base,
            sbref.nrows,
        )?;
        let mut sel = ColSel {
            n: sbref.nrows,
            count: 0,
            bits: bm,
        };
        let _ = sel.recount();
        Ok(sel)
    }

    fn filter(
        &mut self,
        unit: &ColUnit,
        preds: &[ColPred],
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        for p in preds {
            if sel.is_empty() {
                return Ok(false);
            }
            let vec = self.read_col(unit, p.col, None)?;
            for idx in sel.to_indices() {
                let i = idx as usize;
                let cv = col_vec_value(&vec, i);
                if !eval_pred_val(&self.schema.cols[p.col], &cv, p) {
                    sel.clear(idx);
                }
            }
        }
        Ok(!sel.is_empty())
    }

    fn filter_group(
        &mut self,
        _unit: &ColUnit,
        _gp: &ColGroupPred,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        Ok(!sel.is_empty())
    }

    fn read_col(
        &mut self,
        unit: &ColUnit,
        col: usize,
        sel: Option<&ColSel>,
    ) -> Result<ColVec, SiftError> {
        let store = self.schema.cols[col].store;
        let rows: Vec<ColValue> = if unit.in_wbuf {
            let wu = &self.wbuf_units[unit.unit_idx as usize];
            match sel {
                Some(s) => s
                    .to_indices()
                    .into_iter()
                    .map(|i| wu.rows[i as usize].row.vals[col].clone())
                    .collect(),
                None => wu.rows.iter().map(|r| r.row.vals[col].clone()).collect(),
            }
        } else {
            let seg = self
                .imm_segs
                .iter()
                .find(|s| s.entry.generation == unit.seg_gen)
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: "segment not found".to_owned(),
                })?;
            let dc = decode_unit_col(
                self.host,
                self.rel,
                seg.entry,
                &self.schema,
                unit.unit_idx as usize,
                col,
            )?;
            match sel {
                Some(s) => s
                    .to_indices()
                    .into_iter()
                    .map(|i| dc.value_at(i as usize))
                    .collect(),
                None => (0..unit.nrows as usize).map(|i| dc.value_at(i)).collect(),
            }
        };
        Ok(col_values_to_vec(store, &rows))
    }

    fn tids(&mut self, unit: &ColUnit, sel: &ColSel) -> Result<Vec<SiftKey>, SiftError> {
        if unit.in_wbuf {
            let wu = &self.wbuf_units[unit.unit_idx as usize];
            return Ok(sel
                .to_indices()
                .into_iter()
                .map(|i| wu.rows[i as usize].tid)
                .collect());
        }
        let seg = self
            .imm_segs
            .iter()
            .find(|s| s.entry.generation == unit.seg_gen)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "segment not found".to_owned(),
            })?;
        let mut reader = F1SegmentReader::open(self.host, self.rel, seg.entry)?;
        let urec = reader.read_unit(unit.unit_idx as usize)?;
        Ok(sel
            .to_indices()
            .into_iter()
            .map(|i| urec.keys[i as usize])
            .collect())
    }

    fn vet(
        &mut self,
        unit: &ColUnit,
        vis: &mut dyn ColVisibility,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError> {
        let tids = self.tids(unit, sel)?;
        let indices = sel.to_indices();
        let mut by_blk: BTreeMap<u32, Vec<(u32, u16)>> = BTreeMap::new();
        for (idx, tid) in indices.into_iter().zip(tids) {
            let blk = sift_f1_store::wire::sift_key_block(tid);
            let off = sift_f1_store::wire::sift_key_offset(tid);
            by_blk.entry(blk).or_default().push((idx, off));
        }
        for (blk, pairs) in by_blk {
            let mut offmask = [0u64; 8];
            for &(_, off) in &pairs {
                offmask_set(&mut offmask, off);
            }
            let _ = vis.filter_page(blk, &mut offmask);
            for (idx, off) in pairs {
                if !offmask_test(&offmask, off) {
                    sel.clear(idx);
                }
            }
        }
        Ok(!sel.is_empty())
    }

    fn counters(&self) -> &ColCounters {
        &self.counters
    }
}

#[inline]
fn offmask_set(mask: &mut [u64; 8], off: u16) {
    let b = usize::from(off - 1);
    mask[b / 64] |= 1u64 << (b % 64);
}

#[inline]
fn offmask_test(mask: &[u64; 8], off: u16) -> bool {
    let b = usize::from(off - 1);
    ((mask[b / 64] >> (b % 64)) & 1) != 0
}

fn to_col_zone(z: &SiftCZone) -> ColZone {
    let f = z.flags;
    let has = |bit| (f & bit) != 0;
    ColZone {
        min: z.min,
        max: z.max,
        sum_i: z.sum_i,
        sum_f: z.sum_f,
        nvals: z.nvals,
        nnull: z.nnull,
        nosum: has(sift_f1_store::enc::SIFT_COLZ_NOSUM),
        has_nan: has(sift_f1_store::enc::SIFT_COLZ_NAN),
        is_const: has(sift_f1_store::enc::SIFT_COLZ_CONST),
        has_ovf: has(sift_f1_store::enc::SIFT_COLZ_OVERFLOW),
        inline_vals: has(sift_f1_store::enc::SIFT_COLZ_INLINE),
    }
}

fn compute_feed_zones(schema: &ColSchema, rows: &[WbufFeedRow]) -> Vec<ColZone> {
    schema
        .cols
        .iter()
        .enumerate()
        .map(|(c, def)| {
            let mut z = ColZone {
                min: i64::MAX,
                max: i64::MIN,
                nvals: rows.len() as u32,
                ..ColZone::default()
            };
            let mut has = false;
            let mut sum_i = 0i128;
            let mut sum_f = 0.0f64;
            for v in rows.iter().map(|r| &r.row.vals[c]) {
                if v.is_null() {
                    z.nnull += 1;
                    continue;
                }
                has = true;
                let key = match def.store {
                    ColStore::Int => {
                        let k = v.as_i64().unwrap_or(0);
                        sum_i += i128::from(k);
                        Some(k)
                    }
                    ColStore::F4 | ColStore::F8 => {
                        let f = v.as_f64().unwrap_or(0.0);
                        sum_f += f;
                        Some(f8_to_key(f))
                    }
                    ColStore::Str | ColStore::Var => None,
                };
                if let Some(k) = key {
                    z.min = z.min.min(k);
                    z.max = z.max.max(k);
                }
            }
            if !has {
                z.min = 0;
                z.max = 0;
            }
            match def.store {
                ColStore::Int => match i64::try_from(sum_i) {
                    Ok(s) => z.sum_i = s,
                    Err(_) => z.nosum = true,
                },
                ColStore::F4 | ColStore::F8 => z.sum_f = sum_f,
                ColStore::Str | ColStore::Var => {}
            }
            z
        })
        .collect()
}

fn to_scan_snapshot(snap: &F1Snapshot) -> ScanSnapshot {
    match snap {
        F1Snapshot::Mvcc {
            xmin,
            xmax,
            cur_xid,
            cur_cid,
            running_xids,
        } => ScanSnapshot {
            xmin: *xmin,
            xmax: *xmax,
            cur_xid: *cur_xid,
            cur_cid: *cur_cid,
            running_xids: running_xids.clone(),
            aborted_xids: Default::default(),
        },
        _ => ScanSnapshot {
            xmin: 0,
            xmax: u32::MAX,
            ..ScanSnapshot::default()
        },
    }
}

fn eval_pred_val(def: &sift_col_api::ColDef, v: &ColValue, p: &ColPred) -> bool {
    match p.op {
        ColOp::IsNull => return v.is_null(),
        ColOp::NotNull => return !v.is_null(),
        _ => {
            if v.is_null() {
                return false;
            }
        }
    }
    match def.store {
        ColStore::Int => {
            let x = v.as_i64().unwrap_or(0);
            let test = ColTest::compile(def, None, p);
            test.eval_i64(x)
        }
        ColStore::F4 | ColStore::F8 => {
            let x = f8_to_key(v.as_f64().unwrap_or(0.0));
            let test = ColTest::compile(def, None, p);
            test.eval_i64(x)
        }
        ColStore::Str | ColStore::Var => {
            let s = v.as_bytes().unwrap_or(&[]);
            str_matches_op(p.op, s, &p.vals)
        }
    }
}

fn fold_row_into_agg(
    schema: &ColSchema,
    vals: &[ColValue],
    query: &F1AggQuery,
    out: &mut F1AggResult,
) {
    for p in &query.preds {
        if !eval_pred_val(&schema.cols[p.col], &vals[p.col], p) {
            return;
        }
    }
    let gkey = query.group_col.and_then(|gc| {
        let v = &vals[gc];
        if v.is_null() {
            None
        } else {
            match schema.cols[gc].store {
                ColStore::Int => v.as_i64(),
                ColStore::F4 | ColStore::F8 => v.as_f64().map(f8_to_key),
                ColStore::Str | ColStore::Var => None,
            }
        }
    });
    let st = out.groups.entry(gkey).or_default();
    match query.agg {
        F1AggKind::CountStar => st.add_count(1),
        F1AggKind::CountCol(c) => {
            if !vals[c].is_null() {
                st.add_count(1);
            }
        }
        F1AggKind::SumInt(c) | F1AggKind::MinInt(c) | F1AggKind::MaxInt(c) => {
            if let Some(v) = vals[c].as_i64() {
                st.add_int(1, i128::from(v), Some(v), Some(v));
            }
        }
        F1AggKind::SumFloat(c) => {
            if let Some(f) = vals[c].as_f64() {
                st.add_float(1, f);
            }
        }
    }
}

fn col_vec_value(vec: &ColVec, i: usize) -> ColValue {
    if vec.is_null(i) {
        return ColValue::null();
    }
    match vec.store {
        ColStore::Int => ColValue::int(vec.ints[i]),
        ColStore::F4 | ColStore::F8 => ColValue::float(vec.floats[i]),
        ColStore::Str | ColStore::Var => match vec.str_at(i) {
            Some(b) => ColValue::bytes(b),
            None => ColValue::null(),
        },
    }
}

fn col_values_to_vec(store: ColStore, rows: &[ColValue]) -> ColVec {
    let n = rows.len() as u32;
    let nwords = rows.len().div_ceil(64);
    let mut nulls = vec![0u64; nwords];
    let mut any_null = false;
    let mut ints = Vec::new();
    let mut floats = Vec::new();
    let mut voff = Vec::new();
    let mut vbytes = Vec::new();
    if matches!(store, ColStore::Str | ColStore::Var) {
        voff.push(0u64);
    }
    for (i, cv) in rows.iter().enumerate() {
        if cv.is_null() {
            nulls[i / 64] |= 1u64 << (i % 64);
            any_null = true;
        }
        match store {
            ColStore::Int => ints.push(cv.as_i64().unwrap_or(0)),
            ColStore::F4 | ColStore::F8 => floats.push(cv.as_f64().unwrap_or(0.0)),
            ColStore::Str | ColStore::Var => {
                if let Some(b) = cv.as_bytes() {
                    vbytes.extend_from_slice(b);
                }
                voff.push(vbytes.len() as u64);
            }
        }
    }
    let _ = HashMap::<u32, u32>::new();
    let _ = f8_from_key(0);
    ColVec {
        store,
        n,
        ints,
        floats,
        codes: Vec::new(),
        dict: None,
        voff,
        vbytes,
        nulls: any_null.then_some(nulls),
        ovf: None,
        offsets: None,
        nrows: n,
    }
}
