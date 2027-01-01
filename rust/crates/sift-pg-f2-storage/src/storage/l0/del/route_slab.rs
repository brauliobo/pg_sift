use super::bulk_orch::del_bulk_range_orch;
use super::pend::stamp::pend_del_stamp_impl;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::WALK_MAX;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, INVALID_BLOCK_NUMBER, SIFT_BULK_DEL_MIN,
    SIFT_DEL_FINISH_TRIES, SIFT_L0_GRACE_PAGES, SIFT_PD_CHAIN_UNSETTLED, SIFT_PD_TID_SUCC, SIFT_PEND_DEL_CAP,
    SIFT_PEND_DEL_FOLD_PAGES, SIFT_PEND_DEL_PLAIN, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_INDEX,
    SIFT_PEND_DEL_WAIT_MASK, SIFT_PEND_DEL_WAIT_SLAB, SIFT_PEND_DEL_WAITING, sift_r3_del_gate_finish_try,
    sift_r3_del_global_vis_removable_fxid, sift_r3_del_maint_note_parts_try, sift_r3_del_maint_request_fold_try,
    sift_r3_del_pd_append_try, sift_r3_del_rel_index_invalid,
};
use crate::f2::storage::l0::delvec::xid_is_normal;
use crate::f2::storage::l0::ops::slab_flush::{flush_slab, slab_is_free};
use crate::f2::storage::l0::ops::slab_flush_rows;
use crate::manifest::common::CSiftPartTailView;
use crate::manifest::mf::rt_read::lock_part_inner;
use crate::manifest::mf::{rt_read::find_key_ver_inner, rt_tail::part_tail_read_inner};
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_abi::bytes::{u32_at, u64_at};
use sift_abi::pg::BLCKSZ;
use sift_f2_manifest::{SiftPartitionEntry, bounds::BoundBytes};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_core::sys::common::AlignedPage;
#[inline]
fn fxid_is_normal(fx: u64) -> bool {
    fx >= 3
}
pub fn pd_has_resolved_xid(page: &[u8], mut in_progress: impl FnMut(u32) -> bool) -> bool {
    let hdr_sz = core::mem::size_of::<CPendDelPageData>();
    let rec_sz = core::mem::size_of::<CPendDelRec>();
    let data_off = 24 + hdr_sz;
    if page.len() < data_off {
        return false;
    }
    let n = super::pend::pd_held(page);
    for chunk in page[data_off..data_off + n * rec_sz].chunks_exact(rec_sz) {
        let (tid, xmax) = (u64_at(chunk, 0), u32_at(chunk, 8));
        if (tid & SIFT_PD_TID_SUCC) == 0 && (!xid_is_normal(xmax) || !in_progress(xmax)) {
            return true;
        }
    }
    false
}
fn xid_resolved(page: &[u8]) -> bool {
    pd_has_resolved_xid(page, |xmax| unsafe { sift_pg_sys::pg::TransactionIdIsInProgress(xmax) })
}

