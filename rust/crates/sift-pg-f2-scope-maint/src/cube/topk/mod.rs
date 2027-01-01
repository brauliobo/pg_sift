use crate::cube::abi::Section;
use crate::cube::abi::{PG_MAX_ALLOC_SIZE, SiftScopeDayEntryC, SiftScopeMonthEntryC};
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    SIFT_GRANULE_ROW_BITS, SIFT_GRANULE_ROW_MASK, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS, SIFT_L2_HAS_TOPK,
    SIFT_L2_TOPK_PARTIAL, SIFT_MMAP_BITSET, SIFT_MMAP_LIST16, SIFT_MMAP_LIST32, SIFT_RING_KIND_ORDINAL,
    SIFT_RING_KIND_TIMESTAMP, SIFT_SCOPE_PURE_GRANULE, SIFT_SCOPE_RING_NONNULL_PCT, SIFT_SCOPE_TOPK_CAP,
    SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_MULTI_TOPK, SIFT_SMETA_TOPK_WIDE, SIFT_TSTRIDE_ROWS, SiftArrivalRangeC,
    SiftMonthMapAccC, SiftMonthMapEntryC, SiftScopeGranRefC, SiftScopeL2ExtraTopKC, SiftScopeL2RootC,
    SiftScopeMetaHeaderC, SiftScopeMonthBucketC, SiftScopeMonthCellC, SiftScopeMonthMapHeaderC, SiftScopeNewestC,
    SiftScopeRingCandC, SiftScopeSpanC, SiftScopeTopKEntryC, SiftScopeTopKEntryWideC, SiftTimeStrideC, SiftTopKHeapC,
    sift_f2a_l2_month_dir_off, sift_f2a_monthmap_offset, sift_f2a_ring_offset, sift_f2a_scope_key_refs,
    sift_f2a_spec_rings_info, sift_f2a_spec_rings_set,
};
use crate::f2::cube::cube::scope_month_of;
use crate::f2::cube::dayblock::{sift_scope_month_end, sift_scope_month_start};
use crate::f2::cube::heap::{sift_newest_cmp, sift_rs_f2a_topk_write, sift_topk_excl_mask, sift_topk_truncated};
use crate::f2::cube::object::topk_desc;
use crate::f2::cube::object_excl::{sift_rs_f2a_scope_excl_months, sift_rs_f2a_scope_ring_excl_mask};
use crate::f2::cube::wire::put_pod;
use crate::f2::cube::{palloc, pfree};
use crate::scope::store::entity::ScopeEntity;
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
pub(crate) mod monthmap;
pub mod rings;
pub use monthmap::{
    sift_rs_f2a_mmap_write, sift_rs_f2a_scope_monthmap_bucket_granules, sift_rs_f2a_scope_monthmap_buckets,
    sift_rs_f2a_scope_monthmap_ngranules, sift_rs_f2a_scope_monthmap_nmonths,
};
pub use rings::{
    sift_rs_f2a_scope_latest, sift_rs_f2a_scope_latest_ring, sift_rs_f2a_scope_monthmap_granules,
    sift_rs_f2a_scope_ring_ties, sift_scope_rings_pick,
};
const MMAP_SORTED_MAX: u32 = 16;
#[inline]
const fn topk_entry_size(wide: bool) -> u32 {
    if wide { size_of::<SiftScopeTopKEntryWideC>() as u32 } else { size_of::<SiftScopeTopKEntryC>() as u32 }
}
#[inline]
const fn l2x_present(ring: u32) -> u16 {
    1u16 << (ring - 1)
}
#[inline]
const fn l2x_partial(ring: u32) -> u16 {
    1u16 << (3 + ring)
}
#[inline]
fn root_extra(r: &SiftScopeL2RootC) -> SiftScopeL2ExtraTopKC {
    let mut x = SiftScopeL2ExtraTopKC::default();
    unsafe {
        sift_pg_base::guard::copy_opt(
            ptr::from_ref(&r.reserved1[0]).cast::<u8>(),
            ptr::from_mut(&mut x).cast::<u8>(),
            size_of::<SiftScopeL2ExtraTopKC>(),
        );
    }
    x
}
pub(crate) unsafe fn sift_topk_read(slot: *const c_char, n: u32, wide: bool, out: &mut [SiftScopeNewestC]) {
    unsafe {
        let mut prev_time = 0i64;
        let out_s = &mut *out;
        for i in 0..n {
            let mut entry = if wide {
                let mut e = SiftScopeTopKEntryWideC::default();
                sift_pg_base::guard::copy_opt(
                    slot.add((i as usize) * size_of::<SiftScopeTopKEntryWideC>()).cast::<u8>(),
                    ptr::from_mut(&mut e).cast::<u8>(),
                    size_of::<SiftScopeTopKEntryWideC>(),
                );
                SiftScopeNewestC { time: e.time, gidx: e.gidx, row_ord: u32::from(e.row_ord) }
            } else {
                let mut e = SiftScopeTopKEntryC::default();
                sift_pg_base::guard::copy_opt(
                    slot.add((i as usize) * size_of::<SiftScopeTopKEntryC>()).cast::<u8>(),
                    ptr::from_mut(&mut e).cast::<u8>(),
                    size_of::<SiftScopeTopKEntryC>(),
                );
                let loc = e.loc;
                SiftScopeNewestC {
                    time: e.time,
                    gidx: loc >> SIFT_GRANULE_ROW_BITS,
                    row_ord: loc & SIFT_GRANULE_ROW_MASK,
                }
            };
            if i > 0 {
                entry.time = (prev_time as u64).wrapping_sub(entry.time as u64) as i64;
            }
            prev_time = entry.time;
            out_s[i as usize] = entry;
        }
    }
}
pub(crate) fn sift_hdr_rings(hr: &SiftScopeMetaHeaderC) -> u32 {
    if (hr.flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return 1;
    }
    u32::from(topk_desc(hr).ntopk_rings).max(1)
}
pub fn sift_ring_count(r: &SiftScopeL2RootC, ring: u32) -> u32 {
    let rr = r;
    if ring == 0 { u32::from(rr.topk_count) } else { u32::from(root_extra(rr).extra_count[(ring - 1) as usize]) }
}
pub unsafe fn sift_ring_start(r: &SiftScopeL2RootC, ring: u32, wide: bool) -> u32 {
    let mut n = 0u32;
    for j in 0..ring {
        n += sift_ring_count(&*r, j);
    }
    n * topk_entry_size(wide)
}
pub use self::sift_ring_start as sift_rings_bytes;
pub unsafe fn sift_rs_f2a_rings_write(
    rings: &[SiftTopKHeapC],
    mut partial: u32,
    wide: bool,
    out: &mut dyn ScopeOut,
    rr: &mut SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    if !(1..=SIFT_SCOPE_TOPK_RINGS_CAP).contains(&rings.len()) {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope ring: invalid ring count"));
    }
    for (r, ring) in rings.iter().enumerate() {
        if sift_topk_truncated(ring) {
            partial |= 1u32 << r;
        }
    }
    let mut wn0 = 0u32;
    unsafe { sift_rs_f2a_topk_write(&rings[0], wide, out, &mut wn0) }?;
    rr.topk_count = wn0 as u16;
    let mut x = SiftScopeL2ExtraTopKC::default();
    for (r, ring) in rings.iter().enumerate().skip(1) {
        let r = r as u32;
        let mut wn = 0u32;
        unsafe { sift_rs_f2a_topk_write(ring, wide, out, &mut wn) }?;
        x.extra_count[(r - 1) as usize] = wn as u16;
        x.extra_flags |= l2x_present(r);
        if ((partial >> r) & 1) != 0 {
            x.extra_flags |= l2x_partial(r);
        }
    }
    unsafe {
        sift_pg_base::guard::copy_opt(
            ptr::from_ref(&x).cast::<u8>(),
            ptr::from_mut(&mut rr.reserved1[0]).cast::<u8>(),
            size_of::<SiftScopeL2ExtraTopKC>(),
        );
    }
    rr.flags |= SIFT_L2_HAS_TOPK | if (partial & 1) != 0 { SIFT_L2_TOPK_PARTIAL } else { 0 };
    Ok(())
}
pub unsafe fn sift_rings_excl_masks(rings: &[SiftTopKHeapC]) -> [u64; SIFT_SCOPE_TOPK_RINGS_CAP] {
    core::array::from_fn(|i| rings.get(i).map_or(0, |ring| unsafe { sift_topk_excl_mask(ring) }))
}
pub(crate) trait TimeEntry {
    fn id(&self) -> i32;
}
impl TimeEntry for SiftScopeMonthEntryC {
    fn id(&self) -> i32 {
        self.month_id
    }
}
impl TimeEntry for SiftScopeDayEntryC {
    fn id(&self) -> i32 {
        self.day_id
    }
}
impl TimeEntry for SiftMonthMapEntryC {
    fn id(&self) -> i32 {
        self.month_id
    }
}
fn bucket(id: i32, len: usize) -> usize {
    (id as u32).wrapping_mul(2_654_435_761) as usize & (len - 1)
}
pub(crate) fn note(ht: &mut [u32], id: i32, slot: u32) {
    let mut at = bucket(id, ht.len());
    while ht[at] != 0 {
        at = (at + 1) & (ht.len() - 1);
    }
    ht[at] = slot + 1;
}
pub(crate) fn indexed_time<T: TimeEntry>(ht: &[u32], entries: &[T], id: i32) -> Result<usize, usize> {
    let mut at = bucket(id, ht.len());
    loop {
        let slot = ht[at];
        if slot == 0 {
            return Err(entries.len());
        }
        let i = (slot - 1) as usize;
        if entries[i].id() == id {
            return Ok(i);
        }
        at = (at + 1) & (ht.len() - 1);
    }
}
pub(crate) struct IdixTable<'a, T> {
    pub(crate) unsorted: &'a mut bool,
    pub(crate) ht: &'a mut *mut u32,
    pub(crate) ht_cap: &'a mut u32,
    pub(crate) entries: *mut T,
    pub(crate) n: u32,
}
impl<'a> IdixTable<'a, SiftScopeMonthEntryC> {
    pub(crate) fn from_months(t: &'a mut crate::cube::abi::SiftScopeMonthTableC) -> Self {
        Self { unsorted: &mut t.unsorted, ht: &mut t.ht, ht_cap: &mut t.ht_cap, entries: t.e, n: t.n }
    }
}
impl<'a> IdixTable<'a, SiftMonthMapEntryC> {
    fn from_map(t: &'a mut SiftMonthMapAccC) -> Self {
        Self { unsorted: &mut t.unsorted, ht: &mut t.ht, ht_cap: &mut t.ht_cap, entries: t.e, n: t.n }
    }
}
impl<T: TimeEntry> IdixTable<'_, T> {
    unsafe fn rebuild(&mut self) -> Result<(), sift_host::SiftError> {
        let c = (u64::from(self.n) * 2).next_power_of_two().max(128);
        if c > (PG_MAX_ALLOC_SIZE / size_of::<u32>()) as u64 {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope summary time index exceeds size limit",
                "Use fewer distinct days or months per scope key.",
            ));
        }
        unsafe {
            pfree(core::mem::take(self.ht));
            *self.ht_cap = 0;
            *self.ht = sift_pg_base::pg::palloc0_checked(c as usize * size_of::<u32>())?.cast();
            *self.ht_cap = c as u32;
            let table = sift_pg_base::guard::opt_slice_mut(*self.ht, c as usize);
            for (i, e) in sift_pg_base::guard::opt_slice(self.entries, self.n as usize).iter().enumerate() {
                note(table, e.id(), i as u32);
            }
        }
        Ok(())
    }
    pub(crate) unsafe fn lookup(&self, key: i32) -> (bool, u32) {
        let entries = unsafe { sift_pg_base::guard::opt_slice(self.entries, self.n as usize) };
        let at = if *self.unsorted {
            indexed_time(unsafe { sift_pg_base::guard::opt_slice(*self.ht, *self.ht_cap as usize) }, entries, key)
        } else {
            entries.binary_search_by_key(&key, TimeEntry::id)
        };
        match at {
            Ok(i) => (true, i as u32),
            Err(i) => (false, i as u32),
        }
    }
    pub(crate) unsafe fn prepare_insert(&mut self, lo: &mut u32, sorted_max: u32) -> Result<(), sift_host::SiftError> {
        if !*self.unsorted && *lo < self.n {
            if self.n >= sorted_max {
                unsafe { self.rebuild()? };
                *self.unsorted = true;
                *lo = self.n;
            } else {
                unsafe {
                    let p = self.entries.add(*lo as usize);
                    ptr::copy(p, p.add(1), (self.n - *lo) as usize);
                }
            }
        }
        Ok(())
    }
    pub(crate) unsafe fn after_insert(&mut self, lo: u32) -> Result<(), sift_host::SiftError> {
        if *self.unsorted {
            if self.n * 2 > *self.ht_cap {
                return unsafe { self.rebuild() };
            }
            unsafe {
                note(
                    sift_pg_base::guard::opt_slice_mut(*self.ht, *self.ht_cap as usize),
                    (*self.entries.add(lo as usize)).id(),
                    lo,
                );
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_scope_ring_present(
    m: &crate::cube::abi::SiftScopeMetaC,
    rr: &SiftScopeL2RootC,
    ring: u32,
) -> bool {
    ring < m.ntopk_rings
        && (rr.flags & SIFT_L2_HAS_TOPK) != 0
        && (ring == 0 || (root_extra(rr).extra_flags & l2x_present(ring)) != 0)
}
pub(crate) fn sift_scope_ring_partial(rr: &SiftScopeL2RootC, ring: u32) -> bool {
    if ring == 0 {
        (rr.flags & SIFT_L2_TOPK_PARTIAL) != 0
    } else {
        (root_extra(rr).extra_flags & l2x_partial(ring)) != 0
    }
}
pub(crate) unsafe fn scope_topk_get_ring_inner(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if m.topk_packed.get() {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope rings are read before sift_scope_meta_ensure_topk unpacked them",
            ));
        }
        sift_pg_base::zero::zero_slice(out, SIFT_SCOPE_TOPK_CAP);
        if !sift_scope_ring_present(m, &*r, ring) {
            *n_out = 0;
            return Ok(());
        }
        let wide = (m.hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
        let esize = topk_entry_size(wide);
        let n = sift_ring_count(&*r, ring).min(SIFT_SCOPE_TOPK_CAP as u32);
        let at = sift_f2a_ring_offset(&*r) + u64::from(sift_ring_start(r, ring, wide));
        let tsec = m.topk.get();
        if at + u64::from(n) * u64::from(esize) > tsec.len() {
            *n_out = 0;
            return Ok(());
        }
        if let Some(ring) = tsec.memory() {
            sift_topk_read(
                ring[at as usize..].as_ptr().cast(),
                n,
                wide,
                sift_pg_base::guard::opt_slice_mut(out, n as usize),
            );
        } else {
            let mut bytes = [0u8; SIFT_SCOPE_TOPK_CAP * size_of::<SiftScopeTopKEntryWideC>()];
            tsec.read_into(at, &mut bytes[..(n * esize) as usize])?;
            sift_topk_read(
                bytes.as_ptr().cast::<c_char>(),
                n,
                wide,
                sift_pg_base::guard::opt_slice_mut(out, n as usize),
            );
        }
        *n_out = n;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scope_topk_get_ring(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { scope_topk_get_ring_inner(m, r, ring, out, &mut *n_out) }
}
pub fn sift_scope_ring_nulls_last(m: &crate::cube::abi::SiftScopeMetaC, ring: u32) -> bool {
    if ring >= m.ntopk_rings {
        return false;
    }
    if (m.hdr.flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return true;
    }
    ((topk_desc(&m.hdr).nulls_last_mask >> ring) & 1) != 0
}
pub fn sift_scope_ring_serves(
    m: &crate::cube::abi::SiftScopeMetaC,
    ring: u32,
    nulls_first: bool,
    leaf_not_null: bool,
) -> bool {
    ring < m.ntopk_rings && (leaf_not_null || (!nulls_first && sift_scope_ring_nulls_last(m, ring)))
}
/* ---- 2. Month map ---- */
pub unsafe fn sift_rs_f2a_mmap_add(
    ar: &mut SiftMonthMapAccC,
    month_id: i32,
    ordinal: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let last_hit = ar.last < ar.n && {
            sift_pg_base::guard::opt_slice(ar.e, ar.n as usize)[ar.last as usize].month_id == month_id
        };
        let mut lo = if last_hit { ar.last } else { IdixTable::from_map(ar).lookup(month_id).1 };
        let missing =
            lo == ar.n || { sift_pg_base::guard::opt_slice(ar.e, ar.n as usize)[lo as usize].month_id != month_id };
        if missing {
            if ar.n == ar.cap {
                ar.cap = if ar.cap == 0 { 8 } else { ar.cap * 2 };
                ar.e = crate::cube::common::regrow_in(
                    core::ptr::null_mut(),
                    ar.e.cast::<c_void>().cast(),
                    (ar.cap as usize) * size_of::<SiftMonthMapEntryC>(),
                )
                .cast::<SiftMonthMapEntryC>();
            }
            IdixTable::from_map(ar).prepare_insert(&mut lo, MMAP_SORTED_MAX)?;
            ar.n += 1;
            ar.e.add(lo as usize).write(SiftMonthMapEntryC { month_id, n: 0, cap: 0, pad: 0, ord: ptr::null_mut() });
            IdixTable::from_map(ar).after_insert(lo)?;
        }
        ar.last = lo;
        let e = &mut sift_pg_base::guard::opt_slice_mut(ar.e, ar.n as usize)[lo as usize];
        let dup_last =
            e.n > 0 && { sift_pg_base::guard::opt_slice(e.ord, e.n as usize)[(e.n - 1) as usize] == ordinal };
        if dup_last {
            return Ok(());
        }
        if e.n == e.cap {
            e.cap = if e.cap == 0 { 8 } else { e.cap * 2 };
            e.ord = crate::cube::common::regrow_in(
                core::ptr::null_mut(),
                e.ord.cast::<c_void>().cast(),
                (e.cap as usize) * size_of::<u32>(),
            )
            .cast::<u32>();
        }
        e.ord.add(e.n as usize).write(ordinal);
        e.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_mmap_free(a: &mut SiftMonthMapAccC) {
    unsafe {
        let ar = &mut *a;
        let e_s = sift_pg_base::guard::opt_slice(ar.e, (ar.n) as usize);
        for i in 0..ar.n {
            pfree(e_s[i as usize].ord.cast::<c_void>());
        }
        pfree(ar.e);
        pfree(ar.ht);
        *a = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
unsafe fn remap_arrival(ranges: Section<'_>, arrival: u32) -> Result<u32, sift_host::SiftError> {
    crate::f2::cube::abi::sift_f2a_bld_phase_visit(9);
    let rsz = size_of::<SiftArrivalRangeC>() as u64;
    let mut hi = (ranges.len() / rsz) as u32;
    let mut lo = 0u32;
    let read_range =
        |idx: u32| -> Result<SiftArrivalRangeC, sift_host::SiftError> { ranges.read(u64::from(idx) * rsz) };
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if read_range(mid)?.first <= arrival {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let range = read_range(lo)?;
    Ok(range.final_ord + (arrival - range.first))
}
