//! Two-level aggregate hash tables and bucket eviction.
use super::table::{self, sift_ht_destroy, sift_ht_find};
use crate::common::ht_bytes;
use crate::group::dist_tiered::sift_ht_ext_ptr as ht_ext_ptr;
use core::ptr;
use sift_host::SiftError;

use sift_ht::hash::hash_radix;

use crate::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftSaltedHT, CSiftTwoLevelHT,
    SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT, SIFT_TWOLEVEL_BUCKETS, SIFT_TWOLEVEL_THRESHOLD,
    sift_host_current_mcxt,
};
#[inline]
const fn tlht_bucket_of(hash: u64) -> usize {
    hash_radix(hash, 8)
}

unsafe fn table_init_in_ctx(
    ht: *mut CSiftSaltedHT,
    slots: u32,
    shape: &CSiftRadixShape,
    cxt: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        table::init(
            ht,
            slots,
            shape.wide_key,
            shape.ext_stride,
            shape.ext_dist_off,
        )?
    };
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
) -> Result<*mut CSiftSaltedHT, SiftError> {
    let bht: *mut CSiftSaltedHT = &mut tl.buckets[b];
    if !tl.bucket_init[b] {
        let slots = min_slots.max(SIFT_HT_MIN_SLOTS);
        let shape = tl.shape;
        let cxt = tl.cxt;
        // SAFETY: initializes bucket `b` in `tl.cxt`.
        unsafe { table_init_in_ctx(bht, slots, &shape, cxt) }?;
        tl.bucket_init[b] = true;
    }
    Ok(bht)
}

unsafe fn copy_slot_into(
    dst: *mut CSiftSaltedHT,
    src: &CSiftSaltedHT,
    s: *const CSiftAggSlot64,
) -> Result<(), SiftError> {
    let mut ns = ptr::null_mut();
    let mut found = false;
    // SAFETY: the destination is a disjoint bucket and the source slot is occupied.
    unsafe {
        let slot_ref = &*s;
        if src.key_is_wide {
            let wk = slot_ref.key[0] as usize as *const u32;
            let key =
                table::InsertKey::Wide(wk.add(1).cast(), *wk, ptr::null(), 0, slot_ref.key[1]);
            table::ht_probe_insert(&mut *dst, slot_ref.hash64, key, false, &mut found, &mut ns)?;
        } else {
            table::upsert_inline(dst, slot_ref.hash64, &slot_ref.key, &mut found, &mut ns)?;
        }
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

pub(crate) unsafe fn init(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    min_slots: u32,
) -> Result<(), SiftError> {
    // SAFETY: zeroes `tl` and reads `shape`.
    unsafe {
        ptr::write_bytes(tl, 0, 1);
        (*tl).shape = *shape;
        (*tl).cxt = sift_host_current_mcxt();
        let sh = (*tl).shape;
        let cxt = (*tl).cxt;
        table_init_in_ctx(&mut (*tl).single, min_slots, &sh, cxt)
    }
}

pub(crate) unsafe fn convert(t: &mut CSiftTwoLevelHT) -> Result<(), SiftError> {
    if t.two_level {
        return Ok(());
    }
    let mut per_bucket = [0u32; SIFT_TWOLEVEL_BUCKETS];
    let single = t.single;
    // SAFETY: the original table stays live until every occupied slot has moved to its bucket.
    unsafe {
        let occupied = || {
            (0..single.capacity as usize)
                .filter(|&i| *single.ctrl.add(i) & 0x80 != 0)
                .map(|i| {
                    let slot = single.slots.add(i);
                    (tlht_bucket_of((*slot).hash64), slot)
                })
        };
        for (bucket, _) in occupied() {
            per_bucket[bucket] += 1;
        }
        t.epoch += 1;
        for (b, slot) in occupied() {
            let want = (u64::from(per_bucket[b]) * 8 / 7 + 1) as u32;
            let dst = ensure_bucket(t, b, want.next_power_of_two())?;
            copy_slot_into(dst, &single, slot)?;
            t.bucket_epoch[b] = t.epoch;
        }
        t.count = u64::from(single.count);
        sift_ht_destroy(&mut t.single);
    }
    t.two_level = true;
    Ok(())
}

pub(crate) unsafe fn init_from_ht(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    src: *mut CSiftSaltedHT,
) -> Result<(), SiftError> {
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
        convert(&mut *tl)
    }
}

pub(crate) unsafe fn upsert(
    t: &mut CSiftTwoLevelHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        if !t.two_level && t.single.count >= SIFT_TWOLEVEL_THRESHOLD {
            convert(t)?;
        }
        if t.two_level {
            let b = tlht_bucket_of(hash);
            let bucket = ensure_bucket(t, b, SIFT_HT_MIN_SLOTS)?;
            table::upsert_inline(bucket, hash, key, found, out)?;
            t.epoch += 1;
            t.bucket_epoch[b] = t.epoch;
        } else {
            table::upsert_inline(&mut t.single, hash, key, found, out)?;
        }
        t.count += u64::from(!*found);
    }
    Ok(())
}

pub(crate) unsafe fn upsert_batch(
    t: &mut CSiftTwoLevelHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    // SAFETY: inputs and outputs cover n entries. Growth invalidates earlier pointers in the same bucket.
    unsafe {
        if !t.two_level && t.single.count.saturating_add(n) >= SIFT_TWOLEVEL_THRESHOLD {
            convert(t)?;
        }
        if !t.two_level {
            table::upsert_batch(&mut t.single, hashes, keys, n, slots)?;
            t.count = u64::from(t.single.count);
            return Ok(());
        }
        t.epoch += 1;
        for i in 0..n as usize {
            let hash = *hashes.add(i);
            let b = tlht_bucket_of(hash);
            let bucket = ensure_bucket(t, b, SIFT_HT_MIN_SLOTS)?;
            let generation = (*bucket).gen_id;
            let mut found = false;
            table::upsert_inline(bucket, hash, keys.add(i), &mut found, slots.add(i))?;
            if (*bucket).gen_id != generation {
                for (j, &prev) in sift_pg_base::guard::opt_slice(hashes, i).iter().enumerate() {
                    if tlht_bucket_of(prev) == b {
                        *slots.add(j) = sift_ht_find(bucket, prev, keys.add(j));
                    }
                }
            }
            t.bucket_epoch[b] = t.epoch;
            t.count += u64::from(!found);
        }
    }
    Ok(())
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

pub(crate) unsafe fn plan_evict(
    t: &mut CSiftTwoLevelHT,
    target_bytes: u64,
    out: &mut [u32; SIFT_TWOLEVEL_BUCKETS],
) -> Result<usize, SiftError> {
    unsafe {
        convert(t)?;
    }
    let mut cur_bytes = unsafe { sift_tlht_bytes(t) };
    if cur_bytes <= target_bytes {
        return Ok(0);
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
    let mut planned = 0;
    for &(b, _, bytes) in &cands[..ncand] {
        if cur_bytes <= target_bytes {
            break;
        }
        out[planned] = b;
        planned += 1;
        cur_bytes = cur_bytes.saturating_sub(bytes);
    }
    Ok(planned)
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
