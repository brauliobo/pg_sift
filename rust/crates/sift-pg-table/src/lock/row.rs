//! Live C-ABI cutover for `src/table/f2/lock/row.c`, backed by `sift-table-f2::lock`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use sift_shm::RelFileLocator;
use sift_table_f2::lock::RowLockEntry;

use crate::common::CSiftMxMembers;
use crate::common::{
    LOCK_WAIT_BLOCK, LOCK_WAIT_SKIP, R3_ERR_SERIALIZATION, SIFT_PD_TID_MASK, TM_BEING_MODIFIED,
    TM_DELETED, TM_OK, TM_SELF_MODIFIED, TM_UPDATED, tbl_pg_val, tbl_pg_void,
};
use crate::common::{R3_ERR_LOCK_NOT_AVAILABLE, cstr_str, raise_pg_err};
use crate::lock::esc_ops::{esc_before_row_lock_impl, esc_promote_impl, sift_esc_should_escalate};
use crate::lock::tier1::{
    sift_rowlock_release_new, sift_rowlock_release_tier1, sift_tbl_rowlock_lower,
    tbl_rowlock_acquire_impl, tbl_rowlock_mark_updated_impl,
};
use sift_pg_base::c_host::sift_host_check_interrupts;
use sift_pg_base::guard::host_try;

const TM_INVISIBLE: c_int = 1;
const TM_WOULD_BLOCK: c_int = 6;

const LOCK_TUPLE_KEY_SHARE: c_int = 0;
const LOCK_WAIT_ERROR: c_int = 2;

