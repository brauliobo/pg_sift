//! Thin C-ABI shim for 64-arm fused `COUNT(DISTINCT)` (`src/agg/accumulator.h`),
//! backed by safe `sift_ht::distinct::fused_ops` and `sift_ht::hash::du64_pair_hash`.

use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;

use sift_ht::distinct::fused::FUSED_BUCKET_FIRST_CAP;
use sift_ht::distinct::fused::FUSED_BUCKETS;
use sift_ht::distinct::fused::FUSED_FIRST_CAP;
use sift_ht::distinct::fused::FusedSlot;
use sift_ht::distinct::fused::du_pack_h32;
use sift_ht::distinct::fused::fused_bucket_hash_dedup;
use sift_ht::distinct::fused::fused_bucket_of;
use sift_ht::distinct::fused::fused_bucket_of_h32;
use sift_ht::distinct::fused::fused_bucket_sort_dedup;
use sift_ht::distinct::fused::fused_flat_insert_fresh;
use sift_ht::distinct::fused::fused_flat_rehash;
use sift_ht::distinct::fused::fused_plan_bucket_caps;
use sift_ht::hash::du64_pair_hash;

use crate::c::sift_host_free;
use crate::guard::{opt_slice, opt_slice_mut};
use sift_planner::distinct_u64::SiftDuStats;

use crate::abi::vec::host_alloc_in;

#[repr(C)]
#[derive(Debug, Default)]
struct FusedBucket {
    p: *mut FusedSlot,
    n: u32,
    cap: u32,
}

impl FusedBucket {
    #[inline]
    fn push(&mut self, entry: FusedSlot) {
        assert!(self.n < self.cap);
        // SAFETY: Only the prefix before n is initialized. The next slot is reserved.
        unsafe { self.p.add(self.n as usize).write(entry) };
        self.n += 1;
    }

    fn entries(&mut self) -> &mut [FusedSlot] {
        // SAFETY: Each successful push initializes exactly one more slot.
        unsafe { opt_slice_mut(self.p, self.n as usize) }
    }

    fn release(&mut self) -> u64 {
        let old = core::mem::take(self);
        if !old.p.is_null() {
            // SAFETY: This bucket owns the allocation until it is released.
            unsafe { sift_host_free(old.p) };
        }
        u64::from(old.cap) * size_of::<FusedSlot>() as u64
    }
}

/// Opaque C-ABI backing struct for `SiftFusedDistinct` (`src/agg/accumulator.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFusedDistinct {
    cx: *mut HostMemCtx,
    budget: u64,
    radix_cap: u64,
    tab: *mut FusedSlot,
    cap: usize,
    count: usize,
    bk: *mut FusedBucket,
    kept: u64,
    fresh: u64,
    bk_bytes: u64,
    scratch: *mut u32,
    scratch_cap: u64,
    stats: *mut SiftDuStats,
    reduced: bool,
}

/// Iterator cursor over deduplicated `(gid, val, mask)` entries of `SiftFusedDistinct`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFusedIter {
    pub bucket: u32,
    pub idx: usize,
    pub drain: bool,
}

fn fused_bytes_of(f: &CSiftFusedDistinct) -> u64 {
    let tab_bytes = if f.tab.is_null() {
        0
    } else {
        (f.cap as u64) * (size_of::<FusedSlot>() as u64)
    };
    let scratch_bytes = f.scratch_cap * (size_of::<u32>() as u64);
    (size_of::<CSiftFusedDistinct>() as u64)
        .saturating_add(tab_bytes)
        .saturating_add(f.bk_bytes)
        .saturating_add(scratch_bytes)
}

#[inline]
fn admit(f: &CSiftFusedDistinct, next_bytes: u64) -> bool {
    if f.budget != 0 && next_bytes > f.budget {
        return false;
    }
    // SAFETY: `f.stats` is null or a valid writable `SiftDuStats`.
    if let Some(st) = unsafe { f.stats.as_mut() } {
        st.peak = st.peak.max(next_bytes);
    }
    true
}

