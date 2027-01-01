use crate::abi::ws::sift_r3_mcxt_delete;
use crate::amscan::core::unordered_batch_impl;
use crate::amscan::ord_merge::{OrdEntry, OrdMerge, OrdSpec};
use crate::amscan::pg::{OrdSort, OrdTuples, PairKey, ord_heap_key_pg_try};
use crate::amscan::{
    AmScan, SIFT_GORD_CHECK, SIFT_GORD_DEAD, SIFT_GORD_UNKNOWN, SiftOrdBoundC, key_to_tid_d, ord_check_open_pg_try,
    ord_index_rel, ord_open_heap_first_pg_try, ord_snapshot, ord_spill_visit, ord_want_itup, ord_work_mem_kb,
    tid_to_key_d,
};
use crate::common::{allocset_create, regrow_huge_in};
use crate::scan::ggroups_gfree::{SiftColGroupsC, sift_rs_col_gorder_groups_open};
use crate::scan::source::ColumnScanSource;
use crate::scan::{GOrdPairC, SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS};
use core::ffi::c_int;
use core::mem::{MaybeUninit, size_of};
use core::ptr::{self, NonNull};
use sift_abi::HostIndexScan;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox, PgMemCtx, PgSlice, TempFile, checked_array_bytes};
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
struct OrdBuf<'cx, T> {
    slots: Option<PgSlice<'cx, MaybeUninit<T>>>,
    len: usize,
}
impl<'cx, T: Copy> OrdBuf<'cx, T> {
    const fn new() -> Self {
        Self { slots: None, len: 0 }
    }
    fn capacity(&self) -> usize {
        self.slots.as_deref().map_or(0, <[MaybeUninit<T>]>::len)
    }
    fn bytes(&self) -> usize {
        self.capacity() * size_of::<T>()
    }
    fn push(
        &mut self,
        cx: McxtRef<'cx>,
        value: T,
        min: usize,
        available: impl FnOnce() -> usize,
    ) -> Result<bool, SiftError> {
        if self.len == self.capacity() {
            let cap = (self.len * 2).max(min);
            let bytes = checked_array_bytes::<T>(cap)?;
            if bytes - self.bytes() > available() {
                return Ok(false);
            }
            const { sift_pg_base::pg::mem::fits_palloc::<T>() };
            let old = self.slots.take();
            let len = core::mem::take(&mut self.len);
            // SAFETY: the only owner yielded the chunk. On allocation error the context reclaims it.
            let raw = unsafe { regrow_huge_in(Some(cx), old, bytes)?.into_raw().cast::<u8>() };
            self.len = len;
            let slots = ptr::slice_from_raw_parts_mut(raw.cast(), cap);
            // SAFETY: the allocation holds cap slots, including the initialized prefix.
            self.slots = unsafe { PgBox::from_raw(slots) };
        }
        let slots = self.slots.as_deref_mut().ok_or_else(|| SiftError::invariant("missing ordered scan allocation"))?;
        slots[self.len].write(value);
        self.len += 1;
        Ok(true)
    }
    fn values(&mut self) -> &mut [T] {
        let Some(slots) = self.slots.as_deref_mut() else { return &mut [] };
        let prefix = NonNull::from(&mut slots[..self.len]);
        // SAFETY: push writes each slot before extending this exclusive prefix.
        unsafe { NonNull::slice_from_raw_parts(prefix.cast(), self.len).as_mut() }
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
enum MarkRows<'cx> {
    Memory(OrdBuf<'cx, OrdMark>),
    Spill(TempFile<'cx>),
}
struct Marks<'cx> {
    rows: MarkRows<'cx>,
    saved: core::ops::Range<usize>,
    replay: usize,
}
impl<'cx> Marks<'cx> {
    fn remember(&mut self, cx: McxtRef<'cx>, mark: OrdMark) -> Result<(), SiftError> {
        if let MarkRows::Memory(mem) = &mut self.rows {
            let held = mem.bytes();
            if !mem.push(cx, mark, 64, || ord_budget().saturating_sub(held))? {
                let mut file = TempFile::create(cx)?;
                for row in mem.values() {
                    file.write(&row.encode())?;
                }
                self.rows = MarkRows::Spill(file);
            }
        }
        if let MarkRows::Spill(file) = &mut self.rows {
            file.seek((self.saved.end * MARK_BYTES) as i64)?;
            file.write(&mark.encode())?;
        }
        self.saved.end += 1;
        self.replay = self.saved.end;
        Ok(())
    }
    /// The next row to give again after a restore.
    fn again(&mut self) -> Result<Option<OrdMark>, SiftError> {
        if self.replay >= self.saved.end {
            return Ok(None);
        }
        let at = self.replay;
        let row = match &mut self.rows {
            MarkRows::Memory(mem) => mem.values()[at],
            MarkRows::Spill(file) => {
                let mut bytes = [0; MARK_BYTES];
                file.seek((at * MARK_BYTES) as i64)?;
                file.read_exact(&mut bytes)?;
                OrdMark::decode(&bytes)
            }
        };
        self.replay += 1;
        Ok(Some(row))
    }
    fn mark(&mut self) {
        if let MarkRows::Memory(mem) = &mut self.rows {
            mem.values().copy_within(self.replay.., 0);
            mem.len -= self.replay;
            self.saved = 0..mem.len;
        } else if self.replay == self.saved.end {
            self.saved = 0..0;
        } else {
            self.saved.start = self.replay;
        }
        self.replay = self.saved.start;
    }
}
/// The rows of a scan whose sources keep no order, from the two runs of NULLs and values.
#[derive(Default)]
struct OrderedRuns {
    run: c_int,
    nulls: bool,
    left: usize,
}
struct OrderedScanGroups<'cx> {
    cursor: &'cx mut SiftColGroupsC,
    arenas: [PgMemCtx<'cx>; 2],
}
enum GroupStep {
    Ready,
    Done,
    Unordered,
}
/// An index scan in the order of the first column, or of the first and the second.
pub(crate) struct OrdScan {
    cx: McxtRef<'static>,
    src: ColumnScanSource,
    /// Lives in `cx`, or in `groups` for a pair scan.
    merge: Option<&'static mut OrdMerge<'static>>,
    desc: bool,
    pair: bool,
    pairs: OrdBuf<'static, GOrdPairC>,
    nulls: OrdBuf<'static, u64>,
    rows: OrdBuf<'static, OrdRow>,
    sort: Option<OrdSort>,
    tuples: OrdTuples,
    runs: OrderedRuns,
    idx: usize,
    ahead: Option<(OrdEntry, c_int)>,
    marks: Option<Marks<'static>>,
    gleaf: c_int,
    kleaf: c_int,
    gcur: i64,
    groups: Option<OrderedScanGroups<'static>>,
    bygroup: bool,
}
#[inline]
fn ord_budget() -> usize {
    ord_work_mem_kb().saturating_mul(1024).min(4usize << 30)
}
impl OrdScan {
    fn held(&self) -> usize {
        self.pairs.bytes() + self.nulls.bytes() + self.rows.bytes()
    }
    fn spill(&mut self, next: OrdRow) -> Result<(), SiftError> {
        ord_spill_visit();
        let mem_kb = ord_work_mem_kb().saturating_sub(self.held() / 1024);
        let mut sort = OrdSort::begin(self.cx, self.desc, self.pair, mem_kb)?;
        for p in self.pairs.values() {
            sort.put(OrdRow { g: 0, knull: false, k: p.key, tid: p.tid })?;
        }
        for &tid in self.nulls.values().iter() {
            sort.put(OrdRow { g: 0, knull: true, k: 0, tid })?;
        }
        for &row in self.rows.values().iter() {
            sort.put(row)?;
        }
        self.pairs = OrdBuf::new();
        self.nulls = OrdBuf::new();
        self.rows = OrdBuf::new();
        sort.put(next)?;
        self.sort = Some(sort);
        Ok(())
    }
    fn add(&mut self, row: OrdRow) -> Result<(), SiftError> {
        if let Some(sort) = &mut self.sort {
            return sort.put(row);
        }
        let held = self.held();
        let available = || {
            let budget = ord_budget();
            (budget / 2).min(budget.saturating_sub(64 * 1024)).saturating_sub(held)
        };
        let fits = if self.pair {
            self.rows.push(self.cx, row, 1024, available)?
        } else if row.knull {
            self.nulls.push(self.cx, row.tid, 1024, available)?
        } else {
            self.pairs.push(self.cx, GOrdPairC { key: row.k, tid: row.tid }, 1024, available)?
        };
        if !fits {
            self.spill(row)?;
        }
        Ok(())
    }
    /// Reads every row of the sources and sorts them.
    unsafe fn sort_all(&mut self, scan: &HostIndexScan, so: &mut AmScan) -> Result<(), SiftError> {
        // SAFETY: the batch is read before the next one replaces it.
        while let Some(batch) = unsafe { unordered_batch_impl(scan, so, self.pair)? } {
            for (r, tid) in batch.tids.iter().enumerate() {
                let tid = tid_to_key_d(tid);
                let (values, isnull) = batch.second.unwrap_or((batch.vals, batch.nulls));
                // SAFETY: the bitmap has a bit for each row of the batch.
                let knull = isnull.is_some_and(|n| sift_abi::bits::bit_test(n, r as usize));
                let g = if self.pair { batch.vals[r] } else { 0 };
                self.add(OrdRow { g, knull, k: values[r], tid })?;
            }
        }
        if let Some(sort) = &mut self.sort {
            sort.perform()?;
        } else if self.pair {
            sift_host::sort::sort_unstable(self.rows.values());
            self.runs.left = self.rows.len;
        } else {
            sift_host::sort::sort_unstable(self.pairs.values());
        }
        self.idx = if self.desc { self.runs.left.wrapping_sub(1) } else { 0 };
        Ok(())
    }
    fn next_group(&mut self) -> Result<GroupStep, SiftError> {
        let prev = self.merge.take();
        self.ahead = None;
        let Some(groups) = &mut self.groups else { return Ok(GroupStep::Done) };
        let Some(group) = groups.cursor.next()? else {
            self.groups = None;
            return Ok(GroupStep::Done);
        };
        self.gcur = group;
        let mut b = <SiftOrdBoundC as FromZeros>::new_zeroed();
        b.npin = 1;
        b.pinleaf[0] = self.gleaf;
        b.pinval[0] = self.gcur;
        groups.arenas.swap(0, 1);
        let spec = OrdSpec { leaf: self.kleaf, rows: ORD_ROWS, desc: self.desc, nulls_first: self.desc, collid: 0 };
        // SAFETY: the new merge borrows the active arena. Only the previous arena resets after transfer.
        let next = unsafe {
            let cx = sift_pg_base::pg::context(groups.arenas[0].mcxt().as_ptr());
            OrdMerge::open(prev, self.src.get()?, &spec, Some(&b), cx)?
        };
        groups.arenas[1].reset()?;
        if let Some(g) = next
            && g.grouped() == self.gleaf
            && g.index_order()?
        {
            self.merge = Some(g);
            return Ok(GroupStep::Ready);
        }
        Ok(GroupStep::Unordered)
    }
    unsafe fn open_pair(&mut self, scan: &HostIndexScan, so: &mut AmScan) -> Result<(), SiftError> {
        let only = match self.tuples.pair_key(scan)? {
            PairKey::Null => {
                self.bygroup = true;
                return Ok(());
            }
            PairKey::All => None,
            PairKey::Value(v) => Some(v),
        };
        // SAFETY: the source and the context outlive the cursor.
        let cursor = unsafe {
            sift_rs_col_gorder_groups_open(self.src.get()?, self.gleaf, self.kleaf, only, self.desc, self.cx)?
        };
        if let Some(cursor) = cursor {
            let arena = || PgMemCtx::growing(self.cx, c"sift_col ordered groups");
            self.groups = Some(OrderedScanGroups { cursor, arenas: [arena()?, arena()?] });
            if !matches!(self.next_group()?, GroupStep::Unordered) {
                self.bygroup = true;
                return Ok(());
            }
            self.groups = None;
        }
        // SAFETY: forwarded from the caller.
        unsafe { self.sort_all(scan, so) }
    }
    /// Opens the scan and hangs it on `so`.
    unsafe fn open(scan: &HostIndexScan, so: &mut AmScan, desc: bool) -> Result<(), SiftError> {
        // SAFETY: `so` is the state of `scan`.
        unsafe { ord_open_heap_first_pg_try(scan, so)? };
        let cx = allocset_create(unsafe { so.cxt.as_ref() }, c"sift_col ordered scan")?.into_raw();
        // SAFETY: the context is deleted by `ordered_end_impl`, after the scan that borrows it.
        let cx = unsafe { sift_pg_base::pg::context(cx) };
        // SAFETY: the tuples and the source stay in this context.
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
        // SAFETY: the context is current.
        let tuples = unsafe { OrdTuples::form(scan, so.ordpair)? };
        let src = unsafe {
            ColumnScanSource::open(
                so.heap()?,
                ord_index_rel(scan),
                ord_snapshot(scan)?,
                cx,
                SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS,
                None,
            )?
        };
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
            marks: None,
            gleaf: 0,
            kleaf: 0,
            gcur: 0,
            groups: None,
            bygroup: false,
        };
        // SAFETY: `so.cxt` holds the scan state until `ordered_end_impl` drops it.
        let held = unsafe { sift_pg_base::pg::context(so.cxt) }.boxed(scan_state)?.into_raw();
        so.ord = NonNull::new(held);
        // SAFETY: the box was just made, and `so.ord` is its only other holder.
        let o = unsafe { &mut *held };
        let leaf = |at: usize| so.first[at];
        if o.pair {
            (o.gleaf, o.kleaf) = (leaf(1), leaf(2));
            // SAFETY: forwarded from the caller.
            return unsafe { o.open_pair(scan, so) };
        }
        let spec = OrdSpec { leaf: leaf(1), rows: ORD_ROWS, desc, nulls_first: desc, collid: 0 };
        // SAFETY: the source closes after the scan drops its merge.
        let merge = unsafe { OrdMerge::open(None, o.src.get()?, &spec, None, cx)? };
        if let Some(g) = merge
            && g.index_order()?
        {
            o.merge = Some(g);
        }
        Ok(())
    }
    fn give(&mut self, scan: &HostIndexScan, key: i64, isnull: bool, tid: CItemPointerData) -> Result<(), SiftError> {
        if let Some(marks) = &mut self.marks {
            marks.remember(self.cx, OrdMark { g: self.gcur, key, isnull, tid })?;
        }
        self.tuples.fill(scan, self.gcur, key, isnull, &tid);
        Ok(())
    }
    /// The next entry of the merge, with what its source knows of it.
    fn next_entry(&mut self) -> Result<Option<(OrdEntry, c_int)>, SiftError> {
        if let Some(ahead) = self.ahead.take() {
            return Ok(Some(ahead));
        }
        loop {
            if let Some(g) = self.merge.as_deref_mut()
                && let Some(entry) = g.next()?
            {
                return Ok(Some((entry, g.state(&entry.tid)?)));
            }
            if !self.pair || !matches!(self.next_group()?, GroupStep::Ready) {
                return Ok(None);
            }
        }
    }
    unsafe fn next(&mut self, scan: &HostIndexScan, so: &mut AmScan) -> Result<bool, SiftError> {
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
            let r = self.rows.values()[self.idx];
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
                self.runs.left = if self.runs.nulls { self.nulls.len } else { self.pairs.len };
                self.idx = if self.desc { self.runs.left.wrapping_sub(1) } else { 0 };
            }
            self.runs.left -= 1;
            let (key, isnull, tid) = if self.runs.nulls {
                (0, true, self.nulls.values()[self.idx])
            } else {
                let p = self.pairs.values()[self.idx];
                (p.key, false, p.tid)
            };
            self.idx = step(self.idx, self.desc);
            self.give(scan, key, isnull, key_to_tid_d(tid))?;
            return Ok(true);
        }
        let want_itup = ord_want_itup(scan);
        loop {
            let Some((entry, mut state)) = self.next_entry()? else { return Ok(false) };
            let OrdEntry { key, isnull, tid, .. } = entry;
            if state == SIFT_GORD_DEAD {
                let Some(g) = self.merge.as_deref_mut() else { return Ok(false) };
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
pub(crate) unsafe fn ordered_next_impl(scan: &HostIndexScan, so: &mut AmScan, dir: c_int) -> Result<bool, SiftError> {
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
    if let Some(marks) = &mut o.marks
        && let Some(m) = marks.again()?
    {
        o.tuples.fill(scan, m.g, m.key, m.isnull, &m.tid);
        return Ok(true);
    }
    // SAFETY: as above.
    unsafe { o.next(scan, so) }
}
pub(crate) unsafe fn ordered_end_impl(so: &mut AmScan) -> Result<(), SiftError> {
    let Some(held) = so.ord.take() else { return Ok(()) };
    // SAFETY: `open` made the box in `so.cxt`, and `so.ord` no longer holds it.
    let Some(mut o) = (unsafe { PgBox::from_raw(held.as_ptr()) }) else { return Ok(()) };
    if let Some(sort) = o.sort.take() {
        sort.end();
    }
    o.merge = None;
    o.groups = None;
    o.marks = None;
    so.dirty_rows += o.src.close()?.unwrap_or_default();
    let cx = o.cx;
    drop(o);
    // SAFETY: the scan and all its buffers have been dropped.
    unsafe { sift_r3_mcxt_delete(cx.as_ptr()) };
    Ok(())
}
pub fn sift_col_ordered_type(oid: u32) -> bool {
    matches!(oid, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
/// Keeps the rows from the one returned last on, for a restore.
pub(crate) fn sift_col_ordered_mark(so: &mut AmScan) -> Result<(), SiftError> {
    ordered_state(so)?
        .marks
        .get_or_insert_with(|| Marks { rows: MarkRows::Memory(OrdBuf::new()), saved: 0..0, replay: 0 })
        .mark();
    Ok(())
}
pub(crate) fn sift_col_ordered_restore(so: &mut AmScan) -> Result<(), SiftError> {
    if let Some(marks) = &mut ordered_state(so)?.marks {
        marks.replay = marks.saved.start;
    }
    Ok(())
}
fn ordered_state(so: &mut AmScan) -> Result<&mut OrdScan, SiftError> {
    // SAFETY: the state lives until `ordered_end_impl`, which takes it out of `so` first.
    so.ord.map(|mut o| unsafe { o.as_mut() }).ok_or_else(|| SiftError::invariant("no ordered scan to mark"))
}
