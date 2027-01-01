use crate::common::{
    LOCK_WAIT_BLOCK, LOCK_WAIT_SKIP, SIFT_PD_TID_MASK, TABLE_ERR_LOCK_NOT_AVAILABLE, TABLE_ERR_SERIALIZATION_FAILURE,
    TM_BEING_MODIFIED, TM_DELETED, TM_OK, TM_SELF_MODIFIED, TM_UPDATED, cstr_str, raise_pg_err, tbl_pg_val,
    tbl_pg_void,
};
use crate::leaf::lock::CTmFailureData;
use crate::lock::esc_ops::{esc_before_row_lock_impl, esc_promote_impl, sift_esc_should_escalate};
use crate::lock::tier1::{
    sift_rowlock_release_new, sift_tbl_rowlock_lower, tbl_rowlock_acquire_impl, tbl_rowlock_mark_updated_impl,
};
use crate::row::leaf::row_locked_result_inner;
use crate::types::CSiftF2Loc;
use core::ffi::c_int;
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
        self.blkid_hi == other.blkid_hi && self.blkid_lo == other.blkid_lo && self.posid == other.posid
    }
    #[inline]
    fn pack(self) -> u64 {
        let blk = (u64::from(self.blkid_hi) << 16) | u64::from(self.blkid_lo);
        (blk << 16) | u64::from(self.posid)
    }
    #[inline]
    pub(crate) fn unpack(tid: u64) -> Self {
        let blk = (tid >> 16) as u32;
        Self { blkid_hi: (blk >> 16) as u16, blkid_lo: (blk & 0xFFFF) as u16, posid: (tid & 0xFFFF) as u16 }
    }
}
use crate::leaf::lock::esc_rel_ids as sift_r3_esc_rel_ids;
use crate::leaf::lock::{
    lrow_2pc_probe_try, lrow_ctid_moved_parts, lrow_cur_xid_try, lrow_drop_overflow_try, lrow_fetch_and_ack_try,
    lrow_isolation_xact_snap, lrow_part_count_try, lrow_stage_flush_try, lrow_state_and_res_try, lrow_xact_wait_try,
};
fn tier1_result(lr: &CSiftRowLockResult, tid: u64, tmfd: &mut CTmFailureData) -> c_int {
    if lr.result == TM_UPDATED || lr.result == TM_DELETED {
        let t = if lr.result == TM_UPDATED { lr.updated_tid } else { tid };
        (tmfd.ctid, tmfd.xmax) = (CItemPointer::unpack(t), lr.xid);
    } else if lr.result == TM_BEING_MODIFIED || lr.result == TM_SELF_MODIFIED {
        (tmfd.xmax, tmfd.cmax) = (lr.xid, lr.cid);
    }
    lr.result
}
struct RowLockCtx<'a> {
    rel: &'a sift_abi::HostRel,
    mode: c_int,
    wait_policy: c_int,
    tmfd: &'a mut CTmFailureData,
}
impl RowLockCtx<'_> {
    fn lock_entry_or_partition(
        &mut self,
        loc: &RelFileLocator,
        tid: u64,
        part_id: u64,
        reread: &mut bool,
        took: &mut CSiftRowLockResult,
    ) -> Result<c_int, sift_host::SiftError> {
        unsafe {
            let mut lr = CSiftRowLockResult { result: TM_OK, ..Default::default() };
            let should_esc = sift_esc_should_escalate(*loc, part_id, self.mode, false);
            if !should_esc {
                lr = tbl_rowlock_acquire_impl(self.rel, tid, part_id, self.mode)?;
                *took = lr;
                if !lr.stripe_full {
                    return Ok(tier1_result(&lr, tid, self.tmfd));
                }
            }
            let mut nparts = 0u32;
            lrow_part_count_try(&*self.rel, &mut nparts)?;

            let (res, again) = esc_promote_impl(
                self.rel,
                (part_id, nparts),
                (self.mode, self.wait_policy, lr.stripe_full),
                self.tmfd,
            )?;
            *reread = again;
            if res != TM_OK || again {
                return Ok(res);
            }
            lr = tbl_rowlock_acquire_impl(self.rel, tid, part_id, self.mode)?;
            *took = lr;
            if !lr.stripe_full {
                return Ok(tier1_result(&lr, tid, self.tmfd));
            }
            lrow_part_count_try(&*self.rel, &mut nparts)?;
            let (res, again) =
                esc_promote_impl(self.rel, (part_id, nparts), (self.mode, self.wait_policy, true), self.tmfd)?;
            *reread = again;
            Ok(res)
        }
    }
    fn lock_held(
        &mut self,
        part_id: u64,
        tid: u64,
        reread: &mut bool,
        took: &mut CSiftRowLockResult,
    ) -> Result<c_int, sift_host::SiftError> {
        let (loc, dbid, relid) = sift_r3_esc_rel_ids(self.rel);
        let mut res = lrow_2pc_probe_try(self.rel, dbid, relid, tid & SIFT_PD_TID_MASK, self.mode, self.tmfd)?;
        let mut covered = false;
        if res == TM_OK {
            (res, covered, *reread) =
                esc_before_row_lock_impl(self.rel, part_id, self.mode, self.wait_policy, self.tmfd)?;
        }
        if res != TM_OK || *reread || covered {
            return Ok(res);
        }
        self.lock_entry_or_partition(&loc, tid, part_id, reread, took)
    }
    fn lock_row(
        &mut self,
        tid: u64,
        snap: Option<&sift_abi::HostSnap>,
        cid: u32,
        judge_delta: bool,
        mut initial: Option<&CSiftF2Loc>,
        waited: &mut bool,
        mut locked: Option<&mut CSiftF2Loc>,
    ) -> Result<c_int, sift_host::SiftError> {
        unsafe {
            let waiting_for = CItemPointer::unpack(tid);
            let delta_snap = if judge_delta && self.mode != LOCK_TUPLE_KEY_SHARE { snap } else { None };
            *self.tmfd = CTmFailureData::default();
            *waited = false;
            loop {
                sift_pg_base::pg::check_interrupts()?;
                let (part_id, mut res) = lrow_state_and_res_try(self.rel, tid, initial.take(), cid, self.tmfd)?;
                let mut reread = false;
                let mut took = CSiftRowLockResult { prev_mode: self.mode, ..Default::default() };
                if res == TM_OK {
                    res = self.lock_held(part_id, tid, &mut reread, &mut took)?;
                }
                if res == TM_OK && reread {
                    *waited = true;
                    continue;
                }
                let raised = took.added || self.mode > took.prev_mode;
                if res == TM_OK && (raised || delta_snap.is_some() || locked.is_some()) {
                    res = row_locked_result_inner(
                        self.rel,
                        tid,
                        cid,
                        raised,
                        delta_snap,
                        self.tmfd,
                        locked.as_deref_mut(),
                    )?;
                }
                if res != TM_OK && raised {
                    drop_holder(self.rel, tid, part_id, &took)?;
                }
                if res != TM_BEING_MODIFIED || self.wait_policy != LOCK_WAIT_BLOCK {
                    return Ok(res);
                }
                *waited = true;
                let xmax = self.tmfd.xmax;
                lrow_xact_wait_try(xmax, self.rel, waiting_for)?;
            }
        }
    }
}
fn drop_holder(
    rel: &sift_abi::HostRel,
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
pub struct RowLockModifyOut<'a> {
    pub tmfd: &'a mut CTmFailureData,
    pub initial: Option<&'a CSiftF2Loc>,
    pub waited: &'a mut bool,
    pub locked: &'a mut CSiftF2Loc,
}
pub unsafe fn sift_tbl_f2_lock_for_modify(
    rel: &sift_abi::HostRel,
    tid: u64,
    mode: c_int,
    wait: bool,
    snap: Option<&sift_abi::HostSnap>,
    cid: u32,
    out: RowLockModifyOut<'_>,
) -> c_int {
    unsafe {
        tbl_pg_val(rel.as_ptr(), || {
            let eff_snap = match snap {
                Some(snap) => Some(snap),
                None => crate::leaf::lock_latest_snap()?.cast::<sift_abi::HostSnap>().as_ref(),
            };
            let mut w = false;
            let wp = if wait { LOCK_WAIT_BLOCK } else { LOCK_WAIT_ERROR };
            let mut ctx = RowLockCtx { rel, mode, wait_policy: wp, tmfd: out.tmfd };
            let res = ctx.lock_row(tid, eff_snap, cid, true, out.initial, &mut w, Some(out.locked))?;
            *out.waited = w;
            Ok(res)
        })
    }
}
pub fn sift_tbl_f2_record_update(rel: &sift_abi::HostRel, old_tid: u64, new_tid: u64, xid: u32, cid: u32) {
    unsafe {
        tbl_pg_void(rel.as_ptr(), || tbl_rowlock_mark_updated_impl(rel, old_tid, new_tid, xid, cid, false, false));
    }
}
pub fn sift_tbl_f2_record_delete(rel: &sift_abi::HostRel, tid: u64, cid: u32, changing_part: bool) {
    unsafe {
        tbl_pg_void(rel.as_ptr(), || {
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
    tmfd: *mut CTmFailureData,
) -> c_int {
    unsafe {
        tbl_pg_val(rel, || {
            lrow_stage_flush_try(&*rel)?;
            let mut cur = *tid;
            let mut traversed = false;
            let mut at_latest = false;
            let mut ctx = RowLockCtx { rel: &*rel, mode, wait_policy, tmfd: &mut *tmfd };
            loop {
                let mut waited = false;
                let res = ctx.lock_row(cur.pack(), snapshot.as_ref(), cid, !at_latest, None, &mut waited, None)?;
                ctx.tmfd.traversed = traversed;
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
                let tmfd_ctid = ctx.tmfd.ctid;
                let iso_xact = lrow_isolation_xact_snap();
                if res == TM_UPDATED
                    && ((flags & TUPLE_LOCK_FLAG_FIND_LAST_VERSION) != 0 || (!iso_xact && tmfd_ctid.eq_ip(cur)))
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
                    lrow_fetch_and_ack_try(&*rel, cur, &*snapshot, &*slot, cid, at_latest, flags)?;
                    ctx.tmfd.ctid = cur;
                    *tid = cur;
                }
                return Ok(res);
            }
        })
    }
}