unsafe fn bucket_ordered(b: &mut FusedBucket, stats: *mut SiftDuStats) {
    if b.n <= 1 || b.p.is_null() {
        return;
    }
    let (out, cmps, sort_bound) = fused_bucket_sort_dedup(b.entries());
    b.n = out as u32;
    // SAFETY: `stats` is null or valid writable.
    if let Some(st) = unsafe { stats.as_mut() } {
        st.sorted += 1;
        st.sort_bound += sort_bound;
        st.comparisons += cmps;
    }
}

fn bucket_dedup(f: &mut CSiftFusedDistinct, bi: usize, is_final: bool, window: u64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let bucket = &mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi];
        let bn = bucket.n;
        if let Some(st) = f.stats.as_mut() {
            st.visits += u64::from(bn);
        }
        if bn <= 1 {
            return true;
        }
        let cap = (u64::from(bn) * 2).max(64).next_power_of_two();
        if cap > window || (cap > f.scratch_cap && !grow_scratch(f, cap, is_final)) {
            if is_final {
                bucket_ordered(bucket, f.stats);
            }
            return is_final;
        }
        if is_final && let Some(st) = f.stats.as_mut() {
            st.used = st.used.max(cap);
        }
        let slots = opt_slice_mut(f.scratch, cap as usize);
        let (out, probes) = fused_bucket_hash_dedup(bucket.entries(), slots);
        bucket.n = out as u32;
        if let Some(st) = f.stats.as_mut() {
            st.probes += probes;
        }
        true
    }
}

fn grow_scratch(f: &mut CSiftFusedDistinct, cap: u64, is_final: bool) -> bool {
    let bytes = cap * size_of::<u32>() as u64;
    if !admit(f, fused_bytes_of(f).saturating_add(bytes)) {
        return false;
    }
    // SAFETY: Allocate initialized slots before replacing the previous allocation.
    unsafe {
        let slots = host_alloc_in(f.cx, bytes as usize, 8, true).cast::<u32>();
        if slots.is_null() {
            return false;
        }
        if !f.scratch.is_null() {
            sift_host_free(f.scratch);
        }
        f.scratch = slots;
        f.scratch_cap = cap;
        if is_final && let Some(st) = f.stats.as_mut() {
            st.allocated = st.allocated.max(cap);
        }
    }
    true
}

const FUSED_TILE: usize = 256;
const FUSED_AHEAD: usize = 12;

#[cold]
#[inline(never)]
fn buckets_reduce(f: &mut CSiftFusedDistinct, is_final: bool, window: u64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if is_final && let Some(st) = f.stats.as_mut() {
            st.finished += 1;
            st.retained = f.scratch_cap;
        }
        let mut kept = 0u64;
        for i in 0..FUSED_BUCKETS {
            let bn = u64::from(opt_slice(f.bk, FUSED_BUCKETS)[i].n);
            if is_final && let Some(st) = f.stats.as_mut() {
                st.buckets += u64::from(bn > 0);
                st.largest = st.largest.max(bn);
            }
            if !bucket_dedup(f, i, is_final, window) {
                return false;
            }
            kept += u64::from(opt_slice(f.bk, FUSED_BUCKETS)[i].n);
        }
        f.kept = kept;
        f.fresh = 0;
        if is_final && let Some(st) = f.stats.as_mut() {
            st.emitted += kept;
            st.visits += kept;
        }
        true
    }
}

