//! Live C-ABI cutover replacing `src/col/f2/del/{pend_ready,route,slab}.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_limit_get};
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::r3_f2_gp_ffi::corrupt_err;
use crate::r3_f2_gp_ffi::del_ops_ffi::slab_flush::{del_slab_flush_impl, l0_slab_due_impl};
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, CSlabDue, INVALID_BLOCK_NUMBER,
    SIFT_BOUND_BYTES, SIFT_BULK_DEL_MIN, SIFT_DEL_FINISH_TRIES, SIFT_L0_GRACE_PAGES,
    SIFT_PD_TID_MASK, SIFT_PD_TID_SUCC, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_FOLD_PAGES,
    SIFT_PEND_DEL_PLAIN, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_MASK,
    SIFT_PEND_DEL_WAIT_SLAB, SIFT_PEND_DEL_WAITING, sift_r3_del_bulk_try,
    sift_r3_del_gate_finish_try, sift_r3_del_global_vis_removable_fxid,
    sift_r3_del_l0_slab_flush_at_try, sift_r3_del_l0_slab_flush_available_try,
    sift_r3_del_maint_here_available, sift_r3_del_maint_note_parts_try,
    sift_r3_del_maint_request_fold_try, sift_r3_del_manifest_find_entry_try,
    sift_r3_del_manifest_find_key_try, sift_r3_del_next_forced_blocker_try,
    sift_r3_del_page_get_used, sift_r3_del_part_lock_held, sift_r3_del_part_tail_read_try,
    sift_r3_del_pd_append_try, sift_r3_del_pd_stamp_unsettled_try, sift_r3_del_rel_index_invalid,
    sift_r3_del_xid_in_progress,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{CChainStamp, xid_is_normal};

const WALK_MAX: u32 = 1_048_576;

#[inline]
fn fxid_is_normal(fx: u64) -> bool {
    fx >= 3
}

fn xid_resolved(page: *const u8) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let used = unsafe { sift_r3_del_page_get_used(page) } as usize;
    let hdr_sz = core::mem::size_of::<CPendDelPageData>();
    let rec_sz = core::mem::size_of::<CPendDelRec>();
    let n = used.saturating_sub(hdr_sz) / rec_sz;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let recs = unsafe { page.add(24 + hdr_sz).cast::<CPendDelRec>() };
    for i in 0..n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { *recs.add(i) };
        if (r.tid & SIFT_PD_TID_SUCC) == 0
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && (!xid_is_normal(r.xmax) || !unsafe { sift_r3_del_xid_in_progress(r.xmax) })
        {
            return true;
        }
    }
    false
}

fn chain_ready_impl(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv_in: *const CPartTailViewBuf,
    head_page: *const u8,
    min_normal: c_int,
    growing: c_int,
    may_flush_slab: bool,
    urgent: bool,
    blocked_slab: *mut u32,
) -> Result<bool, SiftError> {
    let mut local_tv = CPartTailViewBuf([0; 264]);
    let tv = if tv_in.is_null() {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_del_part_tail_read_try(rel, e, &mut local_tv, eb) }
        })?;
        &local_tv
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &*tv_in }
    };
    let index_ready =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        (unsafe { sift_pend_del_wait_reason(rel, false) } & SIFT_PEND_DEL_WAIT_INDEX) == 0;
    let mut check_slab = tv.l0_head() != INVALID_BLOCK_NUMBER;
    let mut due = false;
    let mut ready = false;
    let mut normal = growing;
    let mut blk = tv.pd_head();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let part_id = unsafe { (*e).part_id() as u32 };
    let mut page_buf = [0u8; BLCKSZ];
    let mut steps = 0u32;

    while blk != INVALID_BLOCK_NUMBER {
        let first = blk == tv.pd_head();
        let (pd, page) = if first && !head_page.is_null() {
            steps += 1;
            if steps > WALK_MAX {
                return Err(corrupt_err("the pending deletes chain loops".to_string()));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            // SAFETY: `head_page` is a valid pending-delete page.
            (
                unsafe { *head_page.add(24).cast::<CPendDelPageData>() },
                head_page,
            )
        } else {
            let pd = super::pend::read_pd_chain_page(rel, blk, part_id, &mut steps, &mut page_buf)?;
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
                crate::guard::host_try(|eb2| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { sift_r3_del_l0_slab_flush_available_try(rel, e, &mut avail, eb2) }
                })?;
            }
            if !may_flush_slab || !avail {
                if !blocked_slab.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *blocked_slab = tv.l0_head() };
                }
                return Ok(false);
            }
            check_slab = false;
        }
        if (flags & SIFT_PEND_DEL_WAITING) == 0 {
            due |= min_normal == 0
                || (flags & SIFT_PEND_DEL_PLAIN) != 0
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                || unsafe { sift_r3_del_global_vis_removable_fxid(min_xid) };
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

fn find_entry(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out: &mut CPartitionEntryBuf,
) -> Result<bool, SiftError> {
    let mut found = false;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { sift_r3_del_manifest_find_entry_try(rel, part_id, key_lo, out, &mut found, eb) }
    })?;
    Ok(found)
}

