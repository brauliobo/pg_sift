//! Vectorized granule-level MVCC visibility, SSI predicate lock hooks, BM25
//! `filter_page`, and update/HOT chain caches (`src/table/f2/{mvcc,chain_cache}.c`).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use sift_f2_l0::{
    BOOTSTRAP_XID, DelVec, FROZEN_XID, INVALID_XID, MvccSnapshot, PendDelIndex, PendDelRec,
    XidOracle, XidStatus, pack_tid, tid_block, tid_offset, xid_is_valid,
};
use sift_f2_manifest::{ColDeltaChain, SiftColDeltaEntryHdr};

/// PostgreSQL snapshot classification (`SnapshotType`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SnapshotKind {
    Mvcc,
    Dirty,
    SelfSnap,
    Any,
    Toast,
    HistoricMvcc,
}

/// Output populated by `SnapshotKind::Dirty` probes (`snap->xmin`/`xmax`/`speculativeToken`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirtySnapOut {
    pub xmin: u32,
    pub xmax: u32,
    pub speculative_token: u32,
}

/// Serializable Snapshot Isolation (SSI) predicate lock hook interface.
pub trait SsiHook {
    fn predicate_lock_relation(&mut self, rel_id: u32);
    fn predicate_lock_page(&mut self, rel_id: u32, vblock: u32);
    fn predicate_lock_tuple(&mut self, rel_id: u32, tid: u64);
    fn conflict_in(&mut self, rel_id: u32, tid: u64);
}

/// Zero-overhead no-op SSI hook.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoopSsiHook;

impl SsiHook for NoopSsiHook {
    fn predicate_lock_relation(&mut self, _rel_id: u32) {}
    fn predicate_lock_page(&mut self, _rel_id: u32, _vblock: u32) {}
    fn predicate_lock_tuple(&mut self, _rel_id: u32, _tid: u64) {}
    fn conflict_in(&mut self, _rel_id: u32, _tid: u64) {}
}

/// Recording SSI hook for behavioral & concurrency testing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordingSsiHook {
    pub rel_locks: Vec<u32>,
    pub page_locks: Vec<(u32, u32)>,
    pub tuple_locks: Vec<(u32, u64)>,
    pub conflicts: Vec<(u32, u64)>,
}

impl SsiHook for RecordingSsiHook {
    fn predicate_lock_relation(&mut self, rel_id: u32) {
        self.rel_locks.push(rel_id);
    }
    fn predicate_lock_page(&mut self, rel_id: u32, vblock: u32) {
        self.page_locks.push((rel_id, vblock));
    }
    fn predicate_lock_tuple(&mut self, rel_id: u32, tid: u64) {
        self.tuple_locks.push((rel_id, tid));
    }
    fn conflict_in(&mut self, rel_id: u32, tid: u64) {
        self.conflicts.push((rel_id, tid));
    }
}

/// Granule-level visibility metadata extracted from a granule or `RowBuf`.
#[derive(Clone, Debug)]
pub struct GranuleVisInput<'a> {
    pub granule_id: u32,
    pub nrows: u16,
    pub all_frozen: bool,
    pub single_xact: Option<u32>,
    pub tids: &'a [u64],
    pub xmins: &'a [u32],
    pub cmins: &'a [u32],
    pub delvec: Option<&'a DelVec>,
}

/// Per-statement XID status cache (`SiftXidCache`) + MVCC visibility evaluator (`SiftTblVis`).
#[derive(Clone, Debug)]
pub struct SiftTblVis {
    pub rel_id: u32,
    pub kind: SnapshotKind,
    pub snap: MvccSnapshot,
    pub snap_xmin: u64,
    pub serializable: bool,
    pub pd_epoch: u64,
    pub pd_cid: u32,
    xid_cache: HashMap<u32, XidStatus>,
}

impl SiftTblVis {
    /// Creates a new visibility context (`sift_tbl_f2_vis_begin`).
    pub fn new(rel_id: u32, kind: SnapshotKind, snap: MvccSnapshot, serializable: bool) -> Self {
        let snap_xmin = u64::from(snap.xmin);
        let pd_cid = snap.cur_cid;
        Self {
            rel_id,
            kind,
            snap,
            snap_xmin,
            serializable,
            pd_epoch: if kind == SnapshotKind::Mvcc { 1 } else { 0 },
            pd_cid,
            xid_cache: HashMap::new(),
        }
    }

