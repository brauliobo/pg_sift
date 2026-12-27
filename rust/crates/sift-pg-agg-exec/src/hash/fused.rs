//! Thin C-ABI shim for 64-arm fused `COUNT(DISTINCT)` (`src/agg/distinct/fused.h`),
//! backed by safe `sift_ht::distinct::fused_ops` and `sift_ht::hash::du64_pair_hash`.

use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_ht::FUSED_MAX_ARMS;
use sift_ht::distinct::fused_ops::{
    FUSED_BUCKET_FIRST_CAP, FUSED_BUCKETS, FUSED_FIRST_CAP, FusedSlot, du_pack_h32,
    fused_bucket_hash_dedup, fused_bucket_of, fused_bucket_of_h32, fused_bucket_sort_dedup,
    fused_flat_insert_fresh, fused_flat_rehash, fused_plan_bucket_caps,
};
use sift_ht::hash::du64_pair_hash;

use crate::c_host::sift_host_free;
use crate::guard::{opt_slice, opt_slice_mut};
use sift_planner::distinct_u64::SiftDuStats;

use crate::abi::vec::host_alloc_in;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct FusedBucket {
    p: *mut FusedSlot,
    n: u32,
    cap: u32,
}

/// Opaque C-ABI backing struct for `SiftFusedDistinct` (`src/agg/distinct/fused.h`).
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
    // SAFETY: `b.p` holds `b.n` readable/writable `FusedSlot` items.
    let slice = unsafe { opt_slice_mut(b.p, b.n as usize) };
    let (out, cmps, sort_bound) = fused_bucket_sort_dedup(slice);
    b.n = out as u32;
    // SAFETY: `stats` is null or valid writable.
    if let Some(st) = unsafe { stats.as_mut() } {
        st.sorted += 1;
        st.sort_bound += sort_bound;
        st.comparisons += cmps;
    }
}

unsafe fn bucket_dedup(f: &mut CSiftFusedDistinct, bi: usize, is_final: bool, window: u64) -> bool {
    // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid `FusedBucket`s.
    let bn = unsafe { opt_slice(f.bk, FUSED_BUCKETS)[bi].n };
    // SAFETY: `f.stats` is null or valid writable.
    if let Some(st) = unsafe { f.stats.as_mut() } {
        st.visits += u64::from(bn);
    }
    if bn <= 1 {
        return true;
    }
    let cap = (u64::from(bn) * 2).max(64).next_power_of_two();
    let scratch_add = cap * (size_of::<u32>() as u64);
    if cap > window
        || (cap > f.scratch_cap && !admit(f, fused_bytes_of(f).saturating_add(scratch_add)))
    {
        if !is_final {
            return false;
        }
        // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
        unsafe { bucket_ordered(&mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi], f.stats) };
        return true;
    }
    if cap > f.scratch_cap {
        let bytes = (cap as usize) * size_of::<u32>();
        // SAFETY: allocates scratch hash table in `f.cx` via `SIFT_HOST_TRY`.
        let new_scratch = unsafe { host_alloc_in(f.cx, bytes, 8, false) }.cast::<u32>();
        if new_scratch.is_null() {
            if !is_final {
                return false;
            }
            // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
            unsafe { bucket_ordered(&mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi], f.stats) };
            return true;
        }
        if !f.scratch.is_null() {
            // SAFETY: `f.scratch` was allocated via `sift_host_alloc`.
            unsafe { sift_host_free(f.scratch.cast()) };
        }
        f.scratch = new_scratch;
        f.scratch_cap = cap;
        // SAFETY: `f.stats` is null or valid writable.
        if is_final && let Some(st) = unsafe { f.stats.as_mut() } {
            st.allocated = st.allocated.max(cap);
        }
    }
    // SAFETY: `f.stats` is null or valid writable.
    if is_final && let Some(st) = unsafe { f.stats.as_mut() } {
        st.used = st.used.max(cap);
    }
    // SAFETY: `f.bk[bi].p[..n]` and `f.scratch[..cap]` are valid disjoint writable slices.
    let (out, probes) = unsafe {
        let b = &mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi];
        let entries = opt_slice_mut(b.p, b.n as usize);
        let slots = opt_slice_mut(f.scratch, cap as usize);
        let res = fused_bucket_hash_dedup(entries, slots);
        b.n = res.0 as u32;
        res
    };
    let _ = out;
    // SAFETY: `f.stats` is null or valid writable.
    if let Some(st) = unsafe { f.stats.as_mut() } {
        st.probes += probes;
    }
    true
}

