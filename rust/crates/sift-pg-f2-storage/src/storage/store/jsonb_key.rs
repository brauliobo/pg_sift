use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};

use sift_abi::ffi::CRelFileLocator;
use sift_f2_part::store::scan::jpath_hash_words;
use sift_host::SiftError;

use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Store};
use crate::f2::storage::col_delta::cd_anchor_of;

use super::types::{
    CPlanSnapshot, JPATH_CACHE_SLOTS, JPATH_MAX_LEAF, JpathKey, JpathShm, PG_INVALID_BLOCK,
    partentry_disk_tail_blk,
};

pub(crate) fn jpath_key_bytes(key: &JpathKey) -> &[u8] {
    // SAFETY: `JpathKey` is `#[repr(C)]` POD with explicit zeroed padding fields.
    unsafe {
        core::slice::from_raw_parts(core::ptr::from_ref(key).cast::<u8>(), size_of::<JpathKey>())
    }
}

fn jpath_shm_get(rel: *mut sift_abi::HostRel) -> Result<*mut JpathShm, SiftError> {
    let op_shm = super::op_spec::jpath_shm(rel, size_of::<JpathShm>())?;
    Ok(op_shm.cast())
}

pub(crate) fn jpath_shm_lookup(
    rel: *mut sift_abi::HostRel,
    key: &JpathKey,
) -> Result<Option<bool>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let shm = jpath_shm_get(rel)?;
        if shm.is_null() {
            return Ok(None);
        }
        let slots = &(*shm).slots;
        for sl in slots {
            let s1 = sl.seq.load(Ordering::Relaxed);
            if s1 == 0 || (s1 & 1) != 0 {
                continue;
            }
            fence(Ordering::Acquire);
            let (k, c) = (
                ptr::read_volatile(&raw const sl.key),
                ptr::read_volatile(&raw const sl.covered),
            );
            fence(Ordering::Acquire);
            if sl.seq.load(Ordering::Relaxed) == s1 && k == *key {
                return Ok(Some(c));
            }
        }
        Ok(None)
    }
}

pub(crate) fn jpath_shm_store(
    rel: *mut sift_abi::HostRel,
    key: &JpathKey,
    covered: bool,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let shm = jpath_shm_get(rel)?;
        if shm.is_null() {
            return Ok(());
        }
        let sref = &*shm;
        let mut target: Option<usize> = None;
        for (i, sl) in sref.slots.iter().enumerate() {
            let s1 = sl.seq.load(Ordering::Relaxed);
            if s1 == 0 && target.is_none() {
                target = Some(i);
            } else if s1 != 0 && (s1 & 1) == 0 {
                fence(Ordering::Acquire);
                let k = ptr::read_volatile(&raw const sl.key);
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

        let mut_sl = (&raw const *sl).cast_mut();
        ptr::write_volatile(&raw mut (*mut_sl).key, *key);
        ptr::write_volatile(&raw mut (*mut_sl).covered, covered);

        fence(Ordering::Release);
        let next = s.wrapping_add(2);
        sl.seq
            .store(if next == 0 { 2 } else { next }, Ordering::Relaxed);
        Ok(())
    }
}

pub(crate) fn plan_unhydrated_tail_hash(
    rel: *mut sift_abi::HostRel,
    plan: &CPlanSnapshot,
) -> Result<Option<(u64, bool)>, SiftError> {
    let info_recovery = unsafe { super::types::sift_store_recovery() };
    let in_recovery = info_recovery;
    // SAFETY: `plan.partitions` holds `plan.npartitions` entries.
    let parts =
        unsafe { crate::guard::opt_slice(plan.partitions, plan.npartitions.max(0) as usize) };
    let mut h = 0u64;
    let mut has_l0 = false;
    for e in parts {
        let tail_blk = partentry_disk_tail_blk(e);
        if tail_blk != PG_INVALID_BLOCK && in_recovery {
            return Ok(None);
        }
        let (ap_appends, ap_delta) = super::op_dispatch::part_appends(rel, e.part_id)?;
        let appends = ap_appends;
        let cd = ap_delta;
        if tail_blk != PG_INVALID_BLOCK || cd != 0 {
            let w = [e.part_id, u64::from(tail_blk), appends, cd];
            has_l0 = true;
            h = jpath_hash_words(h, &w);
        }
    }
    Ok(Some((h, has_l0)))
}

pub(crate) fn extract_bms(bms: *const c_void) -> Result<(Vec<i32>, bool), SiftError> {
    let (c_count, c_overflow) = unsafe {
        let mut overflow = false;
        let count = super::types::sift_store_bitmap(
            bms.cast_mut(),
            core::ptr::null_mut(),
            JPATH_MAX_LEAF as c_int,
            &mut overflow,
        );
        (count, overflow)
    };
    let cnt = c_count.max(0) as usize;
    let mut out = vec![0i32; cnt];
    if cnt > 0 {
        unsafe {
            let mut overflow = false;
            let count = super::types::sift_store_bitmap(
                bms.cast_mut(),
                out.as_mut_ptr(),
                JPATH_MAX_LEAF as c_int,
                &mut overflow,
            );
            (count, overflow)
        };
    }
    Ok((out, c_overflow))
}

pub(crate) fn jpath_make_key(
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    store: *const CSiftF2Store,
    plan: &CPlanSnapshot,
    leaves: &[i32],
    overflow: bool,
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<Option<JpathKey>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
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
            let (parts, tails) = (
                crate::guard::opt_slice(plan.partitions, np),
                crate::guard::opt_slice(plan.tails, np),
            );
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
            let (sn_valid, sn_xmin, sn_xmax, sn_cid) = {
                let (mut xmin, mut xmax, mut cid) = (0, 0, 0);
                let valid =
                    super::types::sift_store_snapshot_bounds(&mut xmin, &mut xmax, &mut cid);
                (valid, xmin, xmax, cid)
            };
            if !sn_valid {
                return Ok(None);
            }
            out.has_l0 = true;
            out.l0_hash = l0_hash;
            out.snap_xmin = sn_xmin as u32;
            out.snap_xmax = sn_xmax as u32;
            out.snap_curcid = sn_cid as u32;
        }
        let mut loc = CRelFileLocator::default();
        super::types::sift_store_locator(rel, (&raw mut loc).cast());
        let schema_hash = if !store.is_null() {
            (*(*store).schema).hash
        } else {
            let sc_schema = super::op_dispatch::schema(rel)?;
            (*sc_schema.cast::<CSiftColSchema>()).hash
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
}