fn bucket_put(f: &mut CSiftFusedDistinct, mut entry: FusedSlot, h: u64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let thresh = (f.radix_cap.saturating_mul(2)).max(f.kept);
        if f.fresh >= thresh {
            if !buckets_reduce(f, false, u64::MAX) {
                return false;
            }
        }
        let bi = fused_bucket_of(h);
        let (bn, bcap) = {
            let b = &opt_slice(f.bk, FUSED_BUCKETS)[bi];
            (b.n, b.cap)
        };
        if bn == bcap {
            let new_cap = (u64::from(bcap) * 2).max(FUSED_BUCKET_FIRST_CAP as u64);
            let full_bytes = new_cap.saturating_mul(size_of::<FusedSlot>() as u64);
            if new_cap <= u64::from(u32::MAX)
                && admit(f, fused_bytes_of(f).saturating_add(full_bytes))
            {
                let new_p = host_alloc_in(f.cx, full_bytes as usize, 8, false).cast::<FusedSlot>();
                if new_p.is_null() {
                    return false;
                }
                {
                    let b = &mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi];
                    if !b.p.is_null() {
                        if b.n > 0 {
                            ptr::copy_nonoverlapping(b.p, new_p, b.n as usize);
                        }
                        sift_host_free(b.p);
                    }
                    let add_bytes = (new_cap - u64::from(b.cap)) * (size_of::<FusedSlot>() as u64);
                    b.p = new_p;
                    b.cap = new_cap as u32;
                    f.bk_bytes = f.bk_bytes.saturating_add(add_bytes);
                }
            } else {
                if bcap == 0 || !bucket_dedup(f, bi, false, u64::MAX) {
                    return false;
                }
                let b = &opt_slice(f.bk, FUSED_BUCKETS)[bi];
                if b.n > b.cap - b.cap / 4 {
                    return false;
                }
            }
        }
        entry.h32 = du_pack_h32(h);
        (*f.bk.add(bi)).push(entry);
        f.fresh += 1;
        f.reduced = false;
        true
    }
}

#[cold]
#[inline(never)]
fn convert_to_buckets(f: &mut CSiftFusedDistinct) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let live = fused_bytes_of(f);
        let dir_bytes = (FUSED_BUCKETS * size_of::<FusedBucket>()) as u64;
        if !admit(f, live.saturating_add(dir_bytes)) {
            return false;
        }
        let old_slots = opt_slice(f.tab, f.cap);
        let (caps, total_bytes) =
            fused_plan_bucket_caps(old_slots, dir_bytes, size_of::<FusedSlot>() as u64);
        if !admit(f, live.saturating_add(total_bytes)) {
            return false;
        }
        let bk = host_alloc_in(f.cx, dir_bytes as usize, 8, true).cast::<FusedBucket>();
        if bk.is_null() {
            return false;
        }
        let bk_slice = opt_slice_mut(bk, FUSED_BUCKETS);
        for (i, &cap) in caps.iter().enumerate() {
            if cap == 0 {
                continue;
            }
            let p = host_alloc_in(f.cx, cap * size_of::<FusedSlot>(), 8, false).cast::<FusedSlot>();
            if p.is_null() {
                for bj in &mut bk_slice[..i] {
                    bj.release();
                }
                sift_host_free(bk);
                return false;
            }
            bk_slice[i] = FusedBucket {
                p,
                n: 0,
                cap: cap as u32,
            };
        }
        for &e in old_slots {
            if e.gid1 == 0 {
                continue;
            }
            let b = &mut bk_slice[fused_bucket_of_h32(e.h32)];
            b.push(e);
        }
        if !f.tab.is_null() {
            sift_host_free(f.tab);
        }
        let old_count = f.count as u64;
        f.bk = bk;
        f.bk_bytes = total_bytes;
        f.kept = old_count;
        f.fresh = 0;
        f.tab = ptr::null_mut();
        f.cap = 0;
        f.count = 0;
        if let Some(st) = f.stats.as_mut() {
            st.converted += 1;
            st.visits += 2 * old_count;
        }
        true
    }
}

#[cold]
#[inline(never)]
fn table_grow(f: &mut CSiftFusedDistinct) -> bool {
    let new_cap = f.cap.saturating_mul(2);
    let new_bytes = (new_cap as u64) * (size_of::<FusedSlot>() as u64);
    if !admit(f, fused_bytes_of(f).saturating_add(new_bytes)) {
        return false;
    }
    // SAFETY: allocates zeroed table in `f.cx`.
    let dst = unsafe { host_alloc_in(f.cx, new_bytes as usize, 8, true) }.cast::<FusedSlot>();
    if dst.is_null() {
        return false;
    }
    // SAFETY: `f.tab[..f.cap]` and `dst[..new_cap]` are valid disjoint slices; frees old `f.tab`.
    unsafe {
        fused_flat_rehash(opt_slice(f.tab, f.cap), opt_slice_mut(dst, new_cap));
        sift_host_free(f.tab);
    }
    f.tab = dst;
    f.cap = new_cap;
    true
}

