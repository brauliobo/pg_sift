use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use crate::amscan::core::unordered_batch_impl;
use crate::amscan::ord_merge::{OrdEntry, OrdMerge, OrdSpec};
use crate::amscan::pg::{OrdSort, OrdTuples, PairKey, ord_heap_key_pg_try};
use crate::amscan::{
    ColScanOpaqueC, SIFT_GORD_CHECK, SIFT_GORD_DEAD, SIFT_GORD_UNKNOWN, SiftOrdBoundC, key_to_tid_d,
    ord_check_open_pg_try, ord_index_rel, ord_open_heap_first_pg_try, ord_snapshot, ord_spill_visit, ord_want_itup,
    ord_work_mem_kb, tid_to_key_d,
};
use crate::common::{allocset_create, regrow_huge_in};
use crate::scan::ggroups_gfree::{SiftColGroupsC, sift_rs_col_gorder_groups_next, sift_rs_col_gorder_groups_open};
use crate::scan::source::{sift_rs_col_close, sift_rs_col_open};
use crate::scan::{GOrdPairC, SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, bit_test};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::HostIndexScan;
use sift_abi::HostMemCtx;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox, TempFile};
use sift_pg_base::zero::FromZeros;
const ORD_ROWS: u32 = 1 << 28;
/// A row of an ordered scan that the sources give in no order.
#[derive(Copy, Clone, Eq, PartialEq, PartialOrd, Ord)]
pub(super) struct OrdRow {
    pub g: i64,
    pub knull: bool,
    pub k: i64,
    pub tid: u64,
}
/// An array in a memory context that may grow past 1 GB.
struct OrdBuf<T> {
    chunk: NonNull<T>,
    filled: usize,
    room: usize,
}
impl<T: Copy> OrdBuf<T> {
    const fn new() -> Self {
        Self { chunk: NonNull::dangling(), filled: 0, room: 0 }
    }
    /// # Safety
    /// `cx` is the context of the earlier calls, and lives as long as this array is used.
    unsafe fn grow(&mut self, cx: *mut HostMemCtx, room: usize) -> Result<(), SiftError> {
        let cur = if self.room == 0 { ptr::null_mut() } else { self.chunk.as_ptr().cast() };
        // SAFETY: `cur` is the chunk of this array.
        let raw = unsafe { regrow_huge_in(cx, cur, room * size_of::<T>())? };
        self.chunk = NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("null host allocation"))?;
        self.room = room;
        Ok(())
    }
    fn push(&mut self, value: T) {
        assert!(self.filled < self.room);
        // SAFETY: the slot is inside the chunk.
        unsafe { self.chunk.add(self.filled).write(value) };
        self.filled += 1;
    }
    fn as_slice(&self) -> &[T] {
        // SAFETY: the first `len` values are written.
        unsafe { NonNull::slice_from_raw_parts(self.chunk, self.filled).as_ref() }
    }
    fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: as above, borrowed exclusively.
        unsafe { NonNull::slice_from_raw_parts(self.chunk, self.filled).as_mut() }
    }
    /// Gives the chunk back.
    fn free(&mut self) {
        if self.room > 0 {
            // SAFETY: this array owns its chunk.
            unsafe { crate::common::pg_free(self.chunk.as_ptr()) };
            *self = Self::new();
        }
    }
}
/// A returned row, kept for a restore.
#[derive(Copy, Clone)]
struct OrdMark {
    g: i64,
    key: i64,
    isnull: bool,
    tid: CItemPointerData,
}
const MARK_BYTES: usize = 23;
impl OrdMark {
    fn encode(&self) -> [u8; MARK_BYTES] {
        let mut out = [0; MARK_BYTES];
        out[..8].copy_from_slice(&self.g.to_ne_bytes());
        out[8..16].copy_from_slice(&self.key.to_ne_bytes());
        out[16] = u8::from(self.isnull);
        out[17..].copy_from_slice(&tid_to_key_d(&self.tid).to_ne_bytes()[..6]);
        out
    }
    fn decode(bytes: &[u8; MARK_BYTES]) -> Self {
        let word = |at: usize, len: usize| {
            let mut w = [0; 8];
            w[..len].copy_from_slice(&bytes[at..at + len]);
            u64::from_ne_bytes(w)
        };
        Self { g: word(0, 8) as i64, key: word(8, 8) as i64, isnull: bytes[16] != 0, tid: key_to_tid_d(word(17, 6)) }
    }
}
/// The rows since the mark, in memory or, past the budget, in a temporary file.
struct Marks {
    mem: OrdBuf<OrdMark>,
    file: Option<TempFile<'static>>,
    base: u64,
    count: usize,
    replay: usize,
    marked: bool,
}
impl Marks {
    fn seek_to(file: &mut TempFile<'static>, at: u64) -> Result<(), SiftError> {
        file.seek((at as usize * MARK_BYTES) as i64)
    }
    /// # Safety
    /// `cx` lives as long as the marks.
    unsafe fn remember(&mut self, cx: McxtRef<'static>, mark: OrdMark) -> Result<(), SiftError> {
        if self.file.is_none() && self.count >= self.mem.room {
            let cap = (self.mem.room * 2).max(64);
            if cap * size_of::<OrdMark>() > ord_budget() {
                let mut file = TempFile::create(cx)?;
                for (at, mark) in self.mem.as_slice().iter().enumerate() {
                    Self::seek_to(&mut file, at as u64)?;
                    file.write(&mark.encode())?;
                }
                self.mem.free();
                self.file = Some(file);
                self.base = 0;
            } else {
                // SAFETY: forwarded from the caller.
                unsafe { self.mem.grow(cx.as_ptr(), cap)? };
            }
        }
        match &mut self.file {
            Some(file) => {
                Self::seek_to(file, self.base + self.count as u64)?;
                file.write(&mark.encode())?;
            }
            None => self.mem.push(mark),
        }
        self.count += 1;
        self.replay = self.count;
        Ok(())
    }
    /// The next row to give again after a restore.
    fn again(&mut self) -> Result<Option<OrdMark>, SiftError> {
        if !self.marked || self.replay >= self.count {
            return Ok(None);
        }
        let at = self.replay;
        self.replay += 1;
        let Some(file) = &mut self.file else { return Ok(Some(self.mem.as_slice()[at])) };
        let mut bytes = [0; MARK_BYTES];
        Self::seek_to(file, self.base + at as u64)?;
        file.read_exact(&mut bytes)?;
        Ok(Some(OrdMark::decode(&bytes)))
    }
    fn mark(&mut self) {
        if self.file.is_some() {
            self.base = if self.count == self.replay { 0 } else { self.base + self.replay as u64 };
        } else if self.replay > 0 {
            self.mem.as_mut_slice().copy_within(self.replay.., 0);
            self.mem.filled -= self.replay;
        }
        self.count -= self.replay;
        self.replay = 0;
        self.marked = true;
    }
}
/// The rows of a scan whose sources keep no order, from the two runs of NULLs and values.
#[derive(Default)]
struct OrderedRuns {
    run: c_int,
    nulls: bool,
    left: usize,
}
/// An index scan in the order of the first column, or of the first and the second.
pub(crate) struct OrdScan {
    cx: McxtRef<'static>,
    src: NonNull<SiftColSourceC>,
    /// Lives in `cx`, or in `groups` for a pair scan.
    merge: Option<NonNull<OrdMerge<'static>>>,
    desc: bool,
    pair: bool,
    pairs: OrdBuf<GOrdPairC>,
    nulls: OrdBuf<u64>,
    rows: OrdBuf<OrdRow>,
    sort: Option<OrdSort>,
    tuples: OrdTuples,
    runs: OrderedRuns,
    idx: usize,
    ahead: Option<(OrdEntry, c_int)>,
    marks: Marks,
    gleaf: c_int,
    kleaf: c_int,
    gcur: i64,
    cursor: *mut SiftColGroupsC,
    bygroup: bool,
    groups: [*mut HostMemCtx; 2],
    gsel: usize,
    bad: bool,
}
#[inline]
fn ord_budget() -> usize {
    ord_work_mem_kb().saturating_mul(1024).min(4usize << 30)
}
impl OrdScan {
    fn held(&self) -> usize {
        self.pairs.room * size_of::<GOrdPairC>()
            + self.nulls.room * size_of::<u64>()
            + self.rows.room * size_of::<OrdRow>()
    }
    /// Makes room in one of the arrays, or moves all of them into a sort when the budget is spent.
    fn room<T: Copy>(&mut self, buf: fn(&mut Self) -> &mut OrdBuf<T>) -> Result<bool, SiftError> {
        let (len, cap) = {
            let b = buf(self);
            (b.filled, b.room)
        };
        if len < cap {
            return Ok(true);
        }
        let grown = (cap * 2).max(1024);
        let budget = ord_budget();
        let limit = (budget / 2).min(budget.saturating_sub(64 * 1024));
        if self.held() + (grown - cap) * size_of::<T>() > limit {
            self.spill()?;
            return Ok(false);
        }
        let cx = self.cx.as_ptr();
        // SAFETY: the arrays live with the scan, in its context.
        unsafe { buf(self).grow(cx, grown)? };
        Ok(true)
    }
    fn spill(&mut self) -> Result<(), SiftError> {
        ord_spill_visit();
        let mem_kb = ord_work_mem_kb().saturating_sub(self.held() / 1024);
        let mut sort = OrdSort::begin(self.cx, self.desc, self.pair, mem_kb)?;
        for p in self.pairs.as_slice() {
            sort.put(OrdRow { g: 0, knull: false, k: p.key, tid: p.tid })?;
        }
        for &tid in self.nulls.as_slice() {
            sort.put(OrdRow { g: 0, knull: true, k: 0, tid })?;
        }
        for &row in self.rows.as_slice() {
            sort.put(row)?;
        }
        self.sort = Some(sort);
        self.pairs.free();
        self.nulls.free();
        self.rows.free();
        Ok(())
    }
    fn add(&mut self, row: OrdRow) -> Result<(), SiftError> {
        if self.sort.is_none() {
            if self.pair {
                if self.room(|o| &mut o.rows)? {
                    self.rows.push(row);
                    return Ok(());
                }
            } else if row.knull {
                if self.room(|o| &mut o.nulls)? {
                    self.nulls.push(row.tid);
                    return Ok(());
                }
            } else if self.room(|o| &mut o.pairs)? {
                self.pairs.push(GOrdPairC { key: row.k, tid: row.tid });
                return Ok(());
            }
        }
        self.sort.as_mut().ok_or_else(|| SiftError::invariant("an ordered scan without its sort"))?.put(row)
    }
    /// Reads every row of the sources and sorts them.
    unsafe fn sort_all(&mut self, scan: &HostIndexScan, so: &mut ColScanOpaqueC) -> Result<(), SiftError> {
        // SAFETY: the batch is read before the next one replaces it.
        while let Some(batch) = unsafe { unordered_batch_impl(scan, so, self.pair)? } {
            for (r, tid) in batch.tids.iter().enumerate() {
                let tid = tid_to_key_d(tid);
                let (values, isnull) = batch.second.unwrap_or((batch.vals, batch.nulls));
                // SAFETY: the bitmap has a bit for each row of the batch.
                let knull = isnull.is_some_and(|n| unsafe { bit_test(n.as_ptr(), r as u32) });
                let g = if self.pair { batch.vals[r] } else { 0 };
                self.add(OrdRow { g, knull, k: values[r], tid })?;
            }
        }
        if let Some(sort) = &mut self.sort {
            sort.perform()?;
        } else if self.pair {
            sift_host::sort::sort_unstable(self.rows.as_mut_slice());
            self.runs.left = self.rows.filled;
        } else {
            sift_host::sort::sort_unstable(self.pairs.as_mut_slice());
        }
        self.idx = if self.desc { self.runs.left.wrapping_sub(1) } else { 0 };
        Ok(())
    }
    fn merge(&mut self) -> Option<&mut OrdMerge<'static>> {
        // SAFETY: the context of the merge is reset only after the pointer is replaced.
        self.merge.map(|mut m| unsafe { m.as_mut() })
    }
    unsafe fn next_group(&mut self) -> Result<bool, SiftError> {
        let prev = self.merge.take();
        self.ahead = None;
        let mut found = false;
        if !self.cursor.is_null() {
            // SAFETY: the cursor is open.
            unsafe { host_result!(sift_rs_col_gorder_groups_next(self.cursor, &mut self.gcur, &mut found))? };
        }
        // SAFETY: both group contexts are live, and the merge in the reset one is no longer referenced.
        unsafe {
            if !found {
                sift_r3_mcxt_reset(self.groups[self.gsel]);
                return Ok(false);
            }
        }
        let mut b = <SiftOrdBoundC as FromZeros>::new_zeroed();
        b.npin = 1;
        b.pinleaf[0] = self.gleaf;
        b.pinval[0] = self.gcur;
        self.gsel ^= 1;
        let spec = OrdSpec { leaf: self.kleaf, rows: ORD_ROWS, desc: self.desc, nulls_first: self.desc, collid: 0 };
        // SAFETY: the source closes after the scan drops its merge, and the previous merge is in the other context.
        let next = unsafe {
            let prev = prev.map(|mut p| p.as_mut());
            let cx = sift_pg_base::pg::context(self.groups[self.gsel]);
            let next = OrdMerge::open(prev, self.src.as_mut(), &spec, Some(&b), cx)?;
            sift_r3_mcxt_reset(self.groups[self.gsel ^ 1]);
            next
        };
        let Some(g) = next.filter(|g| g.grouped() == self.gleaf && !g.ends() && !g.compact()) else {
            self.bad = true;
            return Ok(false);
        };
        self.merge = Some(NonNull::from(g));
        Ok(true)
    }
    unsafe fn open_pair(&mut self, scan: &HostIndexScan, so: &mut ColScanOpaqueC) -> Result<(), SiftError> {
        for cx in &mut self.groups {
            *cx = allocset_create(self.cx.as_ptr(), c"sift_col ordered groups")?;
        }
        let only = match self.tuples.pair_key(scan)? {
            PairKey::Null => {
                self.bygroup = true;
                return Ok(());
            }
            PairKey::All => None,
            PairKey::Value(v) => Some(v),
        };
        // SAFETY: the source and the context outlive the cursor.
        unsafe {
            host_result!(sift_rs_col_gorder_groups_open(
                self.src.as_mut(),
                self.gleaf,
                self.kleaf,
                only.as_ref().map_or(ptr::null(), ptr::from_ref),
                self.desc,
                self.cx,
                &mut self.cursor
            ))?;
        }
        if !self.cursor.is_null() {
            self.bygroup = true;
            // SAFETY: the cursor is open.
            unsafe { self.next_group()? };
            if !self.bad {
                return Ok(());
            }
            self.cursor = ptr::null_mut();
            self.bygroup = false;
            self.bad = false;
        }
        // SAFETY: forwarded from the caller.
        unsafe { self.sort_all(scan, so) }
    }
    /// Opens the scan and hangs it on `so`.
    unsafe fn open(scan: &HostIndexScan, so: &mut ColScanOpaqueC, desc: bool) -> Result<(), SiftError> {
        // SAFETY: `so` is the state of `scan`.
        unsafe { ord_open_heap_first_pg_try(scan, so)? };
        let cx = allocset_create(so.cxt, c"sift_col ordered scan")?;
        // SAFETY: the context is deleted by `ordered_end_impl`, after the scan that borrows it.
        let cx = unsafe { sift_pg_base::pg::context(cx) };
        // SAFETY: the tuples and the source stay in this context.
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
        // SAFETY: the context is current.
        let tuples = unsafe { OrdTuples::form(scan, so.ordpair)? };
        let mut src: *mut SiftColSourceC = ptr::null_mut();
        let heap = so.heap()?;
        // SAFETY: the arguments live through the call, which writes the source to `src`.
        unsafe {
            call_host(|err| {
                sift_rs_col_open(crate::scan::source::ops::SiftRsColOpenArgs {
                    heap,
                    index: ord_index_rel(scan),
                    snapshot: ptr::from_ref(ord_snapshot(scan)).cast_mut(),
                    mcxt: cx.as_ptr(),
                    flags: SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS,
                    view: ptr::null(),
                    keys: ptr::null(),
                    out: (&raw mut src).cast(),
                    err,
                })
            })?;
        }
        let src = NonNull::new(src).ok_or_else(|| SiftError::invariant("an ordered scan without a source"))?;
        let scan_state = Self {
            cx,
            src,
            merge: None,
            desc,
            pair: so.ordpair,
            pairs: OrdBuf::new(),
            nulls: OrdBuf::new(),
            rows: OrdBuf::new(),
            sort: None,
            tuples,
            runs: OrderedRuns::default(),
            idx: 0,
            ahead: None,
            marks: Marks { mem: OrdBuf::new(), file: None, base: 0, count: 0, replay: 0, marked: false },
            gleaf: 0,
            kleaf: 0,
            gcur: 0,
            cursor: ptr::null_mut(),
            bygroup: false,
            groups: [ptr::null_mut(); 2],
            gsel: 0,
            bad: false,
        };
        // SAFETY: `so.cxt` holds the scan state until `ordered_end_impl` drops it.
        let held = unsafe { sift_pg_base::pg::context(so.cxt) }.boxed(scan_state)?.into_raw();
        so.ord = NonNull::new(held);
        // SAFETY: the box was just made, and `so.ord` is its only other holder.
        let o = unsafe { &mut *held };
        // SAFETY: `first` maps the key columns to their leaves.
        let leaf = |at: usize| unsafe { *so.first.add(at) };
        if o.pair {
            (o.gleaf, o.kleaf) = (leaf(1), leaf(2));
            // SAFETY: forwarded from the caller.
            return unsafe { o.open_pair(scan, so) };
        }
        let spec = OrdSpec { leaf: leaf(1), rows: ORD_ROWS, desc, nulls_first: desc, collid: 0 };
        // SAFETY: the source closes after the scan drops its merge.
        let merge = unsafe { OrdMerge::open(None, o.src.as_mut(), &spec, None, cx)? };
        o.merge = merge.filter(|g| !g.ends() && !g.compact()).map(NonNull::from);
        Ok(())
    }
    fn give(&mut self, scan: &HostIndexScan, key: i64, isnull: bool, tid: CItemPointerData) -> Result<(), SiftError> {
        if self.marks.marked {
            // SAFETY: the marks live with the scan.
            unsafe { self.marks.remember(self.cx, OrdMark { g: self.gcur, key, isnull, tid })? };
        }
        self.tuples.fill(scan, self.gcur, key, isnull, &tid);
        Ok(())
    }
    /// The next entry of the merge, with what its source knows of it.
    unsafe fn next_entry(&mut self) -> Result<Option<(OrdEntry, c_int)>, SiftError> {
        if let Some(ahead) = self.ahead.take() {
            return Ok(Some(ahead));
        }
        loop {
            if let Some(g) = self.merge()
                && let Some(entry) = g.next()?
            {
                return Ok(Some((entry, g.state(&entry.tid)?)));
            }
            // SAFETY: forwarded from the caller.
            if !self.pair || !unsafe { self.next_group()? } {
                return Ok(None);
            }
        }
    }
    unsafe fn next(&mut self, scan: &HostIndexScan, so: &mut ColScanOpaqueC) -> Result<bool, SiftError> {
        if let Some(sort) = &mut self.sort {
            let Some(row) = sort.next()? else { return Ok(false) };
            self.gcur = row.g;
            self.give(scan, row.k, row.knull, key_to_tid_d(row.tid))?;
            return Ok(true);
        }
        let step = |at: usize, desc: bool| if desc { at.wrapping_sub(1) } else { at + 1 };
        if self.pair && !self.bygroup {
            if self.runs.left == 0 {
                return Ok(false);
            }
            self.runs.left -= 1;
            let r = self.rows.as_slice()[self.idx];
            self.idx = step(self.idx, self.desc);
            self.gcur = r.g;
            self.give(scan, r.k, r.knull, key_to_tid_d(r.tid))?;
            return Ok(true);
        }
        if !self.pair && self.merge.is_none() {
            while self.runs.left == 0 {
                let run = self.runs.run;
                self.runs.run += 1;
                if run >= 2 {
                    return Ok(false);
                }
                self.runs.nulls = (run == 0) == self.desc;
                self.runs.left = if self.runs.nulls { self.nulls.filled } else { self.pairs.filled };
                self.idx = if self.desc { self.runs.left.wrapping_sub(1) } else { 0 };
            }
            self.runs.left -= 1;
            let (key, isnull, tid) = if self.runs.nulls {
                (0, true, self.nulls.as_slice()[self.idx])
            } else {
                let p = self.pairs.as_slice()[self.idx];
                (p.key, false, p.tid)
            };
            self.idx = step(self.idx, self.desc);
            self.give(scan, key, isnull, key_to_tid_d(tid))?;
            return Ok(true);
        }
        let want_itup = ord_want_itup(scan);
        loop {
            // SAFETY: forwarded from the caller.
            let Some((entry, mut state)) = (unsafe { self.next_entry()? }) else { return Ok(false) };
            let OrdEntry { key, isnull, tid, .. } = entry;
            if state == SIFT_GORD_DEAD {
                let Some(g) = self.merge() else { return Ok(false) };
                let ahead = match g.next()? {
                    Some(e) => Some((e, g.state(&e.tid)?)),
                    None => None,
                };
                let repeated = g.repeated();
                self.ahead = ahead;
                if !repeated {
                    continue;
                }
                if want_itup {
                    state = SIFT_GORD_UNKNOWN;
                }
            }
            if state == SIFT_GORD_UNKNOWN || (want_itup && state == SIFT_GORD_CHECK) {
                // SAFETY: `so` is the state of `scan`.
                let held = unsafe { ord_heap_key_pg_try(scan, so, &self.tuples, self.gcur, &tid)? };
                if held != Some((!isnull).then_some(key)) {
                    continue;
                }
            }
            self.give(scan, key, isnull, tid)?;
            return Ok(true);
        }
    }
}
pub(crate) unsafe fn ordered_next_impl(
    scan: &HostIndexScan,
    so: &mut ColScanOpaqueC,
    dir: c_int,
) -> Result<bool, SiftError> {
    let first = so.ord.is_none();
    if first {
        // SAFETY: `so` is the state of `scan`.
        unsafe {
            ord_check_open_pg_try(scan, so.ordpair)?;
            OrdScan::open(scan, so, dir < 0)?;
        }
    }
    let Some(mut held) = so.ord else { return Err(SiftError::invariant("an ordered scan without its state")) };
    // SAFETY: the state lives until `ordered_end_impl`.
    let o = unsafe { held.as_mut() };
    if first && o.merge.is_none() && !o.pair {
        // SAFETY: `so` is the state of `scan`.
        unsafe { o.sort_all(scan, so)? };
    }
    if let Some(m) = o.marks.again()? {
        o.tuples.fill(scan, m.g, m.key, m.isnull, &m.tid);
        return Ok(true);
    }
    // SAFETY: as above.
    unsafe { o.next(scan, so) }
}
pub(crate) unsafe fn ordered_end_impl(so: &mut ColScanOpaqueC) -> Result<(), SiftError> {
    let Some(held) = so.ord.take() else { return Ok(()) };
    // SAFETY: `open` made the box in `so.cxt`, and `so.ord` no longer holds it.
    let Some(mut o) = (unsafe { PgBox::from_raw(held.as_ptr()) }) else { return Ok(()) };
    if let Some(sort) = o.sort.take() {
        sort.end();
    }
    drop(o.marks.file.take());
    // SAFETY: the source and the context are the ones this scan opened, and nothing else refers to them.
    unsafe {
        so.dirty_rows += o.src.as_ref().cnt.dirty_rows as i64;
        host_result!(sift_rs_col_close(o.src.as_ptr().cast()))?;
        sift_r3_mcxt_delete(o.cx.as_ptr());
    }
    Ok(())
}
pub fn sift_col_ordered_type(oid: u32) -> bool {
    matches!(oid, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
/// Keeps the rows from the one returned last on, for a restore.
pub(crate) fn sift_col_ordered_mark(so: &mut ColScanOpaqueC) -> Result<(), SiftError> {
    ordered_state(so)?.marks.mark();
    Ok(())
}
pub(crate) fn sift_col_ordered_restore(so: &mut ColScanOpaqueC) -> Result<(), SiftError> {
    ordered_state(so)?.marks.replay = 0;
    Ok(())
}
fn ordered_state(so: &mut ColScanOpaqueC) -> Result<&mut OrdScan, SiftError> {
    // SAFETY: the state lives until `ordered_end_impl`, which takes it out of `so` first.
    so.ord.map(|mut o| unsafe { o.as_mut() }).ok_or_else(|| SiftError::invariant("no ordered scan to mark"))
}