fn note_dead(rel: *mut c_void, part_id: u64, key_lo: *const u8) -> Result<(), SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    if find_entry(rel, part_id, key_lo, &mut e)? {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_del_maint_note_parts_try(rel, &e, eb) }
        })?;
    }
    Ok(())
}

fn forced_fold_at(
    rel: *mut c_void,
    part_id: u64,
    e: &CPartitionEntryBuf,
    blocked_slab: &mut u32,
) -> Result<bool, SiftError> {
    *blocked_slab = INVALID_BLOCK_NUMBER;
    let mut tv = CPartTailViewBuf([0; 264]);
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_del_part_tail_read_try(rel, e, &mut tv, eb) }
    })?;
    let mut foldable = false;
    if tv.pd_head() != INVALID_BLOCK_NUMBER {
        let mut stamp = CChainStamp::default();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_pd_stamp_unsettled_try(rel, part_id, tv.pd_head(), &mut stamp, eb)
            }
        })?;
        if stamp.pages >= (4 * SIFT_PEND_DEL_FOLD_PAGES) as u32 {
            foldable = pend_del_foldable_impl(rel, part_id, e.key_lo(), 0, false, blocked_slab)?;
        }
    }
    Ok(*blocked_slab != INVALID_BLOCK_NUMBER || foldable)
}

fn blocked_forced_slab(
    rel: *mut c_void,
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
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    n: c_int,
) -> Result<bool, SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    if !find_entry(rel, part_id, key_lo, &mut e)? {
        return Ok(false);
    }
    let mut tv = CPartTailViewBuf([0; 264]);
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_del_part_tail_read_try(rel, &e, &mut tv, eb) }
    })?;
    if tv.pd_head() == INVALID_BLOCK_NUMBER {
        return Ok(false);
    }
    let mut stamp = CChainStamp::default();
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { sift_r3_del_pd_stamp_unsettled_try(rel, part_id, tv.pd_head(), &mut stamp, eb) }
    })?;
    Ok((stamp.pages + 1) >= SIFT_PEND_DEL_FOLD_PAGES as u32
        && stamp.count + (n as u64) > (stamp.pages as u64) * (SIFT_PEND_DEL_CAP as u64))
}

fn pend_del_foldable_impl(
    rel: *mut c_void,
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
    chain_ready_impl(
        rel,
        &e,
        ptr::null(),
        ptr::null(),
        SIFT_PEND_DEL_FOLD_PAGES,
        growing,
        may_flush_slab,
        false,
        blocked_slab,
    )
}

