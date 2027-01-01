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
        let p = &*s.reader::<SiftScopePoolC>()?;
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
pub unsafe fn sift_rs_f2a_scpool_append_section(
    p: *mut SiftScopePoolC,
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
        return unsafe { sift_rs_f2a_scpool_append(p, bytes[off as usize..].as_ptr(), len) };
    }
    let mut buf = [0u8; 8192];
    for at in (0..len).step_by(buf.len()) {
        let take = (buf.len() as u64).min(len - at);
        s.read_into(off + at, &mut buf[..take as usize])?;
        unsafe { sift_rs_f2a_scpool_append(p, buf.as_ptr().cast(), take) }?;
    }
    Ok(())
}
impl SiftScopePoolC {
    fn read_owned(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_pool(3);
        if self.spill.is_open() {
            return self.spill.read_at(off, dst);
        }
        let owned = unsafe { opt_slice(self.bytes.data.cast::<u8>(), self.bytes.len as usize) };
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
pub(crate) unsafe fn sift_scpool_section<'a>(p: *const SiftScopePoolC) -> Section<'a> {
    unsafe {
        let pr = &*p;
        if pr.spill.is_open() || pr.nrefs > 0 {
            Section::shared(p.cast_mut(), pr.len)
        } else {
            opt_slice(pr.bytes.data.cast::<u8>(), pr.len as usize).into()
        }
    }
}
pub unsafe fn sift_rs_f2a_scpool_seal(p: *mut SiftScopePoolC) -> Result<(), sift_host::SiftError> {
    let pr = unsafe { &mut *p };
    if !pr.spill.is_open() {
        return Ok(());
    }
    pr.spill.seal()?;
    let disk_len = pr.spill.disk_len();
    if !pr.spill.has_prefix()
        && disk_len > 0
        && disk_len <= u64::from(pr.spill.block()) * u64::from(pr.spill.slots().max(2))
        && pool_budget_charge(pr, pr.shared_held + disk_len)
    {
        pr.spill.load()?;
    }
    Ok(())
}
fn pool_free(p: &mut SiftScopePoolC) {
    unsafe {
        pool_budget_release(p);
        if !p.bytes.data.is_null() {
            pfree(p.bytes.data);
            p.bytes = StringInfoDataC::default();
        }
        p.spill.free();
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
pub unsafe extern "C" fn sift_scpool_close(p: *mut SiftScopePoolC) {
    unsafe {
        let pr = &mut *p;
        pr.spill.close();
        pool_free(pr);
    }
}
pub fn sift_rs_f2a_scope_sections_equal(a: Section<'_>, b: Section<'_>) -> Result<bool, SiftError> {
    if a.len() != b.len() || a.is_empty() {
        return Ok(a.len() == b.len());
    }
    let a = a.view(0, a.len())?;
    Ok(*a == *b.view(0, b.len())?)
}
/* ---- Bounded external merge sort (SiftScopeSort) ---- */
pub(crate) unsafe fn sift_scsort_init(
    s: *mut SiftScopeSortC,
    cx: *mut HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
    size: u32,
    cmp: Option<crate::f2::cube::abi::SiftSortCmpFn>,
    unique: bool,
) {
    unsafe {
        let blim = (&*budget).limit;
        let max_bytes = (blim / 16).clamp(BLCKSZ as u64, 16 * (BLCKSZ as u64));
        *s = sift_pg_base::zero::FromZeros::new_zeroed();
        let sr = &mut *s;
        sr.cx = cx;
        sr.budget = budget;
        sr.size = size;
        sr.cmp = cmp;
        sr.unique = unique;
        sr.cap = (BLCKSZ as u32) / size;
        sr.max_cap = (max_bytes as u32) / size;
    }
}
unsafe fn sort_pool(s: &mut SiftScopeSortC, idx: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        let lim = (&*s.budget).limit;
        let p = &mut s.pool[idx] as *mut SiftScopePoolC;
        let st = sift_rs_f2a_scpool_init_blk(p, s.cx, lim, BLCKSZ as u32, 2);
        if st.is_ok() {
            sift_scpool_attach_budget(p, s.budget);
        }
        st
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
        let mut order: Vec<usize> = (0..n).collect();
        sift_host::sort::sort_unstable_by(&mut order[..], &mut |&a, &b| {
            let c = cmp_fn(s.items.add(a * sz).cast::<c_void>(), s.items.add(b * sz).cast::<c_void>());
            c.cmp(&0)
        });
        let mut sorted = vec![0u8; n * sz];
        for (dst_i, &src_i) in order.iter().enumerate() {
            sift_pg_base::guard::copy_opt(
                s.items.add(src_i * sz).cast::<u8>(),
                sorted.as_mut_ptr().add(dst_i * sz),
                sz,
            );
        }
        if !s.unique {
            sift_pg_base::guard::copy_opt(sorted.as_ptr(), s.items.cast::<u8>(), n * sz);
            return;
        }
        let mut out = 0usize;
        for i in 0..n {
            let cur = sorted.as_ptr().add(i * sz);
            let dup = out > 0 && { cmp_fn(s.items.add((out - 1) * sz).cast(), cur.cast()) == 0 };
            if dup {
                continue;
            }
            sift_pg_base::guard::copy_opt(cur, s.items.add(out * sz).cast::<u8>(), sz);
            out += 1;
        }
        s.n = out as u32;
    }
}
unsafe fn sort_flush(s: &mut SiftScopeSortC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let len = u64::from(s.n) * u64::from(s.size);
        let was_zero = s.runs == 0;
        s.runs += 1;
        if was_zero {
            sort_pool(s, 0)?;
        }
        let p = &mut s.pool[0] as *mut SiftScopePoolC;
        sift_rs_f2a_scpool_append(p, ptr::from_ref(&len).cast(), size_of::<u64>() as u64)?;
        let st = sift_rs_f2a_scpool_append(p, s.items.cast(), len);
        if st.is_ok() {
            s.n = 0;
        }
        st
    }
}
fn sort_grow(s: &mut SiftScopeSortC) -> bool {
    unsafe {
        sift_f2a_phase_visit_pool(5);
        let (delta, budget) = (u64::from(s.cap) * u64::from(s.size), &*s.budget);
        if s.cap * 2 > s.max_cap || pool_budget_live(budget) + delta > budget.limit {
            return false;
        }
        s.items = repalloc_or_alloc(s.items.cast(), (s.cap as usize) * 2 * (s.size as usize)).cast::<c_char>();
        s.cap *= 2;
        true
    }
}
pub unsafe fn sift_rs_f2a_scsort_put(
    s: *mut SiftScopeSortC,
    record: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = {
            sift_f2a_phase_visit_pool(6);
            &mut *s
        };
        let sz = sr.size as usize;
        if sr.items.is_null() {
            sr.items = palloc_in(sr.cx, sz * (sr.cap as usize), false).cast::<c_char>();
        }
        if sr.n == sr.cap {
            sort_batch(sr);
            if sr.n >= sr.cap / 2 && !sort_grow(sr) {
                sort_flush(sr)?;
            }
        }
        sift_pg_base::guard::copy_opt(record.cast::<u8>(), sr.items.add((sr.n as usize) * sz).cast::<u8>(), sz);
        sr.n += 1;
        Ok(())
    }
}
unsafe fn sort_merge(s: &mut SiftScopeSortC) -> Result<(), sift_host::SiftError> {
    sift_f2a_phase_visit_pool(7);
    let active = s.active as usize;
    let next = 1 - active;
    unsafe { sift_rs_f2a_scpool_seal(&mut s.pool[active]) }?;
    unsafe { sort_pool(s, next) }?;
    let Some(cmp_fn) = s.cmp else {
        return Ok(());
    };
    let sz = u64::from(s.size);
    let src_ptr = &mut s.pool[active] as *mut SiftScopePoolC;
    let dst_ptr = &mut s.pool[next] as *mut SiftScopePoolC;
    let src_len = unsafe { (&*src_ptr).len };
    let mut pos = 0u64;
    let head0 = s.items;
    let head1 = unsafe { s.items.add(s.size as usize) };
    let heads = [head0, head1];
    loop {
        if pos >= src_len {
            break;
        }
        let mut at = [0u64; 2];
        let mut end = [0u64; 2];
        let mut total = 0u64;
        for i in 0..2 {
            let mut len = 0u64;
            if pos < src_len {
                unsafe { crate::f2::cube::pool_read_into(src_ptr.cast(), pos, &mut len) }?;
                pos += size_of::<u64>() as u64;
                if len > 0 {
                    unsafe { (*src_ptr).read_at(pos, opt_slice_mut(heads[i].cast(), sz as usize)) }?;
                }
            }
            at[i] = pos;
            pos += len;
            end[i] = pos;
            total += len;
        }
        unsafe { sift_rs_f2a_scpool_append(dst_ptr, ptr::from_ref(&total).cast(), size_of::<u64>() as u64) }?;
        while at[0] < end[0] || at[1] < end[1] {
            let i = usize::from(
                at[0] == end[0] || (at[1] < end[1] && { unsafe { cmp_fn(heads[0].cast(), heads[1].cast()) > 0 } }),
            );
            sift_pg_base::pg::check_interrupts()?;
            unsafe { sift_rs_f2a_scpool_append(dst_ptr, heads[i].cast(), sz) }?;
            at[i] += sz;
            if at[i] < end[i] {
                unsafe { (*src_ptr).read_at(at[i], opt_slice_mut(heads[i].cast(), sz as usize)) }?;
            }
        }
    }
    unsafe { sift_scpool_close(src_ptr) };
    s.active = next as u32;
    s.runs = s.runs.div_ceil(2);
    Ok(())
}
pub unsafe fn sift_rs_f2a_scsort_finish<'a>(s: *mut SiftScopeSortC) -> Result<Section<'a>, sift_host::SiftError> {
    unsafe {
        let sr = {
            sift_f2a_phase_visit_pool(8);
            &mut *s
        };
        if sr.n > 0 {
            sort_batch(sr);
        }
        if sr.runs == 0 {
            return Ok(opt_slice(sr.items.cast::<u8>(), sr.n as usize * sr.size as usize).into());
        }
        sort_flush(sr)?;
        while sr.runs > 1 {
            sort_merge(sr)?;
        }
        let active = sr.active as usize;
        let p = &mut sr.pool[active] as *mut SiftScopePoolC;
        sift_rs_f2a_scpool_seal(p)?;
        let (sec, count) = (sift_scpool_section(p), size_of::<u64>() as u64);
        sec.range(count, sec.len() - count)
    }
}
pub unsafe fn sift_scsort_close(s: *mut SiftScopeSortC) {
    unsafe {
        let sr = &mut *s;
        pfree(sr.items);
        if sr.runs > 0 {
            sift_scpool_close(&mut sr.pool[sr.active as usize]);
        }
    }
}
