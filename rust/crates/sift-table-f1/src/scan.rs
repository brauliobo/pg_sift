#![forbid(unsafe_code)]

//! Format 1 `sift_table` scans (sequential, parallel, TID-range, bitmap,
//! TABLESAMPLE), index fetch (`fetch_by_tid`), lazy `F1TupleSlot`, ANALYZE
//! reservoir sampling, and index build range scan.
//!
//! Mirrors `src/table/f1/{scan.c, scan_int.h, fetch.c, slot.c, analyze.c}`.

use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};

use sift_col_api::{ColRow, ColSchema, ColValue};
use sift_f1_store::enc::SIFT_TBL_REC_DEAD;
use sift_f1_store::wire::{SIFT_SB_PAGES, SiftKey, sift_block_sb, sift_key_block, sift_key_make};
use sift_host::{Host, SiftError};

use crate::am::F1TableRel;
use crate::gscan::{F1GroupRowRef, F1GroupScan, wbuf_batch_for_sb};
use crate::mvcc::{
    DelState, F1RowVer, F1Snapshot, F1TblVers, F1XidOracle, F1XidState, chain_skip, del_state,
    filter_page_vers, inserted_visible, is_visible,
};
use crate::wbuf::decode_row_values;

/// Scan direction (`ScanDirection`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ScanDirection {
    Forward,
    Backward,
}

/// Lazy virtual tuple slot (`table/f1/slot.c`).
///
/// Holds either a materialized row (e.g., from a `DLTA` write buffer) or a lazy
/// column-group handle `(token, pos)` that decodes columns on demand when `get_attr`
/// or `get_some_attrs` is invoked.
#[derive(Clone, Debug)]
pub struct F1TupleSlot {
    pub tid: SiftKey,
    pub valid: bool,
    pub values: Vec<ColValue>,
    pub nvalid: usize,
    lazy_ref: Option<F1GroupRowRef>,
    /// Instrumentation counter: how many columns were actually decoded lazily.
    pub decoded_attrs: usize,
}

impl F1TupleSlot {
    pub fn new(ncols: usize) -> Self {
        Self {
            tid: 0,
            valid: false,
            values: vec![ColValue::null(); ncols],
            nvalid: 0,
            lazy_ref: None,
            decoded_attrs: 0,
        }
    }

    pub fn clear(&mut self) {
        self.tid = 0;
        self.valid = false;
        self.nvalid = 0;
        self.lazy_ref = None;
    }

    /// Stores a materialized row (all attributes immediately valid).
    pub fn store_row(&mut self, row: ColRow) {
        self.tid = row.tid;
        self.nvalid = row.vals.len();
        self.values = row.vals;
        self.valid = true;
        self.lazy_ref = None;
    }

    /// Binds a lazy column-group row without decoding any attribute (`sift_tbl_slot_store_group`).
    pub fn store_group(&mut self, r: F1GroupRowRef) {
        self.tid = r.tid;
        self.nvalid = 0;
        self.valid = true;
        self.lazy_ref = Some(r);
    }

    #[inline]
    pub fn is_lazy(&self) -> bool {
        self.lazy_ref.is_some() && self.nvalid < self.values.len()
    }

    /// Ensures attributes `0..up_to` are decoded (`slot_getsomeattrs`).
    pub fn get_some_attrs<H: Host>(
        &mut self,
        up_to: usize,
        gscan: Option<&mut F1GroupScan<'_, H>>,
    ) -> Result<(), SiftError> {
        let want = up_to.min(self.values.len());
        if self.nvalid >= want {
            return Ok(());
        }
        if let (Some(r), Some(g)) = (self.lazy_ref, gscan) {
            let ok = g.fill_attrs(r.token, r.pos, self.nvalid, want, &mut self.values)?;
            if ok {
                self.decoded_attrs += want - self.nvalid;
                self.nvalid = want;
            }
        }
        Ok(())
    }

    /// Lazily decodes up to and returns attribute `col`.
    pub fn get_attr<H: Host>(
        &mut self,
        col: usize,
        gscan: Option<&mut F1GroupScan<'_, H>>,
    ) -> Result<&ColValue, SiftError> {
        self.get_some_attrs(col + 1, gscan)?;
        Ok(&self.values[col])
    }