use crate::common::TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS;
pub const TUPLE_LOCK_FLAG_FIND_LAST_VERSION: u8 = 1 << 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftRowLockResult {
    pub result: c_int,
    pub xid: u32,
    pub cid: u32,
    pub updated_tid: u64,
    pub stripe_full: bool,
    pub added: bool,
    pub prev_mode: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CItemPointer {
    pub blkid_hi: u16,
    pub blkid_lo: u16,
    pub posid: u16,
}

impl CItemPointer {
    #[inline]
    pub fn block(self) -> u32 {
        (u32::from(self.blkid_hi) << 16) | u32::from(self.blkid_lo)
    }

    #[inline]
    fn eq_ip(self, other: Self) -> bool {
        self.blkid_hi == other.blkid_hi
            && self.blkid_lo == other.blkid_lo
            && self.posid == other.posid
    }

    #[inline]
    fn pack(self) -> u64 {
        let blk = (u64::from(self.blkid_hi) << 16) | u64::from(self.blkid_lo);
        (blk << 16) | u64::from(self.posid)
    }

    #[inline]
    fn unpack(tid: u64) -> Self {
        let blk = (tid >> 16) as u32;
        Self {
            blkid_hi: (blk >> 16) as u16,
            blkid_lo: (blk & 0xFFFF) as u16,
            posid: (tid & 0xFFFF) as u16,
        }
    }
}

use crate::pg_leaf::lock::{
    esc_rel_ids as sift_r3_esc_rel_ids, lrow_2pc_probe_try as sift_r3_lrow_2pc_probe_try,
    lrow_ctid_moved_parts as sift_r3_lrow_ctid_moved_parts,
    lrow_cur_xid_try as sift_r3_lrow_cur_xid_try,
    lrow_drop_overflow_try as sift_r3_lrow_drop_overflow_try,
    lrow_fetch_and_ack_try as sift_r3_lrow_fetch_and_ack_try,
    lrow_isolation_xact_snap as sift_r3_lrow_isolation_xact_snap,
    lrow_latest_snap_try as sift_r3_lrow_latest_snap_try,
    lrow_locked_result_try as sift_r3_lrow_locked_result_try,
    lrow_part_count_try as sift_r3_lrow_part_count_try,
    lrow_stage_flush_try as sift_r3_lrow_stage_flush_try,
    lrow_state_and_res_try as sift_r3_lrow_state_and_res_try,
    lrow_tmfd_ctid as sift_r3_lrow_tmfd_ctid, lrow_tmfd_set_ctid as sift_r3_lrow_tmfd_set_ctid,
    lrow_tmfd_set_mod as sift_r3_lrow_tmfd_set_mod,
    lrow_tmfd_set_traversed as sift_r3_lrow_tmfd_set_traversed,
    lrow_tmfd_set_upd_del as sift_r3_lrow_tmfd_set_upd_del,
    lrow_tmfd_xmax as sift_r3_lrow_tmfd_xmax, lrow_tmfd_zero as sift_r3_lrow_tmfd_zero,
    lrow_xact_wait_try as sift_r3_lrow_xact_wait_try,
};

// Keep unused imports / constants referenced cleanly
const _: () = {
    let _ = (
        TM_INVISIBLE,
        core::mem::size_of::<RowLockEntry>(),
        core::mem::size_of::<CSiftMxMembers>(),
    );
};

fn tier1_result(lr: &CSiftRowLockResult, tid: u64, tmfd: *mut c_void) -> c_int {
    if lr.result == TM_UPDATED || lr.result == TM_DELETED {
        let t = if lr.result == TM_UPDATED {
            lr.updated_tid
        } else {
            tid
        };
        // SAFETY: updates `tmfd->ctid` and `tmfd->xmax`.
        unsafe { sift_r3_lrow_tmfd_set_upd_del(tmfd, t, lr.xid) };
    } else if lr.result == TM_BEING_MODIFIED || lr.result == TM_SELF_MODIFIED {
        // SAFETY: updates `tmfd->xmax` and `tmfd->cmax`.
        unsafe { sift_r3_lrow_tmfd_set_mod(tmfd, lr.xid, lr.cid) };
    }
    lr.result
}

#[allow(clippy::too_many_arguments)]
fn lock_entry_or_partition(
    rel: *mut c_void,
    loc: &RelFileLocator,
    tid: u64,
    part_id: u64,
    mode: c_int,
    wait_policy: c_int,
    tmfd: *mut c_void,
    reread: &mut bool,
    took: &mut CSiftRowLockResult,
) -> Result<c_int, sift_host::SiftError> {
    let mut lr = CSiftRowLockResult {
        result: TM_OK,
        ..Default::default()
    };
    // SAFETY: checks local escalation thresholds directly in Rust.
    let should_esc = unsafe { sift_esc_should_escalate(loc, part_id, mode, false) };
    if !should_esc {
        // SAFETY: acquires tier-1 row lock directly in Rust.
        lr = unsafe { tbl_rowlock_acquire_impl(rel, tid, part_id, mode) }?;
        *took = lr;
        if !lr.stripe_full {
            return Ok(tier1_result(&lr, tid, tmfd));
        }
    }
    let mut nparts = 0u32;
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_r3_lrow_part_count_try(rel, &mut nparts, eb) })?;
    let mut escalated = false;
    // SAFETY: promotes escalation directly in Rust.
    let res = unsafe {
        esc_promote_impl(
            rel,
            part_id,
            nparts,
            mode,
            wait_policy,
            lr.stripe_full,
            sift_rowlock_release_tier1,
            &mut escalated,
            reread,
            tmfd,
        )
    }?;
    if res != TM_OK || *reread {
        return Ok(res);
    }
    // SAFETY: acquires tier-1 row lock directly in Rust.
    lr = unsafe { tbl_rowlock_acquire_impl(rel, tid, part_id, mode) }?;
    *took = lr;
    if !lr.stripe_full {
        return Ok(tier1_result(&lr, tid, tmfd));
    }
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_r3_lrow_part_count_try(rel, &mut nparts, eb) })?;
    // SAFETY: promotes escalation directly in Rust.
    unsafe {
        esc_promote_impl(
            rel,
            part_id,
            nparts,
            mode,
            wait_policy,
            true,
            sift_rowlock_release_tier1,
            &mut escalated,
            reread,
            tmfd,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn lock_held(
    rel: *mut c_void,
    part_id: u64,
    tid: u64,
    mode: c_int,
    wait_policy: c_int,
    tmfd: *mut c_void,
    reread: &mut bool,
    took: &mut CSiftRowLockResult,
) -> Result<c_int, sift_host::SiftError> {
    let mut loc = RelFileLocator::default();
    let mut dbid = 0u32;
    let mut relid = 0u32;
    // SAFETY: reads `Relation` locator and lockRelId fields.
    unsafe { sift_r3_esc_rel_ids(rel, &mut loc, &mut dbid, &mut relid) };
    let mut res = TM_OK;
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        sift_r3_lrow_2pc_probe_try(
            rel,
            dbid,
            relid,
            tid & SIFT_PD_TID_MASK,
            mode,
            tmfd,
            &mut res,
            eb,
        )
    })?;
    let mut covered = false;
    if res == TM_OK {
        // SAFETY: checks escalation coverage directly in Rust.
        res = unsafe {
            esc_before_row_lock_impl(rel, part_id, mode, wait_policy, &mut covered, reread, tmfd)
        }?;
    }
    if res != TM_OK || *reread || covered {
        return Ok(res);
    }
    lock_entry_or_partition(
        rel,
        &loc,
        tid,
        part_id,
        mode,
        wait_policy,
        tmfd,
        reread,
        took,
    )
}