#[cold]
#[inline(never)]
fn table_grow_or_convert(
    f: &mut CSiftFusedDistinct,
    gid: u32,
    val: u64,
    mask: u64,
    h: u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (f.cap as u64) >= f.radix_cap {
            let e = FusedSlot {
                val,
                mask,
                gid1: gid.wrapping_add(1),
                h32: 0,
            };
            return convert_to_buckets(f) && bucket_put(f, e, h);
        }
        if !table_grow(f) {
            return false;
        }
        fused_flat_insert_fresh(opt_slice_mut(f.tab, f.cap), gid, val, mask, h);
        f.count += 1;
        true
    }
}

const TABLE_PUT_OK: u8 = 0;
const TABLE_PUT_CHANGED: u8 = 1;
const TABLE_PUT_OOM: u8 = 2;

struct TablePutFastInArgs<'a0> {
    f: &'a0 mut CSiftFusedDistinct,
    tab: *mut FusedSlot,
    mask_cap: usize,
    grow_limit: usize,
    gid: u32,
    val: u64,
    mask: u64,
    h: u64,
}
#[inline(always)]
fn table_put_fast_in(
    TablePutFastInArgs {
        f,
        tab,
        mask_cap,
        grow_limit,
        gid,
        val,
        mask,
        h,
    }: TablePutFastInArgs<'_>,
) -> u8 {
    let gid1 = gid.wrapping_add(1);
    let mut pos = (h as usize) & mask_cap;
    // SAFETY: `tab` covers `mask_cap + 1` valid `FusedSlot`s (power-of-two cap, >= 30% empty).
    unsafe {
        loop {
            let slot = tab.add(pos);
            let sg = (*slot).gid1;
            if sg == 0 {
                if f.count >= grow_limit {
                    return if table_grow_or_convert(f, gid, val, mask, h) {
                        TABLE_PUT_CHANGED
                    } else {
                        TABLE_PUT_OOM
                    };
                }
                *slot = FusedSlot {
                    val,
                    mask,
                    gid1,
                    h32: du_pack_h32(h),
                };
                f.count += 1;
                return TABLE_PUT_OK;
            }
            if sg == gid1 && (*slot).val == val {
                (*slot).mask |= mask;
                return TABLE_PUT_OK;
            }
            pos = (pos + 1) & mask_cap;
        }
    }
}

#[inline(always)]
fn table_put_fast(
    f: &mut CSiftFusedDistinct,
    gid: u32,
    val: u64,
    mask: u64,
    h: u64,
    grow_limit: usize,
) -> bool {
    let (tab, mask_cap) = (f.tab, f.cap - 1);
    table_put_fast_in(TablePutFastInArgs {
        f,
        tab,
        mask_cap,
        grow_limit,
        gid,
        val,
        mask,
        h,
    }) != TABLE_PUT_OOM
}

#[inline(always)]
fn bucket_put_fast(
    f: &mut CSiftFusedDistinct,
    gid: u32,
    val: u64,
    mask: u64,
    h: u64,
    thresh: u64,
) -> bool {
    let bi = fused_bucket_of(h);
    // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
    unsafe {
        let b = &mut *f.bk.add(bi);
        let e = FusedSlot {
            val,
            mask,
            gid1: gid.wrapping_add(1),
            h32: du_pack_h32(h),
        };
        if f.fresh < thresh && b.n < b.cap {
            b.push(e);
            f.fresh += 1;
            f.reduced = false;
            return true;
        }
        bucket_put(f, e, h)
    }
}