    /// Cached XID status lookup against `oracle`.
    pub fn xid_status<O: XidOracle + ?Sized>(&mut self, xid: u32, oracle: &O) -> XidStatus {
        if !xid_is_valid(xid) || xid == FROZEN_XID || xid == BOOTSTRAP_XID {
            return XidStatus::Committed;
        }
        *self
            .xid_cache
            .entry(xid)
            .or_insert_with(|| oracle.status(xid))
    }

    fn xid_visible_for_snap<O: XidOracle + ?Sized>(
        &mut self,
        xid: u32,
        cid: u32,
        oracle: &O,
        is_insert: bool,
        dirty: Option<&mut DirtySnapOut>,
    ) -> bool {
        match self.kind {
            SnapshotKind::Any => is_insert,
            SnapshotKind::Toast => is_insert && self.xid_status(xid, oracle) != XidStatus::Aborted,
            SnapshotKind::SelfSnap => {
                xid == self.snap.cur_xid || self.xid_status(xid, oracle) == XidStatus::Committed
            }
            SnapshotKind::Dirty => {
                if xid == self.snap.cur_xid {
                    return true;
                }
                match self.xid_status(xid, oracle) {
                    XidStatus::Committed => true,
                    XidStatus::Aborted => false,
                    XidStatus::InProgress => {
                        if let Some(d) = dirty {
                            if is_insert {
                                d.xmin = xid;
                            } else {
                                d.xmax = xid;
                            }
                        }
                        is_insert
                    }
                }
            }
            SnapshotKind::Mvcc | SnapshotKind::HistoricMvcc => {
                if self.snap.cur_xid != INVALID_XID && xid == self.snap.cur_xid {
                    return cid < self.snap.cur_cid;
                }
                if xid >= self.snap.xmax {
                    return false;
                }
                if xid >= self.snap.xmin && self.snap.in_progress.contains(&xid) {
                    return false;
                }
                self.xid_status(xid, oracle) == XidStatus::Committed
            }
        }
    }

    /// Evaluates whether an insertion `(xmin, cmin)` is visible to this snapshot.
    pub fn insert_visible<O: XidOracle + ?Sized>(
        &mut self,
        xmin: u32,
        cmin: u32,
        oracle: &O,
        dirty: Option<&mut DirtySnapOut>,
    ) -> bool {
        if xmin == INVALID_XID || xmin == FROZEN_XID || xmin == BOOTSTRAP_XID {
            return true;
        }
        self.xid_visible_for_snap(xmin, cmin, oracle, true, dirty)
    }

    /// Evaluates whether a deletion `(xmax, cmax)` has taken effect for this snapshot.
    pub fn delete_effective<O: XidOracle + ?Sized>(
        &mut self,
        xmax: u32,
        cmax: u32,
        oracle: &O,
        dirty: Option<&mut DirtySnapOut>,
    ) -> bool {
        if !xid_is_valid(xmax) {
            return false;
        }
        self.xid_visible_for_snap(xmax, cmax, oracle, false, dirty)
    }

    /// Column delta visibility (`sift_tbl_f2_delta_visible`): same rule as row insert.
    pub fn delta_visible<O: XidOracle + ?Sized>(
        &mut self,
        xmin: u32,
        cid: u32,
        oracle: &O,
    ) -> bool {
        self.insert_visible(xmin, cid, oracle, None)
    }