pub(super) fn chain_ready_impl(
    rel: &HostRel,
    e: &SiftPartitionEntry,
    tv_in: Option<&CSiftPartTailView>,
    head_page: Option<&[u8; BLCKSZ]>,
    min_normal: c_int,
    growing: c_int,
    may_flush_slab: bool,
    urgent: bool,
    blocked_slab: Option<&mut u32>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut local_tv = CSiftPartTailView::none(false);
        let tv = match tv_in {
            Some(tv) => tv,
            None => {
                part_tail_read_inner(rel, e, &mut local_tv)?;
                &local_tv
            }
        };
        let index_ready = !sift_r3_del_rel_index_invalid(rel);
        let mut check_slab = tv.l0_head != INVALID_BLOCK_NUMBER;
        let mut due = false;
        let mut ready = false;
        let mut normal = growing;
        let mut blk = tv.pd_head;
        let part_id = e.part_id as u32;
        let mut page_buf = AlignedPage::zero();
        let mut steps = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            let first = blk == tv.pd_head;
            let (pd, page) = if let Some(head_page) = head_page.filter(|_| first) {
                steps += 1;
                if steps > WALK_MAX {
                    return Err(corrupt_err("the pending deletes chain loops".to_string()));
                }
                sift_pg_base::pg::check_interrupts()?;
                (super::pend::pd_hdr(head_page), &head_page[..])
            } else {
                let pd =
                    crate::storage::l0::del::pend::read_pd_chain_page(rel, blk, part_id, &mut steps, &mut page_buf)?;
                (pd, &page_buf.0[..])
            };
            let flags = pd.flags;
            let min_xid = pd.min_xid;
            let transactional = urgent && index_ready && fxid_is_normal(pd.max_xid);
            let resolved = (flags & SIFT_PEND_DEL_WAIT_MASK) == SIFT_PEND_DEL_WAITING && xid_resolved(page);
            blk = pd.next_or_prev_blk;
            if (flags & SIFT_PEND_DEL_SETTLED) != 0 {
                return Ok(ready || (first && min_normal == 0));
            }
            if check_slab && (flags & SIFT_PEND_DEL_WAIT_SLAB) != 0 {
                if !may_flush_slab || !slab_is_free(rel, e)? {
                    if let Some(blocked_slab) = blocked_slab {
                        *blocked_slab = tv.l0_head;
                    }
                    return Ok(false);
                }
                check_slab = false;
            }
            if (flags & SIFT_PEND_DEL_WAITING) == 0 {
                due |= min_normal == 0
                    || (flags & SIFT_PEND_DEL_PLAIN) != 0
                    || sift_r3_del_global_vis_removable_fxid(min_xid);
                normal += 1;
                ready |= transactional || (normal >= min_normal && due);
            } else if (flags & SIFT_PEND_DEL_WAIT_INDEX) == 0 || index_ready {
                ready |= resolved || (flags & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
            }
            if ready && !check_slab {
                return Ok(true);
            }
        }
        Ok(ready)
    }
}
fn find_entry(rel: &HostRel, part_id: u64, key: Option<&BoundBytes>) -> Result<Option<SiftPartitionEntry>, SiftError> {
    let (_, entry) = find_key_ver_inner(rel, key, false)?;
    Ok((entry.part_id == part_id).then_some(entry))
}
fn note_dead(rel: &HostRel, part_id: u64, key: Option<&BoundBytes>) -> Result<(), SiftError> {
    if let Some(e) = find_entry(rel, part_id, key)? {
        sift_r3_del_maint_note_parts_try(rel, &e)?;
    }
    Ok(())
}
fn blocked_forced_slab(rel: &HostRel, part_id: u64, key: Option<&BoundBytes>) -> Result<u32, SiftError> {
    let mut blocked = INVALID_BLOCK_NUMBER;
    if let Some(e) = find_entry(rel, part_id, key)? {
        forced_fold(rel, &e, &mut blocked)?;
    }
    Ok(blocked)
}
fn forced_fold(rel: &HostRel, e: &SiftPartitionEntry, blocked: &mut u32) -> Result<bool, SiftError> {
    let mut tv = CSiftPartTailView::none(false);
    part_tail_read_inner(rel, e, &mut tv)?;
    if tv.pd_head == INVALID_BLOCK_NUMBER {
        return Ok(false);
    }
    let stamp = pend_del_stamp_impl(rel, e.part_id, tv.pd_head, SIFT_PD_CHAIN_UNSETTLED)?;
    if stamp.pages < (4 * SIFT_PEND_DEL_FOLD_PAGES) as u32 {
        return Ok(false);
    }
    pend_del_foldable_impl(rel, e.part_id, Some(&e.key_lo), 0, false, Some(blocked))
}
fn fills_last_page(rel: &HostRel, part_id: u64, key: Option<&BoundBytes>, n: c_int) -> Result<bool, SiftError> {
    let Some(e) = find_entry(rel, part_id, key)? else { return Ok(false) };
    let mut tv = CSiftPartTailView::none(false);
    part_tail_read_inner(rel, &e, &mut tv)?;
    if tv.pd_head == INVALID_BLOCK_NUMBER {
        return Ok(false);
    }
    let stamp = pend_del_stamp_impl(rel, part_id, tv.pd_head, SIFT_PD_CHAIN_UNSETTLED)?;
    Ok(stamp.pages + 1 >= SIFT_PEND_DEL_FOLD_PAGES as u32
        && stamp.count + n as u64 > u64::from(stamp.pages) * SIFT_PEND_DEL_CAP as u64)
}
fn pend_del_foldable_impl(
    rel: &HostRel,
    part_id: u64,
    key: Option<&BoundBytes>,
    growing: c_int,
    may_flush_slab: bool,
    blocked_slab: Option<&mut u32>,
) -> Result<bool, SiftError> {
    let Some(e) = find_entry(rel, part_id, key)? else { return Ok(false) };
    chain_ready_impl(rel, &e, None, None, SIFT_PEND_DEL_FOLD_PAGES, growing, may_flush_slab, false, blocked_slab)
}
pub(crate) fn route_finish_impl(
    rel: &HostRel,
    mut part_id: u64,
    key: Option<&BoundBytes>,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    mut blocked_slab: u32,
) -> Result<(), SiftError> {
    unsafe {
        if blocked_slab == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        let mut cur_key = key.copied().unwrap_or([0; super::SIFT_BOUND_BYTES]);
        for _ in 0..SIFT_DEL_FINISH_TRIES {
            sift_pg_base::pg::check_interrupts()?;
            if blocked_slab != INVALID_BLOCK_NUMBER {
                flush_slab(rel, part_id, &cur_key, spec, blocked_slab)?;
            }
            del_bulk_range_orch(rel, part_id, &cur_key, None, &[], true, Some(spec))?;
            sift_r3_del_gate_finish_try()?;
            let (entry, _lock) = lock_part_inner(rel, &mut part_id, &cur_key)?;
            cur_key = entry.key_lo;
            blocked_slab = INVALID_BLOCK_NUMBER;
            if !forced_fold(rel, &entry, &mut blocked_slab)? && blocked_slab == INVALID_BLOCK_NUMBER {
                break;
            }
        }
        let (_, e) = find_key_ver_inner(rel, Some(&cur_key), false)?;
        sift_r3_del_maint_note_parts_try(rel, &e)
    }
}
pub unsafe extern "C" fn sift_pend_del_wait_reason(rel: *mut HostRel, slab_busy: bool) -> u16 {
    wait_reason(unsafe { &*rel }, slab_busy)
}
pub(crate) fn wait_reason(rel: &HostRel, slab_busy: bool) -> u16 {
    let mut flags = SIFT_PEND_DEL_WAITING;
    if sift_r3_del_rel_index_invalid(rel) {
        flags |= SIFT_PEND_DEL_WAIT_INDEX;
    }
    if slab_busy {
        flags |= SIFT_PEND_DEL_WAIT_SLAB;
    }
    flags
}
pub(crate) fn sift_l0_grace_due(rows: u32, pages: u32, inserters_settled: bool) -> bool {
    let lim = slab_flush_rows();
    rows >= lim / 2 || pages >= SIFT_L0_GRACE_PAGES || inserters_settled
}