#[inline(always)]
fn put_one(f: &mut CSiftFusedDistinct, gid: u32, val: u64, mask: u64, h: u64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let accepted = if !f.bk.is_null() {
            let thresh = (f.radix_cap.saturating_mul(2)).max(f.kept);
            bucket_put_fast(f, gid, val, mask, h, thresh)
        } else {
            table_put_fast(f, gid, val, mask, h, (f.cap * 7) / 10)
        };
        if accepted && let Some(st) = f.stats.as_mut() {
            st.accepted += 1;
        }
        accepted
    }
}

/// Returns current tracked memory bytes held by `SiftFusedDistinct`.
///
/// # Safety
/// `f` must be null or a valid `SiftFusedDistinct`.
pub unsafe fn sift_fused_bytes(f: *const CSiftFusedDistinct) -> u64 {
    // SAFETY: null-checked valid pointer.
    unsafe { f.as_ref() }.map_or(0, fused_bytes_of)
}

/// Attaches an optional testing `SiftDuStats` counter sink to `f`.
///
/// # Safety
/// `f` must be null or valid writable; `stats` must be null or valid for the lifetime of `f`.
pub unsafe extern "C" fn sift_fused_set_stats(f: *mut CSiftFusedDistinct, stats: *mut SiftDuStats) {
    // SAFETY: null-checked valid pointer.
    if let Some(fd) = unsafe { f.as_mut() } {
        fd.stats = stats;
    }
}

/// Creates a `SiftFusedDistinct` with explicit `radix_cap` in host `MemoryContext` `cx`.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
pub unsafe extern "C" fn sift_fused_create_ex(
    cx: *mut HostMemCtx,
    budget_bytes: u64,
    radix_cap: u64,
) -> *mut CSiftFusedDistinct {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let f = host_alloc_in(cx, size_of::<CSiftFusedDistinct>(), 8, true)
            .cast::<CSiftFusedDistinct>();
        let Some(fd) = f.as_mut() else {
            return ptr::null_mut();
        };
        let tab = host_alloc_in(cx, FUSED_FIRST_CAP * size_of::<FusedSlot>(), 8, true)
            .cast::<FusedSlot>();
        if tab.is_null() {
            sift_host_free(f);
            return ptr::null_mut();
        }
        fd.cx = cx;
        fd.budget = budget_bytes;
        fd.radix_cap = radix_cap.max(FUSED_FIRST_CAP as u64);
        fd.tab = tab;
        fd.cap = FUSED_FIRST_CAP;
        f
    }
}

/// Updates the memory budget of `f`.
///
/// # Safety
/// `f` must be a valid writable pointer.
pub unsafe extern "C" fn sift_fused_set_budget(f: *mut CSiftFusedDistinct, budget_bytes: u64) {
    // SAFETY: null-checked valid pointer.
    if let Some(fd) = unsafe { f.as_mut() } {
        fd.budget = budget_bytes;
    }
}

/// Adds one `(gid, val, mask)` entry; returns `false` if budget would be exceeded.
///
/// # Safety
/// `f` must be a valid writable pointer.
pub unsafe fn sift_fused_add(f: *mut CSiftFusedDistinct, gid: u32, val: u64, mask: u64) -> bool {
    if mask == 0 {
        return true;
    }
    // SAFETY: null-checked valid pointer.
    let Some(fd) = (unsafe { f.as_mut() }) else {
        return false;
    };
    put_one(fd, gid, val, mask, du64_pair_hash(val, gid))
}