    /// Vectorized insertion visibility over a granule (`sift_tbl_f2_vis_inserts`).
    /// Writes a 64-bit word selection bitmap into `sel` (resized to `nrows.div_ceil(64)`)
    /// and returns the number of visible rows.
    pub fn vis_inserts<O: XidOracle + ?Sized>(
        &mut self,
        input: &GranuleVisInput<'_>,
        oracle: &O,
        sel: &mut Vec<u64>,
    ) -> u16 {
        let nrows = usize::from(input.nrows);
        let nwords = nrows.div_ceil(64);
        sel.clear();
        sel.resize(nwords, 0);
        if nrows == 0 {
            return 0;
        }

        // Fast path: all-frozen or single-xact visible granule sets all bits in 64-bit words.
        if input.all_frozen || self.kind == SnapshotKind::Any {
            set_all_rows(sel, nrows);
            return input.nrows;
        }
        if let Some(sx) = input.single_xact
            && sx != self.snap.cur_xid
        {
            if self.insert_visible(sx, 0, oracle, None) {
                set_all_rows(sel, nrows);
                return input.nrows;
            }
            return 0;
        }

        let mut count = 0u16;
        for r in 0..nrows {
            let xmin = input.xmins.get(r).copied().unwrap_or(FROZEN_XID);
            let cmin = input.cmins.get(r).copied().unwrap_or(0);
            if self.insert_visible(xmin, cmin, oracle, None) {
                sel[r / 64] |= 1u64 << (r % 64);
                count += 1;
            }
        }
        count
    }

    /// Counts rows excluded from `sel` whose inserter aborted (`sift_tbl_f2_vis_failed_inserts`).
    pub fn vis_failed_inserts<O: XidOracle + ?Sized>(
        &mut self,
        input: &GranuleVisInput<'_>,
        sel: &[u64],
        oracle: &O,
    ) -> u16 {
        let nrows = usize::from(input.nrows);
        let mut failed = 0u16;
        for r in 0..nrows {
            if (sel[r / 64] & (1u64 << (r % 64))) != 0 {
                continue;
            }
            let xmin = input.xmins.get(r).copied().unwrap_or(FROZEN_XID);
            if self.xid_status(xmin, oracle) == XidStatus::Aborted {
                failed += 1;
            }
        }
        failed
    }