fn route_finish_impl(
    rel: *mut c_void,
    mut part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    mut blocked_slab: u32,
) -> Result<(), SiftError> {
    let mut more = blocked_slab != INVALID_BLOCK_NUMBER;
    if !more {
        return Ok(());
    }
    let mut cur_key = [0u8; SIFT_BOUND_BYTES];
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::copy_nonoverlapping(key_lo, cur_key.as_mut_ptr(), SIFT_BOUND_BYTES) };
    for _ in 0..SIFT_DEL_FINISH_TRIES {
        if !more {
            break;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        if blocked_slab != INVALID_BLOCK_NUMBER {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_l0_slab_flush_at_try(
                        rel,
                        part_id,
                        cur_key.as_ptr(),
                        spec,
                        blocked_slab,
                        eb,
                    )
                }
            })?;
        }
        let mut resolved = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_bulk_try(
                    rel,
                    part_id,
                    cur_key.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    true,
                    spec,
                    &mut resolved,
                    eb,
                )
            }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_del_gate_finish_try(eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_next_forced_blocker_try(
                    rel,
                    &mut part_id,
                    cur_key.as_mut_ptr(),
                    &mut blocked_slab,
                    &mut more,
                    eb,
                )
            }
        })?;
    }
    let mut e = CPartitionEntryBuf([0; 192]);
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_del_manifest_find_key_try(rel, cur_key.as_ptr(), &mut e, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_del_maint_note_parts_try(rel, &e, eb) }
    })?;
    Ok(())
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_wait_reason(rel: *mut c_void, slab_busy: bool) -> u16 {
    let mut flags = SIFT_PEND_DEL_WAITING;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_r3_del_rel_index_invalid(rel) } {
        flags |= SIFT_PEND_DEL_WAIT_INDEX;
    }
    if slab_busy {
        flags |= SIFT_PEND_DEL_WAIT_SLAB;
    }
    flags
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_slab_hits(
    sorted_tids: *const u64,
    nrefs: u32,
    recs: *const CPendDelRec,
    n: c_int,
    hit: *mut bool,
) -> c_int {
    let tids = if nrefs == 0 {
        &[]
    } else {
        // SAFETY: `sorted_tids` has `nrefs` ascending elements.
        unsafe { slice::from_raw_parts(sorted_tids, nrefs as usize) }
    };
    let mut nhit: c_int = 0;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tid = unsafe { (*recs.add(i)).tid };
        let h =
            (tid & SIFT_PD_TID_SUCC) == 0 && tids.binary_search(&(tid & SIFT_PD_TID_MASK)).is_ok();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *hit.add(i) = h };
        if h {
            nhit += 1;
        }
    }
    nhit
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_grace_due(rows: u32, pages: u32, inserters_settled: bool) -> bool {
    // SAFETY: reads `l0_slab_flush_rows` limit via `sift_host_limit_get`.
    let lim = unsafe { sift_host_limit_get(c"l0_slab_flush_rows".as_ptr(), 4096) } as u32;
    rows >= lim / 2 || pages >= SIFT_L0_GRACE_PAGES || inserters_settled
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_pend_del_chain_ready_at(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    head_page: *const u8,
    min_normal: c_int,
    growing: c_int,
    may_flush_slab: bool,
    urgent: bool,
    blocked_slab: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let r = chain_ready_impl(
            rel,
            e,
            tv,
            head_page,
            min_normal,
            growing,
            may_flush_slab,
            urgent,
            blocked_slab,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = r };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_foldable`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_foldable(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: c_int,
    p_4: bool,
    p_5: *mut u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_pend_del_foldable(p_0, p_1, p_2, p_3, p_4, p_5, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pend_del_foldable(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    growing: c_int,
    may_flush_slab: bool,
    blocked_slab: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let r =
            pend_del_foldable_impl(rel, part_id, key_lo, growing, may_flush_slab, blocked_slab)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = r };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_request_ready`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_request_ready(p_0: *mut c_void, p_1: u64, p_2: *const u8) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_r3_pend_del_request_ready(p_0, p_1, p_2, eb))
    };
}

pub unsafe extern "C" fn sift_r3_pend_del_request_ready(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_del_maint_here_available() } {
            return Ok(());
        }
        request_fold_if_chain_ready(rel, part_id, key_lo)
    })
}

