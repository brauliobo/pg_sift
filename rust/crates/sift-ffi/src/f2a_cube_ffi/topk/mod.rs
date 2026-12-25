//! Live Rust replacement for `src/col/f2/cube/topk.c`.
//!
//! Ring decoders/encoders, month-map accumulator and binary-search reader,
//! newest-row Top-K queries, tie collection, and ring candidate selection.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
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
use crate::f2a_cube_ffi::cube::scope_month_of;
use crate::f2a_cube_ffi::dayblock::{sift_scope_month_end, sift_scope_month_start};
use crate::f2a_cube_ffi::dim::{sift_idix_find, sift_idix_note, sift_rs_f2a_idix_rebuild};
use crate::f2a_cube_ffi::heap::{
    sift_newest_cmp, sift_rs_f2a_topk_write, sift_topk_excl_mask, sift_topk_truncated,
};
use crate::f2a_cube_ffi::object_excl::{
    sift_rs_f2a_scope_excl_months, sift_rs_f2a_scope_ring_excl_mask,
};
use crate::f2a_cube_ffi::wire::{put_pod, si_append};
use crate::f2a_cube_ffi::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};

pub(crate) mod monthmap;
pub(crate) mod rings;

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
    // SAFETY: `r.reserved1[0]` is 8 bytes matching `SiftScopeL2ExtraTopKC`.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&r.reserved1[0]).cast::<u8>(),
            ptr::from_mut(&mut x).cast::<u8>(),
            size_of::<SiftScopeL2ExtraTopKC>(),
        );
    }
    x
}

/// # Safety
/// `slot` (for `n` entries) and `out` (for `n` entries) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_topk_read(
    slot: *const c_char,
    n: u32,
    wide: bool,
    out: *mut SiftScopeNewestC,
) {
    let mut prev_time = 0i64;
    #[allow(clippy::needless_range_loop)]
    for i in 0..n {
        let mut entry = if wide {
            let mut e = SiftScopeTopKEntryWideC::default();
            // SAFETY: reads 16-byte wide entry.
            unsafe {
                ptr::copy_nonoverlapping(
                    slot.add((i as usize) * size_of::<SiftScopeTopKEntryWideC>())
                        .cast::<u8>(),
                    ptr::from_mut(&mut e).cast::<u8>(),
                    size_of::<SiftScopeTopKEntryWideC>(),
                );
            }
            SiftScopeNewestC {
                time: e.time,
                gidx: e.gidx,
                row_ord: u32::from(e.row_ord),
            }
        } else {
            let mut e = SiftScopeTopKEntryC::default();
            // SAFETY: reads 12-byte compact entry.
            unsafe {
                ptr::copy_nonoverlapping(
                    slot.add((i as usize) * size_of::<SiftScopeTopKEntryC>())
                        .cast::<u8>(),
                    ptr::from_mut(&mut e).cast::<u8>(),
                    size_of::<SiftScopeTopKEntryC>(),
                );
            }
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
        // SAFETY: `i < n`.
        unsafe { *out.add(i as usize) = entry };
    }
}

/// # Safety
/// `hdr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hdr_rings(hdr: *const SiftScopeMetaHeaderC) -> u32 {
    // SAFETY: `hdr` is valid.
    let hr = unsafe { &*hdr };
    if (hr.flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return 1;
    }
    let mut d = SiftScopeTopKDescC::default();
    // SAFETY: copies 8-byte descriptor from `reserved[0]`.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&hr.reserved[0]).cast::<u8>(),
            ptr::from_mut(&mut d).cast::<u8>(),
            size_of::<SiftScopeTopKDescC>(),
        );
    }
    u32::from(d.ntopk_rings).max(1)
}

/// # Safety
/// `r` must be valid.
pub unsafe extern "C" fn sift_ring_count(r: *const SiftScopeL2RootC, ring: u32) -> u32 {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if ring == 0 {
        u32::from(rr.topk_count)
    } else {
        u32::from(root_extra(rr).extra_count[(ring - 1) as usize])
    }
}

/// # Safety
/// `r` must be valid.
pub unsafe extern "C" fn sift_ring_start(r: *const SiftScopeL2RootC, ring: u32, wide: bool) -> u32 {
    let mut n = 0u32;
    for j in 0..ring {
        // SAFETY: `r` is valid.
        n += unsafe { sift_ring_count(r, j) };
    }
    n * topk_entry_size(wide)
}