    /// Materializes every attribute into an owned `ColRow`.
    pub fn materialize<H: Host>(
        &mut self,
        gscan: Option<&mut F1GroupScan<'_, H>>,
    ) -> Result<ColRow, SiftError> {
        self.get_some_attrs(self.values.len(), gscan)?;
        self.lazy_ref = None;
        Ok(ColRow::new(self.tid, self.values.clone()))
    }
}

/// Shared parallel scan coordinator (`ParallelTableScanDesc` in `scan.c`).
#[derive(Debug)]
pub struct F1ParallelScanState {
    next_sb: AtomicU32,
    total_sbs: u32,
}

impl F1ParallelScanState {
    pub fn new(total_vblocks: u64) -> Self {
        let total_sbs = if total_vblocks == 0 {
            0
        } else {
            total_vblocks.div_ceil(SIFT_SB_PAGES as u64) as u32
        };
        Self {
            next_sb: AtomicU32::new(0),
            total_sbs,
        }
    }

    pub fn reinitialize(&self) {
        self.next_sb.store(0, Ordering::Release);
    }

    /// Claims the next superblock for a parallel worker (`None` when exhausted).
    pub fn claim_sb(&self) -> Option<u32> {
        let sb = self.next_sb.fetch_add(1, Ordering::AcqRel);
        (sb < self.total_sbs).then_some(sb)
    }
}

/// Stored row returned by [`F1TableScan::next_stored`] (for `VACUUM FULL` / `CLUSTER`).
#[derive(Clone, Debug)]
pub struct F1StoredRow {
    pub ver: F1RowVer,
    pub row: ColRow,
}

enum ScanItem {
    Group(F1GroupRowRef),
    Wbuf(F1RowVer, ColRow),
}

/// Sequential, TID-range, and parallel Format 1 table scan (`table/f1/scan.c`).
#[derive(Debug)]
pub struct F1TableScan<'a, H: Host> {
    host: &'a H,
    rel: sift_host::RelHandle,
    schema: ColSchema,
    snap: F1Snapshot,
    tomb: Option<sift_f1_store::tomb::TombLog>,
    gscan: Option<F1GroupScan<'a, H>>,
    wbuf_rows: Vec<(F1RowVer, ColRow)>,
    wbuf_cursor: isize,
    group_done: bool,
    min_tid: SiftKey,
    max_tid: SiftKey,
}

impl<'a, H: Host> F1TableScan<'a, H> {
    /// Starts a scan over `tbl` in superblock range `[sb_lo, sb_hi)`.
    pub fn begin(
        host: &'a H,
        tbl: &mut F1TableRel,
        snap: F1Snapshot,
        sb_lo: u32,
        sb_hi: u32,
    ) -> Result<Self, SiftError> {
        tbl.refresh(host)?;
        tbl.sync_tomb(host)?;
        let Some(dir) = tbl.dir.clone() else {
            return Ok(Self {
                host,
                rel: tbl.rel,
                schema: tbl.schema.clone(),
                snap,
                tomb: None,
                gscan: None,
                wbuf_rows: Vec::new(),
                wbuf_cursor: -1,
                group_done: true,
                min_tid: 0,
                max_tid: u64::MAX,
            });
        };

        let gscan = F1GroupScan::begin(
            host,
            tbl.rel,
            tbl.schema.clone(),
            &dir,
            tbl.tomb.clone(),
            sb_lo,
            sb_hi,
        )?;

        let mut wbuf_rows = Vec::new();
        let max_sb = dir.meta.sum_dl.div_ceil(SIFT_SB_PAGES as u64) as u32;
        let eff_hi = sb_hi.min(max_sb);
        for sb in sb_lo..eff_hi {
            for r in wbuf_batch_for_sb(host, tbl.rel, &mut tbl.wbufs, sb)? {
                let rv = F1RowVer {
                    key: r.tid,
                    in_wbuf: true,
                    xmin: r.xmin,
                    cmin: r.cmin,
                    flags: r.flags,
                    token: 0,
                    payload: None,
                };
                wbuf_rows.push((rv, r.row));
            }
        }
        wbuf_rows.sort_by_key(|(rv, _)| rv.key);

        Ok(Self {
            host,
            rel: tbl.rel,
            schema: tbl.schema.clone(),
            snap,
            tomb: tbl.tomb.clone(),
            gscan: Some(gscan),
            wbuf_rows,
            wbuf_cursor: -1,
            group_done: false,
            min_tid: 0,
            max_tid: u64::MAX,
        })
    }