const FUSED_TILE: usize = 256;
const FUSED_AHEAD: usize = 32;

#[cold]
#[inline(never)]
unsafe fn buckets_reduce(f: &mut CSiftFusedDistinct, is_final: bool, window: u64) -> bool {
    // SAFETY: `f.stats` is null or valid writable.
    if is_final && let Some(st) = unsafe { f.stats.as_mut() } {
        st.finished += 1;
        st.retained = f.scratch_cap;
    }
    let mut kept = 0u64;
    for i in 0..FUSED_BUCKETS {
        // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
        let bn = u64::from(unsafe { opt_slice(f.bk, FUSED_BUCKETS)[i].n });
        // SAFETY: `f.stats` is null or valid writable.
        if is_final && let Some(st) = unsafe { f.stats.as_mut() } {
            st.buckets += u64::from(bn > 0);
            st.largest = st.largest.max(bn);
        }
        // SAFETY: deduplicates bucket `i`.
        if !unsafe { bucket_dedup(f, i, is_final, window) } {
            return false;
        }
        // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
        kept += u64::from(unsafe { opt_slice(f.bk, FUSED_BUCKETS)[i].n });
    }
    f.kept = kept;
    f.fresh = 0;
    // SAFETY: `f.stats` is null or valid writable.
    if is_final && let Some(st) = unsafe { f.stats.as_mut() } {
        st.emitted += kept;
        st.visits += kept;
    }
    true
}

unsafe fn bucket_put(f: &mut CSiftFusedDistinct, mut entry: FusedSlot, h: u64) -> bool {
    let thresh = (f.radix_cap.saturating_mul(2)).max(f.kept);
    if f.fresh >= thresh {
        // SAFETY: periodic radix compaction when fresh entries exceed threshold.
        if !unsafe { buckets_reduce(f, false, u64::MAX) } {
            return false;
        }
    }
    let bi = fused_bucket_of(h);
    // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
    let (bn, bcap) = unsafe {
        let b = &opt_slice(f.bk, FUSED_BUCKETS)[bi];
        (b.n, b.cap)
    };
    if bn == bcap {
        let new_cap = (u64::from(bcap) * 2).max(FUSED_BUCKET_FIRST_CAP as u64);
        let full_bytes = new_cap.saturating_mul(size_of::<FusedSlot>() as u64);
        if new_cap <= u64::from(u32::MAX) && admit(f, fused_bytes_of(f).saturating_add(full_bytes))
        {
            // SAFETY: allocates resized bucket array in `f.cx` via `SIFT_HOST_TRY`.
            let new_p =
                unsafe { host_alloc_in(f.cx, full_bytes as usize, 8, false) }.cast::<FusedSlot>();
            if new_p.is_null() {
                return false;
            }
            // SAFETY: `f.bk[bi]` and `new_p` are disjoint valid buffers.
            unsafe {
                let b = &mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi];
                if !b.p.is_null() {
                    if b.n > 0 {
                        let old_s = opt_slice(b.p, b.n as usize);
                        let new_s = opt_slice_mut(new_p, b.n as usize);
                        new_s.copy_from_slice(old_s);
                    }
                    sift_host_free(b.p.cast());
                }
                let add_bytes = (new_cap - u64::from(b.cap)) * (size_of::<FusedSlot>() as u64);
                b.p = new_p;
                b.cap = new_cap as u32;
                f.bk_bytes = f.bk_bytes.saturating_add(add_bytes);
            }
        } else {
            // SAFETY: attempts in-place dedup of full bucket `bi` when growth is denied.
            if bcap == 0 || !unsafe { bucket_dedup(f, bi, false, u64::MAX) } {
                return false;
            }
            // SAFETY: `f.bk` holds `FUSED_BUCKETS` valid buckets.
            let b = unsafe { &opt_slice(f.bk, FUSED_BUCKETS)[bi] };
            if b.n > b.cap - b.cap / 4 {
                return false;
            }
        }
    }
    entry.h32 = du_pack_h32(h);
    // SAFETY: `b.n < b.cap` and `b.p` has capacity `b.cap`.
    unsafe {
        let b = &mut opt_slice_mut(f.bk, FUSED_BUCKETS)[bi];
        opt_slice_mut(b.p, b.cap as usize)[b.n as usize] = entry;
        b.n += 1;
    }
    f.fresh += 1;
    f.reduced = false;
    true
}