pub(super) fn sift_r3_pend_del_chain_ready_at(
    rel: &HostRel,
    entry: &crate::storage::abi::structs::CSiftPartitionEntry,
    allow_flush: bool,
) -> Result<bool, SiftError> {
    let entry = unsafe { &*core::ptr::from_ref(entry).cast::<SiftPartitionEntry>() };
    chain_ready_impl(rel, entry, None, None, 0, 0, allow_flush, false, None)
}
pub unsafe fn sift_pend_del_foldable(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: *const u8,
    p_3: c_int,
    p_4: bool,
    p_5: *mut u32,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, false, |out| {
            *out = pend_del_foldable_impl(&*p_0, p_1, p_2.cast::<BoundBytes>().as_ref(), p_3, p_4, p_5.as_mut())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_pend_del_request_ready(p_0: *mut HostRel, p_1: u64, p_2: *const u8) {
    unsafe { pg_result(p_0, || sift_r3_pend_del_request_ready(&*p_0, p_1, p_2.cast::<BoundBytes>().as_ref())) };
}
pub fn sift_r3_pend_del_request_ready(
    rel: &HostRel,
    part_id: u64,
    key_lo: Option<&BoundBytes>,
) -> Result<(), SiftError> {
    if !(crate::host::bindings().maint.sift_maint_here_available)() {
        return Ok(());
    }
    request_fold_if_chain_ready(rel, part_id, key_lo)
}
fn request_fold_if_chain_ready(rel: &HostRel, part_id: u64, key: Option<&BoundBytes>) -> Result<(), SiftError> {
    let Some(e) = find_entry(rel, part_id, key)? else { return Ok(()) };
    if chain_ready_impl(rel, &e, None, None, SIFT_PEND_DEL_FOLD_PAGES, 0, true, true, None)? {
        sift_r3_del_maint_request_fold_try(rel, part_id, key, false)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_pend_del_request_ready_at(
    p_0: *mut HostRel,
    p_1: *const CPartitionEntryBuf,
    p_2: *const CPartTailViewBuf,
    p_3: bool,
) {
    unsafe { pg_result(p_0, || request_ready_at(&*p_0, &*p_1.cast(), p_2.cast::<CSiftPartTailView>().as_ref(), p_3)) };
}
pub(crate) fn request_ready_at(
    rel: &HostRel,
    e: &SiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    head_ready: bool,
) -> Result<(), SiftError> {
    if !(crate::host::bindings().maint.sift_maint_here_available)() {
        return Ok(());
    }
    if head_ready || chain_ready_impl(rel, e, tv, None, SIFT_PEND_DEL_FOLD_PAGES, 0, true, true, None)? {
        sift_r3_del_maint_request_fold_try(rel, e.part_id, Some(&e.key_lo), false)?;
    }
    Ok(())
}
pub unsafe fn sift_del_route(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: *const u8,
    p_3: *const CPendDelRec,
    p_4: c_int,
    p_5: *const sift_pg_base::abi::CSiftPartSpec,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, sift_abi::pg::INVALID_BLOCK_NUMBER, |out| {
            sift_r3_del_route(p_0, p_1, p_2, p_3, p_4, p_5, out)
        })
    }
}
pub unsafe fn sift_r3_del_route(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    out_blk: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        *out_blk = route_deletes(
            &*rel,
            part_id,
            &*key_lo.cast(),
            sift_pg_base::guard::opt_slice(recs, n.max(0) as usize),
            spec.as_ref(),
        )?;
        Ok(())
    }
}
pub(crate) fn route_deletes(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    recs: &[CPendDelRec],
    spec: Option<&sift_pg_base::abi::CSiftPartSpec>,
) -> Result<u32, SiftError> {
    unsafe {
        let key = Some(key_lo);
        let n = recs.len() as c_int;
        let maint = (crate::host::bindings().maint.sift_maint_here_available)();
        let may_flush_slab = !PartLock::Change.of(rel, part_id).held(LockMode::EXCLUSIVE);
        let mut blocked_slab = INVALID_BLOCK_NUMBER;
        let bulk_now = n >= SIFT_BULK_DEL_MIN
            || (!maint
                && fills_last_page(rel, part_id, key, n)?
                && pend_del_foldable_impl(rel, part_id, key, 1, may_flush_slab, None)?);
        if bulk_now {
            del_bulk_range_orch(rel, part_id, key_lo, None, recs, true, spec)?;
            if !may_flush_slab {
                blocked_slab = blocked_forced_slab(rel, part_id, key)?;
            }
        } else {
            let pages = sift_r3_del_pd_append_try(rel, part_id, key_lo, recs, 0)?;
            let forced = pages >= 4 * SIFT_PEND_DEL_FOLD_PAGES;
            let watchdog = pages >= 2 * SIFT_PEND_DEL_FOLD_PAGES;
            if maint && pages < SIFT_PEND_DEL_FOLD_PAGES {
                request_fold_if_chain_ready(rel, part_id, key)?;
            } else {
                let bptr = (forced && !may_flush_slab).then_some(&mut blocked_slab);
                if pend_del_foldable_impl(rel, part_id, key, 0, may_flush_slab || (maint && !forced), bptr)? {
                    if forced || !sift_r3_del_maint_request_fold_try(rel, part_id, key, watchdog)? {
                        del_bulk_range_orch(rel, part_id, key_lo, None, &[], true, spec)?;
                        if forced && !may_flush_slab {
                            blocked_slab = blocked_forced_slab(rel, part_id, key)?;
                        }
                    }
                }
            }
        }
        note_dead(rel, part_id, key)?;
        Ok(blocked_slab)
    }
}

/// Deletes the rows of `recs` from the parts of a partition, unless its range is no longer the one from `key_lo` to
/// `key_hi`.
pub(crate) fn route_range(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    key_hi: &BoundBytes,
    recs: &[CPendDelRec],
    spec: &sift_pg_base::abi::CSiftPartSpec,
) -> Result<bool, SiftError> {
    let key = Some(key_lo);
    let resolved = unsafe { del_bulk_range_orch(rel, part_id, key_lo, Some(key_hi), recs, true, Some(spec))? };
    if resolved < 0 {
        return Ok(false);
    }
    let blocked = blocked_forced_slab(rel, part_id, key)?;
    note_dead(rel, part_id, key)?;
    route_finish_impl(rel, part_id, key, spec, blocked)?;
    Ok(true)
}
pub unsafe fn sift_del_route_finish(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: *const u8,
    p_3: *const sift_pg_base::abi::CSiftPartSpec,
    p_4: u32,
) {
    unsafe { pg_result(p_0, || route_finish_impl(&*p_0, p_1, p_2.cast::<BoundBytes>().as_ref(), &*p_3, p_4)) };
}
