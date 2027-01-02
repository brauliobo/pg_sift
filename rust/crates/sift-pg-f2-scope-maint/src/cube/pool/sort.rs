use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::SectionRead;
use crate::cube::abi::SiftScopePoolC;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
pub(crate) unsafe fn sift_scpool_find_source(
    s: Section<'_>,
    mut off: u64,
    len: u64,
    source: *const c_void,
) -> Option<u64> {
    if len == 0 {
        return None;
    }
    unsafe {
        let p = &*s.reader::<SiftScopePoolC>().map(core::cell::UnsafeCell::get)?;
        if p.borrow_source != source {
            return None;
        }
        off += s.reader_off();
        let i = next_pool_ref(p, off);
        if i == p.nrefs {
            return None;
        }
        let r = &sift_pg_base::guard::opt_slice(p.refs, p.nrefs as usize)[i as usize];
        if off < r.off || len > r.off + r.len - off {
            return None;
        }
        Some(r.source.get().reader_off() + (off - r.off))
    }
}
pub fn sift_rs_f2a_scpool_append_section(
    p: &mut dyn ScopeOut,
    s: Section<'_>,
    off: u64,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    if len == 0 {
        return Ok(());
    }
    if let Some(bytes) = s.memory() {
        if !s.fits(off, len) {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope pool: byte range outside section"));
        }
        return p.append(&bytes[off as usize..(off + len) as usize]);
    }
    let mut buf = [0u8; 8192];
    for at in (0..len).step_by(buf.len()) {
        let take = (buf.len() as u64).min(len - at);
        s.read_into(off + at, &mut buf[..take as usize])?;
        p.append(&buf[..take as usize])?;
    }
    Ok(())
}
impl SiftScopePoolC {
    fn read_owned(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_pool(3);
        if self.spill.is_open() {
            return self.spill.read_at(off, dst);
        }
        let owned = self.owned_bytes();
        dst.copy_from_slice(&owned[off as usize..][..dst.len()]);
        Ok(())
    }
}
impl SectionRead for SiftScopePoolC {
    fn read_at(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        let refs = unsafe { opt_slice(self.refs, self.nrefs as usize) };
        let mut i = next_pool_ref(self, off) as usize;
        while !dst.is_empty() {
            let left = dst.len() as u64;
            let take = match refs.get(i) {
                None => left,
                Some(r) if off < r.off => left.min(r.off - off),
                Some(r) => left.min(r.off + r.len - off),
            };
            let (head, tail) = dst.split_at_mut(take as usize);
            match refs.get(i) {
                None => self.read_owned(self.owned_len - (self.len - off), head)?,
                Some(r) if off < r.off => self.read_owned(r.owned_off - (r.off - off), head)?,
                Some(r) => {
                    r.source.get().read_into(off - r.off, head)?;
                    i += 1;
                }
            }
            off += take;
            dst = tail;
        }
        Ok(())
    }
}
pub(crate) fn sift_scpool_section<'a>(pr: &SiftScopePoolC) -> Section<'a> {
    unsafe {
        if pr.spill.is_open() || pr.nrefs > 0 {
            Section::shared_cell(&*ptr::from_ref(pr).cast::<core::cell::UnsafeCell<SiftScopePoolC>>(), pr.len)
        } else {
            opt_slice(pr.bytes.data.cast::<u8>(), pr.len as usize).into()
        }
    }
}
impl SiftScopePoolC {
    #[inline]
    pub(crate) fn section(&self) -> Section<'_> {
        sift_scpool_section(self)
    }
    pub fn seal(&mut self) -> Result<(), SiftError> {
        if !self.spill.is_open() {
            return Ok(());
        }
        self.spill.seal()?;
        let disk_len = self.spill.disk_len();
        if !self.spill.has_prefix()
            && disk_len > 0
            && disk_len <= u64::from(self.spill.block()) * u64::from(self.spill.slots().max(2))
            && pool_budget_charge(self, self.shared_held + disk_len)
        {
            self.spill.load()?;
        }
        Ok(())
    }
}
pub fn sift_scpool_close(p: &mut SiftScopePoolC) {
    p.spill.close();
    unsafe {
        pool_budget_release(p);
        if !p.bytes.data.is_null() {
            pfree(p.bytes.data);
            p.bytes = StringInfoDataC::default();
        }
        if !p.refs.is_null() {
            pfree(p.refs);
        }
    }
    p.refs = ptr::null_mut();
    p.nrefs = 0;
    p.cap_refs = 0;
    p.len = 0;
    p.owned_len = 0;
}
pub fn sift_rs_f2a_scope_sections_equal(a: Section<'_>, b: Section<'_>) -> Result<bool, SiftError> {
    if a.len() != b.len() || a.is_empty() {
        return Ok(a.len() == b.len());
    }
    let a = a.view(0, a.len())?;
    Ok(*a == *b.view(0, b.len())?)
}
/* ---- Bounded external merge sort (SiftScopeSort) ---- */
pub type SiftSortCmpFn = fn(&[u8], &[u8]) -> core::cmp::Ordering;
/// C-ABI mirror of `SiftScopeSort` (3008 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeSortC {
    pool: [SiftScopePoolC; 2],
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) budget: *mut SiftScopePoolBudgetC,
    cmp: Option<SiftSortCmpFn>,
    items: *mut c_char,
    pub(crate) size: u32,
    pub(crate) cap: u32,
    pub(crate) max_cap: u32,
    pub(crate) n: u32,
    runs: u32,
    _reserved: u32,
    pub(crate) unique: bool,
}