    /// Starts a parallel worker scan over superblocks dynamically claimed from `pstate`.
    pub fn collect_parallel<O: F1XidOracle>(
        host: &'a H,
        tbl: &mut F1TableRel,
        snap: &F1Snapshot,
        oracle: &O,
        pstate: &F1ParallelScanState,
    ) -> Result<Vec<ColRow>, SiftError> {
        let mut out = Vec::new();
        while let Some(sb) = pstate.claim_sb() {
            let mut sub = Self::begin(host, tbl, snap.clone(), sb, sb + 1)?;
            let mut slot = F1TupleSlot::new(tbl.schema.ncols());
            while sub.next_slot(ScanDirection::Forward, oracle, &mut slot)? {
                out.push(slot.materialize(sub.gscan_mut())?);
            }
        }
        Ok(out)
    }

    /// Restricts the scan to `[min_tid, max_tid]` (`sift_tbl_scan_set_tidrange`).
    pub fn set_tid_range(&mut self, min_tid: SiftKey, max_tid: SiftKey) {
        self.min_tid = min_tid;
        self.max_tid = max_tid;
    }

    pub fn gscan_mut(&mut self) -> Option<&mut F1GroupScan<'a, H>> {
        self.gscan.as_mut()
    }

    pub fn seek_end(&mut self) {
        if let Some(g) = &mut self.gscan {
            g.seek_end();
        }
        self.wbuf_cursor = self.wbuf_rows.len() as isize;
        self.group_done = false;
    }

    fn next_raw_item<O: F1XidOracle>(
        &mut self,
        dir: ScanDirection,
        oracle: &O,
    ) -> Result<Option<ScanItem>, SiftError> {
        match dir {
            ScanDirection::Forward => {
                if !self.group_done
                    && let Some(g) = &mut self.gscan
                    && let Some(r) = g.next_row(&self.snap, oracle)?
                {
                    return Ok(Some(ScanItem::Group(r)));
                }
                self.group_done = true;
                let next_i = self.wbuf_cursor + 1;
                if next_i >= 0 && (next_i as usize) < self.wbuf_rows.len() {
                    self.wbuf_cursor = next_i;
                    let (rv, row) = self.wbuf_rows[next_i as usize].clone();
                    return Ok(Some(ScanItem::Wbuf(rv, row)));
                }
                Ok(None)
            }
            ScanDirection::Backward => {
                if self.wbuf_cursor > 0 {
                    self.wbuf_cursor -= 1;
                    let (rv, row) = self.wbuf_rows[self.wbuf_cursor as usize].clone();
                    return Ok(Some(ScanItem::Wbuf(rv, row)));
                }
                if let Some(g) = &mut self.gscan
                    && let Some(r) = g.prev_row(&self.snap, oracle)?
                {
                    return Ok(Some(ScanItem::Group(r)));
                }
                Ok(None)
            }
        }
    }

    /// Advances to the next visible tuple and populates `slot` (lazily for column groups).
    pub fn next_slot<O: F1XidOracle>(
        &mut self,
        dir: ScanDirection,
        oracle: &O,
        slot: &mut F1TupleSlot,
    ) -> Result<bool, SiftError> {
        slot.clear();
        while let Some(item) = self.next_raw_item(dir, oracle)? {
            match item {
                ScanItem::Group(r) => {
                    if r.tid < self.min_tid || r.tid > self.max_tid {
                        continue;
                    }
                    let plain = self.gscan.as_ref().is_some_and(|g| g.is_plain());
                    if !plain {
                        let rv = F1RowVer {
                            key: r.tid,
                            in_wbuf: false,
                            xmin: r.xmin,
                            cmin: r.cmin,
                            ..F1RowVer::default()
                        };
                        if !is_visible(&self.snap, oracle, self.tomb.as_ref(), &rv) {
                            continue;
                        }
                    }
                    slot.store_group(r);
                    return Ok(true);
                }
                ScanItem::Wbuf(rv, row) => {
                    if rv.key < self.min_tid || rv.key > self.max_tid {
                        continue;
                    }
                    if !is_visible(&self.snap, oracle, self.tomb.as_ref(), &rv) {
                        continue;
                    }
                    slot.store_row(row);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Yields the next stored row version regardless of visibility (`sift_tbl_scan_next_stored`).
    pub fn next_stored<O: F1XidOracle>(
        &mut self,
        oracle: &O,
    ) -> Result<Option<F1StoredRow>, SiftError> {
        let any = F1Snapshot::Any;
        let saved = core::mem::replace(&mut self.snap, any);
        let res = self.next_raw_item(ScanDirection::Forward, oracle)?;
        self.snap = saved;
        match res {
            None => Ok(None),
            Some(ScanItem::Wbuf(ver, row)) => Ok(Some(F1StoredRow { ver, row })),
            Some(ScanItem::Group(r)) => {
                let mut slot = F1TupleSlot::new(self.schema.ncols());
                slot.store_group(r);
                let row = slot.materialize(self.gscan.as_mut())?;
                Ok(Some(F1StoredRow {
                    ver: F1RowVer {
                        key: r.tid,
                        in_wbuf: false,
                        xmin: r.xmin,
                        cmin: r.cmin,
                        ..F1RowVer::default()
                    },
                    row,
                }))
            }
        }
    }

    pub fn host(&self) -> &'a H {
        self.host
    }

    pub fn rel(&self) -> sift_host::RelHandle {
        self.rel
    }
}

// ============================================================================
// Index Fetch & Point Lookups (`table/f1/fetch.c`)
// ============================================================================

/// Outcome of [`F1IndexFetch::fetch_by_tid`] (`sift_tbl_index_fetch_tuple`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1FetchOutcome {
    pub found: bool,
    pub call_again: bool,
    pub all_dead: bool,
}

/// Index fetch state with HOT chain continuation (`SiftTblFetchData` in `fetch.c`).
#[derive(Clone, Debug, Default)]
pub struct F1IndexFetch {
    next_hot: Option<SiftKey>,
    all_dead: bool,
}

impl F1IndexFetch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.next_hot = None;
        self.all_dead = false;
    }

    /// Fetches visible tuple(s) along the HOT chain starting at `tid` (`sift_tbl_index_fetch_tuple`).
    #[allow(clippy::too_many_arguments)]
    pub fn fetch_by_tid<H: Host, O: F1XidOracle>(
        &mut self,
        host: &H,
        tbl: &mut F1TableRel,
        tid: SiftKey,
        snap: &F1Snapshot,
        oracle: &O,
        oldest_xid: u32,
        slot: &mut F1TupleSlot,
    ) -> Result<F1FetchOutcome, SiftError> {
        slot.clear();
        tbl.refresh(host)?;
        tbl.sync_tomb(host)?;

        let start = if let Some(nh) = self.next_hot.take() {
            nh
        } else {
            let (skipped, dead_prefix) = chain_skip(
                snap,
                oracle,
                tbl.tomb.as_ref(),
                Some(&mut tbl.hops),
                tid,
                oldest_xid,
            );
            self.all_dead = dead_prefix;
            skipped
        };

        let mut cur = start;
        loop {
            let Some(rv) = tbl.fetch_row(host, cur, false)? else {
                return Ok(F1FetchOutcome {
                    found: false,
                    call_again: false,
                    all_dead: self.all_dead,
                });
            };
            let visible = is_visible(snap, oracle, tbl.tomb.as_ref(), &rv);
            let del = del_state(oracle, tbl.tomb.as_ref(), cur, None);
            let has_hot_succ = del.hot && del.succ != 0 && !matches!(del.state, DelState::None);

            if !visible {
                let (_, ins_dead, _) = inserted_visible(snap, oracle, &rv);
                let del_removable = del.xid != 0 && oracle.is_removable(del.xid, oldest_xid);
                self.all_dead &= ins_dead || del_removable;
                if has_hot_succ {
                    cur = del.succ;
                    continue;
                }
                return Ok(F1FetchOutcome {
                    found: false,
                    call_again: false,
                    all_dead: self.all_dead,
                });
            }

            if let Some(p) = rv.payload {
                slot.store_row(ColRow::new(cur, decode_row_values(&p)?));
            }
            if has_hot_succ && matches!(snap, F1Snapshot::Any | F1Snapshot::Dirty { .. }) {
                self.next_hot = Some(del.succ);
                return Ok(F1FetchOutcome {
                    found: true,
                    call_again: true,
                    all_dead: false,
                });
            }
            return Ok(F1FetchOutcome {
                found: true,
                call_again: false,
                all_dead: false,
            });
        }
    }

    /// Follows committed updates from `tid` to the latest live version (`sift_tbl_tuple_get_latest_tid`).
    pub fn get_latest_tid<H: Host, O: F1XidOracle>(
        host: &H,
        tbl: &mut F1TableRel,
        mut tid: SiftKey,
        oracle: &O,
    ) -> Result<SiftKey, SiftError> {
        tbl.refresh(host)?;
        tbl.sync_tomb(host)?;
        for _ in 0..100_000 {
            let del = del_state(oracle, tbl.tomb.as_ref(), tid, None);
            if del.state == DelState::Updated && del.succ != 0 {
                tid = del.succ;
            } else {
                break;
            }
        }
        Ok(tid)
    }

    /// Returns whether `tid` refers to an existing stored row (`sift_tbl_tuple_tid_valid`).
    pub fn tid_valid<H: Host>(
        host: &H,
        tbl: &mut F1TableRel,
        tid: SiftKey,
    ) -> Result<bool, SiftError> {
        Ok(tbl.fetch_row(host, tid, true)?.is_some())
    }
}

