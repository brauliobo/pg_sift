//! JSONB path coverage cache keys and DSM seqlock cache (split from `jsonb.rs`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};

use sift_abi::ffi::CRelFileLocator;
use sift_f2_part::store_scan::jpath_hash_words;
use sift_host::SiftError;

use crate::f2_storage::col_delta::cd_anchor_of;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry,
};

use super::types::{
    CPlanSnapshot, CStorePgOp, JPATH_CACHE_SLOTS, JPATH_MAX_LEAF, JpathKey, JpathShm,
    PG_INVALID_BLOCK, partentry_disk_tail_blk, store_op,
};

pub(crate) fn jpath_key_bytes(key: &JpathKey) -> &[u8] {
    // SAFETY: `JpathKey` is `#[repr(C)]` POD with explicit zeroed padding fields.
    unsafe {
        core::slice::from_raw_parts((key as *const JpathKey).cast::<u8>(), size_of::<JpathKey>())
    }
}

fn jpath_shm_get(rel: *mut c_void) -> Result<*mut JpathShm, SiftError> {
    let mut op = CStorePgOp {
        p0: rel,
        u0: size_of::<JpathShm>() as u64,
        ..Default::default()
    };
    store_op(10, &mut op)?;
    Ok(op.p1.cast())
}

pub(crate) fn jpath_shm_lookup(
    rel: *mut c_void,
    key: &JpathKey,
) -> Result<Option<bool>, SiftError> {
    let shm = jpath_shm_get(rel)?;
    if shm.is_null() {
        return Ok(None);
    }
    // SAFETY: `shm` is an initialized `JpathShm` in DSM.
    let slots = unsafe { &(*shm).slots };
    for sl in slots {
        let s1 = sl.seq.load(Ordering::Relaxed);
        if s1 == 0 || (s1 & 1) != 0 {
            continue;
        }
        fence(Ordering::Acquire);
        // SAFETY: seqlock read validated by `s1 == seq` below.
        let (k, c) = unsafe {
            (
                ptr::read_volatile(&raw const sl.key),
                ptr::read_volatile(&raw const sl.covered),
            )
        };
        fence(Ordering::Acquire);
        if sl.seq.load(Ordering::Relaxed) == s1 && k == *key {
            return Ok(Some(c));
        }
    }
    Ok(None)
}

