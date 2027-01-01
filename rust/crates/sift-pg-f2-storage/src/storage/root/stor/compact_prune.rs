use crate::c::sift_host_free;
use crate::f2::manifest::mf::io::split_lock;
use crate::f2::manifest::mf::rt_owners::require_owners_inner;
use crate::f2::manifest::mf::rt_read::collect_range_inner;
use crate::f2::storage::abi::base::{CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::consts::{SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTITION_MERGE_BYTES};
use crate::f2::storage::abi::structs::{
    CSiftColRemap, CSiftColSchema, CSiftCompactIn, CSiftF2Rel, CSiftPartDesc, CSiftRowBuf,
};
use crate::f2::storage::build::du::{WriteDeletes, mf_find_entry_inner};
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::compact::runner::vac::maint_api::{
    sift_f2_step_budget, sift_maint_stage, sift_maint_step_spent,
};
use crate::f2::storage::compact::runner::{sift_compact_bits_of, sift_compact_open_input};
use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_extents_push;
use crate::f2::storage::l0::gbuf::{sift_cache_commit, sift_cache_room};
use crate::f2::storage::part::base::api::sift_r3_part_blocks;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{PartitionTier, StorageMetadata, StoreLayout};
use crate::f2::storage::store::store_open_impl;
use crate::f2::storage::tier::build_anchor::CColDeltaAnchor;
use crate::host::{
    SiftCacheLru, SiftCacheLruNode, sift_cache_lru_enter, sift_cache_lru_evict, sift_cache_lru_find,
    sift_cache_lru_touch, sift_horizon_vacuum_read_end, sift_rs_r3_horizon_vac_acquire,
};
use crate::storage::tier::obj::SiftTierPartRefC;
use core::ffi::CStr;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
use sift_abi::handles::SiftTierRemote;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::{LockMode, PartLock, RelFields as _, guard};
use sift_pg_col::am::index_api::sift_col_rel;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_core::sys::root::extent::ReleaseExtents;
const SIFT_PHASE_MERGE_NEIGHBOURS: c_int = 8;
use crate::f2::storage::abi::consts::SIFT_TIER_FETCH_BATCH;
/* ---- Compact hooks (f2_storage_pg_compact.c) ---- */
pub unsafe fn sift_f2d_phase_compact_marks_overlap() {
    unsafe { StoreLayout::run(7, 30) };
}
pub unsafe fn sift_f2d_compact_drop_row_wide_try(
    rel: &HostRel,
    rb: &CSiftRowBuf,
    row: c_int,
    ev: &mut sift_pg_core::sys::root::extent::SiftExtVec,
) -> Result<(), SiftError> {
    let store = store_open_impl(rel.as_ptr())?;
    let mut r = PartitionTier {
        partition: crate::host::input_ptr(rb),
        target: store.cast(),
        data: ptr::from_mut(ev).cast(),
        ..PartitionTier::new(0, row, rel.as_ptr())
    };
    unsafe { r.partition_result() }
}
pub use sift_pg_table::leaf::CExtVec;
pub(crate) unsafe fn sift_f2d_compact_drop_cols_wide_try(
    rel: &HostRel,
    v: &crate::f2::storage::abi::granule::CGranuleView,
    remap: &CSiftColRemap,
    r0: c_int,
    r1: c_int,
    released: &mut crate::storage::compact::Released<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let store = store_open_impl(rel.as_ptr())?;
        let host = (*store).host;
        if host.is_null() || (*host).release_wide_ref.is_none() {
            return Ok(());
        }
        let ncols = i32::from((*v.hdr).nchunks) - 1;
        let mut drop_flags = vec![true; ncols.max(1) as usize];
        for &physical in sift_pg_base::guard::opt_slice(remap.phys, remap.ncols.max(0) as usize) {
            let ph = i32::from(physical);
            if ph >= 0 && ph < ncols {
                drop_flags[ph as usize] = false;
            }
        }
        let mut ev = CExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
        let mut r = PartitionTier {
            result_code: r0,
            count: r1,
            partition: crate::host::input_ptr(v),
            data: (&raw mut ev).cast(),
            source: crate::host::input_ptr(drop_flags.as_ptr()),
            target: store.cast(),
            ..PartitionTier::new(1, ncols, rel.as_ptr())
        };
        let st = r.partition_result();
        if st.is_ok() && ev.n > 0 {
            let (rel_ext, nrel) = released.variables();
            if let Some(mut dst) = ReleaseExtents::from_raw(rel_ext.cast(), nrel) {
                dst.append(sift_pg_base::guard::opt_slice(ev.ext.cast(), ev.n.max(0) as usize));
            }
        }
        if !ev.ext.is_null() {
            sift_host_free(ev.ext);
        }
        st
    }
}
pub unsafe fn sift_f2d_spool_read_desc_try(
    source: &sift_abi::handles::SiftSpool,
    dst: &mut CSiftPartDesc,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: ptr::from_mut(dst).cast(),
        value: size_of::<CPartDesc>() as u64,
        ..PartitionTier::new(14, 2, source.as_ptr())
    };
    unsafe { r.read_result() }
}
pub unsafe fn sift_f2d_compact_read_one_input_try(
    rel: &HostRel,
    part_id: u64,
    hc: &mut crate::host::CXidHorizonCache,
    dst: &mut CSiftCompactIn,
) -> Result<(), SiftError> {
    unsafe {
        let store = store_open_impl(rel.as_ptr())?;
        let host = (*store).host;
        let mut icx = ptr::null_mut();
        let part = sift_compact_open_input(rel, &dst.d, part_id as u32, &mut icx);
        let input_context = sift_pg_base::pg::PgMemCtx::from_owned(icx);
        let dir = WriteDeletes::granule_directory(rel, part.cast())?;
        let ng = part_ngranules(&*part);
        dst.ngranules = ng;
        dst.g_hi = ng;
        let grows = scope_alloc((ng.max(1) as usize) * size_of::<u16>(), true)?.cast::<u16>();
        dst.grows = grows;
        let rows = sift_pg_base::guard::opt_slice_mut(grows, ng as usize);
        for (row, granule) in rows.iter_mut().zip(sift_pg_base::guard::opt_slice(dir, ng as usize)) {
            *row = granule.nrows;
        }
        sift_host_free(dir);
        if !host.is_null() && (*host).build_col_remap.is_some() {
            let mut rmr =
                PartitionTier { partition: store.cast(), data: part.cast(), ..PartitionTier::new(2, 0, rel.as_ptr()) };
            rmr.partition_result()?;
            dst.remap = (rmr.value as *mut u8).cast();
        }
        drop(input_context);
        dst.dead = sift_compact_bits_of(rel, &dst.d, rows, hc)?;
        Ok(())
    }
}
pub(crate) fn entry_idle(e: &sift_f2_manifest::wire::SiftPartitionEntry) -> bool {
    if crate::f2::manifest::mf::io::is_tail_backed(e) {
        return crate::f2::manifest::mf::io::disk_tail_blk(e) == INVALID_BLOCK_NUMBER;
    }
    e.l0_slab_blk == INVALID_BLOCK_NUMBER
        && e.pend_del_blk == INVALID_BLOCK_NUMBER
        && (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
}
pub(crate) fn can_join_entries(
    a: &sift_f2_manifest::wire::SiftPartitionEntry,
    b: &sift_f2_manifest::wire::SiftPartitionEntry,
) -> bool {
    entry_idle(a)
        && entry_idle(b)
        && a.total_bytes.saturating_add(b.total_bytes) < SIFT_PARTITION_MERGE_BYTES
        && a.key_hi == b.key_lo
}
pub unsafe fn sift_f2d_compact_merge_neighbours_try(rel: &HostRel) -> Result<c_int, SiftError> {
    unsafe { host_result!(sift_rs_r3_horizon_vac_acquire(rel.as_ptr(), false)) }?;
    struct VacG<'a>(&'a HostRel);
    impl Drop for VacG<'_> {
        fn drop(&mut self) {
            unsafe { sift_horizon_vacuum_read_end(self.0.as_ptr().cast()) };
        }
    }
    let _vg = VacG(rel);
    let meta =
        sift_pg_base::guard::host_out(sift_f2_manifest::wire::SiftColMetaPageData::default(), |output, eb| unsafe {
            crate::f2::manifest::pg_io::sift_f2_pg_col_meta_read_try(rel.as_ptr(), output, eb)
        })?;
    let (mut entries, _) =
        collect_range_inner(rel, meta.partdir_root_blk, meta.partdir_level as u16, None, None, false)?;
    let n = entries.len();
    let first = (0..n.saturating_sub(1)).find(|&k| can_join_entries(&entries[k], &entries[k + 1]));
    let Some(first) = first else {
        return Ok(0);
    };
    let Some(_split) = split_lock(rel).try_hold(LockMode::EXCLUSIVE)? else {
        return Ok(0);
    };
    let mut next: Vec<isize> = (0..n).map(|k| if k + 1 < n { (k + 1) as isize } else { -1 }).collect();
    let mut i = first;
    let mut merged: c_int = 0;
    let budget = sift_f2_step_budget();
    while next[i] >= 0 && !sift_maint_step_spent(budget) {
        let j = next[i] as usize;
        sift_pg_base::pg::check_interrupts()?;
        sift_maint_stage(SIFT_PHASE_MERGE_NEIGHBOURS as u32, i as u64, n as u64);
        if !can_join_entries(&entries[i], &entries[j]) {
            i = j;
            continue;
        }
        let pid_a = entries[i].part_id;
        let pid_b = entries[j].part_id;
        let lo = pid_a.min(pid_b);
        let hi = pid_a.max(pid_b);
        let locks = (
            PartLock::Change.of(rel, lo).hold(LockMode::EXCLUSIVE)?,
            (hi != lo).then(|| PartLock::Change.of(rel, hi).hold(LockMode::EXCLUSIVE)).transpose()?,
        );
        let step_res = (|| -> Result<bool, SiftError> {
            let key_a = entries[i].key_lo;
            let key_b = entries[j].key_lo;
            let (fa, _, ea) = unsafe { mf_find_entry_inner(rel, pid_a, key_a.as_ptr())? };
            let (fb, _, eb_ent) = unsafe { mf_find_entry_inner(rel, pid_b, key_b.as_ptr())? };
            entries[i] = ea;
            entries[j] = eb_ent;
            let join = fa && fb && entries[i].key_hi == entries[j].key_lo && can_join_entries(&entries[i], &entries[j]);
            if join {
                let mut mr = PartitionTier {
                    kind: 7,
                    relation: rel.as_ptr().cast(),
                    value: pid_a,
                    size: pid_b,
                    partition: crate::host::input_ptr(entries[i].key_lo.as_ptr()),
                    data: crate::host::input_ptr(entries[j].key_lo.as_ptr()),
                    ..Default::default()
                };
                unsafe { mr.partition_result()? };
            }
            Ok(join)
        })();
        drop(locks);
        if step_res? {
            let mut dr = PartitionTier::new(6, 0, rel.as_ptr());
            unsafe { dr.partition_result()? };
            merged += 1;
            entries[i].total_bytes += entries[j].total_bytes;
            entries[i].key_hi = entries[j].key_hi;
            next[i] = next[j];
        } else {
            i = j;
        }
    }
    Ok(merged)
}
pub unsafe fn sift_f2d_store_open_try(rel: &HostRel) -> Result<*const sift_pg_table::types::CSiftF2Store, SiftError> {
    store_open_impl(rel.as_ptr()).map(|p| p.cast_const())
}
pub unsafe fn sift_f2d_store_delta_attnum(store: &sift_pg_table::types::CSiftF2Store, c: c_int) -> i16 {
    unsafe {
        if c < store.ncols {
            let mut r = StoreLayout { result_code: c, ..StoreLayout::new(8, 8, store) };
            r.inspect();
            r.value as i64 as i16
        } else {
            (c + 1) as i16
        }
    }
}
pub(crate) unsafe fn sift_f2d_fold_folds_granule(
    fold: crate::storage::compact::CompactFold,
    src_gen: u64,
    granule: u32,
) -> bool {
    let mut r = StorageMetadata { value: src_gen, oid: granule, ..StorageMetadata::new(5, 4, fold.as_ptr()) };
    unsafe { r.inspect() };
    r.mode != 0
}
/* ---- Prune / Stage validate / Tier / Anchor LRU (f2_storage_pg_prune.c) ---- */
/// The columns that an index stores.
pub(crate) fn schema_of(index: &HostRel) -> Result<&CSiftColSchema, SiftError> {
    // SAFETY: the index is open, and its schema lives as long as its cache entry.
    unsafe {
        let col = guard(|| sift_col_rel(index.as_ptr()))?.cast::<CSiftColRel>();
        (*col).schema.cast::<CSiftColSchema>().as_ref().ok_or_else(|| SiftError::invariant("an index has no schema"))
    }
}
pub fn sift_f2d_f2_rel(index: &HostRel) -> *const CSiftF2Rel {
    unsafe { sift_f2_rel(index.as_ptr()) }
}
pub unsafe fn sift_f2d_tier_refs_try(rel: &HostRel) -> Result<Vec<SiftTierPartRefC>, SiftError> {
    let mut count = 0;
    unsafe {
        let refs = crate::storage::tier::policy::tier_refs_impl(rel, &mut count)?;
        Ok(sift_pg_base::guard::opt_slice(refs, count.max(0) as usize).to_vec())
    }
}
pub unsafe fn sift_f2d_tier_check_one_try(
    rel: &HostRel,
    tier_ref: &SiftTierPartRefC,
    msg_buf: &mut [c_char],
) -> Result<c_int, SiftError> {
    let mut r = PartitionTier {
        partition: crate::host::input_ptr(tier_ref),
        data: msg_buf.as_mut_ptr().cast(),
        value: msg_buf.len() as u64,
        ..PartitionTier::new(1, 0, rel.as_ptr())
    };
    unsafe { r.tier_result() }?;
    Ok(r.mode)
}
pub unsafe fn sift_f2d_tier_raise_try(st_code: c_int, msg: &CStr, what: &CStr) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: crate::host::input_ptr(what.as_ptr()),
        ..PartitionTier::new(2, st_code, msg.as_ptr())
    };
    unsafe { r.tier_result() }
}
pub unsafe fn sift_f2d_tier_host_prime_try(rel: &HostRel, parts: &[&CSiftPartDesc]) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let nu = parts.len();
            let n = nu as c_int;
            let mut gens = [0u64; SIFT_TIER_FETCH_BATCH];
            for i in 0..nu {
                gens[i] = parts[i].part_gen;
            }
            let mut refs = [sift_f2_manifest::wire::SiftTierPartRef::default(); SIFT_TIER_FETCH_BATCH];
            let mut found = [false; SIFT_TIER_FETCH_BATCH];
            {
                crate::f2::storage::tier::policy::sift_tier_ref_find_batch(
                    rel,
                    gens.as_ptr(),
                    n,
                    refs.as_mut_ptr().cast(),
                    found.as_mut_ptr(),
                );
            }
            for i in 0..nu {
                if !found[i] {
                    let rname = rel.name();
                    return Err(corrupt_err(format!(
                        "sift index \"{rname}\": part {} is in object storage and the tier directory has no ref for it",
                        gens[i]
                    )));
                }
            }
            let mut done = [false; SIFT_TIER_FETCH_BATCH];
            for i in 0..nu {
                if done[i] {
                    continue;
                }
                let pid = refs[i].policy_id;
                let mut batch = [sift_f2_manifest::wire::SiftTierPartRef::default(); SIFT_TIER_FETCH_BATCH];
                let mut count = 0usize;
                for j in i..nu {
                    if !done[j] && refs[j].policy_id == pid {
                        batch[count] = refs[j];
                        done[j] = true;
                        count += 1;
                    }
                }
                if count > 1 {
                    let mut pr = PartitionTier {
                        oid: pid,
                        partition: crate::host::input_ptr(batch.as_ptr()),
                        ..PartitionTier::new(5, count as i32, rel.as_ptr())
                    };
                    pr.tier_result()?;
                }
            }
            Ok(())
        })()
    }
}
pub unsafe fn sift_f2d_tier_host_pf_open_try(rel: &HostRel, remote: &SiftTierRemote) -> Result<*mut c_void, SiftError> {
    let mut r = PartitionTier { partition: crate::host::input_ptr(remote), ..PartitionTier::new(4, 0, rel.as_ptr()) };
    unsafe { r.tier_result()? };
    Ok(r.data.cast())
}
pub unsafe fn sift_f2d_tier_host_read_try(
    rel: &HostRel,
    remote: &SiftTierRemote,
    off: u64,
    dst: &mut [core::mem::MaybeUninit<u8>],
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: crate::host::input_ptr(remote),
        data: dst.as_mut_ptr().cast(),
        value: off,
        size: dst.len() as u64,
        ..PartitionTier::new(4, 1, rel.as_ptr())
    };
    unsafe { r.tier_result() }
}
pub unsafe fn sift_f2d_tier_host_read_ranges_try(
    rel: &HostRel,
    remote: &SiftTierRemote,
    ranges: &[crate::storage::l0::gbuf::CByteRange],
    dst: &mut [u8],
) -> Result<(), SiftError> {
    if ranges.is_empty() {
        return Ok(());
    }
    let mut r = PartitionTier {
        result_code: ranges.len() as i32,
        partition: crate::host::input_ptr(remote),
        data: crate::host::input_ptr(ranges.as_ptr()),
        source: dst.as_mut_ptr().cast(),
        ..PartitionTier::new(4, 2, rel.as_ptr())
    };
    unsafe { r.tier_result() }
}
pub(crate) unsafe fn sift_f2d_tier_release_one_try(
    rel: &HostRel,
    part_id: u32,
    d: &CSiftPartDesc,
    dropped: bool,
    checked: &mut bool,
    released: &mut crate::storage::compact::Released<'_>,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let (ext_vec, ext_n) = released.variables();
            if !(*checked) && dropped && (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                require_owners_inner(rel)?;
                *checked = true;
            }
            if (u32::from(d.ext_flags) & u32::from(SIFT_PART_EXT_REMOTE)) == 0
                && (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
            {
                let part = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_r3_part_open_desc(rel.as_ptr(), core::ptr::from_ref(d).cast(), part_id, output, eb)
                })?;
                let mut nb: c_int = 0;
                let mut blocks = ptr::null_mut();
                { sift_r3_part_blocks(part, &mut nb, &mut blocks) }?;
                if let Some(mut dst) = ReleaseExtents::from_raw(ext_vec.cast(), ext_n) {
                    dst.append(sift_pg_base::guard::opt_slice(blocks.cast(), nb.max(0) as usize))
                };
            }
            if dropped {
                { sift_r3_dv_extents_push(rel, &*core::ptr::from_ref(d).cast(), ext_vec, ext_n) }?;
            }
            Ok(())
        })()
    }
}
#[repr(C)]
struct AnchorKey {
    part_id: u64,
    gen_num: u64,
    loc: CRelFileLocator,
    blk: u32,
}
#[repr(C)]
struct AnchorMemo {
    key: AnchorKey,
    node: SiftCacheLruNode,
    anchor: CColDeltaAnchor,
}
#[inline]
fn anchors_lru() -> *mut SiftCacheLru {
    crate::f2::storage::root::stor::stor_sift_globals().anchors.cast()
}
pub fn sift_f2d_anchor_lru_evict() -> bool {
    unsafe { sift_cache_lru_evict(anchors_lru().cast()) }
}
pub unsafe fn sift_f2d_anchor_lru_get(
    loc: &CRelFileLocator,
    part_id: u64,
    gen_num: u64,
    blk: u32,
) -> Option<CColDeltaAnchor> {
    unsafe {
        let key = AnchorKey { part_id, gen_num, loc: *loc, blk };
        let lru = anchors_lru();
        let m = { sift_cache_lru_find(lru, (&raw const key).cast()) }.cast::<AnchorMemo>();
        let anchor = m.as_ref()?.anchor;
        sift_cache_lru_touch(lru, m.cast());
        Some(anchor)
    }
}
pub unsafe fn sift_f2d_anchor_lru_put(
    loc: &CRelFileLocator,
    part_id: u64,
    gen_num: u64,
    blk: u32,
    val: &CColDeltaAnchor,
) -> Result<(), SiftError> {
    unsafe {
        if !{ sift_cache_room(size_of::<AnchorMemo>()) } {
            return Ok(());
        }
        let key = AnchorKey { part_id, gen_num, loc: *loc, blk };
        let lru = anchors_lru();
        let m = sift_cache_lru_enter(lru, (&raw const key).cast())?.cast::<AnchorMemo>();
        (*m).anchor = *val;
        if !{ sift_cache_commit() } {
            crate::f2::manifest::mf::rt_parts::sift_manifest_anchor_forget();
        }
        Ok(())
    }
}
