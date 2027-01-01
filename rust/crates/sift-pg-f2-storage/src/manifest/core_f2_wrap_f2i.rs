use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2CompactCut, Cf2Heap, Cf2InspectDead, Cf2InspectParts, Cf2OpenPart, Cf2Status, Cf2Vacuum, PeekPhase,
};
use crate::manifest::fsm::lease;
use crate::manifest::rt::inspect::CF2StatusFill;
use crate::storage::l0::del::{SIFT_PD_TID_MASK, SIFT_PD_TID_SUCC};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::handles::{PartRow, StatusRow};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::inspect::CSecDirEntry;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg_leaf;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_sys::pg::UnlockRelationOid;
/* ---- `f2_rt_inspect` wrappers (`sift_f2i_pg_*`) ---- */
#[inline]
pub(crate) fn sift_f2i_pg_horizon_guard_try(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| sift_pg_table::host::sift_horizon_read_guard(rel.as_ptr())) }
}
#[inline]
pub(crate) fn sift_f2i_pg_horizon_unguard(rel: &HostRel, guarded: bool) {
    unsafe { (crate::host::bindings().crt.sift_horizon_read_unguard)(rel.as_ptr(), guarded) };
}

#[inline]
pub(crate) unsafe fn sift_f2i_pg_derived_space_try(
    rel: &HostRel,
    meta: &SiftColMetaPageData,
    is_scope: bool,
) -> Result<(i32, u64), SiftError> {
    let mut a = pg_leaf!(Cf2InspectDead; p1: ptr::from_ref(meta).cast_mut(), p0: rel.as_ptr(), b0: is_scope);
    unsafe { a.try_call()? };
    Ok((a.i0 as i32, a.u0))
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_derived_parts_try(
    rel: &HostRel,
    meta: &SiftColMetaPageData,
    row: &mut PartRow,
) -> Result<(), SiftError> {
    let mut a =
        pg_leaf!(Cf2InspectParts; n0: 0, p2: ptr::from_mut(row), p1: ptr::from_ref(meta).cast_mut(), p0: rel.as_ptr());
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_emit_part_try(
    rel: &HostRel,
    part_id: u64,
    d: &SiftPartDesc,
    row: &mut PartRow,
) -> Result<(), SiftError> {
    let mut a = Cf2InspectParts {
        n0: 1,
        p2: ptr::from_mut(row).cast(),
        p1: ptr::from_ref(d).cast_mut().cast(),
        p0: rel.as_ptr().cast(),
        u0: part_id,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_emit_buffer_try(part_id: u64, row: &mut PartRow) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2InspectParts; n0: 2, p0: ptr::from_mut(row), u0: part_id);
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2i_pg_l0_crowded_try(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| crate::f2::storage::compact::runner::vac::maint_api::sift_f2_l0_crowded(rel)) }
}
#[inline]
pub(crate) fn sift_f2i_pg_slab_rows_try(rel: &HostRel, part_id: u64, l0_head: u32) -> Result<u32, SiftError> {
    unsafe {
        pg_try_call(|| crate::f2::storage::l0::ops::slab::sift_l0_slab_rows(rel.as_ptr(), part_id, l0_head) as u32)
    }
}
pub(crate) fn pending_range(tids: impl Iterator<Item = u64>) -> (i64, Option<CSiftTidIndexEntry>) {
    let mut range = CSiftTidIndexEntry { tid_min: u64::MAX, tid_max: 0, blk_bloom: 0 };
    let mut count = 0;
    for raw in tids.filter(|tid| tid & SIFT_PD_TID_SUCC == 0) {
        let tid = raw & SIFT_PD_TID_MASK;
        count += 1;
        range.tid_min = range.tid_min.min(tid);
        range.tid_max = range.tid_max.max(tid);
        range.blk_bloom |= sift_abi::hash::tid_block_bit(tid);
    }
    (count, (count != 0).then_some(range))
}
pub(crate) fn pending_deletes(
    rel: &HostRel,
    part_id: u64,
    head: u32,
) -> Result<(i64, Option<CSiftTidIndexEntry>), SiftError> {
    if head == INVALID_BLOCK_NUMBER {
        return Ok((0, None));
    }
    unsafe {
        let mut n = 0;
        let recs =
            pg_try_call(|| crate::storage::l0::del::sift_pend_del_read_live(rel.as_ptr(), part_id, head, &mut n))?;
        let summary = pending_range(sift_pg_base::guard::opt_slice(recs, n.max(0) as usize).iter().map(|r| r.tid));
        pfree(recs.cast());
        Ok(summary)
    }
}
#[inline]
pub(crate) fn sift_f2i_pg_pend_del_pages_try(rel: &HostRel, part_id: u64, pd_head: u32) -> Result<c_int, SiftError> {
    unsafe {
        pg_try_call(|| {
            let (mut n, mut np, mut pages) = (0, 0, ptr::null_mut());
            let recs = crate::f2::storage::l0::del::pend::stamp::sift_pend_del_read(
                rel, part_id, pd_head, &mut n, &mut pages, &mut np,
            );
            pfree(recs.cast());
            pfree(pages.cast());
            np
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fold_due_try(
    rel: &HostRel,
    cd: &SiftColDeltaAnchor,
    total_bytes: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_table::host::sift_f2_fold_due(rel.as_ptr(), ptr::read(ptr::from_ref(cd).cast()), total_bytes)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_f2i_pg_compact_due_try(
    rel: &HostRel,
    part_id: u64,
    pd: &[SiftPartDesc],
    l0_crowded: bool,
    want_chain: bool,
    want_dead: bool,
) -> Result<(bool, bool), SiftError> {
    let mut a = pg_leaf!(Cf2CompactCut; b3: false, b2: want_dead, b1: want_chain, b0: l0_crowded, i0: pd.len() as i64, u0: part_id);
    (a.p0, a.p1) = (rel.as_ptr().cast(), pd.as_ptr().cast_mut().cast());
    unsafe { a.try_call()? };
    Ok((a.b3, a.n0 != 0))
}
unsafe fn part_dirty_granules_rs(
    rel: &HostRel,
    d: &SiftPartDesc,
    part: Option<&CSiftPart>,
    ng: u32,
    pending: Option<&CSiftTidIndexEntry>,
) -> Result<u32, SiftError> {
    unsafe {
        if ng == 0 {
            return Ok(0);
        }
        if d.level == 0 {
            return Ok(ng);
        }
        let pending = pending.filter(|p| !sift_part_tid_excludes(d, p.tid_min, p.tid_max));
        if d.dv_blk == INVALID_BLOCK_NUMBER && pending.is_none() {
            return Ok(0);
        }
        let Some(pending) = pending else {
            return sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::l0::delvec::api::sift_dv_dirty_granules(
                    rel,
                    ptr::from_ref(d).cast(),
                    ptr::null(),
                    ng,
                    ptr::null_mut(),
                )
            });
        };
        let words = ng.div_ceil(64) as usize;
        let mut bits = vec![0u64; words];
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            let mut grows = Vec::new();
            if d.dv_nblocks > 1
                && let Some(part) = part
            {
                let dir = pg_try_call(|| crate::storage::abi::sift_part_granule_dir(rel, part))?;
                grows.extend(sift_pg_base::guard::opt_slice(dir, ng as usize).iter().map(|g| g.nrows));
            }
            let grows_ptr = if grows.is_empty() { ptr::null() } else { grows.as_ptr() };
            let bits_ptr = bits.as_mut_ptr();
            sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::l0::delvec::api::sift_dv_dirty_granules(
                    rel,
                    ptr::from_ref(d).cast(),
                    grows_ptr,
                    ng,
                    bits_ptr,
                )
            })?;
        }
        if ng == 1 {
            bits[0] |= 1;
        } else if let Some(part) = part {
            let mut tix_len = 0u64;
            let tix = sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::part::base::api::sift_part_read_section(
                    rel.as_ptr(),
                    part,
                    crate::abi::consts::SEC_TID_INDEX,
                    &mut tix_len,
                )
            })?
            .cast::<CSiftTidIndexEntry>();
            if tix_len == u64::from(ng) * size_of::<CSiftTidIndexEntry>() as u64 {
                for (g, ix) in sift_pg_base::guard::opt_slice(tix, ng as usize).iter().enumerate() {
                    if ix.tid_max >= pending.tid_min
                        && ix.tid_min <= pending.tid_max
                        && ix.blk_bloom & pending.blk_bloom != 0
                    {
                        bits[g >> 6] |= 1u64 << (g & 63);
                    }
                }
            }
        }
        Ok(bits.iter().map(|w| w.count_ones()).sum())
    }
}