// ============================================================================
// Bitmap Scan, TABLESAMPLE, ANALYZE, and Index Build Range Scan
// ============================================================================

/// One virtual-block entry fed to [`F1BitmapScan`].
#[derive(Copy, Clone, Debug)]
pub struct BitmapBlockEntry {
    pub vblock: u32,
    pub offmask: [u64; SIFT_OFFMASK_WORDS],
    pub lossy: bool,
}

/// Bitmap table scan over exact/lossy virtual-block bitmasks (`sift_tbl_scan_bitmap_next_tuple`).
#[derive(Debug, Default)]
pub struct F1BitmapScan {
    pub exact_pages: u64,
    pub lossy_pages: u64,
}

impl F1BitmapScan {
    pub fn execute<H: Host, O: F1XidOracle>(
        &mut self,
        host: &H,
        tbl: &mut F1TableRel,
        entries: &[BitmapBlockEntry],
        snap: &F1Snapshot,
        oracle: &O,
    ) -> Result<Vec<ColRow>, SiftError> {
        tbl.refresh(host)?;
        tbl.sync_tomb(host)?;
        let Some(dir) = tbl.dir.clone() else {
            return Ok(Vec::new());
        };
        let vers = F1TblVers::build(host, tbl.rel, &dir)?;
        let mut out = Vec::new();
        for ent in entries {
            if ent.lossy {
                self.lossy_pages += 1;
            } else {
                self.exact_pages += 1;
            }
            let mut mask = ent.offmask;
            let left = filter_page_vers(
                snap,
                oracle,
                tbl.tomb.as_ref(),
                Some(&vers),
                ent.vblock,
                &mut mask,
            );
            if left == 0 {
                continue;
            }
            for (w_idx, &word) in mask.iter().enumerate() {
                let mut m = word;
                while m != 0 {
                    let b = m.trailing_zeros() as usize;
                    let off = (w_idx * 64 + b + 1) as u16;
                    let tid = sift_key_make(ent.vblock, off);
                    if let Some(rv) = tbl.fetch_row(host, tid, false)?
                        && is_visible(snap, oracle, tbl.tomb.as_ref(), &rv)
                        && let Some(p) = rv.payload
                    {
                        out.push(ColRow::new(tid, decode_row_values(&p)?));
                    }
                    m &= m - 1;
                }
            }
        }
        Ok(out)
    }
}

