use super::types::{
    CPlanSnapshot, JPATH_CACHE_SLOTS, JPATH_MAX_LEAF, JpathKey, JpathShm, PG_INVALID_BLOCK, partentry_disk_tail_blk,
};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Store};
use crate::f2::storage::col_delta::cd_anchor_of;
use core::ffi::c_int;
use core::mem::size_of;
use core::sync::atomic::Ordering;
use sift_f2_part::store::scan::jpath_hash_words;
use sift_host::SiftError;
pub(crate) fn jpath_key_bytes(key: &JpathKey) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(core::ptr::from_ref(key).cast::<u8>(), size_of::<JpathKey>()) }
}
fn jpath_shm(rel: &sift_abi::HostRel) -> Result<Option<&'static JpathShm>, SiftError> {
    let shm = super::op_spec::jpath_shm(rel, size_of::<JpathShm>())?;
    // SAFETY: the segment is null or holds a `JpathShm`, stays mapped until the backend ends, and all of it is atomics.
    Ok(unsafe { shm.cast::<JpathShm>().as_ref() })
}
pub(crate) fn jpath_shm_lookup(rel: &sift_abi::HostRel, key: &JpathKey) -> Result<Option<bool>, SiftError> {
    Ok(jpath_shm(rel)?.and_then(|shm| shm.slots.iter().find_map(|slot| slot.load(key))))
}
pub(crate) fn jpath_shm_store(rel: &sift_abi::HostRel, key: &JpathKey, covered: bool) -> Result<(), SiftError> {
    let Some(shm) = jpath_shm(rel)? else { return Ok(()) };
    let held = || shm.slots.iter().find(|slot| slot.load(key).is_some());
    let slot = held()
        .or_else(|| shm.slots.iter().find(|slot| slot.is_empty()))
        .unwrap_or_else(|| &shm.slots[shm.next_victim.fetch_add(1, Ordering::Relaxed) as usize % JPATH_CACHE_SLOTS]);
    slot.store(key, covered);
    Ok(())
}
pub(crate) fn plan_unhydrated_tail_hash(
    rel: &sift_abi::HostRel,
    plan: &CPlanSnapshot,
) -> Result<Option<(u64, bool)>, SiftError> {
    unsafe {
        let info_recovery = super::types::sift_store_recovery();
        let in_recovery = info_recovery;
        let parts = crate::guard::opt_slice(plan.partitions, plan.npartitions.max(0) as usize);
        let (mut h, mut has_l0) = (0u64, false);
        for e in parts {
            let tail_blk = partentry_disk_tail_blk(e);
            if tail_blk != PG_INVALID_BLOCK && in_recovery {
                return Ok(None);
            }
            let (ap_appends, ap_delta) = super::op_dispatch::part_appends(rel, e.part_id)?;
            let (appends, cd) = (ap_appends, ap_delta);
            if tail_blk != PG_INVALID_BLOCK || cd != 0 {
                let w = [e.part_id, u64::from(tail_blk), appends, cd];
                has_l0 = true;
                h = jpath_hash_words(h, &w);
            }
        }
        Ok(Some((h, has_l0)))
    }
}
pub(crate) unsafe fn jpath_make_key(
    rel: &sift_abi::HostRel,
    is_table: bool,
    store: Option<&CSiftF2Store>,
    plan: &CPlanSnapshot,
    leaves: &[i32],
    overflow: bool,
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<Option<JpathKey>, SiftError> {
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
        let (mut l0_hash, mut has_l0) = (0u64, false);
        if !plan.tails.is_null() {
            let np = plan.npartitions.max(0) as usize;
            let (parts, tails) =
                (crate::guard::opt_slice(plan.partitions, np), crate::guard::opt_slice(plan.tails, np));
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
            let Some((sn_xmin, sn_xmax, sn_cid)) = super::types::sift_store_snapshot_bounds() else {
                return Ok(None);
            };
            out.has_l0 = true;
            out.l0_hash = l0_hash;
            out.snap_xmin = sn_xmin as u32;
            out.snap_xmax = sn_xmax as u32;
            out.snap_curcid = sn_cid as u32;
        }
        let loc = sift_pg_base::pg::RelFields::locator(rel);
        let schema_hash = if let Some(st) = store {
            (*st.schema).hash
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