/// # Safety
/// `r` must be valid.
pub unsafe extern "C" fn sift_rings_bytes(
    r: *const SiftScopeL2RootC,
    nrings: u32,
    wide: bool,
) -> u32 {
    // SAFETY: delegates to `sift_ring_start`.
    unsafe { sift_ring_start(r, nrings, wide) }
}

/// FFI entrypoint for `sift_rings_write`.
///
/// # Safety
/// `rings`, `out`, and `root` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_rings_write(
    rings: *const SiftTopKHeapC,
    nrings: u32,
    mut partial: u32,
    wide: bool,
    out: *mut c_void,
    root: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !(1..=SIFT_SCOPE_TOPK_RINGS_CAP).contains(&nrings) {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope ring: invalid ring count",
        );
    }
    for r in 0..nrings {
        // SAFETY: `r < nrings`.
        if unsafe { sift_topk_truncated(rings.add(r as usize)) } {
            partial |= 1u32 << r;
        }
    }
    let mut wn0 = 0u32;
    // SAFETY: writes ring 0.
    crate::try_status!(unsafe { sift_rs_f2a_topk_write(rings, wide, out, &mut wn0, err) });
    // SAFETY: `root` is valid.
    let rr = unsafe { &mut *root };
    rr.topk_count = wn0 as u16;
    let mut x = SiftScopeL2ExtraTopKC::default();
    for r in 1..nrings {
        let mut wn = 0u32;
        // SAFETY: writes extra ring `r`.
        crate::try_status!(unsafe {
            sift_rs_f2a_topk_write(rings.add(r as usize), wide, out, &mut wn, err)
        });
        x.extra_count[(r - 1) as usize] = wn as u16;
        x.extra_flags |= l2x_present(r);
        if ((partial >> r) & 1) != 0 {
            x.extra_flags |= l2x_partial(r);
        }
    }
    // SAFETY: writes 8-byte `x` into `rr.reserved1[0]`.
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
}

