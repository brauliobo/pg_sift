//! Live C-ABI exports for `src/agg/ht/twolevel.h`, replacing `src/agg/ht/twolevel.c`.
//!
//! All bucket routing, auto-conversion, batch upsert, and coldest-bucket eviction planning
//! run in Rust (`sift-ht`); spill I/O (`sift_gspill_put_*`) executes in C via control-flow
//! inversion in `src/host_pg/agg_exec_shells.c`.

use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::hash::hash_radix;

use crate::agg::exec::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftSaltedHT, CSiftTwoLevelHT,
    SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT, SIFT_TWOLEVEL_BUCKETS, SIFT_TWOLEVEL_THRESHOLD,
    sift_host_current_mcxt,
};
use crate::agg::exec::hash::table::{
    sift_ht_destroy, sift_ht_find, sift_rs_ht_init_ex, sift_rs_ht_upsert, sift_rs_ht_upsert_batch,
    sift_rs_ht_upsert_wide,
};

#[inline]
const fn tlht_bucket_of(hash: u64) -> usize {
    hash_radix(hash, 8)
}

#[inline]
fn ht_bytes(ht: &CSiftSaltedHT) -> u64 {
    u64::from(ht.capacity) * (size_of::<CSiftAggSlot64>() as u64 + 1)
        + u64::from(ht.ext_cap) * u64::from(ht.ext_stride)
        + ht.arena_cap
}

#[inline]
unsafe fn ht_ext_ptr(ht: &CSiftSaltedHT, s: *const CSiftAggSlot64) -> *mut u8 {
    if ht.inline_ext {
        // SAFETY: `s` is a valid slot; `agg_raw` is 32 bytes inside it.
        unsafe { ptr::addr_of!((*s).agg_raw).cast::<u8>().cast_mut() }
    } else {
        // SAFETY: `s.ext_idx < ht.ext_used`.
        unsafe {
            ht.ext_slab
                .add(((*s).ext_idx as usize) * (ht.ext_stride as usize))
        }
    }
}

