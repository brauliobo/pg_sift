use super::table::{self, sift_ht_destroy, sift_ht_find};
use crate::abi::vec::{
    CSiftAggSlot64, CSiftRadixShape, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT,
    SIFT_TWOLEVEL_BUCKETS, SIFT_TWOLEVEL_THRESHOLD, sift_host_current_mcxt,
};
use crate::hash::dist::DistSet;
use core::ptr;
use sift_host::SiftError;
use sift_ht::hash::hash_radix;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline]
const fn tlht_bucket_of(hash: u64) -> usize {
    hash_radix(hash, 8)
}
fn table_init_in_ctx(
    ht: &mut CSiftSaltedHT,
    slots: u32,
    shape: &CSiftRadixShape,
    cxt: Option<sift_pg_base::pg::McxtRef<'_>>,
) -> Result<(), SiftError> {
    table::init(ht, slots, shape.wide_key, shape.ext_stride, shape.ext_dist_off)?;
    ht.inline_ext = shape.inline_ext;
    if let Some(cx) = cxt {
        ht.cxt = cx.as_ptr();
    }
    Ok(())
}
crate::pg_safe_fns! {
    ensure_bucket(tl: &mut CSiftTwoLevelHT, b: usize, min_slots: u32) -> Result<&mut CSiftSaltedHT, SiftError> => {
    let (shape, cxt) = (tl.shape, tl.cxt);
    let bht = &mut tl.buckets[b];
    if !tl.bucket_init[b] {
        let slots = min_slots.max(SIFT_HT_MIN_SLOTS);
        let cx = (!cxt.is_null())
            .then(|| { <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cxt) });
        table_init_in_ctx(bht, slots, &shape, cx)?;
        tl.bucket_init[b] = true;
    }
    Ok(bht)
};
    copy_slot_into(dst: &mut CSiftSaltedHT, src: &CSiftSaltedHT, slot_ref: &CSiftAggSlot64) -> Result<(), SiftError> => {
    {
        let (ns, _) = if src.key_is_wide {
            let kb = src.wide_key_bytes(slot_ref);
            let key = table::InsertKey::Wide(kb.as_ptr(), kb.len() as u32, ptr::null(), 0, slot_ref.key[1]);
            table::ht_probe_insert(dst, slot_ref.hash64, key, false)?
        } else {
            table::upsert_inline(dst, slot_ref.hash64, &slot_ref.key)?
        };
        let ns = &mut *ns;
        ns.flags = slot_ref.flags;
        if dst.inline_ext || dst.ext_stride == 0 {
            ns.agg_raw = slot_ref.agg_raw;
        } else {
            sift_pg_base::guard::copy_opt(src.state_ptr(slot_ref), dst.state_ptr(ns), dst.ext_stride as usize);
        }
        if src.ext_dist_off != SIFT_HT_NO_EXT && !src.inline_ext {
            let st = opt_slice_mut(src.state_ptr(slot_ref), src.ext_stride as usize);
            *st[src.ext_dist_off as usize..].as_mut_ptr().cast::<*mut DistSet>() = ptr::null_mut();
        }
    }
    Ok(())
};
    pub(crate) init(tl: &mut CSiftTwoLevelHT, shape: &CSiftRadixShape, min_slots: u32) -> Result<(), SiftError> => {
    let cx = {
        opt_slice_mut(ptr::from_mut(tl).cast::<u8>(), size_of::<CSiftTwoLevelHT>()).fill(0);
        let cxt = sift_host_current_mcxt();
        tl.cxt = cxt;
        (!cxt.is_null()).then(|| <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cxt))
    };
    tl.shape = *shape;
    let sh = tl.shape;
    table_init_in_ctx(&mut tl.single, min_slots, &sh, cx)
};
    pub(crate) convert(t: &mut CSiftTwoLevelHT) -> Result<(), SiftError> => {
    if t.two_level {
        return Ok(());
    }
    let mut per_bucket = [0u32; SIFT_TWOLEVEL_BUCKETS];
    for slot in t.single.groups() {
        per_bucket[tlht_bucket_of(slot.hash64)] += 1;
    }
    t.epoch += 1;
    let mut single = core::mem::take(&mut t.single);
    let moved = single.groups().try_for_each(|slot| {
        let b = tlht_bucket_of(slot.hash64);
        let want = (u64::from(per_bucket[b]) * 8 / 7 + 1) as u32;
        let dst = ensure_bucket(t, b, want.next_power_of_two())?;
        copy_slot_into(dst, &single, slot)?;
        t.bucket_epoch[b] = t.epoch;
        Ok(())
    });
    if moved.is_err() {
        t.single = single;
        return moved;
    }
    t.count = u64::from(single.count());
    { sift_ht_destroy(&mut single) };
    t.two_level = true;
    Ok(())
};
    pub(crate) init_from_ht(
    tl: &mut CSiftTwoLevelHT,
    shape: &CSiftRadixShape,
    src: &mut CSiftSaltedHT,
) -> Result<(), SiftError> => {
    {
        opt_slice_mut(ptr::from_mut(tl).cast::<u8>(), size_of::<CSiftTwoLevelHT>()).fill(0);
        tl.cxt = if !src.cxt.is_null() { src.cxt } else { sift_host_current_mcxt() };
    }
    tl.shape = *shape;
    tl.single = core::mem::take(src);
    tl.count = u64::from(tl.single.count());
    convert(tl)
};
}
pub(crate) fn upsert(
    t: &mut CSiftTwoLevelHT,
    hash: u64,
    key: &[u64; 2],
    found: &mut bool,
    out: &mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    if !t.two_level && t.single.count >= SIFT_TWOLEVEL_THRESHOLD {
        convert(t)?;
    }
    let (slot, f) = if t.two_level {
        let b = tlht_bucket_of(hash);
        let bucket = ensure_bucket(t, b, SIFT_HT_MIN_SLOTS)?;
        let res = table::upsert_inline(bucket, hash, key)?;
        t.epoch += 1;
        t.bucket_epoch[b] = t.epoch;
        res
    } else {
        table::upsert_inline(&mut t.single, hash, key)?
    };
    *out = slot;
    *found = f;
    t.count += u64::from(!f);
    Ok(())
}
pub(crate) unsafe fn upsert_batch(
    t: &mut CSiftTwoLevelHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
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
        let nu = n as usize;
        let (hashes_s, keys_s, slots_s) = (opt_slice(hashes, nu), opt_slice(keys, nu), opt_slice_mut(slots, nu));
        for i in 0..nu {
            let hash = hashes_s[i];
            let b = tlht_bucket_of(hash);
            let bucket = ensure_bucket(t, b, SIFT_HT_MIN_SLOTS)?;
            let generation = bucket.gen_id;
            let (slot, found) = table::upsert_inline(bucket, hash, &keys_s[i])?;
            slots_s[i] = slot;
            if bucket.gen_id != generation {
                for (j, &prev) in hashes_s[..i].iter().enumerate() {
                    if tlht_bucket_of(prev) == b {
                        slots_s[j] = sift_ht_find(Some(bucket), prev, Some(&keys_s[j]));
                    }
                }
            }
            t.bucket_epoch[b] = t.epoch;
            t.count += u64::from(!found);
        }
    }
    Ok(())
}
fn tlht_bytes(t: &CSiftTwoLevelHT) -> u64 {
    if !t.two_level {
        return t.single.bytes();
    }
    let mut total = 0u64;
    for b in 0..SIFT_TWOLEVEL_BUCKETS {
        if t.bucket_init[b] {
            total += t.buckets[b].bytes();
        }
    }
    total
}
pub unsafe extern "C" fn sift_tlht_bytes(tl: *const CSiftTwoLevelHT) -> u64 {
    unsafe { tl.as_ref() }.map_or(0, tlht_bytes)
}
pub(crate) fn plan_evict(
    t: &mut CSiftTwoLevelHT,
    target_bytes: u64,
    out: &mut [u32; SIFT_TWOLEVEL_BUCKETS],
) -> Result<usize, SiftError> {
    convert(t)?;
    let mut cur_bytes = tlht_bytes(t);
    if cur_bytes <= target_bytes {
        return Ok(0);
    }
    let mut cands: [(u32, u64, u64); SIFT_TWOLEVEL_BUCKETS] = [(0, 0, 0); SIFT_TWOLEVEL_BUCKETS];
    let mut ncand = 0usize;
    for b in 0..SIFT_TWOLEVEL_BUCKETS {
        if t.bucket_init[b] && t.buckets[b].count > 0 {
            cands[ncand] = (b as u32, t.bucket_epoch[b], t.buckets[b].bytes());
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
crate::pg_safe_fns! {
    pub sift_rs_tlht_finish_evict_bucket(t: &mut CSiftTwoLevelHT, b: u32, count_eviction: bool) => {
        let bi = b as usize;
        if bi >= SIFT_TWOLEVEL_BUCKETS || !t.bucket_init[bi] {
            return;
        }
        let bcount = u64::from(t.buckets[bi].count);
        if bcount > 0 {
            t.count = t.count.saturating_sub(bcount);
            t.spilled_mask[bi >> 6] |= 1u64 << (bi & 63);
        }
        sift_ht_destroy(&mut t.buckets[bi]);
        t.bucket_init[bi] = false;
        if count_eviction {
            t.evictions += 1;
        }
    };
}
pub unsafe extern "C" fn sift_tlht_destroy(tl: *mut CSiftTwoLevelHT) {
    unsafe {
        if tl.is_null() {
            return;
        }
        let t = &mut *tl;
        if !t.two_level {
            sift_ht_destroy(&mut t.single);
        } else {
            for b in 0..SIFT_TWOLEVEL_BUCKETS {
                if t.bucket_init[b] {
                    sift_ht_destroy(&mut t.buckets[b]);
                }
            }
        }
        opt_slice_mut(tl.cast::<u8>(), size_of::<CSiftTwoLevelHT>()).fill(0);
    }
}