pub(crate) fn jpath_shm_store(
    rel: *mut c_void,
    key: &JpathKey,
    covered: bool,
) -> Result<(), SiftError> {
    let shm = jpath_shm_get(rel)?;
    if shm.is_null() {
        return Ok(());
    }
    // SAFETY: `shm` is an initialized `JpathShm` in DSM.
    let sref = unsafe { &*shm };
    let mut target: Option<usize> = None;
    for (i, sl) in sref.slots.iter().enumerate() {
        let s1 = sl.seq.load(Ordering::Relaxed);
        if s1 == 0 && target.is_none() {
            target = Some(i);
        } else if s1 != 0 && (s1 & 1) == 0 {
            fence(Ordering::Acquire);
            // SAFETY: seqlock read validated by `s1 == seq` below.
            let k = unsafe { ptr::read_volatile(&raw const sl.key) };
            fence(Ordering::Acquire);
            if sl.seq.load(Ordering::Relaxed) == s1 && k == *key {
                target = Some(i);
                break;
            }
        }
    }
    let idx = target.unwrap_or_else(|| {
        (sref.next_victim.fetch_add(1, Ordering::Relaxed) as usize) % JPATH_CACHE_SLOTS
    });
    let sl = &sref.slots[idx];
    let s = sl.seq.load(Ordering::Relaxed);
    if (s & 1) != 0
        || sl
            .seq
            .compare_exchange(s, s.wrapping_add(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return Ok(());
    }
    fence(Ordering::Release);
    // SAFETY: odd sequence number grants exclusive write access to this slot.
    unsafe {
        let mut_sl = (&raw const *sl).cast_mut();
        ptr::write_volatile(&raw mut (*mut_sl).key, *key);
        ptr::write_volatile(&raw mut (*mut_sl).covered, covered);
    }
    fence(Ordering::Release);
    let next = s.wrapping_add(2);
    sl.seq
        .store(if next == 0 { 2 } else { next }, Ordering::Relaxed);
    Ok(())
}

pub(crate) fn plan_unhydrated_tail_hash(
    rel: *mut c_void,
    plan: &CPlanSnapshot,
) -> Result<Option<(u64, bool)>, SiftError> {
    let mut info = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    store_op(2, &mut info)?;
    let in_recovery = info.b0;
    // SAFETY: `plan.partitions` holds `plan.npartitions` entries.
    let parts = unsafe {
        crate::guard::opt_slice(
            plan.partitions.cast::<CSiftPartitionEntry>(),
            plan.npartitions.max(0) as usize,
        )
    };
    let mut h = 0u64;
    let mut has_l0 = false;
    for e in parts {
        let tail_blk = partentry_disk_tail_blk(e);
        if tail_blk != PG_INVALID_BLOCK && in_recovery {
            return Ok(None);
        }
        let mut ap = CStorePgOp {
            n0: 5,
            p0: rel,
            u1: e.part_id,
            ..Default::default()
        };
        store_op(13, &mut ap)?;
        let appends = ap.u0;
        let cd = ap.u2;
        if tail_blk != PG_INVALID_BLOCK || cd != 0 {
            let w = [e.part_id, u64::from(tail_blk), appends, cd];
            has_l0 = true;
            h = jpath_hash_words(h, &w);
        }
    }
    Ok(Some((h, has_l0)))
}

pub(crate) fn extract_bms(bms: *const c_void) -> Result<(Vec<i32>, bool), SiftError> {
    let mut c = CStorePgOp {
        p0: bms.cast_mut(),
        n0: JPATH_MAX_LEAF as c_int,
        ..Default::default()
    };
    store_op(11, &mut c)?;
    let cnt = c.n1.max(0) as usize;
    let mut out = vec![0i32; cnt];
    if cnt > 0 {
        let mut ex = CStorePgOp {
            p0: bms.cast_mut(),
            p1: out.as_mut_ptr().cast(),
            n0: JPATH_MAX_LEAF as c_int,
            ..Default::default()
        };
        store_op(11, &mut ex)?;
    }
    Ok((out, c.b0))
}

pub(crate) fn jpath_make_key(
    rel: *mut c_void,
    is_table: bool,
    store: *const CSiftF2Store,
    plan: &CPlanSnapshot,
    leaves: &[i32],
    overflow: bool,
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<Option<JpathKey>, SiftError> {
    if plan.slabs_in_memory || overflow {
        return Ok(None);
    }
    let mut out = JpathKey::default();
    for &leaf in leaves {
        let l = leaf as usize;
        if l >= JPATH_MAX_LEAF {
            return Ok(None);
        }
        out.mask[l >> 6] |= 1u64 << (l & 63);
    }
    let mut l0_hash = 0u64;
    let mut has_l0 = false;
    if !plan.tails.is_null() {
        let np = plan.npartitions.max(0) as usize;
        // SAFETY: `plan.partitions` and `plan.tails` hold `np` entries.
        let (parts, tails) = unsafe {
            (
                crate::guard::opt_slice(plan.partitions.cast::<CSiftPartitionEntry>(), np),
                crate::guard::opt_slice(plan.tails.cast::<CSiftPartTailView>(), np),
            )
        };
        for p in 0..np {
            let tv = &tails[p];
            if tv.has_col_delta {
                let cd = cd_anchor_of(tv);
                let w = [
                    parts[p].part_id,
                    tv.tail_gen,
                    tv.tail_seq,
                    u64::from(cd.delta_head_blkno),
                    u64::from(cd.npages),
                    cd.max_xid,
                ];
                has_l0 = true;
                l0_hash = jpath_hash_words(l0_hash, &w);
            }
            if tv.l0_head != PG_INVALID_BLOCK {
                let w = [parts[p].part_id, u64::from(tv.l0_head)];
                has_l0 = true;
                l0_hash = jpath_hash_words(l0_hash, &w);
            }
        }
    } else if let Some((h, l0)) = plan_unhydrated_tail_hash(rel, plan)? {
        l0_hash = h;
        has_l0 = l0;
    } else {
        return Ok(None);
    }
    if has_l0 {
        let mut sn = CStorePgOp {
            n0: 6,
            ..Default::default()
        };
        store_op(13, &mut sn)?;
        if !sn.b0 {
            return Ok(None);
        }
        out.has_l0 = true;
        out.l0_hash = l0_hash;
        out.snap_xmin = sn.u0 as u32;
        out.snap_xmax = sn.u1 as u32;
        out.snap_curcid = sn.u2 as u32;
    }
    let mut loc = CRelFileLocator::default();
    let mut ri = CStorePgOp {
        p0: rel,
        p1: (&raw mut loc).cast(),
        ..Default::default()
    };
    store_op(2, &mut ri)?;
    let schema_hash = if !store.is_null() {
        // SAFETY: `store` and `(*store).schema` are valid.
        unsafe { (*(*store).schema).hash }
    } else {
        let mut sc = CStorePgOp {
            n0: 4,
            p0: rel,
            ..Default::default()
        };
        store_op(13, &mut sc)?;
        // SAFETY: `sc.p1` is a valid `CSiftColSchema`.
        unsafe { (*sc.p1.cast::<CSiftColSchema>()).hash }
    };
    out.locator = loc;
    out.manifest_version = plan.manifest_version;
    out.total_rows = plan.total_rows;
    out.total_bytes = plan.total_bytes;
    out.schema_hash = schema_hash;
    out.npartitions = plan.npartitions as u32;
    out.is_table = is_table;
    out.has_limit = limit.is_some();
    out.strict_leaf1 = (strict_leaf + 1) as u16;
    if let Some(lim) = limit {
        out.limit_bits = lim.to_bits();
    }
    Ok(Some(out))
}