    /// Vectorized delete filtering (`sift_tbl_f2_vis_deletes`): clears rows in `sel`
    /// deleted by either the part's `DelVec` or the partition's `PendDelIndex`.
    pub fn vis_deletes<O: XidOracle + ?Sized>(
        &mut self,
        input: &GranuleVisInput<'_>,
        pdel: Option<&PendDelIndex>,
        oracle: &O,
        sel: &mut [u64],
    ) -> u16 {
        if matches!(self.kind, SnapshotKind::Any | SnapshotKind::Toast) {
            return count_bits(sel);
        }
        let nrows = usize::from(input.nrows);
        let mut live = 0u16;

        for (widx, word) in sel.iter_mut().enumerate() {
            let mut bits = *word;
            let mut out = 0u64;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                let r = widx * 64 + tz;
                bits &= bits - 1;
                if r >= nrows {
                    break;
                }
                let mut dead = false;
                if let Some(dv) = input.delvec
                    && let Some(xm) = dv.granule(input.granule_id).and_then(|g| g.find(r as u16))
                    && (xm.is_settled() || self.delete_effective(xm.xmax, xm.cmax, oracle, None))
                {
                    dead = true;
                }
                if !dead
                    && let Some(pd) = pdel
                    && let Some(&tid) = input.tids.get(r)
                    && pd.contains(tid)
                {
                    dead = true;
                }
                if !dead {
                    out |= 1u64 << tz;
                    live += 1;
                }
            }
            *word = out;
        }
        live
    }

    /// Combined vectorized granule visibility (`sift_tbl_f2_vis_granule`).
    pub fn vis_granule<O: XidOracle + ?Sized>(
        &mut self,
        input: &GranuleVisInput<'_>,
        pdel: Option<&PendDelIndex>,
        oracle: &O,
        sel: &mut Vec<u64>,
    ) -> u16 {
        let n_ins = self.vis_inserts(input, oracle, sel);
        if n_ins == 0 {
            return 0;
        }
        self.vis_deletes(input, pdel, oracle, sel)
    }

    /// Single-row point visibility (`sift_tbl_f2_vis_point`) with optional SSI hook.
    pub fn vis_point<O: XidOracle + ?Sized, S: SsiHook + ?Sized>(
        &mut self,
        input: &GranuleVisInput<'_>,
        row: u16,
        pdel: Option<&PendDelIndex>,
        oracle: &O,
        ssi: &mut S,
        dirty: Option<&mut DirtySnapOut>,
    ) -> bool {
        let r = usize::from(row);
        if r >= usize::from(input.nrows) {
            return false;
        }
        let tid = input.tids.get(r).copied().unwrap_or(0);
        if self.serializable && tid != 0 {
            ssi.predicate_lock_tuple(self.rel_id, tid);
        }
        let mut dirty_local = DirtySnapOut::default();
        let xmin = if input.all_frozen {
            FROZEN_XID
        } else {
            input.xmins.get(r).copied().unwrap_or(FROZEN_XID)
        };
        let cmin = input.cmins.get(r).copied().unwrap_or(0);
        let ins_ok = self.insert_visible(xmin, cmin, oracle, Some(&mut dirty_local));
        if !ins_ok {
            if let Some(d) = dirty {
                *d = dirty_local;
            }
            return false;
        }
        if !matches!(self.kind, SnapshotKind::Any | SnapshotKind::Toast) {
            if let Some(dv) = input.delvec
                && let Some(xm) = dv.granule(input.granule_id).and_then(|g| g.find(row))
            {
                let dead = xm.is_settled()
                    || self.delete_effective(xm.xmax, xm.cmax, oracle, Some(&mut dirty_local));
                if dead {
                    if let Some(d) = dirty {
                        *d = dirty_local;
                    }
                    return false;
                }
            }
            if let Some(pd) = pdel
                && pd.contains(tid)
            {
                if let Some(d) = dirty {
                    *d = dirty_local;
                }
                return false;
            }
        }
        if let Some(d) = dirty {
            *d = dirty_local;
        }
        true
    }

    /// Dirty-snapshot visibility for one row of a scan (`sift_tbl_f2_vis_scan_dirty_row`),
    /// returning `(visible, dirty_out)` and invoking `relocate` if manifest skew occurred.
    pub fn vis_scan_dirty_row<O, S, F>(
        &mut self,
        input: &GranuleVisInput<'_>,
        row: u16,
        pdel: Option<&PendDelIndex>,
        manifest_skewed: bool,
        oracle: &O,
        ssi: &mut S,
        mut relocate: F,
    ) -> (bool, DirtySnapOut)
    where
        O: XidOracle + ?Sized,
        S: SsiHook + ?Sized,
        F: FnMut(u64) -> Option<(bool, DirtySnapOut)>,
    {
        if manifest_skewed {
            let tid = input.tids.get(usize::from(row)).copied().unwrap_or(0);
            if let Some(res) = relocate(tid) {
                return res;
            }
        }
        let mut out = DirtySnapOut::default();
        let vis = self.vis_point(input, row, pdel, oracle, ssi, Some(&mut out));
        (vis, out)
    }

    /// Pending-delete probe for `tid` inside `pdel` (`sift_tbl_f2_pending_dead`).
    pub fn pending_dead_in_index(&self, pdel: &PendDelIndex, tid: u64) -> bool {
        pdel.contains(tid)
    }

    /// BM25 `filter_page`: clears offsets from `offmask` for virtual block `vblock`
    /// that are not visible to this snapshot (`sift_tbl_f2_filter_page`).
    ///
    /// `lookup(tid)` resolves a row's `(xmin, cmin, del_xmax)` if the row exists.
    pub fn filter_page<O, F>(
        &mut self,
        vblock: u32,
        offmask: &mut [u64],
        pdel: Option<&PendDelIndex>,
        oracle: &O,
        mut lookup: F,
    ) -> usize
    where
        O: XidOracle + ?Sized,
        F: FnMut(u64) -> Option<(u32, u32, Option<u32>)>,
    {
        let mut surviving = 0usize;
        for (widx, word) in offmask.iter_mut().enumerate() {
            let mut bits = *word;
            let mut out = 0u64;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                let off = (widx * 64 + tz) as u16;
                bits &= bits - 1;
                if off == 0 {
                    continue;
                }
                let tid = pack_tid(vblock, off);
                let Some((xmin, cmin, dv_xmax)) = lookup(tid) else {
                    continue;
                };
                if !self.insert_visible(xmin, cmin, oracle, None) {
                    continue;
                }
                if let Some(xmax) = dv_xmax
                    && self.delete_effective(xmax, 0, oracle, None)
                {
                    continue;
                }
                if let Some(pd) = pdel
                    && pd.contains(tid)
                {
                    continue;
                }
                out |= 1u64 << tz;
                surviving += 1;
            }
            *word = out;
        }
        surviving
    }

    /// Registers a relation-wide SSI predicate lock when serializable.
    pub fn predicate_scan<S: SsiHook + ?Sized>(&self, ssi: &mut S) {
        if self.serializable {
            ssi.predicate_lock_relation(self.rel_id);
        }
    }

    /// Registers a point-level SSI predicate lock when serializable.
    pub fn predicate_point<S: SsiHook + ?Sized>(&self, tid: u64, ssi: &mut S) {
        if self.serializable {
            ssi.predicate_lock_page(self.rel_id, tid_block(tid));
            ssi.predicate_lock_tuple(self.rel_id, tid);
        }
    }
}

