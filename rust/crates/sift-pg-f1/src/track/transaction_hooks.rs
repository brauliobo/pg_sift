pub(super) use crate::abi::consts::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, ERRCODE_FEATURE_NOT_SUPPORTED,
    ERRCODE_INSUFFICIENT_PRIVILEGE, PG_NOTICE, ROW_EXCLUSIVE_LOCK, SHARE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK,
};
pub(super) use crate::abi::consts_shared::PG_ERROR;
use crate::col::pg_prim::{
    sift_cpg_cur_cid, sift_cpg_cur_xid, sift_cpg_now_ts, sift_cpg_rel_close, sift_cpg_rel_indrelid,
    sift_cpg_rel_kind, sift_cpg_rel_nblocks, sift_cpg_rel_oid, sift_cpg_tomb_append,
    sift_cpg_tomb_set_chan, sift_cpg_xid_state,
};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
use crate::col::track::hear::{
    sift_rs_col_hear_create, sift_rs_col_hear_drop_all, sift_rs_col_hear_find,
    sift_rs_col_hear_plan, sift_rs_col_hear_read, sift_rs_col_hear_tables,
};
use crate::col::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make,
    sift_rs_col_swap_origin_evidence, sift_rs_col_track_deaf,
};
use crate::common::host_out;
use crate::leaf::pg;
pub(super) use crate::store::host::SIFT_TOMB_LOCK_BLKNO;
use crate::table::col_am::lock::sift_rs_col_drain_writers;
use crate::track::{HearC, INVALID_OID, SIFT_TOMB_DELETE, SiftTombChanC, oid_is_valid};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostF1Log, HostRel};
use sift_host::SiftError;
use sift_pg_base::host_result;
use std::ffi::CString;
pub(super) const ORPHAN_SHM_SLOTS: usize = 64;
pub(super) const ORPHAN_PENDING_XIDS: usize = 8;
pub(super) const ORPHAN_CLAIM_LEASE_US: i64 = 30 * 1_000_000;
pub(super) const ERRCODE_TRIGGER_PROTOCOL: u32 = crate::abi::consts::ERRCODE_TRIGGER_VIOLATED;
#[repr(C)]
pub(crate) struct OrphanDbSlotC {
    pub(crate) db: u32,
    pub(crate) state: u32,
    pub(crate) worker_pid: i32,
    pub(crate) procno: i32,
    pub(crate) claim_ts: i64,
    pub(crate) seq: u64,
    pub(crate) fired_at: i64,
    pub(crate) xids: [u32; ORPHAN_PENDING_XIDS],
    pub(crate) nxids: c_int,
    pub(crate) _pad: u32,
}
#[repr(C)]
pub(super) struct OrphanShmC {
    pub(crate) lock: u8,
    pub(crate) _pad: [u8; 7],
    pub(crate) slots: [OrphanDbSlotC; ORPHAN_SHM_SLOTS],
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct HearPlanC {
    pub(crate) make: *mut sift_abi::PgList,
    pub(crate) enable: *mut sift_abi::PgList,
    pub(crate) drop: *mut sift_abi::PgList,
    pub(crate) bad: bool,
}
impl Default for HearPlanC {
    fn default() -> Self {
        Self {
            make: ptr::null_mut(),
            enable: ptr::null_mut(),
            drop: ptr::null_mut(),
            bad: false,
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct SwapOriginC {
    pub(crate) origin: u32,
    pub(crate) ric: bool,
    pub(crate) in_service: bool,
    pub(crate) tracks_addresses: bool,
    pub(crate) ctid: bool,
    pub(crate) whole: bool,
    pub(crate) h: [HearC; 2],
    pub(crate) per_event_shape: bool,
    pub(crate) first_trigger: u32,
}
#[inline]
pub(super) unsafe fn ereport_b2(
    elevel: i32,
    errcode: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let m = CString::new(msg).unwrap_or_default();
    let d = detail.and_then(|s| CString::new(s).ok());
    let h = hint.and_then(|s| CString::new(s).ok());
    unsafe {
        pg::run(|eb| {
            pg::raw::report(
                i64::from(elevel),
                i64::from(errcode),
                m.as_ptr().cast_mut().cast(),
                d.as_ref()
                    .map_or(ptr::null_mut(), |x| x.as_ptr().cast_mut().cast()),
                h.as_ref()
                    .map_or(ptr::null_mut(), |x| x.as_ptr().cast_mut().cast()),
                eb,
            )
        })
    }
}
pub(crate) unsafe fn sift_r3_trk_stmt_cid() -> Result<u32, SiftError> {
    Ok(unsafe { pg::run(|eb| pg::raw::col_stmt_cid(eb))? } as u32)
}
#[inline]
pub(crate) fn sift_r3_trk_xid_is_current(xid: u32) -> bool {
    unsafe { pg::transaction_id_is_current_transaction_id(u64::from(xid)) != 0 }
}
#[inline]
pub(crate) fn sift_r3_trk_xid_state(xid: u32) -> c_int {
    unsafe { sift_cpg_xid_state(xid) }
}
#[inline]
pub(crate) fn sift_r3_trk_recovery_in_progress() -> bool {
    unsafe { pg::recovery_in_progress() != 0 }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_is_heap_am(rel: *mut HostRel) -> bool {
    unsafe { pg::relam(rel) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_index_is_valid(index: *mut HostRel) -> bool {
    unsafe { pg::indisvalid(index.cast()) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_index_ready(index: *mut HostRel) -> bool {
    unsafe { pg::index_ready(index.cast()) != 0 }
}
pub(crate) fn sift_r3_trk_index_get_relation(indexoid: u32) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::index_get_relation(u64::from(indexoid), false) }?;
    Ok(c as u32)
}
#[inline]
pub(crate) fn sift_r3_trk_now_us() -> i64 {
    unsafe { sift_cpg_now_ts() }
}
#[inline]
pub(crate) fn sift_r3_trk_naptime_ms() -> i32 {
    unsafe { pg::trk_naptime_ms() as i32 }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_async_maint_ok(index: *mut HostRel) -> bool {
    unsafe { pg::is_parallel_worker(index.cast()) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_track_deaf(
    heap: *mut HostRel,
) -> Result<*const c_char, SiftError> {
    let mut why = ptr::null();
    unsafe { sift_rs_col_track_deaf(heap, &mut why)? };
    Ok(why)
}
pub(crate) unsafe fn sift_r3_trk_check_rowkey_valid(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<bool, SiftError> {
    Ok(unsafe { pg::run(|eb| pg::raw::track_info(index.cast(), heap, eb))? } != 0)
}
pub(crate) unsafe fn sift_r3_trk_log_get(
    index: *mut HostRel,
    header_only: bool,
) -> Result<(*mut HostF1Log, SiftTombChanC), SiftError> {
    let log = unsafe { pg::run(|eb| pg::raw::col_log_header(header_only, index.cast(), eb))? };
    let mut chan = SiftTombChanC::default();
    if !log.is_null() {
        unsafe { sift_r3_trk_log_read_chan(log, &mut chan) };
    }
    Ok((log, chan))
}
#[inline]
pub(crate) unsafe fn sift_r3_trk_log_set_chan(
    index: *mut HostRel,
    log: *mut HostF1Log,
    chan: *const SiftTombChanC,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_cpg_tomb_set_chan(index, log.cast(), chan.cast())) }
}
pub(crate) unsafe fn sift_r3_trk_log_read_chan(
    log: *const HostF1Log,
    out_chan: *mut SiftTombChanC,
) {
    unsafe { pg::dvecs(log.cast_mut(), out_chan.cast()) };
}
pub(crate) unsafe fn sift_r3_trk_hear_channel(
    heap: *mut HostRel,
    index: *mut HostRel,
    out_h: *mut HearC,
) -> Result<(), SiftError> {
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index);
        let trigs = host_out(ptr::null_mut(), |o, eb| {
            sift_rs_col_hear_find(index, ctid, o, eb)
        })?;
        let heapoid = sift_cpg_rel_oid(heap);
        host_result!(sift_rs_col_hear_read(heapoid, index, trigs, out_h.cast()))
    }
}
pub(crate) unsafe fn sift_r3_trk_baseline(
    index: *mut HostRel,
    heap: *mut HostRel,
    log: *mut HostF1Log,
) -> Result<(), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::track_wait(eb))?;
        let nblocks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(heap, o, eb))?;
        let xid = host_out(0u32, |o, eb| sift_cpg_cur_xid(o, eb))?;
        let cid = host_out(0u32, |o, eb| sift_cpg_cur_cid(true, o, eb))?;
        let mut vmbuf: i64 = 0;
        let mut offs = [0u16; 300];
        let res = (|| -> Result<(), SiftError> {
            for blk in 0..nblocks {
                let c = pg::run(|eb| {
                    let (st, c) = pg::raw::check_for_interrupts(
                        heap.cast(),
                        vmbuf,
                        u64::from(blk),
                        offs.as_mut_ptr().cast(),
                        eb,
                    );
                    vmbuf = c.1;
                    (st, c)
                })?;
                for &off in &offs[..(c.0 as usize)] {
                    let key = (u64::from(blk) << 16) | u64::from(off);
                    host_result!(sift_cpg_tomb_append(
                        index,
                        log.cast(),
                        key,
                        xid,
                        cid,
                        SIFT_TOMB_DELETE as u8,
                        0,
                        0,
                    ))?;
                }
            }
            Ok(())
        })();
        if vmbuf != 0 {
            let _ = pg::run(|eb| pg::raw::maint_release_buffer(vmbuf, eb));
        }
        res
    }
}
pub(crate) unsafe fn sift_r3_trk_repack_witness(
    heap: *mut HostRel,
    index: *mut HostRel,
    witness: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let oheap = host_out(INVALID_OID, |o, eb| {
            crate::root::rowkey::sift_rs_col_repack_origin(heap, o, eb)
        })?;
        let oindex = host_out(INVALID_OID, |o, eb| {
            crate::root::rowkey::sift_rs_col_repack_origin(index, o, eb)
        })?;
        if !oid_is_valid(oheap) || !oid_is_valid(oindex) {
            return Ok(());
        }
        let orig = pg::run(|eb| {
            pg::raw::try_relation_open(u64::from(oindex), i64::from(ACCESS_SHARE_LOCK), eb)
        })?;
        if orig.is_null() {
            return Ok(());
        }
        let res = (|| -> Result<(), SiftError> {
            let rk = sift_cpg_rel_kind(orig.cast()) as u8;
            if rk == b'i' && sift_cpg_rel_indrelid(orig.cast()) == oheap {
                let ctid = crate::track::sift_col_track_ctid(orig.cast());
                let trigs = host_out(ptr::null_mut(), |o, eb| {
                    sift_rs_col_hear_find(orig.cast(), ctid, o, eb)
                })?;
                let mut h = [HearC::default(); 2];
                host_result!(sift_rs_col_hear_read(
                    oheap,
                    orig.cast(),
                    trigs,
                    h.as_mut_ptr().cast(),
                ))?;
                if h[0].ok && h[1].ok {
                    *witness = h[0].witness;
                    *witness.add(1) = h[1].witness;
                }
            }
            Ok(())
        })();
        sift_cpg_rel_close(orig.cast(), ACCESS_SHARE_LOCK);
        res
    }
}
pub(crate) unsafe fn sift_r3_trk_can_reuse_origin(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<bool, SiftError> {
    let ctid = unsafe { crate::track::sift_col_track_ctid(index) };
    let mut orig = SwapOriginC::default();
    let mut got = false;
    unsafe {
        sift_rs_col_swap_origin_evidence(heap, index, ctid, (&raw mut orig).cast(), &mut got)?
    };
    Ok(got
        && orig.in_service
        && orig.whole
        && !orig.tracks_addresses
        && orig.ctid == ctid
        && orig.per_event_shape)
}
pub(crate) unsafe fn sift_r3_trk_install_triggers(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut may = false;
        sift_rs_col_hear_may_make(heap, index, concurrent, &mut may)?;
        pg::run(|eb| pg::raw::track_gate(1, eb))?;
        if !may {
            let fc = pg::run(|eb| pg::raw::col_final_name(index.cast(), eb))?;
            let fname = CStr::from_ptr(fc as *const c_char).to_string_lossy();
            let rc = pg::run(|eb| pg::raw::col_index_ref(index.cast(), eb))?;
            let iref = CStr::from_ptr(rc as *const c_char).to_string_lossy();
            let qc = pg::run(|eb| pg::raw::quote_literal_cstr(index.cast(), eb))?;
            let rk = CStr::from_ptr(qc as *const c_char).to_string_lossy();
            let msg = format!(
                "sift_col index \"{fname}\": its track_changes triggers were not made, so its log is not complete"
            );
            let hint = format!(
                "ALTER INDEX {iref} SET (track_changes = 'off'), then SET (track_changes = {rk})"
            );
            ereport_b2(
                PG_NOTICE,
                0,
                &msg,
                Some(
                    "Another statement holds the table, or a table above it, and a REINDEX does not wait for it. The maintenance worker makes missing triggers; ALTER INDEX makes any other.",
                ),
                Some(&hint),
            )?;
            return Ok(false);
        }
        if concurrent {
            let heapoid = sift_cpg_rel_oid(heap);
            let ctid = crate::track::sift_col_track_ctid(index);
            let tbls = host_out(ptr::null_mut(), |o, eb| {
                sift_rs_col_hear_tables(heapoid, ctid, o, eb)
            })?;
            let n = if tbls.is_null() {
                0
            } else {
                *(tbls.byte_add(4).cast::<c_int>())
            };
            let cells = if tbls.is_null() {
                ptr::null()
            } else {
                *(tbls.byte_add(16).cast::<*const u64>())
            };
            for i in 0..(n.max(0) as usize) {
                let tbl = (*cells.add(i)) as u32;
                host_result!(sift_rs_col_drain_writers(tbl, SHARE_ROW_EXCLUSIVE_LOCK))?;
            }
        }
        sift_rs_col_hear_drop_all(index)?;
        sift_rs_col_hear_create(heap, index)?;
        pg::run(|eb| pg::raw::command_counter_increment(eb))?;
        if concurrent {
            let ric = pg::run(|eb| pg::raw::col_ric_origin(index.cast(), eb))? as u32;
            if oid_is_valid(ric) {
                sift_rs_col_hear_defer_swap(ric, index.cast())?;
            }
        }
        Ok(true)
    }
}
unsafe fn trk_index_notice(
    index: *mut HostRel,
    msg_tail: &str,
    hint_tail: impl FnOnce(&str) -> String,
) -> Result<(), SiftError> {
    let fc = unsafe { pg::run(|eb| pg::raw::col_final_name(index.cast(), eb))? };
    let rc = unsafe { pg::run(|eb| pg::raw::col_index_ref(index.cast(), eb))? };
    let fname = unsafe { CStr::from_ptr(fc as *const c_char) }.to_string_lossy();
    let iref = unsafe { CStr::from_ptr(rc as *const c_char) }.to_string_lossy();
    let msg = format!("sift_col index \"{fname}\": {msg_tail}");
    let hint = hint_tail(&iref);
    unsafe { ereport_b2(PG_NOTICE, 0, &msg, None, Some(&hint)) }
}
pub(crate) unsafe fn sift_r3_trk_notice_concurrent_incomplete(
    index: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        trk_index_notice(
            index,
            "track_changes log is not complete after a concurrent build",
            |iref| {
                format!(
                    "The next VACUUM completes the log; REINDEX INDEX {iref} without CONCURRENTLY does it now."
                )
            },
        )
    }
}
pub(crate) unsafe fn sift_r3_trk_notice_ctid_queue(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        trk_index_notice(
            index,
            "track_changes = ctid queues about 42 bytes a changed row",
            |iref| {
                format!(
                    "Before a huge UPDATE or DELETE: ALTER INDEX {iref} SET (track_changes = 'off'), then 'ctid' again."
                )
            },
        )
    }
}
pub(crate) unsafe fn sift_r3_trk_request_rearm(index: *mut HostRel) -> Result<(), SiftError> {
    if !unsafe { sift_r3_trk_async_maint_ok(index) } {
        return Ok(());
    }
    unsafe { pg::run(|eb| pg::raw::maint_enqueue_here(index.cast(), eb)) }
}
pub(crate) unsafe fn sift_r3_trk_rearm_if_missing(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<bool, SiftError> {
    if !unsafe { sift_r3_trk_index_ready(index) && sift_r3_trk_index_is_valid(index) } {
        return Ok(false);
    }
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index);
        let trigs = host_out(ptr::null_mut(), |o, eb| {
            sift_rs_col_hear_find(index, ctid, o, eb)
        })?;
        let mut plan = HearPlanC::default();
        let res = host_result!(sift_rs_col_hear_plan(
            heap,
            index,
            trigs,
            (&raw mut plan).cast()
        ));
        let _ = pg::run(|eb| pg::raw::list_free_deep(trigs.cast(), eb));
        res?;
        Ok(!plan.bad && !plan.make.is_null() && plan.enable.is_null())
    }
}
unsafe fn hear_find_and_plan(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<(*mut sift_abi::PgList, HearPlanC), SiftError> {
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index);
        let trigs = host_out(ptr::null_mut(), |o, eb| {
            sift_rs_col_hear_find(index, ctid, o, eb)
        })?;
        let mut plan = HearPlanC::default();
        host_result!(sift_rs_col_hear_plan(
            heap,
            index,
            trigs,
            (&raw mut plan).cast()
        ))?;
        Ok((trigs, plan))
    }
}
pub(crate) unsafe fn sift_r3_trk_rearmable(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<bool, SiftError> {
    unsafe {
        let (trigs, plan) = hear_find_and_plan(index, heap)?;
        if trigs.is_null() {
            if sift_r3_trk_index_ready(index)
                && crate::track::sift_col_track_on(index)
                && sift_r3_trk_check_rowkey_valid(heap, index)?
            {
                return Ok(sift_r3_trk_track_deaf(heap)?.is_null());
            }
            return Ok(false);
        }
        let empty = plan.make.is_null() && plan.enable.is_null() && plan.drop.is_null();
        Ok(!plan.bad && !empty)
    }
}
pub(crate) unsafe fn sift_r3_trk_rearm_apply(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<bool, SiftError> {
    unsafe {
        let (_, plan) = hear_find_and_plan(index, heap)?;
        host_out(false, |o, eb| {
            sift_rs_col_hear_apply(heap, index, (&raw const plan).cast(), o, eb)
        })
    }
}
pub(crate) use super::orphan_queue::*;
pub(crate) use super::orphan_worker::*;
pub(crate) use super::row_changes::*;
