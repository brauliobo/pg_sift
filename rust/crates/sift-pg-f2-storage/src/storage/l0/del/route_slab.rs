use crate::c::sift_host_limit_get;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::WALK_MAX;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::del::slab_flush::{
    DelSlabFlushImplArgs, del_slab_flush_impl, l0_slab_due_impl,
};
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, CSlabDue, INVALID_BLOCK_NUMBER,
    SIFT_BOUND_BYTES, SIFT_BULK_DEL_MIN, SIFT_DEL_FINISH_TRIES, SIFT_L0_GRACE_PAGES,
    SIFT_PD_TID_SUCC, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_FOLD_PAGES, SIFT_PEND_DEL_PLAIN,
    SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_MASK,
    SIFT_PEND_DEL_WAIT_SLAB, SIFT_PEND_DEL_WAITING, SiftR3DelPdAppendTryArgs, sift_r3_del_bulk_try,
    sift_r3_del_gate_finish_try, sift_r3_del_global_vis_removable_fxid,
    sift_r3_del_l0_slab_flush_at_try, sift_r3_del_maint_here_available,
    sift_r3_del_maint_note_parts_try, sift_r3_del_maint_request_fold_try,
    sift_r3_del_manifest_find_entry_try, sift_r3_del_manifest_find_key_try,
    sift_r3_del_next_forced_blocker_try, sift_r3_del_page_get_used, sift_r3_del_part_lock_held,
    sift_r3_del_part_tail_read_try, sift_r3_del_pd_append_try, sift_r3_del_pd_stamp_unsettled_try,
    sift_r3_del_rel_index_invalid, sift_r3_del_xid_in_progress,
};
use crate::f2::storage::l0::delvec::{CChainStamp, xid_is_normal};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::pg_result;
#[inline]
fn fxid_is_normal(fx: u64) -> bool {
    fx >= 3
}
fn xid_resolved(page: *const u8) -> bool {
    unsafe {
        let used = sift_r3_del_page_get_used(page) as usize;
        let hdr_sz = core::mem::size_of::<CPendDelPageData>();
        let rec_sz = core::mem::size_of::<CPendDelRec>();
        let n = used.saturating_sub(hdr_sz) / rec_sz;
        let recs = page.add(24 + hdr_sz).cast::<CPendDelRec>();
        for &r in opt_slice(recs, n) {
            if (r.tid & SIFT_PD_TID_SUCC) == 0
                && (!xid_is_normal(r.xmax) || !sift_r3_del_xid_in_progress(r.xmax))
            {
                return true;
            }
        }
        false
    }
}
struct ChainReadyImplArgs {
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    tv_in: *const CPartTailViewBuf,
    head_page: *const u8,
    min_normal: c_int,
    growing: c_int,
    may_flush_slab: bool,
    urgent: bool,
    blocked_slab: *mut u32,
}
fn chain_ready_impl(
    ChainReadyImplArgs {
        rel,
        e,
        tv_in,
        head_page,
        min_normal,
        growing,
        may_flush_slab,
        urgent,
        blocked_slab,
    }: ChainReadyImplArgs,
) -> Result<bool, SiftError> {
    unsafe {
        let mut local_tv = CPartTailViewBuf([0; 264]);
        let tv = if tv_in.is_null() {
            host_result!(sift_r3_del_part_tail_read_try(rel, e, &mut local_tv))?;
            &local_tv
        } else {
            &*tv_in
        };
        let index_ready = (sift_pend_del_wait_reason(rel, false) & SIFT_PEND_DEL_WAIT_INDEX) == 0;
        let mut check_slab = tv.l0_head() != INVALID_BLOCK_NUMBER;
        let mut due = false;
        let mut ready = false;
        let mut normal = growing;
        let mut blk = tv.pd_head();
        let part_id = (*e).part_id() as u32;
        let mut page_buf = [0u8; BLCKSZ];
        let mut steps = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            let first = blk == tv.pd_head();
            let (pd, page) = if first && !head_page.is_null() {
                steps += 1;
                if steps > WALK_MAX {
                    return Err(corrupt_err("the pending deletes chain loops".to_string()));
                }
                sift_pg_base::pg::check_interrupts()?;
                (*head_page.add(24).cast::<CPendDelPageData>(), head_page)
            } else {
                let pd = crate::storage::l0::del::pend::read_pd_chain_page(
                    rel,
                    blk,
                    part_id,
                    &mut steps,
                    &mut page_buf,
                )?;
                (pd, page_buf.as_ptr())
            };
            let flags = pd.flags;
            let min_xid = pd.min_xid;
            let transactional = urgent && index_ready && fxid_is_normal(pd.max_xid);
            let resolved =
                (flags & SIFT_PEND_DEL_WAIT_MASK) == SIFT_PEND_DEL_WAITING && xid_resolved(page);
            blk = pd.next_or_prev_blk;
            if (flags & SIFT_PEND_DEL_SETTLED) != 0 {
                return Ok(ready || (first && min_normal == 0));
            }
            if check_slab && (flags & SIFT_PEND_DEL_WAIT_SLAB) != 0 {
                let mut avail = false;
                if may_flush_slab {
                    crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_available(
                        rel,
                        e.cast(),
                        &mut avail,
                    )?;
                }
                if !may_flush_slab || !avail {
                    if !blocked_slab.is_null() {
                        *blocked_slab = tv.l0_head();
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
                ready |=
                    resolved || (flags & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
            }
            if ready && !check_slab {
                return Ok(true);
            }
        }
        Ok(ready)
    }
}
fn find_entry(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: &mut CPartitionEntryBuf,
) -> Result<bool, SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_r3_del_manifest_find_entry_try(rel, part_id, key_lo, out, output, eb)
    })
}
fn note_dead(rel: *mut HostRel, part_id: u64, key_lo: *const u8) -> Result<(), SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    if find_entry(rel, part_id, key_lo, &mut e)? {
        unsafe { sift_r3_del_maint_note_parts_try(rel, &e) }?;
    }
    Ok(())
}
fn forced_fold_at(
    rel: *mut HostRel,
    part_id: u64,
    e: &CPartitionEntryBuf,
    blocked_slab: &mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        *blocked_slab = INVALID_BLOCK_NUMBER;
        let tv = sift_pg_base::guard::host_out(CPartTailViewBuf([0; 264]), |tv, eb| {
            sift_r3_del_part_tail_read_try(rel, e, tv, eb)
        })?;
        let mut foldable = false;
        if tv.pd_head() != INVALID_BLOCK_NUMBER {
            let mut stamp = CChainStamp::default();
            (sift_r3_del_pd_stamp_unsettled_try(rel, part_id, tv.pd_head(), &mut stamp))?;
            if stamp.pages >= (4 * SIFT_PEND_DEL_FOLD_PAGES) as u32 {
                foldable =
                    pend_del_foldable_impl(rel, part_id, e.key_lo(), 0, false, blocked_slab)?;
            }
        }
        Ok(*blocked_slab != INVALID_BLOCK_NUMBER || foldable)
    }
}
fn blocked_forced_slab(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> Result<u32, SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    let mut blocked = INVALID_BLOCK_NUMBER;
    if find_entry(rel, part_id, key_lo, &mut e)? {
        let _ = forced_fold_at(rel, part_id, &e, &mut blocked)?;
    }
    Ok(blocked)
}
fn fills_last_page(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    n: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let mut e = CPartitionEntryBuf([0; 192]);
        if !find_entry(rel, part_id, key_lo, &mut e)? {
            return Ok(false);
        }
        let tv = sift_pg_base::guard::host_out(CPartTailViewBuf([0; 264]), |tv, eb| {
            sift_r3_del_part_tail_read_try(rel, &e, tv, eb)
        })?;
        if tv.pd_head() == INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let mut stamp = CChainStamp::default();
        (sift_r3_del_pd_stamp_unsettled_try(rel, part_id, tv.pd_head(), &mut stamp))?;
        Ok((stamp.pages + 1) >= SIFT_PEND_DEL_FOLD_PAGES as u32
            && stamp.count + (n as u64) > (stamp.pages as u64) * (SIFT_PEND_DEL_CAP as u64))
    }
}
fn pend_del_foldable_impl(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    growing: c_int,
    may_flush_slab: bool,
    blocked_slab: *mut u32,
) -> Result<bool, SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    if !find_entry(rel, part_id, key_lo, &mut e)? {
        return Ok(false);
    }
    chain_ready_impl(ChainReadyImplArgs {
        rel,
        e: &e,
        tv_in: ptr::null(),
        head_page: ptr::null(),
        min_normal: SIFT_PEND_DEL_FOLD_PAGES,
        growing,
        may_flush_slab,
        urgent: false,
        blocked_slab,
    })
}
fn route_finish_impl(
    rel: *mut HostRel,
    mut part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    mut blocked_slab: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut more = blocked_slab != INVALID_BLOCK_NUMBER;
        if !more {
            return Ok(());
        }
        let mut cur_key = [0u8; SIFT_BOUND_BYTES];
        ptr::copy_nonoverlapping(key_lo, cur_key.as_mut_ptr(), SIFT_BOUND_BYTES);
        for _ in 0..SIFT_DEL_FINISH_TRIES {
            if !more {
                break;
            }
            sift_pg_base::pg::check_interrupts()?;
            if blocked_slab != INVALID_BLOCK_NUMBER {
                host_result!(sift_r3_del_l0_slab_flush_at_try(
                    rel,
                    part_id,
                    cur_key.as_ptr(),
                    spec,
                    blocked_slab
                ))?;
            }
            let mut resolved = 0;
            sift_r3_del_bulk_try(crate::storage::l0::del::delete::SiftR3DelBulkRangeArgs {
                rel,
                part_id,
                key_lo: cur_key.as_ptr(),
                key_hi: ptr::null(),
                recs_in: ptr::null(),
                n_in: 0,
                fold: true,
                spec,
                out_resolved: &mut resolved,
            })?;
            sift_r3_del_gate_finish_try()?;
            host_result!(sift_r3_del_next_forced_blocker_try(
                rel,
                &mut part_id,
                cur_key.as_mut_ptr(),
                &mut blocked_slab,
                &mut more
            ))?;
        }
        let e = sift_pg_base::guard::host_out(CPartitionEntryBuf([0; 192]), |e, eb| {
            sift_r3_del_manifest_find_key_try(rel, cur_key.as_ptr(), e, eb)
        })?;
        sift_r3_del_maint_note_parts_try(rel, &e)?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_pend_del_wait_reason(rel: *mut HostRel, slab_busy: bool) -> u16 {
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
    let lim = unsafe { sift_host_limit_get(c"l0_slab_flush_rows".as_ptr(), 4096) } as u32;
    rows >= lim / 2 || pages >= SIFT_L0_GRACE_PAGES || inserters_settled
}
#[derive(Debug)]
pub struct SiftR3PendDelChainReadyAtArgs {
    pub may_flush_slab: bool,
    pub urgent: bool,
    pub blocked_slab: *mut u32,
    pub out: *mut bool,
}
pub unsafe fn sift_r3_pend_del_chain_ready_at(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    head_page: *const u8,
    min_normal: c_int,
    growing: c_int,
    SiftR3PendDelChainReadyAtArgs {
        may_flush_slab,
        urgent,
        blocked_slab,
        out,
    }: SiftR3PendDelChainReadyAtArgs,
) -> Result<(), SiftError> {
    let r = chain_ready_impl(ChainReadyImplArgs {
        rel,
        e,
        tv_in: tv,
        head_page,
        min_normal,
        growing,
        may_flush_slab,
        urgent,
        blocked_slab,
    })?;
    unsafe { *out = r };
    Ok(())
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
            sift_r3_pend_del_foldable(p_0, p_1, p_2, p_3, p_4, p_5, out)
        })
    }
}
pub unsafe fn sift_r3_pend_del_foldable(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    growing: c_int,
    may_flush_slab: bool,
    blocked_slab: *mut u32,
    out: *mut bool,
) -> Result<(), SiftError> {
    let r = pend_del_foldable_impl(rel, part_id, key_lo, growing, may_flush_slab, blocked_slab)?;
    unsafe { *out = r };
    Ok(())
}
pub unsafe extern "C" fn sift_pend_del_request_ready(p_0: *mut HostRel, p_1: u64, p_2: *const u8) {
    unsafe { pg_result(p_0, || sift_r3_pend_del_request_ready(p_0, p_1, p_2)) };
}
pub fn sift_r3_pend_del_request_ready(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> Result<(), SiftError> {
    if !sift_r3_del_maint_here_available() {
        return Ok(());
    }
    request_fold_if_chain_ready(rel, part_id, key_lo)
}
fn request_fold_if_chain_ready(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> Result<(), SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    if find_entry(rel, part_id, key_lo, &mut e)?
        && chain_ready_impl(ChainReadyImplArgs {
            rel,
            e: &e,
            tv_in: ptr::null(),
            head_page: ptr::null(),
            min_normal: SIFT_PEND_DEL_FOLD_PAGES,
            growing: 0,
            may_flush_slab: true,
            urgent: true,
            blocked_slab: ptr::null_mut(),
        })?
    {
        let mut ok = false;
        unsafe { sift_r3_del_maint_request_fold_try(rel, part_id, key_lo, false, &mut ok) }?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_pend_del_request_ready_at(
    p_0: *mut HostRel,
    p_1: *const CPartitionEntryBuf,
    p_2: *const CPartTailViewBuf,
    p_3: bool,
) {
    unsafe {
        pg_result(p_0, || {
            sift_r3_pend_del_request_ready_at(p_0, p_1, p_2, p_3)
        })
    };
}
pub unsafe fn sift_r3_pend_del_request_ready_at(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    head_ready: bool,
) -> Result<(), SiftError> {
    if !sift_r3_del_maint_here_available() {
        return Ok(());
    }
    let do_req = head_ready
        || chain_ready_impl(ChainReadyImplArgs {
            rel,
            e,
            tv_in: tv,
            head_page: ptr::null(),
            min_normal: SIFT_PEND_DEL_FOLD_PAGES,
            growing: 0,
            may_flush_slab: true,
            urgent: true,
            blocked_slab: ptr::null_mut(),
        })?;
    if do_req {
        let mut ok = false;
        unsafe {
            sift_r3_del_maint_request_fold_try(rel, (*e).part_id(), (*e).key_lo(), false, &mut ok)
        }?;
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
        let maint = sift_r3_del_maint_here_available();
        let may_flush_slab = !sift_r3_del_part_lock_held(rel, part_id);
        let mut blocked_slab = INVALID_BLOCK_NUMBER;
        let bulk_now = n >= SIFT_BULK_DEL_MIN
            || (!maint
                && fills_last_page(rel, part_id, key_lo, n)?
                && pend_del_foldable_impl(
                    rel,
                    part_id,
                    key_lo,
                    1,
                    may_flush_slab,
                    ptr::null_mut(),
                )?);
        if bulk_now {
            let mut resolved = 0;
            sift_r3_del_bulk_try(crate::storage::l0::del::delete::SiftR3DelBulkRangeArgs {
                rel,
                part_id,
                key_lo,
                key_hi: ptr::null(),
                recs_in: recs,
                n_in: n,
                fold: true,
                spec,
                out_resolved: &mut resolved,
            })?;
            if !may_flush_slab {
                blocked_slab = blocked_forced_slab(rel, part_id, key_lo)?;
            }
        } else {
            let pages = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_r3_del_pd_append_try(SiftR3DelPdAppendTryArgs {
                    rel,
                    part_id,
                    key_lo,
                    recs,
                    n,
                    waiting: 0,
                    out_pages: output,
                    err: eb,
                })
            })?;
            let forced = pages >= 4 * SIFT_PEND_DEL_FOLD_PAGES;
            let watchdog = pages >= 2 * SIFT_PEND_DEL_FOLD_PAGES;
            if maint && pages < SIFT_PEND_DEL_FOLD_PAGES {
                request_fold_if_chain_ready(rel, part_id, key_lo)?;
            } else {
                let bptr = if forced && !may_flush_slab {
                    &mut blocked_slab as *mut u32
                } else {
                    ptr::null_mut()
                };
                if pend_del_foldable_impl(
                    rel,
                    part_id,
                    key_lo,
                    0,
                    may_flush_slab || (maint && !forced),
                    bptr,
                )? {
                    let mut requested = false;
                    if !forced {
                        sift_r3_del_maint_request_fold_try(
                            rel,
                            part_id,
                            key_lo,
                            watchdog,
                            &mut requested,
                        )?;
                    }
                    if forced || !requested {
                        let mut resolved = 0;
                        sift_r3_del_bulk_try(
                            crate::storage::l0::del::delete::SiftR3DelBulkRangeArgs {
                                rel,
                                part_id,
                                key_lo,
                                key_hi: ptr::null(),
                                recs_in: ptr::null(),
                                n_in: 0,
                                fold: true,
                                spec,
                                out_resolved: &mut resolved,
                            },
                        )?;
                        if forced && !may_flush_slab {
                            blocked_slab = blocked_forced_slab(rel, part_id, key_lo)?;
                        }
                    }
                }
            }
        }
        note_dead(rel, part_id, key_lo)?;
        *out_blk = blocked_slab;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftR3DelRouteRangeArgs<'a0, 'a1> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub recs: *const CPendDelRec,
    pub n: c_int,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub out_ok: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_del_route_range(
    SiftR3DelRouteRangeArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        recs,
        n,
        spec,
        out_ok,
        err,
    }: SiftR3DelRouteRangeArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut resolved = 0;
            (sift_r3_del_bulk_try(crate::storage::l0::del::delete::SiftR3DelBulkRangeArgs {
                rel,
                part_id,
                key_lo,
                key_hi,
                recs_in: recs,
                n_in: n,
                fold: true,
                spec,
                out_resolved: &mut resolved,
            }))?;
            if resolved < 0 {
                *out_ok = false;
                return Ok(());
            }
            let blocked = blocked_forced_slab(rel, part_id, key_lo)?;
            note_dead(rel, part_id, key_lo)?;
            route_finish_impl(rel, part_id, key_lo, spec, blocked)?;
            *out_ok = true;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_del_route_finish(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: *const u8,
    p_3: *const sift_pg_base::abi::CSiftPartSpec,
    p_4: u32,
) {
    unsafe { pg_result(p_0, || sift_r3_del_route_finish(p_0, p_1, p_2, p_3, p_4)) };
}
pub fn sift_r3_del_route_finish(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    blocked_slab: u32,
) -> Result<(), SiftError> {
    route_finish_impl(rel, part_id, key_lo, spec, blocked_slab)
}
#[derive(Debug)]
pub struct SiftR3DelSlabFlushArgs<'a0> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub tail: u32,
    pub recs: *const CPendDelRec,
    pub n: c_int,
    pub done: *mut bool,
    pub out: &'a0 mut c_int,
}
pub unsafe fn sift_r3_del_slab_flush(
    SiftR3DelSlabFlushArgs {
        rel,
        part_id,
        key_lo,
        spec,
        tail,
        recs,
        n,
        done,
        out,
    }: SiftR3DelSlabFlushArgs<'_>,
) -> Result<(), SiftError> {
    if n == 0 {
        *out = -1;
        return Ok(());
    }
    let r = unsafe {
        del_slab_flush_impl(DelSlabFlushImplArgs {
            rel,
            part_id,
            key_lo,
            spec,
            tail,
            recs_ptr: opt_slice(recs, n.max(0) as usize),
            n,
            done_ptr: opt_slice_mut(done, n.max(0) as usize),
        })?
    };
    *out = r;
    Ok(())
}
pub unsafe fn sift_r3_l0_slab_due(
    rel: *mut HostRel,
    entry: *const CPartitionEntryBuf,
    horizon: u64,
    out: *mut CSlabDue,
) -> Result<(), SiftError> {
    unsafe {
        let d = l0_slab_due_impl(rel, entry, horizon)?;
        *out = d;
        Ok(())
    }
}