/// Adds a batch of `n` `(gid, val, mask)` entries; returns `n` or first index exceeding budget.
///
/// # Safety
/// `f`, `gids`, `vals`, and `masks` must be valid for `n` elements.
pub unsafe extern "C" fn sift_fused_add_batch(
    f: *mut CSiftFusedDistinct,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    n: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n == 0 || gids.is_null() || vals.is_null() || masks.is_null() {
            return 0;
        }
        let Some(fd) = f.as_mut() else {
            return 0;
        };
        let n_us = n as usize;
        let mut hashes_buf = [core::mem::MaybeUninit::<u64>::uninit(); FUSED_TILE];
        let mut base = 0usize;
        while base < n_us {
            let m = FUSED_TILE.min(n_us - base);
            let hashes_ptr = hashes_buf.as_mut_ptr().cast::<u64>();
            let gp = gids.add(base);
            let vp = vals.add(base);
            let mp = masks.add(base);
            for k in 0..m {
                *hashes_ptr.add(k) = du64_pair_hash(*vp.add(k), *gp.add(k));
            }
            let mut accepted = 0u64;
            let mut i = 0usize;
            if fd.bk.is_null() {
                let mut tab = fd.tab;
                let mut mask_cap = fd.cap - 1;
                let mut grow_limit = (fd.cap * 7) / 10;
                #[cfg(target_arch = "x86_64")]
                {
                    let pre = m.min(FUSED_AHEAD);
                    for k in 0..pre {
                        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                            tab.add((*hashes_ptr.add(k) as usize) & mask_cap).cast(),
                        );
                    }
                }
                while i < m {
                    #[cfg(target_arch = "x86_64")]
                    if i + FUSED_AHEAD < m {
                        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                            tab.add((*hashes_ptr.add(i + FUSED_AHEAD) as usize) & mask_cap)
                                .cast(),
                        );
                    }
                    let mk = *mp.add(i);
                    if mk != 0 {
                        let (gid, val, h) = (*gp.add(i), *vp.add(i), *hashes_ptr.add(i));
                        let st = table_put_fast_in(TablePutFastInArgs {
                            f: fd,
                            tab,
                            mask_cap,
                            grow_limit,
                            gid,
                            val,
                            mask: mk,
                            h,
                        });
                        if st != TABLE_PUT_OK {
                            if st == TABLE_PUT_OOM {
                                if let Some(st) = fd.stats.as_mut() {
                                    st.accepted += accepted;
                                }
                                return (base + i) as u32;
                            }
                            accepted += 1;
                            if !fd.bk.is_null() {
                                i += 1;
                                break;
                            }
                            tab = fd.tab;
                            mask_cap = fd.cap - 1;
                            grow_limit = (fd.cap * 7) / 10;
                        } else {
                            accepted += 1;
                        }
                    }
                    i += 1;
                }
            }
            if i < m {
                let mut thresh = (fd.radix_cap.saturating_mul(2)).max(fd.kept);
                while i < m {
                    #[cfg(target_arch = "x86_64")]
                    if i + 8 < m {
                        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                            fd.bk.add(fused_bucket_of(*hashes_ptr.add(i + 8))).cast(),
                        );
                    }
                    let mk = *mp.add(i);
                    if mk != 0 {
                        if !bucket_put_fast(
                            fd,
                            *gp.add(i),
                            *vp.add(i),
                            mk,
                            *hashes_ptr.add(i),
                            thresh,
                        ) {
                            if let Some(st) = fd.stats.as_mut() {
                                st.accepted += accepted;
                            }
                            return (base + i) as u32;
                        }
                        if fd.fresh == 0 {
                            thresh = (fd.radix_cap.saturating_mul(2)).max(fd.kept);
                        }
                        accepted += 1;
                    }
                    i += 1;
                }
            }
            if accepted != 0
                && let Some(st) = fd.stats.as_mut()
            {
                st.accepted += accepted;
            }
            base += m;
        }
        n
    }
}

/// Prepares `it` to iterate deduplicated entries of `f` with an explicit final
/// scratch hash-table window (`dist_final_scratch`).
///
/// # Safety
/// `f` and `it` must be valid pointers.
pub unsafe extern "C" fn sift_fused_iter_init_ex(
    f: *mut CSiftFusedDistinct,
    it: *mut CSiftFusedIter,
    drain: bool,
    final_scratch_limit: u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (Some(fd), Some(cur)) = (f.as_mut(), it.as_mut()) else {
            return;
        };
        *cur = CSiftFusedIter {
            bucket: 0,
            idx: 0,
            drain,
        };
        if drain {
            if !fd.scratch.is_null() {
                sift_host_free(fd.scratch);
                fd.scratch = ptr::null_mut();
                fd.scratch_cap = 0;
            }
        } else if !fd.bk.is_null() && !fd.reduced {
            if let Some(st) = fd.stats.as_mut() {
                st.fused += 1;
            }
            let _ = buckets_reduce(fd, true, final_scratch_limit);
            fd.reduced = true;
        }
    }
}