#[cold]
#[inline(never)]
unsafe fn convert_to_buckets(f: &mut CSiftFusedDistinct) -> bool {
    let live = fused_bytes_of(f);
    let dir_bytes = (FUSED_BUCKETS * size_of::<FusedBucket>()) as u64;
    if !admit(f, live.saturating_add(dir_bytes)) {
        return false;
    }
    // SAFETY: `f.tab` covers `f.cap` readable `FusedSlot`s when non-null.
    let old_slots = unsafe { opt_slice(f.tab, f.cap) };
    let (caps, total_bytes) =
        fused_plan_bucket_caps(old_slots, dir_bytes, size_of::<FusedSlot>() as u64);
    if !admit(f, live.saturating_add(total_bytes)) {
        return false;
    }
    // SAFETY: allocates zeroed bucket headers in `f.cx`.
    let bk = unsafe { host_alloc_in(f.cx, dir_bytes as usize, 8, true) }.cast::<FusedBucket>();
    if bk.is_null() {
        return false;
    }
    // SAFETY: `bk` holds `FUSED_BUCKETS` freshly allocated zeroed buckets.
    let bk_slice = unsafe { opt_slice_mut(bk, FUSED_BUCKETS) };
    for (i, &cap) in caps.iter().enumerate() {
        if cap == 0 {
            continue;
        }
        // SAFETY: allocates bucket array in `f.cx`.
        let p = unsafe { host_alloc_in(f.cx, cap * size_of::<FusedSlot>(), 8, false) }
            .cast::<FusedSlot>();
        if p.is_null() {
            for bj in &mut bk_slice[..i] {
                if !bj.p.is_null() {
                    // SAFETY: freeing previously allocated buckets on OOM rollback.
                    unsafe { sift_host_free(bj.p.cast()) };
                }
            }
            // SAFETY: freeing `bk` on OOM rollback.
            unsafe { sift_host_free(bk.cast()) };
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
        // SAFETY: `b.p` has capacity `b.cap >= counts[bi]`.
        unsafe { opt_slice_mut(b.p, b.cap as usize)[b.n as usize] = e };
        b.n += 1;
    }
    if !f.tab.is_null() {
        // SAFETY: `f.tab` was allocated via `sift_host_alloc`.
        unsafe { sift_host_free(f.tab.cast()) };
    }
    let old_count = f.count as u64;
    f.bk = bk;
    f.bk_bytes = total_bytes;
    f.kept = old_count;
    f.fresh = 0;
    f.tab = ptr::null_mut();
    f.cap = 0;
    f.count = 0;
    // SAFETY: `f.stats` is null or valid writable.
    if let Some(st) = unsafe { f.stats.as_mut() } {
        st.converted += 1;
        st.visits += 2 * old_count;
    }
    true
}

#[cold]
#[inline(never)]
unsafe fn table_grow(f: &mut CSiftFusedDistinct) -> bool {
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
        sift_host_free(f.tab.cast());
    }
    f.tab = dst;
    f.cap = new_cap;
    true
}

#[cold]
#[inline(never)]
unsafe fn table_grow_or_convert(
    f: &mut CSiftFusedDistinct,
    gid: u32,
    val: u64,
    mask: u64,
    h: u64,
) -> bool {
    if (f.cap as u64) >= f.radix_cap {
        let e = FusedSlot {
            val,
            mask,
            gid1: gid.wrapping_add(1),
            h32: 0,
        };
        // SAFETY: converts flat table to buckets and appends `e`.
        return unsafe { convert_to_buckets(f) && bucket_put(f, e, h) };
    }
    // SAFETY: grows flat table in `f.cx`.
    if !unsafe { table_grow(f) } {
        return false;
    }
    // SAFETY: `f.tab` now covers `f.cap` writable slots.
    fused_flat_insert_fresh(unsafe { opt_slice_mut(f.tab, f.cap) }, gid, val, mask, h);
    f.count += 1;
    true
}