pub(crate) trait SortRecord: crate::cube::abi::Record {
    fn key(&self) -> impl Ord;
}
impl SortRecord for crate::cube::abi::SiftArrivalRangeC {
    fn key(&self) -> impl Ord {
        self.first
    }
}
fn compare_sort_records<T: SortRecord>(a: &[u8], b: &[u8]) -> core::cmp::Ordering {
    assert!(a.len() >= size_of::<T>() && b.len() >= size_of::<T>());
    let (a, b) = unsafe { (a.as_ptr().cast::<T>().read_unaligned(), b.as_ptr().cast::<T>().read_unaligned()) };
    a.key().cmp(&b.key())
}
impl SiftScopeSortC {
    pub(crate) fn close_files(&mut self) {
        for pool in &mut self.pool {
            pool.spill.close_files();
        }
    }
    fn current(&mut self) -> &mut SiftScopePoolC {
        &mut self.pool[0]
    }
    fn start_run(&mut self, index: usize) -> Result<(), SiftError> {
        unsafe {
            let p = &mut self.pool[index];
            sift_rs_f2a_scpool_init_blk(p, sift_pg_base::pg::context(self.cx), (*self.budget).limit, BLCKSZ as u32, 2)?;
            sift_scpool_attach_budget(p, self.budget);
        }
        Ok(())
    }
    fn merge_pass(&mut self) -> Result<(), SiftError> {
        sift_f2a_phase_visit_pool(7);
        self.current().seal()?;

        self.start_run(1)?;
        let [src, dst] = &mut self.pool;
        let heads = unsafe { opt_slice_mut(self.items.cast::<u8>(), self.size as usize * 2) };
        let cmp = self.cmp.ok_or_else(|| SiftError::invariant("scope sort: missing comparison"))?;
        merge_runs(src, dst, heads, cmp, self.runs)?;
        let merged = core::mem::replace(dst, sift_pg_base::zero::FromZeros::new_zeroed());
        self.runs = self.runs.div_ceil(2);
        sift_scpool_close(&mut core::mem::replace(src, merged));
        Ok(())
    }
}
pub(crate) fn sort_budget(
    budget: *mut SiftScopePoolBudgetC,
) -> Result<core::ptr::NonNull<SiftScopePoolBudgetC>, SiftError> {
    core::ptr::NonNull::new(budget)
        .ok_or_else(|| crate::err_of(sift_abi::SiftStatus::ErrInvariant, "scope sort: missing pool budget"))
}