/// Prepares `it` to iterate deduplicated entries of `f` with default scratch window (`u32::MAX`).
///
/// # Safety
/// `f` and `it` must be valid pointers.
pub unsafe extern "C" fn sift_fused_iter_init(
    f: *mut CSiftFusedDistinct,
    it: *mut CSiftFusedIter,
    drain: bool,
) {
    // SAFETY: forwards validated caller contract to `sift_fused_iter_init_ex`.
    unsafe { sift_fused_iter_init_ex(f, it, drain, u64::from(u32::MAX)) };
}

/// Yields the next deduplicated `(gid, val, mask)` entry from `f`; frees each bucket as it finishes
/// when `it.drain` is true.
///
/// # Safety
/// `f`, `it`, `gid_out`, `val_out`, and `mask_out` must be valid pointers.
pub unsafe extern "C" fn sift_fused_iter_next(
    f: *mut CSiftFusedDistinct,
    it: *mut CSiftFusedIter,
    gid_out: *mut u32,
    val_out: *mut u64,
    mask_out: *mut u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (Some(fd), Some(cur)) = (f.as_mut(), it.as_mut()) else {
            return false;
        };

        if fd.bk.is_null() {
            let slots = opt_slice(fd.tab, fd.cap);
            while cur.idx < slots.len() {
                let e = slots[cur.idx];
                cur.idx += 1;
                if e.gid1 != 0 {
                    write_fused_entry(e, gid_out, val_out, mask_out);
                    return true;
                }
            }
            return false;
        }

        let bk_slice = opt_slice_mut(fd.bk, FUSED_BUCKETS);
        while (cur.bucket as usize) < FUSED_BUCKETS {
            let b = &mut bk_slice[cur.bucket as usize];
            if cur.drain && cur.idx == 0 && b.n > 1 {
                bucket_ordered(b, fd.stats);
            }
            if cur.idx < b.n as usize && !b.p.is_null() {
                let e = opt_slice(b.p, b.n as usize)[cur.idx];
                cur.idx += 1;
                write_fused_entry(e, gid_out, val_out, mask_out);
                return true;
            }
            if cur.drain && !b.p.is_null() {
                fd.bk_bytes = fd.bk_bytes.saturating_sub(b.release());
            }
            cur.bucket += 1;
            cur.idx = 0;
        }
        false
    }
}

#[inline]
unsafe fn write_fused_entry(
    e: FusedSlot,
    gid_out: *mut u32,
    val_out: *mut u64,
    mask_out: *mut u64,
) {
    // SAFETY: caller guarantees valid output pointers when non-null.
    unsafe {
        if let Some(g) = gid_out.as_mut() {
            *g = e.gid1 - 1;
        }
        if let Some(v) = val_out.as_mut() {
            *v = e.val;
        }
        if let Some(m) = mask_out.as_mut() {
            *m = e.mask;
        }
    }
}

/// Frees `SiftFusedDistinct` and all host-allocated tables/buckets/scratch.
///
/// # Safety
/// `f` must be null or a pointer returned by `sift_fused_create_ex`.
pub unsafe extern "C" fn sift_fused_free(f: *mut CSiftFusedDistinct) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(fd) = f.as_mut() else {
            return;
        };

        if !fd.bk.is_null() {
            for b in opt_slice_mut(fd.bk, FUSED_BUCKETS) {
                b.release();
            }
            sift_host_free(fd.bk);
            fd.bk = ptr::null_mut();
        }
        for p in [
            fd.tab.cast::<core::ffi::c_void>(),
            fd.scratch.cast::<core::ffi::c_void>(),
            f.cast::<core::ffi::c_void>(),
        ] {
            sift_pg_base::guard::free_opt(p);
        }
    }
}