#[inline(always)]
unsafe fn table_put_fast(
    f: &mut CSiftFusedDistinct,
    gid: u32,
    val: u64,
    mask: u64,
    h: u64,
) -> bool {
    let cap = f.cap;
    let mask_cap = cap - 1;
    let gid1 = gid.wrapping_add(1);
    let mut pos = (h as usize) & mask_cap;
    let tab = f.tab;
    // SAFETY: `tab` covers `cap` valid `FusedSlot`s (power-of-two `cap`, at least 30% empty).
    unsafe {
        loop {
            let slot = tab.add(pos);
            let sg = (*slot).gid1;
            if sg == 0 {
                if (f.count + 1) * 10 > cap * 7 {
                    return table_grow_or_convert(f, gid, val, mask, h);
                }
                *slot = FusedSlot {
                    val,
                    mask,
                    gid1,
                    h32: du_pack_h32(h),
                };
                f.count += 1;
                return true;
            }
            if sg == gid1 && (*slot).val == val {
                (*slot).mask |= mask;
                return true;
            }
            pos = (pos + 1) & mask_cap;
        }
    }
}

#[inline(always)]
unsafe fn bucket_put_fast(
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
        let b = f.bk.add(bi);
        if f.fresh < thresh && (*b).n < (*b).cap {
            *(*b).p.add((*b).n as usize) = FusedSlot {
                val,
                mask,
                gid1: gid.wrapping_add(1),
                h32: du_pack_h32(h),
            };
            (*b).n += 1;
            f.fresh += 1;
            f.reduced = false;
            return true;
        }
        let e = FusedSlot {
            val,
            mask,
            gid1: gid.wrapping_add(1),
            h32: 0,
        };
        bucket_put(f, e, h)
    }
}

#[inline(always)]
unsafe fn put_one(f: &mut CSiftFusedDistinct, gid: u32, val: u64, mask: u64, h: u64) -> bool {
    let accepted = if !f.bk.is_null() {
        let thresh = (f.radix_cap.saturating_mul(2)).max(f.kept);
        // SAFETY: `f.bk` is initialized.
        unsafe { bucket_put_fast(f, gid, val, mask, h, thresh) }
    } else {
        // SAFETY: `f.tab` is initialized.
        unsafe { table_put_fast(f, gid, val, mask, h) }
    };
    // SAFETY: `f.stats` is null or valid writable.
    if accepted && let Some(st) = unsafe { f.stats.as_mut() } {
        st.accepted += 1;
    }
    accepted
}

/// Returns current tracked memory bytes held by `SiftFusedDistinct`.
///
/// # Safety
/// `f` must be null or a valid `SiftFusedDistinct`.
pub unsafe extern "C" fn sift_fused_bytes(f: *const CSiftFusedDistinct) -> u64 {
    // SAFETY: null-checked valid pointer.
    unsafe { f.as_ref() }.map_or(0, fused_bytes_of)
}

/// Attaches an optional testing `SiftDuStats` counter sink to `f`.
///
/// # Safety
/// `f` must be null or valid writable; `stats` must be null or valid for the lifetime of `f`.
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fused_create_ex(
    cx: *mut HostMemCtx,
    budget_bytes: u64,
    radix_cap: u64,
) -> *mut CSiftFusedDistinct {
    let _ = FUSED_MAX_ARMS;
    // SAFETY: allocates in `cx` via `SIFT_HOST_TRY`.
    let f = unsafe { host_alloc_in(cx, size_of::<CSiftFusedDistinct>(), 8, true) }
        .cast::<CSiftFusedDistinct>();
    // SAFETY: `f` is freshly allocated and exclusively owned (null-checked).
    let Some(fd) = (unsafe { f.as_mut() }) else {
        return ptr::null_mut();
    };
    // SAFETY: allocates initial zeroed flat table in `cx`.
    let tab = unsafe { host_alloc_in(cx, FUSED_FIRST_CAP * size_of::<FusedSlot>(), 8, true) }
        .cast::<FusedSlot>();
    if tab.is_null() {
        // SAFETY: freeing freshly allocated `f`.
        unsafe { sift_host_free(f.cast()) };
        return ptr::null_mut();
    }
    fd.cx = cx;
    fd.budget = budget_bytes;
    fd.radix_cap = radix_cap.max(FUSED_FIRST_CAP as u64);
    fd.tab = tab;
    fd.cap = FUSED_FIRST_CAP;
    f
}

/// Updates the memory budget of `f`.
///
/// # Safety
/// `f` must be a valid writable pointer.
#[unsafe(no_mangle)]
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
pub unsafe extern "C" fn sift_fused_add(
    f: *mut CSiftFusedDistinct,
    gid: u32,
    val: u64,
    mask: u64,
) -> bool {
    if mask == 0 {
        return true;
    }
    // SAFETY: null-checked valid pointer.
    // SAFETY: `f` is freshly allocated and exclusively owned (null-checked).
    let Some(fd) = (unsafe { f.as_mut() }) else {
        return false;
    };
    // SAFETY: `fd` is valid.
    unsafe { put_one(fd, gid, val, mask, du64_pair_hash(val, gid)) }
}