#[inline]
fn set_all_rows(sel: &mut [u64], nrows: usize) {
    sel.fill(u64::MAX);
    let rem = nrows % 64;
    if rem != 0
        && let Some(last) = sel.last_mut()
    {
        *last = (1u64 << rem) - 1;
    }
}

#[inline]
fn count_bits(sel: &[u64]) -> u16 {
    sel.iter().map(|w| w.count_ones() as u16).sum()
}

// ---------------------------------------------------------------------------
// Update / HOT Chain Caches (`src/table/f2/chain_cache.{h,c}`)
// ---------------------------------------------------------------------------

/// Indexed pending-delete log for one partition (`SiftPendDelLog`).
#[derive(Clone, Debug, Default)]
pub struct PendDelLog {
    pub part_id: u64,
    pub captured_version: u64,
    pub head_lsn: u64,
    pub checked_epoch: u64,
    pub recs: Vec<PendDelRec>,
    /// Linked list per TID: `newest[tid]` -> index into `recs`; `prev[i]` -> earlier index.
    newest: HashMap<u64, usize>,
    prev: Vec<Option<usize>>,
}

impl PendDelLog {
    /// Builds a per-TID reverse-linked chain from `recs` (oldest to newest).
    pub fn build(
        part_id: u64,
        captured_version: u64,
        head_lsn: u64,
        checked_epoch: u64,
        recs: Vec<PendDelRec>,
    ) -> Self {
        let mut newest = HashMap::with_capacity(recs.len());
        let mut prev = vec![None; recs.len()];
        for (i, r) in recs.iter().enumerate() {
            if r.is_succ() {
                continue;
            }
            let tid = r.raw_tid();
            if let Some(old) = newest.insert(tid, i) {
                prev[i] = Some(old);
            }
        }
        Self {
            part_id,
            captured_version,
            head_lsn,
            checked_epoch,
            recs,
            newest,
            prev,
        }
    }

    pub fn newest_of(&self, tid: u64) -> Option<usize> {
        self.newest.get(&tid).copied()
    }

    pub fn prev_of(&self, idx: usize) -> Option<usize> {
        self.prev.get(idx).copied().flatten()
    }

    pub fn record(&self, idx: usize) -> Option<&PendDelRec> {
        self.recs.get(idx)
    }

    pub fn len(&self) -> usize {
        self.recs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recs.is_empty()
    }
}

/// Indexed column-delta log for one partition (`SiftColDeltaLog`).
#[derive(Clone, Debug, Default)]
pub struct ColDeltaLog {
    pub part_id: u64,
    pub appends: u64,
    pub headers: Vec<SiftColDeltaEntryHdr>,
    newest: HashMap<u64, usize>,
    prev: Vec<Option<usize>>,
}

impl ColDeltaLog {
    pub fn from_chain(part_id: u64, appends: u64, chain: &ColDeltaChain) -> Self {
        let mut headers = Vec::new();
        for p in &chain.pages {
            for r in &p.records {
                headers.push(r.hdr);
            }
        }
        let mut newest = HashMap::with_capacity(headers.len());
        let mut prev = vec![None; headers.len()];
        for (i, h) in headers.iter().enumerate() {
            let tid = h.tid();
            if let Some(old) = newest.insert(tid, i) {
                prev[i] = Some(old);
            }
        }
        Self {
            part_id,
            appends,
            headers,
            newest,
            prev,
        }
    }

    pub fn newest_of(&self, tid: u64) -> Option<usize> {
        self.newest.get(&tid).copied()
    }