fn drop_holder(
    rel: *mut c_void,
    tid: u64,
    part_id: u64,
    took: &CSiftRowLockResult,
) -> Result<(), sift_host::SiftError> {
    let keep = if took.added { -1 } else { took.prev_mode };
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_r3_lrow_drop_overflow_try(rel, tid, keep, eb) })?;
    if took.added {
        // SAFETY: releases newly added tier-1 lock directly in Rust.
        unsafe { sift_rowlock_release_new(rel, tid, part_id) };
    } else {
        // SAFETY: lowers tier-1 lock mode directly in Rust.
        unsafe { sift_tbl_rowlock_lower(rel, tid, took.prev_mode) };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn lock_row_impl(
    rel: *mut c_void,
    tid: u64,
    mode: c_int,
    wait_policy: c_int,
    snap: *mut c_void,
    cid: u32,
    tmfd: *mut c_void,
    judge_delta: bool,
    mut initial: *const c_void,
    waited: &mut bool,
    locked: *mut c_void,
) -> Result<c_int, sift_host::SiftError> {
    let waiting_for = CItemPointer::unpack(tid);
    let delta_snap = if judge_delta && mode != LOCK_TUPLE_KEY_SHARE {
        snap
    } else {
        ptr::null_mut()
    };
    // SAFETY: zeroes `TM_FailureData`.
    unsafe { sift_r3_lrow_tmfd_zero(tmfd) };
    *waited = false;

    loop {
        // SAFETY: checks PG interrupts safely inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        let mut part_id = 0u64;
        let mut res = TM_OK;
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_lrow_state_and_res_try(rel, tid, initial, cid, tmfd, &mut part_id, &mut res, eb)
        })?;
        initial = ptr::null();
        let mut reread = false;
        let mut took = CSiftRowLockResult {
            prev_mode: mode,
            ..Default::default()
        };
        if res == TM_OK {
            res = lock_held(
                rel,
                part_id,
                tid,
                mode,
                wait_policy,
                tmfd,
                &mut reread,
                &mut took,
            )?;
        }
        if res == TM_OK && reread {
            *waited = true;
            continue;
        }
        let raised = took.added || mode > took.prev_mode;
        if res == TM_OK && (raised || !delta_snap.is_null() || !locked.is_null()) {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_lrow_locked_result_try(
                    rel, tid, cid, raised, delta_snap, tmfd, locked, &mut res, eb,
                )
            })?;
        }
        if res != TM_OK && raised {
            drop_holder(rel, tid, part_id, &took)?;
        }
        if res != TM_BEING_MODIFIED || wait_policy != LOCK_WAIT_BLOCK {
            return Ok(res);
        }
        *waited = true;
        // SAFETY: reads `tmfd->xmax`.
        let xmax = unsafe { sift_r3_lrow_tmfd_xmax(tmfd) };
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_lrow_xact_wait_try(xmax, rel, waiting_for, eb) })?;
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_lock_for_modify`.
///
/// # Safety
/// All pointers must match `sift_tbl_f2_lock_for_modify` ABI.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_lock_for_modify(
    rel: *mut c_void,
    tid: u64,
    mode: c_int,
    wait: bool,
    snap: *mut c_void,
    cid: u32,
    tmfd: *mut c_void,
    initial: *const c_void,
    waited: *mut bool,
    locked: *mut c_void,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let eff_snap = if !snap.is_null() {
                snap
            } else {
                let mut latest: *mut c_void = ptr::null_mut();
                host_try(|eb| sift_r3_lrow_latest_snap_try(&mut latest, eb))?;
                latest
            };
            let mut w = false;
            let wp = if wait {
                LOCK_WAIT_BLOCK
            } else {
                LOCK_WAIT_ERROR
            };
            let res = lock_row_impl(
                rel, tid, mode, wp, eff_snap, cid, tmfd, true, initial, &mut w, locked,
            )?;
            *waited = w;
            Ok(res)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_record_update`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_record_update(
    rel: *mut c_void,
    old_tid: u64,
    new_tid: u64,
    xid: u32,
    cid: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            tbl_rowlock_mark_updated_impl(rel, old_tid, new_tid, xid, cid, false, false)
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_record_delete`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_record_delete(
    rel: *mut c_void,
    tid: u64,
    cid: u32,
    changing_part: bool,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            let mut xid = 0u32;
            host_try(|eb| sift_r3_lrow_cur_xid_try(&mut xid, eb))?;
            tbl_rowlock_mark_updated_impl(rel, tid, 0, xid, cid, true, changing_part)
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_lock`.
///
/// # Safety
/// All pointers must match `TableAmRoutine.tuple_lock` ABI.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_lock(
    rel: *mut c_void,
    tid: *mut CItemPointer,
    snapshot: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    mode: c_int,
    wait_policy: c_int,
    flags: u8,
    tmfd: *mut c_void,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            host_try(|eb| sift_r3_lrow_stage_flush_try(rel, eb))?;
            let mut cur = *tid;
            let mut traversed = false;
            let mut at_latest = false;

            loop {
                let mut waited = false;
                let res = lock_row_impl(
                    rel,
                    cur.pack(),
                    mode,
                    wait_policy,
                    snapshot,
                    cid,
                    tmfd,
                    !at_latest,
                    ptr::null(),
                    &mut waited,
                    ptr::null_mut(),
                )?;
                sift_r3_lrow_tmfd_set_traversed(tmfd, traversed);
                if res == TM_BEING_MODIFIED && wait_policy == LOCK_WAIT_SKIP {
                    return Ok(TM_WOULD_BLOCK);
                }
                if res == TM_BEING_MODIFIED {
                    let rname = cstr_str(sift_r3_host_rel_name(rel));
                    return Err(raise_pg_err(
                        R3_ERR_LOCK_NOT_AVAILABLE,
                        &format!("could not obtain lock on row in relation \"{rname}\""),
                        None,
                        None,
                    ));
                }
                let tmfd_ctid = sift_r3_lrow_tmfd_ctid(tmfd);
                let iso_xact = sift_r3_lrow_isolation_xact_snap();
                if res == TM_UPDATED
                    && ((flags & TUPLE_LOCK_FLAG_FIND_LAST_VERSION) != 0
                        || (!iso_xact && tmfd_ctid.eq_ip(cur)))
                {
                    if iso_xact {
                        return Err(raise_pg_err(
                            R3_ERR_SERIALIZATION,
                            "could not serialize access due to concurrent update",
                            None,
                            None,
                        ));
                    }
                    if sift_r3_lrow_ctid_moved_parts(tmfd_ctid) {
                        return Err(raise_pg_err(
                            R3_ERR_SERIALIZATION,
                            "tuple to be locked was already moved to another partition due to concurrent update",
                            None,
                            None,
                        ));
                    }
                    at_latest = tmfd_ctid.eq_ip(cur);
                    cur = tmfd_ctid;
                    traversed = true;
                    continue;
                }
                if res == TM_OK {
                    let _ = TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS;
                    host_try(|eb| {
                        sift_r3_lrow_fetch_and_ack_try(
                            rel, cur, snapshot, slot, cid, at_latest, flags, eb,
                        )
                    })?;
                    sift_r3_lrow_tmfd_set_ctid(tmfd, cur);
                    *tid = cur;
                }
                return Ok(res);
            }
        })
    }
}