/// Adds a batch of `n` `(gid, val, mask)` entries; returns `n` or first index exceeding budget.
///
/// # Safety
/// `f`, `gids`, `vals`, and `masks` must be valid for `n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fused_add_batch(
    f: *mut CSiftFusedDistinct,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    n: u32,
) -> u32 {
    if n == 0 || gids.is_null() || vals.is_null() || masks.is_null() {
        return 0;
    }
    // SAFETY: null-checked; caller guarantees slices hold `n` readable elements.
    let (Some(fd), gs, vs, ms) = (
        unsafe { f.as_mut() },
        unsafe { opt_slice(gids, n as usize) },
        unsafe { opt_slice(vals, n as usize) },
        unsafe { opt_slice(masks, n as usize) },
    ) else {
        return 0;
    };
    let n_us = n as usize;
    let mut hashes = [0u64; FUSED_TILE];
    let mut base = 0usize;
    while base < n_us {
        let m = FUSED_TILE.min(n_us - base);
        let hashes = &mut hashes[..m];
        let gs = &gs[base..base + m];
        let vs = &vs[base..base + m];
        let ms = &ms[base..base + m];
        for ((h, &v), &g) in hashes.iter_mut().zip(vs).zip(gs) {
            *h = du64_pair_hash(v, g);
        }
        let mut accepted = 0u64;
        let mut i = 0usize;
        if fd.bk.is_null() {
            #[cfg(target_arch = "x86_64")]
            {
                let mask_cap = fd.cap - 1;
                let pre = m.min(FUSED_AHEAD);
                for &hi in &hashes[..pre] {
                    // SAFETY: `fd.tab` covers `fd.cap` slots; prefetch hint only.
                    unsafe {
                        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                            fd.tab.add((hi as usize) & mask_cap).cast(),
                        );
                    }
                }
            }
            while i < m {
                #[cfg(target_arch = "x86_64")]
                if i + FUSED_AHEAD < m {
                    let mask_cap = fd.cap - 1;
                    // SAFETY: `fd.tab` covers `fd.cap` slots; prefetch hint only.
                    unsafe {
                        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                            fd.tab
                                .add((hashes[i + FUSED_AHEAD] as usize) & mask_cap)
                                .cast(),
                        );
                    }
                }
                let mk = ms[i];
                if mk != 0 {
                    // SAFETY: `fd.tab` is initialized.
                    if !unsafe { table_put_fast(fd, gs[i], vs[i], mk, hashes[i]) } {
                        // SAFETY: `fd.stats` is null or valid writable.
                        if let Some(st) = unsafe { fd.stats.as_mut() } {
                            st.accepted += accepted;
                        }
                        return (base + i) as u32;
                    }
                    accepted += 1;
                    if !fd.bk.is_null() {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
        }
        if i < m {
            let mut thresh = (fd.radix_cap.saturating_mul(2)).max(fd.kept);
            while i < m {
                let mk = ms[i];
                if mk != 0 {
                    // SAFETY: `fd.bk` is initialized.
                    if !unsafe { bucket_put_fast(fd, gs[i], vs[i], mk, hashes[i], thresh) } {
                        // SAFETY: `fd.stats` is null or valid writable.
                        if let Some(st) = unsafe { fd.stats.as_mut() } {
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
        // SAFETY: `fd.stats` is null or valid writable.
        if accepted != 0
            // SAFETY: caller guarantees valid C-ABI pointers and bounds.
            && let Some(st) = unsafe { fd.stats.as_mut() }
        {
            st.accepted += accepted;
        }
        base += m;
    }
    n
}

/// Prepares `it` to iterate deduplicated entries of `f` with an explicit final
/// scratch hash-table window (`dist_final_scratch`).
///
/// # Safety
/// `f` and `it` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fused_iter_init_ex(
    f: *mut CSiftFusedDistinct,
    it: *mut CSiftFusedIter,
    drain: bool,
    final_scratch_limit: u64,
) {
    // SAFETY: null-checked pointers.
    let (Some(fd), Some(cur)) = (unsafe { f.as_mut() }, unsafe { it.as_mut() }) else {
        return;
    };
    *cur = CSiftFusedIter {
        bucket: 0,
        idx: 0,
        drain,
    };
    if drain {
        if !fd.scratch.is_null() {
            // SAFETY: `fd.scratch` was allocated via `sift_host_alloc`.
            unsafe { sift_host_free(fd.scratch.cast()) };
            fd.scratch = ptr::null_mut();
            fd.scratch_cap = 0;
        }
    } else if !fd.bk.is_null() && !fd.reduced {
        // SAFETY: `fd.stats` is null or valid writable.
        if let Some(st) = unsafe { fd.stats.as_mut() } {
            st.fused += 1;
        }
        // SAFETY: reduces all radix buckets under `final_scratch_limit`.
        let _ = unsafe { buckets_reduce(fd, true, final_scratch_limit) };
        fd.reduced = true;
    }
}

/// Prepares `it` to iterate deduplicated entries of `f` with default scratch window (`u32::MAX`).
///
/// # Safety
/// `f` and `it` must be valid pointers.
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fused_iter_next(
    f: *mut CSiftFusedDistinct,
    it: *mut CSiftFusedIter,
    gid_out: *mut u32,
    val_out: *mut u64,
    mask_out: *mut u64,
) -> bool {
    // SAFETY: null-checked pointers.
    let (Some(fd), Some(cur)) = (unsafe { f.as_mut() }, unsafe { it.as_mut() }) else {
        return false;
    };

    if fd.bk.is_null() {
        // SAFETY: `fd.tab` holds `fd.cap` readable entries when non-null.
        let slots = unsafe { opt_slice(fd.tab, fd.cap) };
        while cur.idx < slots.len() {
            let e = slots[cur.idx];
            cur.idx += 1;
            if e.gid1 != 0 {
                // SAFETY: output pointers are null-checked inside helper.
                unsafe { write_fused_entry(e, gid_out, val_out, mask_out) };
                return true;
            }
        }
        return false;
    }

    // SAFETY: `fd.bk` holds `FUSED_BUCKETS` valid buckets.
    let bk_slice = unsafe { opt_slice_mut(fd.bk, FUSED_BUCKETS) };
    while (cur.bucket as usize) < FUSED_BUCKETS {
        let b = &mut bk_slice[cur.bucket as usize];
        if cur.drain && cur.idx == 0 && b.n > 1 {
            // SAFETY: deduplicates bucket lazily just before draining it.
            unsafe { bucket_ordered(b, fd.stats) };
        }
        if cur.idx < b.n as usize && !b.p.is_null() {
            // SAFETY: `b.p` holds `b.n` readable slots.
            let e = unsafe { opt_slice(b.p, b.n as usize)[cur.idx] };
            cur.idx += 1;
            // SAFETY: output pointers are null-checked inside helper.
            unsafe { write_fused_entry(e, gid_out, val_out, mask_out) };
            return true;
        }
        if cur.drain && !b.p.is_null() {
            let cap_bytes = (b.cap as u64) * (size_of::<FusedSlot>() as u64);
            // SAFETY: `b.p` was allocated via `sift_host_alloc`.
            unsafe { sift_host_free(b.p.cast()) };
            *b = FusedBucket::default();
            fd.bk_bytes = fd.bk_bytes.saturating_sub(cap_bytes);
        }
        cur.bucket += 1;
        cur.idx = 0;
    }
    false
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fused_free(f: *mut CSiftFusedDistinct) {
    // SAFETY: null-checked; `f` and its internal buffers were allocated via `sift_host_alloc`.
    // SAFETY: `f` is freshly allocated and exclusively owned (null-checked).
    let Some(fd) = (unsafe { f.as_mut() }) else {
        return;
    };
    // SAFETY: frees host-allocated bucket buffers, directory, flat table, scratch, and `f`.
    unsafe {
        if !fd.bk.is_null() {
            for b in opt_slice_mut(fd.bk, FUSED_BUCKETS) {
                if !b.p.is_null() {
                    sift_host_free(b.p.cast());
                    b.p = ptr::null_mut();
                }
            }
            sift_host_free(fd.bk.cast());
            fd.bk = ptr::null_mut();
        }
        for p in [
            fd.tab.cast::<core::ffi::c_void>(),
            fd.scratch.cast::<core::ffi::c_void>(),
            f.cast::<core::ffi::c_void>(),
        ] {
            if !p.is_null() {
                sift_host_free(p);
            }
        }
    }
}