/// TABLESAMPLE method (`BERNOULLI` vs `SYSTEM`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SampleMethod {
    Bernoulli,
    System,
}

/// Deterministic `TABLESAMPLE` scan (`scan_sample_next_block` / `scan_sample_next_tuple`).
pub fn sample_scan<H: Host, O: F1XidOracle>(
    host: &H,
    tbl: &mut F1TableRel,
    snap: &F1Snapshot,
    oracle: &O,
    method: SampleMethod,
    pct: f64,
    seed: u64,
) -> Result<Vec<ColRow>, SiftError> {
    let prob = (pct / 100.0).clamp(0.0, 1.0);
    let mut scan = F1TableScan::begin(host, tbl, snap.clone(), 0, u32::MAX)?;
    let mut slot = F1TupleSlot::new(tbl.schema.ncols());
    let mut out = Vec::new();
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut selected_blocks: HashSet<u32> = HashSet::new();
    let mut seen_blocks: HashSet<u32> = HashSet::new();

    while scan.next_slot(ScanDirection::Forward, oracle, &mut slot)? {
        let keep = match method {
            SampleMethod::Bernoulli => next_unit_f64(&mut state) < prob,
            SampleMethod::System => {
                let vb = sift_key_block(slot.tid);
                if seen_blocks.insert(vb) && next_unit_f64(&mut state) < prob {
                    selected_blocks.insert(vb);
                }
                selected_blocks.contains(&vb)
            }
        };
        if keep {
            out.push(slot.materialize(scan.gscan_mut())?);
        }
    }
    Ok(out)
}

