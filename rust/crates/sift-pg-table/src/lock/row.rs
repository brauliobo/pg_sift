use crate::common::{
    LOCK_WAIT_BLOCK, LOCK_WAIT_SKIP, SIFT_PD_TID_MASK, TABLE_ERR_LOCK_NOT_AVAILABLE,
    TABLE_ERR_SERIALIZATION_FAILURE, TM_BEING_MODIFIED, TM_DELETED, TM_OK, TM_SELF_MODIFIED,
    TM_UPDATED, cstr_str, raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::lock::esc_ops::{esc_before_row_lock_impl, esc_promote_impl, sift_esc_should_escalate};
use crate::lock::tier1::{
    sift_rowlock_release_new, sift_rowlock_release_tier1, sift_tbl_rowlock_lower,
    tbl_rowlock_acquire_impl, tbl_rowlock_mark_updated_impl,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use sift_shm::RelFileLocator;
const TM_WOULD_BLOCK: c_int = 6;
const LOCK_TUPLE_KEY_SHARE: c_int = 0;
const LOCK_WAIT_ERROR: c_int = 2;
use crate::common::TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS;
pub const TUPLE_LOCK_FLAG_FIND_LAST_VERSION: u8 = 1 << 1;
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
    pub(crate) fn unpack(tid: u64) -> Self {
        let blk = (tid >> 16) as u32;
        Self {
            blkid_hi: (blk >> 16) as u16,
            blkid_lo: (blk & 0xFFFF) as u16,
            posid: (tid & 0xFFFF) as u16,
        }
    }
}
use crate::leaf::lock::esc_rel_ids as sift_r3_esc_rel_ids;
use crate::leaf::lock::{
    lrow_2pc_probe_try, lrow_ctid_moved_parts, lrow_cur_xid_try, lrow_drop_overflow_try,
    lrow_fetch_and_ack_try, lrow_isolation_xact_snap, lrow_latest_snap_try, lrow_locked_result_try,
    lrow_part_count_try, lrow_stage_flush_try, lrow_state_and_res_try, lrow_tmfd_ctid,
    lrow_tmfd_set_ctid, lrow_tmfd_set_mod, lrow_tmfd_set_traversed, lrow_tmfd_set_upd_del,
    lrow_tmfd_xmax, lrow_tmfd_zero, lrow_xact_wait_try,
};
fn tier1_result(
    lr: &CSiftRowLockResult,
    tid: u64,
    tmfd: *mut crate::leaf::lock::CTmFailureData,
) -> c_int {
    if lr.result == TM_UPDATED || lr.result == TM_DELETED {
        let t = if lr.result == TM_UPDATED {
            lr.updated_tid
        } else {
            tid
        };
        unsafe { lrow_tmfd_set_upd_del(tmfd, t, lr.xid) };
    } else if lr.result == TM_BEING_MODIFIED || lr.result == TM_SELF_MODIFIED {
        unsafe { lrow_tmfd_set_mod(tmfd, lr.xid, lr.cid) };
    }
    lr.result
}
struct RowLockCtx {
    rel: *mut sift_abi::HostRel,
    mode: c_int,
    wait_policy: c_int,
    tmfd: *mut crate::leaf::lock::CTmFailureData,
}
impl RowLockCtx {
    fn lock_entry_or_partition(
        &self,
        loc: &RelFileLocator,
        tid: u64,
        part_id: u64,
        reread: &mut bool,
        took: &mut CSiftRowLockResult,
    ) -> Result<c_int, sift_host::SiftError> {
        unsafe {
            let mut lr = CSiftRowLockResult {
                result: TM_OK,
                ..Default::default()
            };
            let should_esc = sift_esc_should_escalate(loc, part_id, self.mode, false);
            if !should_esc {
                lr = tbl_rowlock_acquire_impl(self.rel, tid, part_id, self.mode)?;
                *took = lr;
                if !lr.stripe_full {
                    return Ok(tier1_result(&lr, tid, self.tmfd));
                }
            }
            let mut nparts = 0u32;
            lrow_part_count_try(self.rel, &mut nparts)?;
            let mut escalated = false;
            let res = esc_promote_impl(
                self.rel,
                (part_id, nparts),
                (self.mode, self.wait_policy, lr.stripe_full),
                sift_rowlock_release_tier1,
                &mut escalated,
                reread,
                self.tmfd,
            )?;
            if res != TM_OK || *reread {
                return Ok(res);
            }
            lr = tbl_rowlock_acquire_impl(self.rel, tid, part_id, self.mode)?;
            *took = lr;
            if !lr.stripe_full {
                return Ok(tier1_result(&lr, tid, self.tmfd));
            }
            lrow_part_count_try(self.rel, &mut nparts)?;
            esc_promote_impl(
                self.rel,
                (part_id, nparts),
                (self.mode, self.wait_policy, true),
                sift_rowlock_release_tier1,
                &mut escalated,
                reread,
                self.tmfd,
            )
        }
    }
    fn lock_held(
        &self,
        part_id: u64,
        tid: u64,
        reread: &mut bool,
        took: &mut CSiftRowLockResult,
    ) -> Result<c_int, sift_host::SiftError> {
        unsafe {
            let mut loc = RelFileLocator::default();
            let (mut dbid, mut relid) = (0u32, 0u32);
            sift_r3_esc_rel_ids(self.rel, &mut loc, &mut dbid, &mut relid);
            let mut res = TM_OK;
            (lrow_2pc_probe_try(
                self.rel,
                dbid,
                relid,
                tid & SIFT_PD_TID_MASK,
                self.mode,
                self.tmfd,
                &mut res,
            ))?;
            let mut covered = false;
            if res == TM_OK {
                res = (esc_before_row_lock_impl(
                    self.rel,
                    part_id,
                    self.mode,
                    self.wait_policy,
                    &mut covered,
                    reread,
                    self.tmfd,
                ))?;
            }
            if res != TM_OK || *reread || covered {
                return Ok(res);
            }
            self.lock_entry_or_partition(&loc, tid, part_id, reread, took)
        }
    }
    fn lock_row(
        &self,
        tid: u64,
        snap: *mut sift_abi::HostSnap,
        cid: u32,
        judge_delta: bool,
        mut initial: *const c_void,
        waited: &mut bool,
        locked: *mut c_void,
    ) -> Result<c_int, sift_host::SiftError> {
        unsafe {
            let waiting_for = CItemPointer::unpack(tid);
            let delta_snap = if judge_delta && self.mode != LOCK_TUPLE_KEY_SHARE {
                snap
            } else {
                ptr::null_mut()
            };
            lrow_tmfd_zero(self.tmfd);
            *waited = false;
            loop {
                sift_pg_base::pg::check_interrupts()?;
                let mut part_id = 0u64;
                let mut res = TM_OK;
                lrow_state_and_res_try(
                    self.rel,
                    tid,
                    initial,
                    cid,
                    self.tmfd,
                    &mut part_id,
                    &mut res,
                )?;
                initial = ptr::null();
                let mut reread = false;
                let mut took = CSiftRowLockResult {
                    prev_mode: self.mode,
                    ..Default::default()
                };
                if res == TM_OK {
                    res = self.lock_held(part_id, tid, &mut reread, &mut took)?;
                }
                if res == TM_OK && reread {
                    *waited = true;
                    continue;
                }
                let raised = took.added || self.mode > took.prev_mode;
                if res == TM_OK && (raised || !delta_snap.is_null() || !locked.is_null()) {
                    res = lrow_locked_result_try(
                        self.rel,
                        tid,
                        cid,
                        raised,
                        delta_snap.cast(),
                        self.tmfd,
                        locked,
                    )?;
                }
                if res != TM_OK && raised {
                    drop_holder(self.rel, tid, part_id, &took)?;
                }
                if res != TM_BEING_MODIFIED || self.wait_policy != LOCK_WAIT_BLOCK {
                    return Ok(res);
                }
                *waited = true;
                let xmax = lrow_tmfd_xmax(self.tmfd);
                lrow_xact_wait_try(xmax, self.rel, waiting_for)?;
            }
        }
    }
}
fn drop_holder(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    part_id: u64,
    took: &CSiftRowLockResult,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let keep = if took.added { -1 } else { took.prev_mode };
        lrow_drop_overflow_try(rel, tid, keep)?;
        if took.added {
            sift_rowlock_release_new(rel, tid, part_id);
        } else {
            sift_tbl_rowlock_lower(rel, tid, took.prev_mode);
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct RowLockModifyOut<'a0> {
    pub tmfd: *mut crate::leaf::lock::CTmFailureData,
    pub initial: *const c_void,
    pub waited: &'a0 mut bool,
    pub locked: *mut c_void,
}
impl<'a0> RowLockModifyOut<'a0> {
    #[inline(always)]
    pub fn new(
        tmfd: *mut crate::leaf::lock::CTmFailureData,
        initial: *const c_void,
        waited: &'a0 mut bool,
        locked: *mut c_void,
    ) -> Self {
        Self {
            tmfd,
            initial,
            waited,
            locked,
        }
    }
}
pub unsafe fn sift_tbl_f2_lock_for_modify(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    mode: c_int,
    wait: bool,
    snap: *mut sift_abi::HostSnap,
    cid: u32,
    out: RowLockModifyOut<'_>,
) -> c_int {
    unsafe {
        tbl_pg_val(rel, || {
            let eff_snap = if !snap.is_null() {
                snap
            } else {
                let mut latest = ptr::null_mut();
                lrow_latest_snap_try(&mut latest)?;
                latest.cast()
            };
            let mut w = false;
            let wp = if wait {
                LOCK_WAIT_BLOCK
            } else {
                LOCK_WAIT_ERROR
            };
            let ctx = RowLockCtx {
                rel,
                mode,
                wait_policy: wp,
                tmfd: out.tmfd,
            };
            let res = ctx.lock_row(tid, eff_snap, cid, true, out.initial, &mut w, out.locked)?;
            *out.waited = w;
            Ok(res)
        })
    }
}
pub unsafe fn sift_tbl_f2_record_update(
    rel: *mut sift_abi::HostRel,
    old_tid: u64,
    new_tid: u64,
    xid: u32,
    cid: u32,
) {
    unsafe {
        tbl_pg_void(rel, || {
            tbl_rowlock_mark_updated_impl(rel, old_tid, new_tid, xid, cid, false, false)
        });
    }
}
pub unsafe fn sift_tbl_f2_record_delete(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    cid: u32,
    changing_part: bool,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let mut xid = 0u32;
            lrow_cur_xid_try(&mut xid)?;
            tbl_rowlock_mark_updated_impl(rel, tid, 0, xid, cid, true, changing_part)
        });
    }
}
pub unsafe extern "C" fn sift_tbl_f2_tuple_lock(
    rel: *mut sift_abi::HostRel,
    tid: *mut CItemPointer,
    snapshot: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    cid: u32,
    mode: c_int,
    wait_policy: c_int,
    flags: u8,
    tmfd: *mut crate::leaf::lock::CTmFailureData,
) -> c_int {
    unsafe {
        tbl_pg_val(rel, || {
            host_result!(lrow_stage_flush_try(rel))?;
            let mut cur = *tid;
            let mut traversed = false;
            let mut at_latest = false;
            let ctx = RowLockCtx {
                rel,
                mode,
                wait_policy,
                tmfd,
            };
            loop {
                let mut waited = false;
                let res = ctx.lock_row(
                    cur.pack(),
                    snapshot,
                    cid,
                    !at_latest,
                    ptr::null(),
                    &mut waited,
                    ptr::null_mut(),
                )?;
                lrow_tmfd_set_traversed(tmfd, traversed);
                if res == TM_BEING_MODIFIED && wait_policy == LOCK_WAIT_SKIP {
                    return Ok(TM_WOULD_BLOCK);
                }
                if res == TM_BEING_MODIFIED {
                    let rname = cstr_str(sift_r3_host_rel_name(rel));
                    return Err(raise_pg_err(
                        TABLE_ERR_LOCK_NOT_AVAILABLE,
                        &format!("could not obtain lock on row in relation \"{rname}\""),
                        None,
                        None,
                    ));
                }
                let tmfd_ctid = lrow_tmfd_ctid(tmfd);
                let iso_xact = lrow_isolation_xact_snap();
                if res == TM_UPDATED
                    && ((flags & TUPLE_LOCK_FLAG_FIND_LAST_VERSION) != 0
                        || (!iso_xact && tmfd_ctid.eq_ip(cur)))
                {
                    if iso_xact {
                        return Err(raise_pg_err(
                            TABLE_ERR_SERIALIZATION_FAILURE,
                            "could not serialize access due to concurrent update",
                            None,
                            None,
                        ));
                    }
                    if lrow_ctid_moved_parts(tmfd_ctid) {
                        return Err(raise_pg_err(
                            TABLE_ERR_SERIALIZATION_FAILURE,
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
                    lrow_fetch_and_ack_try(rel, cur, snapshot, slot, cid, at_latest, flags)?;
                    lrow_tmfd_set_ctid(tmfd, cur);
                    *tid = cur;
                }
                return Ok(res);
            }
        })
    }
}