/// # Safety
/// `rings` (for `nrings`) and `masks` (for `SIFT_SCOPE_TOPK_RINGS_CAP`) must be valid.
pub unsafe extern "C" fn sift_rings_excl_masks(
    rings: *const SiftTopKHeapC,
    nrings: u32,
    masks: *mut u64,
) {
    for r in 0..SIFT_SCOPE_TOPK_RINGS_CAP {
        let m = if r < nrings {
            // SAFETY: `r < nrings`.
            unsafe { sift_topk_excl_mask(rings.add(r as usize)) }
        } else {
            0
        };
        // SAFETY: `r < SIFT_SCOPE_TOPK_RINGS_CAP`.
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

pub(super) unsafe fn meta_topk_info(m: *const c_void) -> MetaTopkInfo {
    // SAFETY: POD/pointer fields initialized immediately by `sift_f2a_meta_topk_full`.
    let mut info: MetaTopkInfo = unsafe { core::mem::zeroed() };
    let MetaTopkInfo {
        hdr_flags,
        ntopk_rings,
        topk_packed,
        reserved0,
        topk_sec,
        monthmap_sec,
        l2_sec,
    } = &mut info;
    // SAFETY: queries topk metadata.
    unsafe {
        sift_f2a_meta_topk_full(
            m,
            hdr_flags,
            ntopk_rings,
            topk_packed,
            reserved0,
            topk_sec,
            monthmap_sec,
            l2_sec,
        );
    }
    info
}

/// Mutable view of a sorted-or-hashed `i32`-keyed table (`SiftScopeMonthTableC` / `SiftScopeDayTableC`).
pub(crate) struct IdixTable<'a> {
    pub(crate) unsorted: &'a mut bool,
    pub(crate) ht: &'a mut *mut u32,
    pub(crate) ht_cap: &'a mut u32,
    pub(crate) entries: *mut c_void,
    pub(crate) stride: usize,
    pub(crate) n: u32,
}

impl<'a> IdixTable<'a> {
    pub(crate) fn from_months(tr: &'a mut crate::f2a_cube_ffi::abi::SiftScopeMonthTableC) -> Self {
        Self {
            unsorted: &mut tr.unsorted,
            ht: &mut tr.ht,
            ht_cap: &mut tr.ht_cap,
            entries: tr.e.cast(),
            stride: size_of::<crate::f2a_cube_ffi::abi::SiftScopeMonthEntryC>(),
            n: tr.n,
        }
    }

    pub(crate) fn from_days(tr: &'a mut crate::f2a_cube_ffi::abi::SiftScopeDayTableC) -> Self {
        Self {
            unsorted: &mut tr.unsorted,
            ht: &mut tr.ht,
            ht_cap: &mut tr.ht_cap,
            entries: tr.e.cast(),
            stride: size_of::<crate::f2a_cube_ffi::abi::SiftScopeDayEntryC>(),
            n: tr.n,
        }
    }

    /// Looks up `key`, returning `(found, slot_or_insert_pos)`.
    ///
    /// # Safety
    /// Table pointers must be valid for `self.n` entries of size `self.stride`.
    pub(crate) unsafe fn lookup(&self, key: i32) -> (bool, u32) {
        if *self.unsorted {
            // SAFETY: probes hash index.
            let i =
                unsafe { sift_idix_find(*self.ht, *self.ht_cap, self.entries, self.stride, key) };
            if i >= 0 {
                (true, i as u32)
            } else {
                (false, self.n)
            }
        } else {
            let mut f = false;
            // SAFETY: binary searches sorted entries.
            let idx = unsafe {
                crate::f2a_cube_ffi::dim::sift_idix_search(
                    self.entries,
                    self.stride,
                    self.n,
                    key,
                    &mut f,
                )
            };
            (f, idx)
        }
    }

    /// Prepares insertion slot `*lo` (rebuilding hash index when crossing `sorted_max` or shifting).
    ///
    /// # Safety
    /// `self.entries` must have capacity for at least `self.n + 1` elements of `self.stride` bytes.
    pub(crate) unsafe fn prepare_insert(
        &mut self,
        lo: &mut u32,
        sorted_max: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if !*self.unsorted && *lo < self.n && self.n >= sorted_max {
            *self.unsorted = true;
            // SAFETY: builds hash index.
            crate::try_status!(unsafe {
                sift_rs_f2a_idix_rebuild(
                    self.ht,
                    self.ht_cap,
                    self.entries,
                    self.stride,
                    self.n,
                    err,
                )
            });
            *lo = self.n;
        }
        if !*self.unsorted && *lo < self.n {
            // SAFETY: shifts trailing entries right by 1.
            unsafe {
                ptr::copy(
                    self.entries.cast::<u8>().add((*lo as usize) * self.stride),
                    self.entries
                        .cast::<u8>()
                        .add((*lo as usize + 1) * self.stride),
                    ((self.n - *lo) as usize) * self.stride,
                );
            }
        }
        SiftStatus::Ok
    }

    /// Updates hash index after inserting at `lo` (with new count `new_n`).
    ///
    /// # Safety
    /// `self.entries` must hold `new_n` initialized entries.
    pub(crate) unsafe fn after_insert(
        &mut self,
        new_n: u32,
        lo: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: updates or rebuilds hash index after insert.
        unsafe {
            idix_after_insert(
                *self.unsorted,
                self.ht,
                self.ht_cap,
                self.entries,
                self.stride,
                new_n,
                lo,
                err,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn idix_after_insert(
    unsorted: bool,
    ht: &mut *mut u32,
    ht_cap: &mut u32,
    entries: *const c_void,
    stride: usize,
    n: u32,
    lo: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsorted && n * 2 > *ht_cap {
        // SAFETY: rebuilds hash index.
        return unsafe { sift_rs_f2a_idix_rebuild(ht, ht_cap, entries, stride, n, err) };
    }
    if unsorted {
        // SAFETY: notes slot `lo`.
        unsafe { sift_idix_note(*ht, *ht_cap, entries, stride, lo) };
    }
    SiftStatus::Ok
}

/// # Safety
/// `m` and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ring_present(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    ring: u32,
) -> bool {
    // SAFETY: queries topk metadata.
    let info = unsafe { meta_topk_info(m) };
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    ring < info.ntopk_rings
        && (rr.flags & SIFT_L2_HAS_TOPK) != 0
        && (ring == 0 || (root_extra(rr).extra_flags & l2x_present(ring)) != 0)
}

/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ring_partial(r: *const SiftScopeL2RootC, ring: u32) -> bool {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if ring == 0 {
        (rr.flags & SIFT_L2_TOPK_PARTIAL) != 0
    } else {
        (root_extra(rr).extra_flags & l2x_partial(ring)) != 0
    }
}

pub(crate) unsafe fn scope_topk_get_ring_inner(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries topk metadata.
    let info = unsafe { meta_topk_info(m) };
    if info.topk_packed {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope rings are read before sift_scope_meta_ensure_topk unpacked them",
        );
    }
    // SAFETY: zeroes output buffer.
    unsafe { ptr::write_bytes(out, 0, SIFT_SCOPE_TOPK_CAP as usize) };
    // SAFETY: checks ring presence.
    if !unsafe { sift_scope_ring_present(m, r, ring) } {
        *n_out = 0;
        return SiftStatus::Ok;
    }
    let wide = (info.hdr_flags & SIFT_SMETA_TOPK_WIDE) != 0;
    let esize = topk_entry_size(wide);
    // SAFETY: reads ring count and offset.
    let n = unsafe { sift_ring_count(r, ring) }.min(SIFT_SCOPE_TOPK_CAP);
    // SAFETY: computes ring start offset.
    let at =
        unsafe { sift_f2a_ring_offset(r) } + u64::from(unsafe { sift_ring_start(r, ring, wide) });
    // SAFETY: `info.topk_sec` is valid.
    let tsec = unsafe { &*info.topk_sec };
    if at + u64::from(n) * u64::from(esize) > tsec.len {
        *n_out = 0;
        return SiftStatus::Ok;
    }
    if !tsec.p.is_null() {
        // SAFETY: `tsec.p + at` spans `n * esize` bytes.
        unsafe { sift_topk_read(tsec.p.add(at as usize), n, wide, out) };
    } else {
        let mut bytes =
            [0u8; (SIFT_SCOPE_TOPK_CAP as usize) * size_of::<SiftScopeTopKEntryWideC>()];
        // SAFETY: reads ring bytes.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                info.topk_sec.cast::<c_void>(),
                at,
                u64::from(n) * u64::from(esize),
                bytes.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
        // SAFETY: decodes ring entries.
        unsafe { sift_topk_read(bytes.as_ptr().cast::<c_char>(), n, wide, out) };
    }
    *n_out = n;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_topk_get_ring`.
///
/// # Safety
/// Pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_topk_get_ring(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    unsafe { scope_topk_get_ring_inner(m, r, ring, out, &mut *n_out, err) }
}

/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_scope_ring_nulls_last(m: *const c_void, ring: u32) -> bool {
    // SAFETY: queries topk metadata.
    let info = unsafe { meta_topk_info(m) };
    if ring >= info.ntopk_rings {
        return false;
    }
    if (info.hdr_flags & SIFT_SMETA_MULTI_TOPK) == 0 {
        return true;
    }
    let mut d = SiftScopeTopKDescC::default();
    // SAFETY: copies 8-byte descriptor from `info.reserved0`.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&info.reserved0).cast::<u8>(),
            ptr::from_mut(&mut d).cast::<u8>(),
            size_of::<SiftScopeTopKDescC>(),
        );
    }
    ((d.nulls_last_mask >> ring) & 1) != 0
}

/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ring_serves(
    m: *const c_void,
    ring: u32,
    nulls_first: bool,
    leaf_not_null: bool,
) -> bool {
    // SAFETY: queries topk metadata.
    let info = unsafe { meta_topk_info(m) };
    // SAFETY: `m` is valid.
    ring < info.ntopk_rings
        && (leaf_not_null || (!nulls_first && unsafe { sift_scope_ring_nulls_last(m, ring) }))
}

/* ---- 2. Month map ---- */

/// FFI entrypoint for `sift_mmap_add`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mmap_add(
    a: *mut SiftMonthMapAccC,
    month_id: i32,
    ordinal: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let mut lo = 0u32;
    let last_hit = ar.last < ar.n && {
        // SAFETY: `ar.last < ar.n`.
        unsafe { (*ar.e.add(ar.last as usize)).month_id == month_id }
    };
    if last_hit {
        lo = ar.last;
    } else if ar.unsorted {
        // SAFETY: probes id hash table.
        let at = unsafe {
            sift_idix_find(
                ar.ht,
                ar.ht_cap,
                ar.e.cast::<c_void>(),
                size_of::<SiftMonthMapEntryC>(),
                month_id,
            )
        };
        lo = if at < 0 { ar.n } else { at as u32 };
    } else {
        let mut hi = ar.n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            // SAFETY: `mid < ar.n`.
            if unsafe { (*ar.e.add(mid as usize)).month_id } < month_id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
    }
    let missing = lo == ar.n || {
        // SAFETY: `lo < ar.n`.
        unsafe { (*ar.e.add(lo as usize)).month_id != month_id }
    };
    if missing {
        if ar.n == ar.cap {
            ar.cap = if ar.cap == 0 { 8 } else { ar.cap * 2 };
            // SAFETY: grows `ar.e`.
            ar.e = unsafe {
                repalloc_or_alloc(
                    ar.e.cast::<c_void>(),
                    (ar.cap as usize) * size_of::<SiftMonthMapEntryC>(),
                )
            }
            .cast::<SiftMonthMapEntryC>();
        }
        // SAFETY: prepares slot `lo` (switching to hash index or shifting).
        crate::try_status!(unsafe {
            IdixTable {
                unsorted: &mut ar.unsorted,
                ht: &mut ar.ht,
                ht_cap: &mut ar.ht_cap,
                entries: ar.e.cast::<c_void>(),
                stride: size_of::<SiftMonthMapEntryC>(),
                n: ar.n,
            }
            .prepare_insert(&mut lo, MMAP_SORTED_MAX, err)
        });
        ar.n += 1;
        // SAFETY: initializes new entry at `lo`.
        unsafe {
            *ar.e.add(lo as usize) = SiftMonthMapEntryC {
                month_id,
                n: 0,
                cap: 0,
                pad: 0,
                ord: ptr::null_mut(),
            };
        }
        // SAFETY: updates hash index after insert.
        crate::try_status!(unsafe {
            idix_after_insert(
                ar.unsorted,
                &mut ar.ht,
                &mut ar.ht_cap,
                ar.e.cast::<c_void>(),
                size_of::<SiftMonthMapEntryC>(),
                ar.n,
                lo,
                err,
            )
        });
    }
    ar.last = lo;
    // SAFETY: `lo < ar.n`.
    let e = unsafe { &mut *ar.e.add(lo as usize) };
    let dup_last = e.n > 0 && {
        // SAFETY: `e.n > 0`.
        unsafe { *e.ord.add((e.n - 1) as usize) == ordinal }
    };
    if dup_last {
        return SiftStatus::Ok;
    }
    if e.n == e.cap {
        e.cap = if e.cap == 0 { 8 } else { e.cap * 2 };
        // SAFETY: grows `e.ord`.
        e.ord = unsafe {
            repalloc_or_alloc(e.ord.cast::<c_void>(), (e.cap as usize) * size_of::<u32>())
        }
        .cast::<u32>();
    }
    // SAFETY: `e.n < e.cap`.
    unsafe { *e.ord.add(e.n as usize) = ordinal };
    e.n += 1;
    SiftStatus::Ok
}

/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_mmap_free(a: *mut SiftMonthMapAccC) {
    if a.is_null() {
        return;
    }
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    for i in 0..ar.n {
        // SAFETY: frees ordinal array `i`.
        unsafe { pfree((*ar.e.add(i as usize)).ord.cast::<c_void>()) };
    }
    // SAFETY: frees entry array, hash table, and zeroes `*a`.
    unsafe {
        pfree(ar.e.cast::<c_void>());
        pfree(ar.ht.cast::<c_void>());
        ptr::write_bytes(a, 0, 1);
    }
}

unsafe fn remap_arrival(
    ranges: *const SiftScopeSectionC,
    arrival: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_bld_phase_visit(9) };
    let rsz = size_of::<SiftArrivalRangeC>() as u64;
    // SAFETY: `ranges` is valid.
    let mut hi = (unsafe { (*ranges).len } / rsz) as u32;
    let mut lo = 0u32;
    let read_range = |idx: u32| -> Result<SiftArrivalRangeC, SiftStatus> {
        // SAFETY: reads range `idx`.
        unsafe { crate::f2a_cube_ffi::read_pod(ranges.cast::<c_void>(), u64::from(idx) * rsz, err) }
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