/// ANALYZE reservoir sample output (`table/f1/analyze.c`).
#[derive(Clone, Debug, Default)]
pub struct F1AnalyzeResult {
    pub sampled_rows: Vec<ColRow>,
    pub live_rows: u64,
    pub dead_rows: u64,
}

/// Performs ANALYZE reservoir sampling (`sift_tbl_scan_analyze_next_tuple`).
pub fn analyze_sample<H: Host, O: F1XidOracle>(
    host: &H,
    tbl: &mut F1TableRel,
    oldest_xid: u32,
    target_rows: usize,
    seed: u64,
    oracle: &O,
) -> Result<F1AnalyzeResult, SiftError> {
    let mut scan = F1TableScan::begin(host, tbl, F1Snapshot::Any, 0, u32::MAX)?;
    let mut res = F1AnalyzeResult::default();
    let mut state = seed ^ 0xA076_1D64_78BD_642F;
    let nv_snap = F1Snapshot::NonVacuumable {
        oldest_xmin: oldest_xid,
    };

    while let Some(stored) = scan.next_stored(oracle)? {
        let dead_rec = (stored.ver.flags & SIFT_TBL_REC_DEAD) != 0;
        let vis = !dead_rec && is_visible(&nv_snap, oracle, tbl.tomb.as_ref(), &stored.ver);
        if vis {
            res.live_rows += 1;
            if target_rows > 0 {
                if res.sampled_rows.len() < target_rows {
                    res.sampled_rows.push(stored.row);
                } else {
                    let j = (next_u64(&mut state) % res.live_rows) as usize;
                    if j < target_rows {
                        res.sampled_rows[j] = stored.row;
                    }
                }
            }
        } else {
            res.dead_rows += 1;
        }
    }
    Ok(res)
}

/// Index build range scan (`sift_tbl_index_build_range_scan` in `analyze.c`).
///
/// Scans `[start_vblock, start_vblock + num_vblocks)`, resolves HOT chain root TIDs so
/// indexes point to the chain root, and invokes `callback(index_tid, &row)` for each
/// indexable tuple. Returns total indexed tuples.
#[allow(clippy::too_many_arguments)]
pub fn index_build_range_scan<H: Host, O: F1XidOracle, F>(
    host: &H,
    tbl: &mut F1TableRel,
    start_vblock: u32,
    num_vblocks: u32,
    oldest_xid: u32,
    oracle: &O,
    mut callback: F,
) -> Result<u64, SiftError>
where
    F: FnMut(SiftKey, &ColRow) -> Result<(), SiftError>,
{
    let sb_lo = sift_block_sb(start_vblock);
    let end_vb = start_vblock.saturating_add(num_vblocks);
    let sb_hi = if num_vblocks == u32::MAX {
        u32::MAX
    } else {
        sift_block_sb(end_vb.saturating_sub(1)).saturating_add(1)
    };
    let mut scan = F1TableScan::begin(host, tbl, F1Snapshot::Any, sb_lo, sb_hi)?;
    let mut indexed = 0u64;

    while let Some(stored) = scan.next_stored(oracle)? {
        let vb = sift_key_block(stored.ver.key);
        if vb < start_vblock || (num_vblocks != u32::MAX && vb >= end_vb) {
            continue;
        }
        if (stored.ver.flags & SIFT_TBL_REC_DEAD) != 0 {
            continue;
        }
        if stored.ver.xmin != 0 && oracle.xid_state(stored.ver.xmin) == F1XidState::Aborted {
            continue;
        }
        let del = del_state(oracle, tbl.tomb.as_ref(), stored.ver.key, None);
        if matches!(del.state, DelState::Deleted | DelState::Updated)
            && oracle.is_removable(del.xid, oldest_xid)
        {
            continue;
        }
        let idx_tid = tbl
            .tomb
            .as_ref()
            .map_or(stored.ver.key, |t| t.hot_root(stored.ver.key));
        callback(idx_tid, &stored.row)?;
        indexed += 1;
    }
    Ok(indexed)
}

#[inline]
fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
fn next_unit_f64(state: &mut u64) -> f64 {
    ((next_u64(state) >> 11) as f64) / ((1u64 << 53) as f64)
}