fn request_fold_if_chain_ready(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
) -> Result<(), SiftError> {
    let mut e = CPartitionEntryBuf([0; 192]);
    if find_entry(rel, part_id, key_lo, &mut e)?
        && chain_ready_impl(
            rel,
            &e,
            ptr::null(),
            ptr::null(),
            SIFT_PEND_DEL_FOLD_PAGES,
            0,
            true,
            true,
            ptr::null_mut(),
        )?
    {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { sift_r3_del_maint_request_fold_try(rel, part_id, key_lo, false, &mut ok, eb) }
        })?;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_request_ready_at`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_request_ready_at(
    p_0: *mut c_void,
    p_1: *const CPartitionEntryBuf,
    p_2: *const CPartTailViewBuf,
    p_3: bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_r3_pend_del_request_ready_at(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_pend_del_request_ready_at(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    head_ready: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_del_maint_here_available() } {
            return Ok(());
        }
        let do_req = head_ready
            || chain_ready_impl(
                rel,
                e,
                tv,
                ptr::null(),
                SIFT_PEND_DEL_FOLD_PAGES,
                0,
                true,
                true,
                ptr::null_mut(),
            )?;
        if do_req {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_maint_request_fold_try(
                        rel,
                        (*e).part_id(),
                        (*e).key_lo(),
                        false,
                        &mut ok,
                        eb,
                    )
                }
            })?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_del_route`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_route(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: *const CPendDelRec,
    p_4: c_int,
    p_5: *const c_void,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, sift_abi::pg::INVALID_BLOCK_NUMBER, |out, eb| {
            sift_r3_del_route(p_0, p_1, p_2, p_3, p_4, p_5, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_del_route(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    spec: *const c_void,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let maint = unsafe { sift_r3_del_maint_here_available() };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let may_flush_slab = !unsafe { sift_r3_del_part_lock_held(rel, part_id) };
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
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_bulk_try(
                        rel,
                        part_id,
                        key_lo,
                        ptr::null(),
                        recs,
                        n,
                        true,
                        spec,
                        &mut resolved,
                        eb,
                    )
                }
            })?;
            if !may_flush_slab {
                blocked_slab = blocked_forced_slab(rel, part_id, key_lo)?;
            }
        } else {
            let mut pages = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_pd_append_try(rel, part_id, key_lo, recs, n, 0, &mut pages, eb)
                }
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
                        crate::guard::host_try(|eb| {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe {
                                sift_r3_del_maint_request_fold_try(
                                    rel,
                                    part_id,
                                    key_lo,
                                    watchdog,
                                    &mut requested,
                                    eb,
                                )
                            }
                        })?;
                    }
                    if forced || !requested {
                        let mut resolved = 0;
                        crate::guard::host_try(|eb| {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe {
                                sift_r3_del_bulk_try(
                                    rel,
                                    part_id,
                                    key_lo,
                                    ptr::null(),
                                    ptr::null(),
                                    0,
                                    true,
                                    spec,
                                    &mut resolved,
                                    eb,
                                )
                            }
                        })?;
                        if forced && !may_flush_slab {
                            blocked_slab = blocked_forced_slab(rel, part_id, key_lo)?;
                        }
                    }
                }
            }
        }
        note_dead(rel, part_id, key_lo)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blk = blocked_slab };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_del_route_range(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    spec: *const c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut resolved = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_bulk_try(
                    rel,
                    part_id,
                    key_lo,
                    key_hi,
                    recs,
                    n,
                    true,
                    spec,
                    &mut resolved,
                    eb,
                )
            }
        })?;
        if resolved < 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = false };
            return Ok(());
        }
        let blocked = blocked_forced_slab(rel, part_id, key_lo)?;
        note_dead(rel, part_id, key_lo)?;
        route_finish_impl(rel, part_id, key_lo, spec, blocked)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ok = true };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_del_route_finish`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_route_finish(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: *const c_void,
    p_4: u32,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_r3_del_route_finish(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_del_route_finish(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    blocked_slab: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        route_finish_impl(rel, part_id, key_lo, spec, blocked_slab)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_del_slab_flush`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_del_slab_flush(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: *const c_void,
    p_4: u32,
    p_5: *const CPendDelRec,
    p_6: c_int,
    p_7: *mut bool,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_del_slab_flush(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_del_slab_flush(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    tail: u32,
    recs: *const CPendDelRec,
    n: c_int,
    done: *mut bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if n == 0 {
            // SAFETY: `out` is writable.
            unsafe { *out = -1 };
            return Ok(());
        }
        // SAFETY: delegates slab flush orchestration to Rust `del_slab_flush_impl`.
        let r = unsafe { del_slab_flush_impl(rel, part_id, key_lo, spec, tail, recs, n, done)? };
        // SAFETY: `out` is writable.
        unsafe { *out = r };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_due(
    rel: *mut c_void,
    entry: *const CPartitionEntryBuf,
    horizon: u64,
    out: *mut CSlabDue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: computes slab grace status in Rust `l0_slab_due_impl`.
        let d = unsafe { l0_slab_due_impl(rel, entry, horizon)? };
        // SAFETY: `out` is writable.
        unsafe { *out = d };
        Ok(())
    })
}