    pub fn prev_of(&self, idx: usize) -> Option<usize> {
        self.prev.get(idx).copied().flatten()
    }

    pub fn header(&self, idx: usize) -> Option<&SiftColDeltaEntryHdr> {
        self.headers.get(idx)
    }

    /// Collects all `(xmin, cid)` delta writers for `tid` in chronological order.
    pub fn writers_of(&self, tid: u64) -> Vec<(u32, u32)> {
        let mut chain = Vec::new();
        let mut cur = self.newest_of(tid);
        while let Some(i) = cur {
            let h = self.headers[i];
            chain.push((h.xmin, h.cid));
            cur = self.prev_of(i);
        }
        chain.reverse();
        chain
    }
}

/// Bounded LRU cache of `PendDelLog` and `ColDeltaLog` instances (`chain_cache.c`).
#[derive(Debug)]
pub struct ChainCache {
    cap: usize,
    pdel: HashMap<u64, Arc<PendDelLog>>,
    pdel_lru: VecDeque<u64>,
    cdelta: HashMap<u64, Arc<ColDeltaLog>>,
    cdelta_lru: VecDeque<u64>,
    pub pages_read: u64,
}

impl ChainCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            pdel: HashMap::new(),
            pdel_lru: VecDeque::new(),
            cdelta: HashMap::new(),
            cdelta_lru: VecDeque::new(),
            pages_read: 0,
        }
    }

    /// Returns a cached `PendDelLog` if valid for `(captured_version, head_lsn, epoch)`.
    pub fn get_pdel(
        &mut self,
        part_id: u64,
        captured_version: u64,
        head_lsn: u64,
        epoch: u64,
    ) -> Option<Arc<PendDelLog>> {
        let entry = self.pdel.get(&part_id)?;
        let valid = (epoch != 0 && entry.checked_epoch == epoch)
            || (entry.captured_version == captured_version && entry.head_lsn == head_lsn);
        if !valid {
            return None;
        }
        let cloned = Arc::clone(entry);
        touch_lru(&mut self.pdel_lru, part_id);
        Some(cloned)
    }

    pub fn put_pdel(&mut self, log: PendDelLog) -> Arc<PendDelLog> {
        let key = log.part_id;
        put_lru_cached(&mut self.pdel, &mut self.pdel_lru, self.cap, key, log)
    }

    /// Returns a cached `ColDeltaLog` if valid for `appends`.
    pub fn get_col_delta(&mut self, part_id: u64, appends: u64) -> Option<Arc<ColDeltaLog>> {
        let entry = self.cdelta.get(&part_id)?;
        if entry.appends != appends {
            return None;
        }
        let cloned = Arc::clone(entry);
        touch_lru(&mut self.cdelta_lru, part_id);
        Some(cloned)
    }

    pub fn put_col_delta(&mut self, log: ColDeltaLog, pages: u64) -> Arc<ColDeltaLog> {
        self.pages_read = self.pages_read.saturating_add(pages);
        let key = log.part_id;
        put_lru_cached(&mut self.cdelta, &mut self.cdelta_lru, self.cap, key, log)
    }

    pub fn invalidate_partition(&mut self, part_id: u64) {
        self.pdel.remove(&part_id);
        self.pdel_lru.retain(|&k| k != part_id);
        self.cdelta.remove(&part_id);
        self.cdelta_lru.retain(|&k| k != part_id);
    }

    pub fn clear(&mut self) {
        self.pdel.clear();
        self.pdel_lru.clear();
        self.cdelta.clear();
        self.cdelta_lru.clear();
    }
}

fn put_lru_cached<V>(
    map: &mut HashMap<u64, Arc<V>>,
    lru: &mut VecDeque<u64>,
    cap: usize,
    key: u64,
    val: V,
) -> Arc<V> {
    let arc = Arc::new(val);
    crate::scan::insert_lru(map, lru, cap, key, Arc::clone(&arc));
    arc
}

fn touch_lru(lru: &mut VecDeque<u64>, key: u64) {
    lru.retain(|&k| k != key);
    lru.push_back(key);
}

/// Convenience helper: extract `(vblock, offset)` from packed TID.
#[inline]
pub const fn unpack_tid(tid: u64) -> (u32, u16) {
    (tid_block(tid), tid_offset(tid))
}
