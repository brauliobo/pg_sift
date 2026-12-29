use crate::f2::cube::abi::{
    SIFT_GRANULE_ROW_BITS, SIFT_GRANULE_ROW_MASK, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS,
    SIFT_L2_HAS_TOPK, SIFT_L2_TOPK_PARTIAL, SIFT_MMAP_BITSET, SIFT_MMAP_LIST16, SIFT_MMAP_LIST32,
    SIFT_RING_KIND_ORDINAL, SIFT_RING_KIND_TIMESTAMP, SIFT_SCOPE_PURE_GRANULE,
    SIFT_SCOPE_RING_NONNULL_PCT, SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_RINGS_CAP,
    SIFT_SMETA_MULTI_TOPK, SIFT_SMETA_TOPK_WIDE, SIFT_TSTRIDE_ROWS, SiftArrivalRangeC,
    SiftMonthMapAccC, SiftMonthMapEntryC, SiftScopeGranRefC, SiftScopeL1NodeC,
    SiftScopeL2ExtraTopKC, SiftScopeL2RootC, SiftScopeMetaHeaderC, SiftScopeMonthBucketC,
    SiftScopeMonthCellC, SiftScopeMonthMapHeaderC, SiftScopeNewestC, SiftScopeRingCandC,
    SiftScopeSectionC, SiftScopeSpanC, SiftScopeTopKDescC, SiftScopeTopKEntryC,
    SiftScopeTopKEntryWideC, SiftTimeStrideC, SiftTopKHeapC, sift_f2a_bytes_read,
    sift_f2a_ent_live, sift_f2a_ent_meta_excl_covered, sift_f2a_ent_ring_zone,
    sift_f2a_ent_scan_ring, sift_f2a_ent_scan_stride, sift_f2a_ent_strides,
    sift_f2a_l2_month_dir_off, sift_f2a_meta_topk_full, sift_f2a_monthmap_offset,
    sift_f2a_ring_offset, sift_f2a_scope_key_refs, sift_f2a_scope_node_at,
    sift_f2a_scope_root_ordinal, sift_f2a_spec_rings_info, sift_f2a_spec_rings_set,
};
use crate::f2::cube::cube::scope_month_of;
use crate::f2::cube::dayblock::{sift_scope_month_end, sift_scope_month_start};
use crate::f2::cube::dim::{sift_idix_find, sift_idix_note, sift_rs_f2a_idix_rebuild};
use crate::f2::cube::heap::{
    sift_newest_cmp, sift_rs_f2a_topk_write, sift_topk_excl_mask, sift_topk_truncated,
};
use crate::f2::cube::object_excl::{
    sift_rs_f2a_scope_excl_months, sift_rs_f2a_scope_ring_excl_mask,
};
use crate::f2::cube::wire::{put_pod, si_append};
use crate::f2::cube::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(crate) mod monthmap;
pub mod rings;
pub use monthmap::{
    sift_rs_f2a_mmap_write, sift_rs_f2a_scope_monthmap_bucket_granules,
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_ngranules,
    sift_rs_f2a_scope_monthmap_nmonths,
};
pub use rings::{
    sift_rs_f2a_scope_latest, sift_rs_f2a_scope_latest_ring, sift_rs_f2a_scope_monthmap_granules,
    sift_rs_f2a_scope_ring_ties, sift_scope_rings_pick,
};
const MMAP_SORTED_MAX: u32 = 16;
#[inline]
const fn topk_entry_size(wide: bool) -> u32 {
    if wide {
        size_of::<SiftScopeTopKEntryWideC>() as u32
    } else {
        size_of::<SiftScopeTopKEntryC>() as u32
    }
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
        ptr::copy_nonoverlapping(
            ptr::from_ref(&r.reserved1[0]).cast::<u8>(),
            ptr::from_mut(&mut x).cast::<u8>(),
            size_of::<SiftScopeL2ExtraTopKC>(),
        );
    }
    x
}
pub(crate) unsafe fn sift_topk_read(
    slot: *const c_char,
    n: u32,
    wide: bool,
    out: *mut SiftScopeNewestC,
) {
    unsafe {
        let mut prev_time = 0i64;
        for i in 0..n {
            let mut entry = if wide {
                let mut e = SiftScopeTopKEntryWideC::default();
                ptr::copy_nonoverlapping(
                    slot.add((i as usize) * size_of::<SiftScopeTopKEntryWideC>())
                        .cast::<u8>(),
                    ptr::from_mut(&mut e).cast::<u8>(),
                    size_of::<SiftScopeTopKEntryWideC>(),
                );
                SiftScopeNewestC {
                    time: e.time,
                    gidx: e.gidx,
                    row_ord: u32::from(e.row_ord),
                }
            } else {
                let mut e = SiftScopeTopKEntryC::default();
                ptr::copy_nonoverlapping(
                    slot.add((i as usize) * size_of::<SiftScopeTopKEntryC>())
                        .cast::<u8>(),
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
            *out.add(i as usize) = entry;
        }
    }
}
pub(crate) fn sift_hdr_rings(hr: &SiftScopeMetaHeaderC) -> u32 {
    if (hr.flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return 1;
    }
    let mut d = SiftScopeTopKDescC::default();
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&hr.reserved[0]).cast::<u8>(),
            ptr::from_mut(&mut d).cast::<u8>(),
            size_of::<SiftScopeTopKDescC>(),
        );
    }
    u32::from(d.ntopk_rings).max(1)
}
pub fn sift_ring_count(r: &SiftScopeL2RootC, ring: u32) -> u32 {
    let rr = r;
    if ring == 0 {
        u32::from(rr.topk_count)
    } else {
        u32::from(root_extra(rr).extra_count[(ring - 1) as usize])
    }
}
pub unsafe fn sift_ring_start(r: *const SiftScopeL2RootC, ring: u32, wide: bool) -> u32 {
    let mut n = 0u32;
    for j in 0..ring {
        n += unsafe { sift_ring_count(&*r, j) };
    }
    n * topk_entry_size(wide)
}
pub use self::sift_ring_start as sift_rings_bytes;
pub unsafe fn sift_rs_f2a_rings_write(
    rings: *const SiftTopKHeapC,
    nrings: u32,
    mut partial: u32,
    wide: bool,
    out: *mut c_void,
    rr: &mut SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        if !(1..=SIFT_SCOPE_TOPK_RINGS_CAP as u32).contains(&nrings) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope ring: invalid ring count",
            );
        }
        for r in 0..nrings {
            if unsafe { sift_topk_truncated(rings.add(r as usize)) } {
                partial |= 1u32 << r;
            }
        }
        let mut wn0 = 0u32;
        crate::try_status!(unsafe {
            crate::status_of(err, sift_rs_f2a_topk_write(rings, wide, out, &mut wn0))
        });
        rr.topk_count = wn0 as u16;
        let mut x = SiftScopeL2ExtraTopKC::default();
        for r in 1..nrings {
            let mut wn = 0u32;
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2a_topk_write(rings.add(r as usize), wide, out, &mut wn),
                )
            });
            x.extra_count[(r - 1) as usize] = wn as u16;
            x.extra_flags |= l2x_present(r);
            if ((partial >> r) & 1) != 0 {
                x.extra_flags |= l2x_partial(r);
            }
        }
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(&x).cast::<u8>(),
                ptr::from_mut(&mut rr.reserved1[0]).cast::<u8>(),
                size_of::<SiftScopeL2ExtraTopKC>(),
            );
        }
        rr.flags |= SIFT_L2_HAS_TOPK
            | if (partial & 1) != 0 {
                SIFT_L2_TOPK_PARTIAL
            } else {
                0
            };
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rings_excl_masks(rings: *const SiftTopKHeapC, nrings: u32, masks: *mut u64) {
    for r in 0..SIFT_SCOPE_TOPK_RINGS_CAP as u32 {
        let m = if r < nrings {
            unsafe { sift_topk_excl_mask(rings.add(r as usize)) }
        } else {
            0
        };
        unsafe { *masks.add(r as usize) = m };
    }
}
pub(super) struct MetaTopkInfo {
    pub(super) hdr_flags: u32,
    pub(super) ntopk_rings: u32,
    pub(super) topk_packed: bool,
    pub(super) reserved0: u64,
    pub(super) topk_sec: *const SiftScopeSectionC,
    pub(super) monthmap_sec: *const SiftScopeSectionC,
    pub(super) l2_sec: *const SiftScopeSectionC,
}
sift_pg_base::from_zeros!(MetaTopkInfo);
pub(super) unsafe fn meta_topk_info(m: *const crate::cube::abi::SiftScopeMetaC) -> MetaTopkInfo {
    let mut info: MetaTopkInfo = FromZeros::new_zeroed();
    let MetaTopkInfo {
        hdr_flags,
        ntopk_rings,
        topk_packed,
        reserved0,
        topk_sec,
        monthmap_sec,
        l2_sec,
    } = &mut info;
    unsafe {
        sift_f2a_meta_topk_full(
            m,
            &mut *hdr_flags,
            &mut *ntopk_rings,
            &mut *topk_packed,
            &mut *reserved0,
            &mut *topk_sec,
            &mut *monthmap_sec,
            &mut *l2_sec,
        );
    }
    info
}
pub(crate) struct IdixTable<'a> {
    pub(crate) unsorted: &'a mut bool,
    pub(crate) ht: &'a mut *mut u32,
    pub(crate) ht_cap: &'a mut u32,
    pub(crate) entries: *mut c_void,
    pub(crate) stride: usize,
    pub(crate) n: u32,
}
impl<'a> IdixTable<'a> {
    pub(crate) fn from_months(tr: &'a mut crate::f2::cube::abi::SiftScopeMonthTableC) -> Self {
        Self {
            unsorted: &mut tr.unsorted,
            ht: &mut tr.ht,
            ht_cap: &mut tr.ht_cap,
            entries: tr.e.cast(),
            stride: size_of::<crate::f2::cube::abi::SiftScopeMonthEntryC>(),
            n: tr.n,
        }
    }
    pub(crate) fn from_days(tr: &'a mut crate::f2::cube::abi::SiftScopeDayTableC) -> Self {
        Self {
            unsorted: &mut tr.unsorted,
            ht: &mut tr.ht,
            ht_cap: &mut tr.ht_cap,
            entries: tr.e.cast(),
            stride: size_of::<crate::f2::cube::abi::SiftScopeDayEntryC>(),
            n: tr.n,
        }
    }
    pub(crate) unsafe fn lookup(&self, key: i32) -> (bool, u32) {
        unsafe {
            if *self.unsorted {
                let i = sift_idix_find(
                    *self.ht,
                    *self.ht_cap,
                    self.entries.cast_const().cast(),
                    self.stride,
                    key,
                );
                if i >= 0 {
                    (true, i as u32)
                } else {
                    (false, self.n)
                }
            } else {
                let mut f = false;
                let idx = crate::f2::cube::dim::sift_idix_search(
                    self.entries.cast_const().cast(),
                    self.stride,
                    self.n,
                    key,
                    &mut f,
                );
                (f, idx)
            }
        }
    }
    pub(crate) unsafe fn prepare_insert(
        &mut self,
        lo: &mut u32,
        sorted_max: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        unsafe {
            if !*self.unsorted && *lo < self.n && self.n >= sorted_max {
                *self.unsorted = true;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_idix_rebuild(
                        self.ht,
                        self.ht_cap,
                        self.entries.cast_const().cast(),
                        self.stride,
                        self.n
                    )
                ));
                *lo = self.n;
            }
            if !*self.unsorted && *lo < self.n {
                ptr::copy(
                    self.entries.cast::<u8>().add((*lo as usize) * self.stride),
                    self.entries
                        .cast::<u8>()
                        .add((*lo as usize + 1) * self.stride),
                    ((self.n - *lo) as usize) * self.stride,
                );
            }
            SiftStatus::Ok
        }
    }
    pub(crate) unsafe fn after_insert(
        &mut self,
        new_n: u32,
        lo: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        unsafe {
            crate::status_of(
                err,
                idix_after_insert(
                    *self.unsorted,
                    self.ht,
                    self.ht_cap,
                    self.entries,
                    self.stride,
                    new_n,
                    lo,
                ),
            )
        }
    }
}
unsafe fn idix_after_insert(
    unsorted: bool,
    ht: &mut *mut u32,
    ht_cap: &mut u32,
    entries: *const c_void,
    stride: usize,
    n: u32,
    lo: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        if unsorted && n * 2 > *ht_cap {
            return unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2a_idix_rebuild(ht, ht_cap, entries.cast(), stride, n),
                )
            };
        }
        if unsorted {
            unsafe { sift_idix_note(*ht, *ht_cap, entries.cast(), stride, lo) };
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_scope_ring_present(
    m: *const crate::cube::abi::SiftScopeMetaC,
    rr: &SiftScopeL2RootC,
    ring: u32,
) -> bool {
    let info = unsafe { meta_topk_info(m) };
    ring < info.ntopk_rings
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
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let info = meta_topk_info(m);
        if info.topk_packed {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope rings are read before sift_scope_meta_ensure_topk unpacked them",
            );
        }
        ptr::write_bytes(out, 0, SIFT_SCOPE_TOPK_CAP);
        if !sift_scope_ring_present(m, &*r, ring) {
            *n_out = 0;
            return SiftStatus::Ok;
        }
        let wide = (info.hdr_flags & SIFT_SMETA_TOPK_WIDE) != 0;
        let esize = topk_entry_size(wide);
        let n = sift_ring_count(&*r, ring).min(SIFT_SCOPE_TOPK_CAP as u32);
        let at = sift_f2a_ring_offset(&*r) + u64::from(sift_ring_start(r, ring, wide));
        let tsec = &*info.topk_sec;
        if at + u64::from(n) * u64::from(esize) > tsec.len {
            *n_out = 0;
            return SiftStatus::Ok;
        }
        if !tsec.p.is_null() {
            sift_topk_read(tsec.p.add(at as usize), n, wide, out);
        } else {
            let mut bytes = [0u8; SIFT_SCOPE_TOPK_CAP * size_of::<SiftScopeTopKEntryWideC>()];
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(
                    info.topk_sec,
                    at,
                    u64::from(n) * u64::from(esize),
                    bytes.as_mut_ptr().cast::<c_void>().cast()
                )
            ));
            sift_topk_read(bytes.as_ptr().cast::<c_char>(), n, wide, out);
        }
        *n_out = n;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_topk_get_ring(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { scope_topk_get_ring_inner(m, r, ring, out, &mut *n_out) }
}
pub unsafe fn sift_scope_ring_nulls_last(
    m: *const crate::cube::abi::SiftScopeMetaC,
    ring: u32,
) -> bool {
    let info = unsafe { meta_topk_info(m) };
    if ring >= info.ntopk_rings {
        return false;
    }
    if (info.hdr_flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return true;
    }
    let mut d = SiftScopeTopKDescC::default();
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&info.reserved0).cast::<u8>(),
            ptr::from_mut(&mut d).cast::<u8>(),
            size_of::<SiftScopeTopKDescC>(),
        );
    }
    ((d.nulls_last_mask >> ring) & 1) != 0
}
pub unsafe fn sift_scope_ring_serves(
    m: *const crate::cube::abi::SiftScopeMetaC,
    ring: u32,
    nulls_first: bool,
    leaf_not_null: bool,
) -> bool {
    let info = unsafe { meta_topk_info(m) };
    ring < info.ntopk_rings
        && (leaf_not_null || (!nulls_first && unsafe { sift_scope_ring_nulls_last(m, ring) }))
}
/* ---- 2. Month map ---- */
pub unsafe fn sift_rs_f2a_mmap_add(
    ar: &mut SiftMonthMapAccC,
    month_id: i32,
    ordinal: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut lo = 0u32;
        let last_hit = ar.last < ar.n && { (*ar.e.add(ar.last as usize)).month_id == month_id };
        if last_hit {
            lo = ar.last;
        } else if ar.unsorted {
            let at = sift_idix_find(
                ar.ht,
                ar.ht_cap,
                ar.e.cast::<c_void>().cast_const().cast(),
                size_of::<SiftMonthMapEntryC>(),
                month_id,
            );
            lo = if at < 0 { ar.n } else { at as u32 };
        } else {
            let mut hi = ar.n;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if (*ar.e.add(mid as usize)).month_id < month_id {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
        }
        let missing = lo == ar.n || { (*ar.e.add(lo as usize)).month_id != month_id };
        if missing {
            if ar.n == ar.cap {
                ar.cap = if ar.cap == 0 { 8 } else { ar.cap * 2 };
                ar.e = repalloc_or_alloc(
                    ar.e.cast::<c_void>().cast(),
                    (ar.cap as usize) * size_of::<SiftMonthMapEntryC>(),
                )
                .cast::<SiftMonthMapEntryC>();
            }
            crate::call_host_ptr(|err| {
                IdixTable {
                    unsorted: &mut ar.unsorted,
                    ht: &mut ar.ht,
                    ht_cap: &mut ar.ht_cap,
                    entries: ar.e.cast::<c_void>(),
                    stride: size_of::<SiftMonthMapEntryC>(),
                    n: ar.n,
                }
                .prepare_insert(&mut lo, MMAP_SORTED_MAX, err)
            })?;
            ar.n += 1;
            *ar.e.add(lo as usize) = SiftMonthMapEntryC {
                month_id,
                n: 0,
                cap: 0,
                pad: 0,
                ord: ptr::null_mut(),
            };
            idix_after_insert(
                ar.unsorted,
                &mut ar.ht,
                &mut ar.ht_cap,
                ar.e.cast::<c_void>(),
                size_of::<SiftMonthMapEntryC>(),
                ar.n,
                lo,
            )?;
        }
        ar.last = lo;
        let e = &mut *ar.e.add(lo as usize);
        let dup_last = e.n > 0 && { *e.ord.add((e.n - 1) as usize) == ordinal };
        if dup_last {
            return Ok(());
        }
        if e.n == e.cap {
            e.cap = if e.cap == 0 { 8 } else { e.cap * 2 };
            e.ord = repalloc_or_alloc(
                e.ord.cast::<c_void>().cast(),
                (e.cap as usize) * size_of::<u32>(),
            )
            .cast::<u32>();
        }
        *e.ord.add(e.n as usize) = ordinal;
        e.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_mmap_free(a: *mut SiftMonthMapAccC) {
    unsafe {
        if a.is_null() {
            return;
        }
        let ar = &mut *a;
        for i in 0..ar.n {
            pfree((*ar.e.add(i as usize)).ord.cast::<c_void>());
        }
        pfree(ar.e);
        pfree(ar.ht);
        ptr::write_bytes(a, 0, 1);
    }
}
unsafe fn remap_arrival(
    ranges: *const SiftScopeSectionC,
    arrival: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_bld_phase_visit(9);
        let rsz = size_of::<SiftArrivalRangeC>() as u64;
        let mut hi = ((*ranges).len / rsz) as u32;
        let mut lo = 0u32;
        let read_range = |idx: u32| -> Result<SiftArrivalRangeC, SiftStatus> {
            crate::f2::cube::read_pod(ranges, u64::from(idx) * rsz, err)
        };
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
}
