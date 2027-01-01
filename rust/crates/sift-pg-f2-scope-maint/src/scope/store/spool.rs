use super::{MAX_ALLOC_SIZE, host_pfree};
use crate::c::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_write, sift_host_realloc,
};
use crate::scope::store::Phase;
use core::cell::UnsafeCell;
use core::ffi::CStr;
use core::marker::PhantomData;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::spill::{JoinStep, SpoolStream};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
const FAN_IN: usize = 8;
const SIFT_PAIR_INIT_ROWS: u32 = (4 * 1024) / 16;
use crate::abi::consts::SIFT_MEM_EXACT_BLOCK;
pub use crate::f2::scope::store::common::CSiftScopeMemberKey;
const _: () = assert!(size_of::<CSiftScopeMemberKey>() == 16);
use super::dj_rt::sift_pg_mem_would_exceed as sift_f2b_hook_mem_would_exceed;
use super::pg_leaf::{
    sift_f2b_hook_log_pair_sort, sift_pg_mem_sort_kb as sift_f2b_hook_mem_sort_kb,
    sift_pg_spool_new_file as sift_f2b_hook_spool_new_file,
};
/// Pairs of a member and a key, in memory up to the budget of the read and in a file after that.
#[derive(Debug)]
pub struct ScopeSpool<'m> {
    mem: *mut CMemTracker,
    keys: Option<Box<ScopeSpool<'m>>>,
    file: *mut HostBufFile,
    total: u64,
    at: u64,
    n: u32,
    page_rows: u32,
    run_rows: u32,
    passes: u32,
    reads: u64,
    writes: u64,
    comparisons: u64,
    run_limit: usize,
    rows: *mut CSiftScopeMemberKey,
    memory: PhantomData<&'m PairMemory>,
}
fn new_file(mem: *mut CMemTracker) -> Result<*mut HostBufFile, SiftError> {
    let mut file = ptr::null_mut();
    // SAFETY: the tracker of a spool outlives it.
    unsafe { sift_f2b_hook_spool_new_file(mem.cast(), &mut file) }?;
    Ok(file)
}
fn seek_row(file: *mut HostBufFile, row: u64) -> Result<(), SiftError> {
    let byte_off = row * (size_of::<CSiftScopeMemberKey>() as u64);
    let fileno = (byte_off / (1u64 << 30)) as i32;
    let offset = (byte_off % (1u64 << 30)) as i64;
    unsafe { sift_pg_base::c::buffile_seek(file, fileno, offset, 0) }
}
fn rw_rows(file: *mut HostBufFile, ptr: *mut u8, bytes: usize, write: bool) -> Result<(), SiftError> {
    unsafe {
        if bytes == 0 {
            return Ok(());
        }
        super::call_eb(|eb| {
            if write {
                sift_host_buffile_write(file, ptr.cast_const(), bytes, eb)
            } else {
                sift_host_buffile_read_exact(file, ptr, bytes, eb)
            }
        })
    }
}
fn write_rows(file: *mut HostBufFile, rows: &[CSiftScopeMemberKey]) -> Result<(), SiftError> {
    rw_rows(file, rows.as_ptr().cast::<u8>().cast_mut(), core::mem::size_of_val(rows), true)
}
fn read_rows(file: *mut HostBufFile, dst: &mut [CSiftScopeMemberKey]) -> Result<(), SiftError> {
    rw_rows(file, dst.as_mut_ptr().cast::<u8>(), core::mem::size_of_val(dst), false)
}
fn write_run(s: &mut ScopeSpool<'_>, rows: &mut [CSiftScopeMemberKey]) -> Result<(), SiftError> {
    if s.file.is_null() {
        s.file = new_file(s.mem)?;
    }
    let mut comps = 0u64;
    sift_host::sort::sort_unstable_by(&mut rows[..], &mut |a, b| {
        comps += 1;
        a.cmp(b)
    });
    s.comparisons += comps;
    write_rows(s.file, rows)?;
    s.writes += rows.len() as u64;
    Ok(())
}
fn spill(s: &mut ScopeSpool<'_>) -> Result<(), SiftError> {
    let n = s.n as usize;
    // SAFETY: the first `n` rows are filled, and `write_run` does not read `rows`.
    let rows = unsafe { sift_pg_base::guard::opt_slice_mut(s.rows, n) };
    write_run(s, rows)?;
    if let Some(ref mut keys) = s.keys {
        for r in rows.iter_mut() {
            *r = CSiftScopeMemberKey { member: r.key, key: 0 };
        }
        write_run(keys, rows)?;
        keys.total += n as u64;
    }
    s.n = 0;
    Ok(())
}
struct MergeRun {
    at: u64,
    end: u64,
    pos: usize,
    page: Vec<CSiftScopeMemberKey>,
}
fn load_page(s: &mut ScopeSpool<'_>, r: &mut MergeRun) -> Result<(), SiftError> {
    let count = u64::from(s.page_rows).min(r.end - r.at) as usize;
    crate::pg::check_interrupts()?;
    seek_row(s.file, r.at)?;
    read_rows(s.file, &mut r.page[..count])?;
    r.pos = 0;
    s.reads += count as u64;
    Ok(())
}
fn merge_runs(
    s: &mut ScopeSpool<'_>,
    runs: &mut [MergeRun],
    out: *mut HostBufFile,
    start: u64,
    width: u64,
) -> Result<(), SiftError> {
    let mut n = 0usize;
    for (idx, i) in (start..s.total).step_by(width as usize).take(FAN_IN).enumerate() {
        runs[idx].at = i;
        runs[idx].end = (i + width).min(s.total);
        load_page(s, &mut runs[idx])?;
        n = idx + 1;
    }
    loop {
        let mut winner: Option<usize> = None;
        for (idx, r) in runs.iter().enumerate().take(n) {
            if r.at < r.end {
                let row = r.page[r.pos];
                if winner.is_none_or(|w| row < runs[w].page[runs[w].pos]) {
                    winner = Some(idx);
                }
            }
        }
        let Some(w) = winner else {
            break;
        };
        let row = runs[w].page[runs[w].pos];
        write_rows(out, &[row])?;
        s.writes += 1;
        runs[w].at += 1;
        runs[w].pos += 1;
        if runs[w].at < runs[w].end && runs[w].pos == s.page_rows as usize {
            load_page(s, &mut runs[w])?;
        }
    }
    Ok(())
}
fn merge_passes(s: &mut ScopeSpool<'_>, run_rows: u32) -> Result<(), SiftError> {
    unsafe {
        let sort_kb = sift_f2b_hook_mem_sort_kb(128).max(1) as usize;
        let mut bytes = sort_kb * 1024 / 2;
        if sift_f2b_hook_mem_would_exceed(s.mem.cast(), bytes) {
            bytes = FAN_IN * 32 * size_of::<CSiftScopeMemberKey>();
        }
        let page_rows = (bytes / FAN_IN / size_of::<CSiftScopeMemberKey>()).max(1);
        s.page_rows = page_rows as u32;
        let mut runs: Vec<MergeRun> = (0..FAN_IN)
            .map(|_| MergeRun { at: 0, end: 0, pos: 0, page: vec![CSiftScopeMemberKey::default(); page_rows] })
            .collect();
        let (start_w, total) = (u64::from(run_rows), s.total);
        for width in core::iter::successors((start_w < total).then_some(start_w), |&w| {
            let nw = w * (FAN_IN as u64);
            (nw < total).then_some(nw)
        }) {
            let out = new_file(s.mem)?;
            for i in (0..total).step_by(FAN_IN * (width as usize)) {
                merge_runs(s, &mut runs, out, i, width)?;
            }
            sift_host_buffile_close(s.file);
            s.file = out;
            s.passes += 1;
        }
        if !s.file.is_null() {
            seek_row(s.file, 0)?;
        }
        s.at = 0;
        Ok(())
    }
}
impl<'m> ScopeSpool<'m> {
    /// # Safety
    /// The tracker has started, and it outlives the spool.
    unsafe fn new(tracker: *mut CMemTracker, spooled: Spooled) -> Result<Self, SiftError> {
        const ROW: usize = size_of::<CSiftScopeMemberKey>();
        // SAFETY: the caller answers for the tracker.
        unsafe {
            let (root_cx, budget) = ((*tracker).root_cx, (*tracker).budget);
            let small = sift_f2b_hook_mem_would_exceed(tracker.cast(), SIFT_PAIR_INIT_ROWS as usize * ROW);
            let run_rows = if small { (SIFT_MEM_EXACT_BLOCK / ROW).max(1) } else { SIFT_PAIR_INIT_ROWS as usize };
            let bytes = run_rows * ROW;
            let mut eb = SiftErrBuf::default();
            let rows = sift_host_alloc(root_cx, ptr::null_mut(), bytes, 8, false, &mut eb);
            if rows.is_null() {
                return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            crate::host::sift_mem_used(tracker);
            let mut spool = Self::empty(tracker);
            spool.keys = (spooled == Spooled::PairsAndKeys).then(|| Box::new(Self::empty(tracker)));
            spool.rows = rows.cast();
            spool.run_rows = run_rows as u32;
            spool.run_limit = bytes.max((budget / 4).min(MAX_ALLOC_SIZE));
            Ok(spool)
        }
    }
    fn empty(mem: *mut CMemTracker) -> Self {
        Self {
            mem,
            keys: None,
            file: ptr::null_mut(),
            total: 0,
            at: 0,
            n: 0,
            page_rows: 0,
            run_rows: 0,
            passes: 0,
            reads: 0,
            writes: 0,
            comparisons: 0,
            run_limit: 0,
            rows: ptr::null_mut(),
            memory: PhantomData,
        }
    }
    pub(crate) fn put(&mut self, a: i64, b: i64) -> Result<(), SiftError> {
        if self.n == self.run_rows && !self.grow()? {
            spill(self)?;
        }
        // SAFETY: `rows` has room for `run_rows` rows, and `n` is below that.
        unsafe { *self.rows.add(self.n as usize) = CSiftScopeMemberKey { member: a, key: b } };
        self.n += 1;
        self.total += 1;
        Ok(())
    }
    /// Doubles the rows in memory, `false` when the budget has no room for them.
    fn grow(&mut self) -> Result<bool, SiftError> {
        let bytes = (self.run_rows as usize).saturating_mul(2 * size_of::<CSiftScopeMemberKey>());
        // SAFETY: the tracker outlives its spools, and `rows` is an allocation of this value.
        unsafe {
            if !self.file.is_null() || bytes > self.run_limit || sift_f2b_hook_mem_would_exceed(self.mem.cast(), bytes)
            {
                return Ok(false);
            }
            let mut eb = SiftErrBuf::default();
            let rows = sift_host_realloc(self.rows.cast(), ptr::null_mut(), bytes, &mut eb);
            if rows.is_null() {
                return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            self.rows = rows.cast();
            self.run_rows *= 2;
            crate::host::sift_mem_used(self.mem.cast());
        }
        Ok(true)
    }
    /// Sorts the pairs and goes back to the first. No pair can be put after it.
    pub(crate) fn sort(&mut self) -> Result<(), SiftError> {
        if !self.spilled() {
            let mut comparisons = 0u64;
            sift_host::sort::sort_unstable_by(self.rows_mut(), &mut |a, b| {
                comparisons += 1;
                a.cmp(b)
            });
            self.comparisons += comparisons;
            self.at = 0;
            return Ok(());
        }
        spill(self)?;
        if !self.rows.is_null() {
            // SAFETY: `rows` is an allocation of this value.
            unsafe { host_pfree(self.rows) };
            self.rows = ptr::null_mut();
        }
        let run_rows = self.run_rows;
        merge_passes(self, run_rows)?;
        self.keys.as_deref_mut().map_or(Ok(()), |keys| merge_passes(keys, run_rows))
    }
    pub(crate) fn seek(&mut self, row: u64) -> Result<(), SiftError> {
        if self.spilled() {
            seek_row(self.file, row)?;
        }
        self.at = row;
        Ok(())
    }
    pub(crate) fn spilled(&self) -> bool {
        !self.file.is_null()
    }
    /// The pairs that are in memory.
    pub(crate) fn rows_mut(&mut self) -> &mut [CSiftScopeMemberKey] {
        // SAFETY: the first `n` rows are filled.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.rows, self.n as usize) }
    }
    /// The keys alone, sorted, when the pairs have left the memory.
    pub(crate) fn sorted_keys(&mut self) -> Option<&mut ScopeSpool<'m>> {
        if self.spilled() { self.keys.as_deref_mut() } else { None }
    }
    pub(crate) fn next_pair(&mut self) -> Result<Option<(i64, i64)>, SiftError> {
        if self.at == self.total {
            return Ok(None);
        }
        let row = if self.file.is_null() {
            unsafe { *self.rows.add(self.at as usize) }
        } else {
            let mut row = CSiftScopeMemberKey::default();
            read_rows(self.file, slice::from_mut(&mut row))?;
            self.reads += 1;
            row
        };
        self.at += 1;
        Ok(Some((row.member, row.key)))
    }
}
impl Drop for ScopeSpool<'_> {
    fn drop(&mut self) {
        let (reads, writes) = (self.reads, self.writes);
        sift_f2b_hook_log_pair_sort(self.total, self.passes, reads, writes, self.comparisons, self.keys.is_some());
        // SAFETY: the file and the rows are this value's, and nothing reads them after it.
        unsafe {
            if !self.file.is_null() {
                sift_host_buffile_close(self.file);
            }
            if !self.rows.is_null() {
                host_pfree(self.rows);
            }
        }
    }
}
impl SpoolStream for ScopeSpool<'_> {
    type Error = SiftError;
    fn sort(&mut self) -> Result<(), SiftError> {
        self.sort()
    }
    fn next_pair(&mut self) -> Result<Option<(i64, i64)>, SiftError> {
        self.next_pair()
    }
    fn seek(&mut self, pos: u64) -> Result<(), SiftError> {
        self.seek(pos)
    }
    fn put_pair(&mut self, a: i64, b: i64) -> Result<(), SiftError> {
        self.put(a, b)
    }
}
/// How a spool of pairs is read back.
#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum Spooled {
    Pairs,
    /// Also the sorted keys alone, for a map in pages.
    PairsAndKeys,
}
/// The memory of one read of pairs. It ends after its spools.
pub(crate) struct PairMemory(Box<UnsafeCell<CMemTracker>>);
impl PairMemory {
    /// A `share`-th part of the memory of the statement.
    pub(crate) fn new(name: &'static CStr, share: i32) -> Result<Self, SiftError> {
        let memory = Self(Box::new(UnsafeCell::new(CMemTracker::default())));
        // SAFETY: the tracker keeps its place for as long as this value lives.
        unsafe { super::pg::sift_pg_w5b_mem_init(memory.tracker().cast(), name.as_ptr(), share) }?;
        Ok(memory)
    }
    /// At most `bytes`.
    pub(crate) fn within(
        name: &'static CStr,
        cx: sift_pg_base::pg::McxtRef<'_>,
        bytes: usize,
    ) -> Result<Self, SiftError> {
        let mut memory = Box::new(UnsafeCell::new(CMemTracker::default()));
        super::pg::sift_pg_mem_init_within(memory.get_mut(), name, cx, bytes)?;
        Ok(Self(memory))
    }
    fn tracker(&self) -> *mut CMemTracker {
        self.0.get()
    }
    pub(crate) fn lent(&self) -> SpoolMemory<'_> {
        SpoolMemory(self.tracker(), PhantomData)
    }
    #[cfg(feature = "testing")]
    pub(crate) fn budget(&self) -> usize {
        // SAFETY: nothing writes the tracker during the read.
        unsafe { (*self.tracker()).budget }
    }
}
impl Drop for PairMemory {
    fn drop(&mut self) {
        // SAFETY: the tracker is this value's. One that did not start has nothing to end.
        let _ = unsafe { super::pg::pg_try_copy(|| crate::host::sift_mem_end(self.tracker())) };
    }
}
/// The memory that spools take their rows from.
#[derive(Copy, Clone)]
pub(crate) struct SpoolMemory<'m>(*mut CMemTracker, PhantomData<&'m PairMemory>);
impl<'m> SpoolMemory<'m> {
    /// # Safety
    /// The tracker has started, and it lives for `'m`.
    pub(crate) unsafe fn from_raw(tracker: *mut CMemTracker) -> Self {
        Self(tracker, PhantomData)
    }
    pub(crate) fn spool(self, spooled: Spooled) -> Result<ScopeSpool<'m>, SiftError> {
        // SAFETY: the tracker lives for `'m`.
        unsafe { ScopeSpool::new(self.0, spooled) }
    }
}
/// Puts the pairs of `groups` and `hop` that meet in one group into `out`.
pub(crate) fn join_via<'m>(
    groups: &mut ScopeSpool<'m>,
    hop: &mut ScopeSpool<'m>,
    out: &mut ScopeSpool<'m>,
) -> Result<(), SiftError> {
    Phase::JoinVia.visit();
    sift_f2_scope_store::spill::join_via_spools(groups, hop, out, crate::pg::check_interrupts, |step| {
        (if step == JoinStep::EmitKeys { Phase::EmitKeys } else { Phase::NextGroup }).visit()
    })
}
/// The codes that a key map gave to the values it collected, null for a column without such values.
pub(crate) struct CollectedCodes(pub(crate) *mut u32);
impl CollectedCodes {
    /// A collected value has the number `-1 - n` until its code is known.
    ///
    /// # Safety
    /// A negative code is a number that the map gave out while it collected.
    unsafe fn settled(&self, code: i64) -> i64 {
        // SAFETY: the caller answers for the number.
        if !self.0.is_null() && code < 0 { i64::from(unsafe { *self.0.add((-1 - code) as usize) }) } else { code }
    }
}
impl Drop for CollectedCodes {
    fn drop(&mut self) {
        // SAFETY: the codes are an allocation of this value, or null.
        unsafe { sift_pg_base::guard::free_opt(self.0) };
    }
}
/// The pairs with the codes that the key maps settled on.
///
/// # Safety
/// The codes are those of the maps that coded the pairs.
pub(crate) unsafe fn settle_codes<'m>(
    mut pairs: ScopeSpool<'m>,
    memory: SpoolMemory<'m>,
    members: &CollectedCodes,
    keys: &CollectedCodes,
) -> Result<ScopeSpool<'m>, SiftError> {
    // SAFETY: the caller answers for the codes.
    let settled = |a, b| unsafe { (members.settled(a), keys.settled(b)) };
    if !pairs.spilled() {
        for row in pairs.rows_mut() {
            crate::pg::check_interrupts()?;
            (row.member, row.key) = settled(row.member, row.key);
        }
        return Ok(pairs);
    }
    let mut out = memory.spool(Spooled::PairsAndKeys)?;
    pairs.sort()?;
    while let Some((a, b)) = pairs.next_pair()? {
        crate::pg::check_interrupts()?;
        let (a, b) = settled(a, b);
        out.put(a, b)?;
    }
    Ok(out)
}