pub(crate) unsafe fn sift_f2i_pg_part_open_inspect_try(
    rel: &HostRel,
    part_id: u32,
    d: &SiftPartDesc,
    pending: Option<&CSiftTidIndexEntry>,
) -> Result<((i64, i64, i64), u32, u32), SiftError> {
    unsafe {
        let part = sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), ptr::from_ref(d).cast(), part_id)
        })?;
        let pv = crate::f2::storage::part::base::api::open_part(part.cast())?;
        let dir = pv.secdir();
        let secs: &[CSecDirEntry] = sift_pg_base::guard::opt_slice(dir.as_ptr().cast(), dir.len());
        let stream_bytes = pv.hdr().stream_bytes;
        let ngranules = pv.ngranules();
        let dirty = part_dirty_granules_rs(rel, d, Some(&*part), ngranules, pending)?;
        Ok((sift_f2_manifest::inspect::part_section_sizes(secs, stream_bytes), ngranules, dirty))
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_part_dirty_remote_try(
    rel: &HostRel,
    d: &SiftPartDesc,
    pending: Option<&CSiftTidIndexEntry>,
) -> Result<u32, SiftError> {
    unsafe { part_dirty_granules_rs(rel, d, None, d.ngranules, pending) }
}
#[inline]
pub(crate) fn sift_f2i_pg_scope_inspect_try(
    rel: &HostRel,
    header_blk: u32,
    meta_gen: u64,
    scope_ord: u16,
) -> Result<(u64, bool), SiftError> {
    let mut a = pg_leaf!(Cf2OpenPart; p0: rel.as_ptr(), n1: u32::from(scope_ord), n0: header_blk, u0: meta_gen);
    unsafe { a.try_call()? };
    Ok((a.u1, a.b0))
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fill_status_row_try(row: &mut StatusRow, f: &CF2StatusFill) -> Result<(), SiftError> {
    let mut a = Cf2Status { p1: ptr::from_ref(f).cast_mut().cast(), p0: ptr::from_mut(row).cast() };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2i_pg_compact_l0_due_try(l0_count: i32, l0_bytes: u64, settled: u64) -> bool {
    crate::f2::storage::compact::core::sift_compact_l0_due(l0_count, l0_bytes, settled, false, 0)
}
#[inline]
pub(crate) fn sift_f2i_pg_col_meta_read_now_try(rel: &HostRel) -> Result<Option<SiftColMetaPageData>, SiftError> {
    let mut meta = SiftColMetaPageData::default();
    let ok = crate::storage::root::rel::meta_ops::read_meta_now_inner(rel, &mut meta)?;
    Ok(ok.then_some(meta))
}
#[inline]
pub(crate) fn sift_f2i_pg_shm_mf_invalidate(rel: &HostRel) -> Result<(), SiftError> {
    (crate::host::bindings().shm.manifest_invalidate)(&lease::locator(rel))
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_acl_and_lock_try(rel: &HostRel, col: bool) -> Result<bool, SiftError> {
    let mut a = pg_leaf!(Cf2Heap; p0: rel.as_ptr(), b0: col);
    unsafe { a.try_call()? };
    Ok(a.b1)
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_run_try(rel: &HostRel, col: bool, force: bool) -> Result<u32, SiftError> {
    let mut a = pg_leaf!(Cf2Vacuum; p0: rel.as_ptr(), b1: force, b0: col);
    unsafe { a.try_call()? };
    Ok(a.n0)
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_unlock(rel: &HostRel, col: bool) {
    unsafe {
        let heapoid = if col { rel.index().map_or(rel.oid(), |index| index.table) } else { rel.oid() };
        UnlockRelationOid(heapoid, sift_pg_base::pg::LockMode::SHARE_UPDATE_EXCLUSIVE.as_raw());
        sift_f2_maint_lock_release(rel);
    }
}
#[inline]
pub(crate) fn sift_fsm_repack_phase_visit(kind: i32) {
    let mut a = PeekPhase { n1: kind as u32, n0: 2 };
    unsafe { a.read() };
}