pub(crate) fn sift_scsort_init<T: SortRecord>(
    sr: &mut SiftScopeSortC,
    cx: &HostMemCtx,
    budget: core::ptr::NonNull<SiftScopePoolBudgetC>,
    unique: bool,
) {
    unsafe {
        let blim = budget.as_ref().limit;
        let max_bytes = (blim / 16).clamp(BLCKSZ as u64, 16 * (BLCKSZ as u64));
        *sr = sift_pg_base::zero::FromZeros::new_zeroed();
        sr.cx = cx.as_ptr();
        sr.budget = budget.as_ptr();
        let size = size_of::<T>() as u32;
        sr.size = size;
        sr.cmp = Some(compare_sort_records::<T>);
        sr.unique = unique;
        sr.cap = (BLCKSZ as u32) / size;
        sr.max_cap = (max_bytes as u32) / size;
    }
}
fn sort_batch(s: &mut SiftScopeSortC) {
    unsafe {
        sift_f2a_phase_visit_pool(4);
        let (n, sz) = (s.n as usize, s.size as usize);
        if n <= 1 {
            return;
        }
        let Some(cmp_fn) = s.cmp else {
            return;
        };
        let items = opt_slice_mut(s.items.cast::<u8>(), n * sz);
        let mut order: Vec<usize> = (0..n).collect();
        sift_host::sort::sort_unstable_by(&mut order[..], &mut |&a, &b| {
            cmp_fn(&items[a * sz..][..sz], &items[b * sz..][..sz])
        });
        let mut sorted = vec![0u8; n * sz];
        for (dst, i) in sorted.chunks_exact_mut(sz).zip(order) {
            dst.copy_from_slice(&items[i * sz..][..sz]);
        }
        let mut out = 0usize;
        for cur in sorted.chunks_exact(sz) {
            if s.unique && out > 0 && cmp_fn(&items[(out - 1) * sz..][..sz], cur) == core::cmp::Ordering::Equal {
                continue;
            }
            items[out * sz..][..sz].copy_from_slice(cur);
            out += 1;
        }
        s.n = out as u32;
    }
}
fn sort_flush(s: &mut SiftScopeSortC) -> Result<(), sift_host::SiftError> {
    unsafe {
        if s.runs == 0 {
            s.start_run(0)?;
        }
        let len = u64::from(s.n) * u64::from(s.size);
        let items = opt_slice(s.items.cast(), len as usize);
        let p = s.current();
        p.append(&len.to_ne_bytes())?;
        p.append(items)?;
        s.runs += 1;
        s.n = 0;
        Ok(())
    }
}
fn sort_grow(s: &mut SiftScopeSortC) -> bool {
    unsafe {
        sift_f2a_phase_visit_pool(5);
        let (delta, budget) = (u64::from(s.cap) * u64::from(s.size), &*s.budget);
        if s.cap * 2 > s.max_cap || pool_budget_live(budget) + delta > budget.limit {
            return false;
        }
        s.items = crate::cube::common::regrow_in(
            core::ptr::null_mut(),
            s.items.cast(),
            (s.cap as usize) * 2 * (s.size as usize),
        )
        .cast::<c_char>();
        s.cap *= 2;
        true
    }
}
pub(in crate::cube) fn sift_rs_f2a_scsort_put<T: SortRecord>(
    sr: &mut SiftScopeSortC,
    record: &T,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_pool(6);
        let sz = size_of::<T>();
        debug_assert_eq!(sz, sr.size as usize);
        if sr.items.is_null() {
            sr.items = palloc_in(sift_pg_base::pg::context(sr.cx), sz * (sr.cap as usize), false).cast::<c_char>();
        }
        if sr.n == sr.cap {
            sort_batch(sr);
            if sr.n >= sr.cap / 2 && !sort_grow(sr) {
                sort_flush(sr)?;
            }
        }
        let dst = opt_slice_mut(sr.items.cast::<core::mem::MaybeUninit<u8>>(), sr.cap as usize * sz);
        let src = opt_slice(ptr::from_ref(record).cast::<core::mem::MaybeUninit<u8>>(), sz);
        dst[sr.n as usize * sz..][..sz].copy_from_slice(src);
        sr.n += 1;
        Ok(())
    }
}
fn merge_runs(
    src: &mut SiftScopePoolC,
    dst: &mut SiftScopePoolC,
    heads: &mut [u8],
    cmp: SiftSortCmpFn,
    runs: u32,
) -> Result<(), SiftError> {
    let sz = heads.len() / 2;
    let (a, b) = heads.split_at_mut(sz);
    let heads = [a, b];
    let mut pos = 0;
    for _ in 0..runs.div_ceil(2) {
        let mut at = [0; 2];
        let mut end = [0; 2];
        let mut total = 0u64;
        for i in 0..2 {
            let mut len = 0;
            if pos < src.len {
                let mut header = [0; 8];
                src.read_at(pos, &mut header)?;
                pos += 8;
                len = u64::from_ne_bytes(header);
                if len > 0 {
                    src.read_at(pos, heads[i])?;
                }
            }
            at[i] = pos;
            pos += len;
            end[i] = pos;
            total += len;
        }
        dst.append(&total.to_ne_bytes())?;
        while at[0] < end[0] || at[1] < end[1] {
            let i = usize::from(
                at[0] == end[0] || (at[1] < end[1] && cmp(heads[0], heads[1]) == core::cmp::Ordering::Greater),
            );
            sift_pg_base::pg::check_interrupts()?;
            dst.append(heads[i])?;
            at[i] += sz as u64;
            if at[i] < end[i] {
                src.read_at(at[i], heads[i])?;
            }
        }
    }
    Ok(())
}
pub fn sift_rs_f2a_scsort_finish<'a>(sr: &mut SiftScopeSortC) -> Result<Section<'a>, sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_pool(8);
        if sr.n > 0 {
            sort_batch(sr);
        }
        if sr.runs == 0 {
            return Ok(opt_slice(sr.items.cast::<u8>(), sr.n as usize * sr.size as usize).into());
        }
        sort_flush(sr)?;
        while sr.runs > 1 {
            sr.merge_pass()?;
        }
        let p = sr.current();
        p.seal()?;
        let (sec, count) = (sift_scpool_section(p), size_of::<u64>() as u64);
        sec.range(count, sec.len() - count)
    }
}
pub fn sift_scsort_close(sr: &mut SiftScopeSortC) {
    unsafe {
        pfree(sr.items);
        if sr.runs > 0 {
            sift_scpool_close(sr.current());
        }
    }
}