unsafe fn table_init_in_ctx(
    ht: *mut CSiftSaltedHT,
    slots: u32,
    shape: &CSiftRadixShape,
    cxt: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: initializes `ht` with `shape` parameters.
    let st = unsafe {
        sift_rs_ht_init_ex(
            ht,
            slots,
            shape.wide_key,
            shape.ext_stride,
            shape.ext_dist_off,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: `ht` is initialized; sets `inline_ext` and overrides `cxt` if specified.
    unsafe {
        (*ht).inline_ext = shape.inline_ext;
        if !cxt.is_null() {
            (*ht).cxt = cxt;
        }
    }
    Ok(())
}

unsafe fn ensure_bucket(
    tl: &mut CSiftTwoLevelHT,
    b: usize,
    min_slots: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftSaltedHT, SiftStatus> {
    let bht: *mut CSiftSaltedHT = &mut tl.buckets[b];
    if !tl.bucket_init[b] {
        let slots = min_slots.max(SIFT_HT_MIN_SLOTS);
        let shape = tl.shape;
        let cxt = tl.cxt;
        // SAFETY: initializes bucket `b` in `tl.cxt`.
        unsafe { table_init_in_ctx(bht, slots, &shape, cxt, err) }?;
        tl.bucket_init[b] = true;
    }
    Ok(bht)
}

unsafe fn copy_slot_into(
    dst: *mut CSiftSaltedHT,
    src: &CSiftSaltedHT,
    s: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut ns: *mut CSiftAggSlot64 = ptr::null_mut();
    let mut found = false;
    // SAFETY: `s` is an occupied slot in `src`.
    let slot_ref = unsafe { &*s };
    let st = if src.key_is_wide {
        let wk = slot_ref.key[0] as usize as *const u32;
        // SAFETY: `wk` points to a valid `SiftWideKey { len, bytes[] }`.
        let klen = unsafe { *wk };
        // SAFETY: payload bytes start 4 bytes after `len`.
        let kb = unsafe { wk.cast::<u8>().add(4) };
        // SAFETY: upserts wide key into `dst`.
        unsafe {
            sift_rs_ht_upsert_wide(
                dst,
                slot_ref.hash64,
                kb.cast(),
                klen,
                slot_ref.key[1],
                false,
                &mut found,
                &mut ns,
                err,
            )
        }
    } else {
        // SAFETY: upserts inline key into `dst`.
        unsafe {
            sift_rs_ht_upsert(
                dst,
                slot_ref.hash64,
                &slot_ref.key,
                &mut found,
                &mut ns,
                err,
            )
        }
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: `ns` and `dst` are valid.
    unsafe {
        (*ns).flags = slot_ref.flags;
        let dst_ref = &*dst;
        if dst_ref.inline_ext || dst_ref.ext_stride == 0 {
            (*ns).agg_raw = slot_ref.agg_raw;
        } else {
            ptr::copy_nonoverlapping(
                ht_ext_ptr(src, s),
                ht_ext_ptr(dst_ref, ns),
                dst_ref.ext_stride as usize,
            );
        }
        if src.ext_dist_off != SIFT_HT_NO_EXT && !src.inline_ext {
            let src_set = ht_ext_ptr(src, s)
                .add(src.ext_dist_off as usize)
                .cast::<*mut CSiftDistSet>();
            *src_set = ptr::null_mut();
        }
    }
    Ok(())
}

/// Initializes a `SiftTwoLevelHT`.
///
/// # Safety
/// `tl`, `shape`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tlht_init(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    min_slots: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `tl` and reads `shape`.
    unsafe {
        ptr::write_bytes(tl, 0, 1);
        (*tl).shape = *shape;
        (*tl).cxt = sift_host_current_mcxt();
        let sh = (*tl).shape;
        let cxt = (*tl).cxt;
        match table_init_in_ctx(&mut (*tl).single, min_slots, &sh, cxt, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// Converts single-level table into 256 buckets.
///
/// # Safety
/// `tl` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tlht_convert(
    tl: *mut CSiftTwoLevelHT,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `tl` is valid.
    let t = unsafe { &mut *tl };
    if t.two_level {
        return SiftStatus::Ok;
    }
    let mut per_bucket = [0u32; SIFT_TWOLEVEL_BUCKETS];
    let cap = t.single.capacity as usize;
    for i in 0..cap {
        // SAFETY: `i < cap`.
        if unsafe { (*t.single.ctrl.add(i) & 0x80) != 0 } {
            // SAFETY: slot `i` is occupied.
            let h = unsafe { (*t.single.slots.add(i)).hash64 };
            per_bucket[tlht_bucket_of(h)] += 1;
        }
    }
    t.epoch += 1;
    let cur_epoch = t.epoch;
    let single_copy = t.single;
    for i in 0..cap {
        // SAFETY: `i < cap`.
        if unsafe { (*single_copy.ctrl.add(i) & 0x80) != 0 } {
            // SAFETY: slot `i` is occupied.
            let s = unsafe { single_copy.slots.add(i) };
            // SAFETY: `s` is valid.
            let b = tlht_bucket_of(unsafe { (*s).hash64 });
            let pb = per_bucket[b];
            let init_slots = if pb > 0 {
                let want = ((u64::from(pb) * 8) / 7 + 1).max(u64::from(SIFT_HT_MIN_SLOTS));
                (want as u32).next_power_of_two()
            } else {
                SIFT_HT_MIN_SLOTS
            };
            // SAFETY: ensures bucket `b` exists.
            let bht = match unsafe { ensure_bucket(t, b, init_slots, err) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            // SAFETY: copies slot into bucket `b`.
            if let Err(st) = unsafe { copy_slot_into(bht, &single_copy, s, err) } {
                return st;
            }
            t.bucket_epoch[b] = cur_epoch;
        }
    }
    t.count = u64::from(t.single.count);
    // SAFETY: destroys single-level table (distinct-set ownership already transferred).
    unsafe { sift_ht_destroy(&mut t.single) };
    t.two_level = true;
    SiftStatus::Ok
}

/// Initializes a `SiftTwoLevelHT` from an existing `SiftSaltedHT` and converts it immediately.
///
/// # Safety
/// `tl`, `shape`, `src`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tlht_init_from_ht(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    src: *mut CSiftSaltedHT,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: transfers `src` into `tl->single` and converts to two-level.
    unsafe {
        ptr::write_bytes(tl, 0, 1);
        (*tl).shape = *shape;
        (*tl).cxt = if !(*src).cxt.is_null() {
            (*src).cxt
        } else {
            sift_host_current_mcxt()
        };
        (*tl).single = *src;
        (*tl).count = u64::from((*src).count);
        ptr::write_bytes(src, 0, 1);
        sift_rs_tlht_convert(tl, err)
    }
}

/// Upserts one inline key into `SiftTwoLevelHT`.
///
/// # Safety
/// `tl`, `key`, `found`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tlht_upsert(
    tl: *mut CSiftTwoLevelHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `tl` is valid.
    let t = unsafe { &mut *tl };
    if !t.two_level && t.single.count >= SIFT_TWOLEVEL_THRESHOLD {
        // SAFETY: converts to two-level at threshold.
        let st = unsafe { sift_rs_tlht_convert(tl, err) };
        if !st.is_ok() {
            return st;
        }
    }
    let mut f = false;
    let mut slot: *mut CSiftAggSlot64 = ptr::null_mut();
    if !t.two_level {
        // SAFETY: upserts into single-level table.
        let st = unsafe { sift_rs_ht_upsert(&mut t.single, hash, key, &mut f, &mut slot, err) };
        if !st.is_ok() {
            return st;
        }
    } else {
        let b = tlht_bucket_of(hash);
        // SAFETY: ensures bucket `b` exists.
        let bht = match unsafe { ensure_bucket(t, b, SIFT_HT_MIN_SLOTS, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        // SAFETY: upserts into bucket `b`.
        let st = unsafe { sift_rs_ht_upsert(bht, hash, key, &mut f, &mut slot, err) };
        if !st.is_ok() {
            return st;
        }
        t.epoch += 1;
        t.bucket_epoch[b] = t.epoch;
    }
    if !f {
        t.count += 1;
    }
    // SAFETY: `found` and `out` are valid writable pointers.
    unsafe {
        *found = f;
        *out = slot;
    }
    SiftStatus::Ok
}

/// Upserts a batch of `n` inline keys into `SiftTwoLevelHT`.
///
/// # Safety
/// `tl`, `hashes`, `keys`, `slots`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tlht_upsert_batch(
    tl: *mut CSiftTwoLevelHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    slots: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `tl` is valid.
    let t = unsafe { &mut *tl };
    if !t.two_level && t.single.count.saturating_add(n) >= SIFT_TWOLEVEL_THRESHOLD {
        // SAFETY: converts to two-level.
        let st = unsafe { sift_rs_tlht_convert(tl, err) };
        if !st.is_ok() {
            return st;
        }
    }
    if !t.two_level {
        let mut created = 0u32;
        // SAFETY: batch-upserts into single-level table.
        let st = unsafe {
            sift_rs_ht_upsert_batch(&mut t.single, hashes, keys, n, slots, &mut created, err)
        };
        if !st.is_ok() {
            return st;
        }
        t.count = u64::from(t.single.count);
        return SiftStatus::Ok;
    }
    t.epoch += 1;
    let cur_epoch = t.epoch;
    for i in 0..n as usize {
        // SAFETY: `i < n`.
        let h = unsafe { *hashes.add(i) };
        let b = tlht_bucket_of(h);
        // SAFETY: ensures bucket `b` exists.
        let bht = match unsafe { ensure_bucket(t, b, SIFT_HT_MIN_SLOTS, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        // SAFETY: `bht` is valid.
        let gen_before = unsafe { (*bht).gen_id };
        let mut f = false;
        let mut slot_p: *mut CSiftAggSlot64 = ptr::null_mut();
        // SAFETY: upserts key `i` into bucket `b`.
        let st = unsafe { sift_rs_ht_upsert(bht, h, keys.add(i), &mut f, &mut slot_p, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: `slots` has `n` writable elements.
        unsafe { *slots.add(i) = slot_p };
        // SAFETY: if bucket `b` grew, re-resolve earlier pointers in this batch targeting `b`.
        if unsafe { (*bht).gen_id != gen_before } {
            for j in 0..i {
                // SAFETY: `j < i < n`.
                let hj = unsafe { *hashes.add(j) };
                if tlht_bucket_of(hj) == b {
                    // SAFETY: re-finds already inserted key `j` in `bht`.
                    let found_j = unsafe { sift_ht_find(bht, hj, keys.add(j)) };
                    // SAFETY: `j < n`.
                    unsafe { *slots.add(j) = found_j };
                }
            }
        }
        t.bucket_epoch[b] = cur_epoch;
        if !f {
            t.count += 1;
        }
    }
    SiftStatus::Ok
}

/// Returns resident bytes of `SiftTwoLevelHT` (`sift_tlht_bytes`).
///
/// # Safety
/// `tl` must be a valid `CSiftTwoLevelHT` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_bytes(tl: *const CSiftTwoLevelHT) -> u64 {
    // SAFETY: `tl` is valid.
    let Some(t) = (unsafe { tl.as_ref() }) else {
        return 0;
    };
    if !t.two_level {
        return ht_bytes(&t.single);
    }
    let mut total = 0u64;
    for b in 0..SIFT_TWOLEVEL_BUCKETS {
        if t.bucket_init[b] {
            total += ht_bytes(&t.buckets[b]);
        }
    }
    total
}

/// Plans which buckets to evict (coldest epoch first, largest footprint tie-break) until
/// resident bytes `<= target_bytes`, writing bucket indices into `out_buckets` and returning count.
///
/// # Safety
/// `tl`, `out_buckets` (at least 256 `u32`s), `out_count`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tlht_plan_evict(
    tl: *mut CSiftTwoLevelHT,
    target_bytes: u64,
    out_buckets: *mut u32,
    out_count: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `tl` is valid.
    let t = unsafe { &mut *tl };
    if !t.two_level {
        // SAFETY: converts to two-level before eviction.
        let st = unsafe { sift_rs_tlht_convert(tl, err) };
        if !st.is_ok() {
            return st;
        }
    }
    // SAFETY: `tl` is valid.
    let mut cur_bytes = unsafe { sift_tlht_bytes(tl) };
    if cur_bytes <= target_bytes {
        // SAFETY: `out_count` is writable.
        unsafe { *out_count = 0 };
        return SiftStatus::Ok;
    }
    let mut cands: [(u32, u64, u64); SIFT_TWOLEVEL_BUCKETS] = [(0, 0, 0); SIFT_TWOLEVEL_BUCKETS];
    let mut ncand = 0usize;
    for b in 0..SIFT_TWOLEVEL_BUCKETS {
        if t.bucket_init[b] && t.buckets[b].count > 0 {
            cands[ncand] = (b as u32, t.bucket_epoch[b], ht_bytes(&t.buckets[b]));
            ncand += 1;
        }
    }
    cands[..ncand].sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.cmp(&a.2)));
    let mut planned = 0u32;
    for &(b, _, bytes) in &cands[..ncand] {
        if cur_bytes <= target_bytes {
            break;
        }
        // SAFETY: `planned < 256`.
        unsafe { *out_buckets.add(planned as usize) = b };
        planned += 1;
        cur_bytes = cur_bytes.saturating_sub(bytes);
    }
    // SAFETY: `out_count` is writable.
    unsafe { *out_count = planned };
    SiftStatus::Ok
}

/// Marks bucket `b` evicted after C has flushed it to `SiftGroupSpill`, destroying its table.
///
/// # Safety
/// `tl` must be a valid `CSiftTwoLevelHT` pointer and `b < 256`.
pub unsafe extern "C" fn sift_rs_tlht_finish_evict_bucket(
    tl: *mut CSiftTwoLevelHT,
    b: u32,
    count_eviction: bool,
) {
    // SAFETY: `tl` is valid.
    let t = unsafe { &mut *tl };
    let bi = b as usize;
    if bi >= SIFT_TWOLEVEL_BUCKETS || !t.bucket_init[bi] {
        return;
    }
    let bcount = u64::from(t.buckets[bi].count);
    if bcount > 0 {
        t.count = t.count.saturating_sub(bcount);
        t.spilled_mask[bi >> 6] |= 1u64 << (bi & 63);
    }
    // SAFETY: destroys evicted bucket table.
    unsafe { sift_ht_destroy(&mut t.buckets[bi]) };
    t.bucket_init[bi] = false;
    if count_eviction {
        t.evictions += 1;
    }
}

/// Destroys a `SiftTwoLevelHT` (`sift_tlht_destroy`).
///
/// # Safety
/// `tl` must be a valid `CSiftTwoLevelHT` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_destroy(tl: *mut CSiftTwoLevelHT) {
    if tl.is_null() {
        return;
    }
    // SAFETY: `tl` is valid.
    let t = unsafe { &mut *tl };
    if !t.two_level {
        // SAFETY: destroys single-level table.
        unsafe { sift_ht_destroy(&mut t.single) };
    } else {
        for b in 0..SIFT_TWOLEVEL_BUCKETS {
            if t.bucket_init[b] {
                // SAFETY: destroys initialized bucket table.
                unsafe { sift_ht_destroy(&mut t.buckets[b]) };
            }
        }
    }
    // SAFETY: zeroes `tl`.
    unsafe { ptr::write_bytes(tl, 0, 1) };
}
