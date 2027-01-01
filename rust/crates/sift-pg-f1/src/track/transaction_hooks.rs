pub(super) use crate::abi::consts::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INSUFFICIENT_PRIVILEGE, PG_NOTICE,
    ROW_EXCLUSIVE_LOCK, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
};
pub(super) use crate::abi::consts_shared::PG_ERROR;
use crate::col::pg_prim::{sift_cpg_tomb_append, sift_cpg_tomb_set_chan, sift_cpg_xid_state};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
use crate::col::track::hear::{
    HearPlan, collect_hear_tables, sift_rs_col_hear_create, sift_rs_col_hear_drop_all, sift_rs_col_hear_find,
    sift_rs_col_hear_plan, sift_rs_col_hear_read,
};
use crate::col::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make, sift_rs_col_swap_origin_evidence,
};
use crate::common::host_out;
use crate::leaf::pg;
pub(super) use crate::store::host::SIFT_TOMB_LOCK_BLKNO;
use crate::table::col_am::lock::sift_rs_col_drain_writers;
use crate::track::{HearC, INVALID_OID, SIFT_TOMB_DELETE, SiftTombChanC, oid_is_valid};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostF1Log, HostRel};
pub(crate) use sift_f1_store::track_transaction_hooks_records::OrphanDbSlotC;
pub(super) use sift_f1_store::track_transaction_hooks_records::{
    ORPHAN_CLAIM_LEASE_US, ORPHAN_PENDING_XIDS, OrphanShmC,
};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::GetCurrentCommandId;
use sift_pg_base::pg::externs::GetCurrentTimestamp;
use sift_pg_base::pg::externs::relation_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_sys::pg::GetCurrentTransactionId;
use std::ffi::CString;
pub(super) const ERRCODE_TRIGGER_PROTOCOL: u32 = crate::abi::consts::ERRCODE_TRIGGER_VIOLATED;
#[inline]
pub(super) fn ereport_b2(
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
                m.as_ptr().cast(),
                d.as_ref().map_or(ptr::null(), |x| x.as_ptr().cast()),
                h.as_ref().map_or(ptr::null(), |x| x.as_ptr().cast()),
                eb,
            )
        })
    }
}
pub(super) fn trk_stmt_cid() -> Result<u32, SiftError> {
    Ok(unsafe { sift_pg_base::pg::pg_try_call(|| u64::from(crate::root::am::sift_col_stmt_cid()))? } as u32)
}
#[inline]
pub(crate) fn sift_r3_trk_xid_is_current(xid: u32) -> bool {
    sift_pg_base::pg::externs::TransactionIdIsCurrentTransactionId(xid)
}
#[inline]
pub(super) fn trk_xid_state(xid: u32) -> c_int {
    unsafe { sift_cpg_xid_state(xid) }
}
#[inline]
pub(super) fn sift_r3_trk_recovery_in_progress() -> bool {
    unsafe { pg::recovery_in_progress() != 0 }
}
#[inline]
pub(super) fn trk_is_heap_am(rel: &HostRel) -> bool {
    unsafe { sift_pg_base::sys::pg_pg_class_am(sift_pg_base::sys::pg_relation_class(rel.as_ptr().cast())) == 2 }
}
#[inline]
pub(super) fn trk_index_is_valid(index: &HostRel) -> bool {
    unsafe { pg::indisvalid(index) }
}
#[inline]
pub(super) fn trk_index_ready(index: &HostRel) -> bool {
    unsafe { pg::index_ready(index.as_ptr().cast()) != 0 }
}
pub(super) fn sift_r3_trk_index_get_relation(indexoid: u32) -> Result<u32, SiftError> {
    Ok(unsafe { pg::index_get_relation(u64::from(indexoid), false)? } as u32)
}
#[inline]
pub(super) fn sift_r3_trk_now_us() -> i64 {
    GetCurrentTimestamp()
}
#[inline]
pub(super) fn sift_r3_trk_naptime_ms() -> i32 {
    pg::trk_naptime_ms() as i32
}
#[inline]
pub(super) fn trk_async_maint_ok(index: &HostRel) -> bool {
    unsafe { pg::is_parallel_worker(index.as_ptr().cast()) != 0 }
}
pub(super) use crate::col::track::swap::sift_rs_col_track_deaf as trk_track_deaf;
pub(super) fn trk_track_deaf_msg(heap: &HostRel) -> Result<Option<String>, SiftError> {
    Ok(trk_track_deaf(heap)?.map(|s| s.to_string_lossy().into_owned()))
}
pub(super) fn trk_check_rowkey_valid(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    Ok(unsafe { pg::run(|eb| pg::raw::track_info(index.as_ptr().cast(), heap.as_ptr(), eb))? } != 0)
}
pub(super) fn trk_log_get(
    index: &HostRel,
    header_only: bool,
) -> Result<Option<(*mut HostF1Log, SiftTombChanC)>, SiftError> {
    let log = crate::root::tomblog::col_log_impl(index, !header_only)?.cast::<HostF1Log>();
    let Some(log_r) = (unsafe { log.as_ref() }) else {
        return Ok(None);
    };
    Ok(Some((log, trk_log_read_chan(log_r))))
}
#[inline]
pub(super) fn trk_log_set_chan(index: &HostRel, log: &HostF1Log, chan: &SiftTombChanC) -> Result<(), SiftError> {
    unsafe { host_result!(sift_cpg_tomb_set_chan(index, &mut *log.as_ptr().cast(), &*ptr::from_ref(chan).cast())) }
}
pub(super) fn trk_log_read_chan(log: &HostF1Log) -> SiftTombChanC {
    let mut chan = SiftTombChanC::default();
    unsafe { pg::dvecs(log.as_ptr(), (&raw mut chan).cast()) };
    chan
}
pub(super) fn trk_hear_channel(heap: &HostRel, index: &HostRel) -> Result<[HearC; 2], SiftError> {
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index.as_ptr());
        let trigs = sift_rs_col_hear_find(index, ctid)?;
        let heapoid = heap.oid();
        sift_rs_col_hear_read(heapoid, index, &trigs)
    }
}
pub(super) fn trk_baseline(index: &HostRel, heap: &HostRel, log: &HostF1Log) -> Result<(), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::track_wait(eb))?;
        let nblocks = guard(|| RelationGetNumberOfBlocksInFork(heap.as_ptr(), 0))?;
        let xid = guard(|| GetCurrentTransactionId())?;
        let cid = guard(|| GetCurrentCommandId(true))?;
        let mut vmbuf: i64 = 0;
        let mut offs = [0u16; 300];
        let res = (|| -> Result<(), SiftError> {
            for blk in 0..nblocks {
                let c = pg::run(|eb| {
                    let (st, c) = pg::raw::check_for_interrupts(
                        heap.as_ptr().cast(),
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
                        &mut *log.as_ptr().cast(),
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
            let _ = pg::maint_release_buffer(vmbuf);
        }
        res
    }
}
pub(super) fn trk_repack_witness(heap: &HostRel, index: &HostRel, witness: &mut [u32; 2]) -> Result<(), SiftError> {
    unsafe {
        let oheap = host_out(INVALID_OID, |o, eb| crate::root::rowkey::sift_rs_col_repack_origin(heap, o, eb))?;
        let oindex = host_out(INVALID_OID, |o, eb| crate::root::rowkey::sift_rs_col_repack_origin(index, o, eb))?;
        if !oid_is_valid(oheap) || !oid_is_valid(oindex) {
            return Ok(());
        }
        let orig =
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::try_relation_open(oindex, ACCESS_SHARE_LOCK))?;
        let Some(orig_r) = orig.cast::<HostRel>().as_ref() else {
            return Ok(());
        };
        let res = (|| -> Result<(), SiftError> {
            if orig_r.kind() == b'i' && orig_r.indexed_table().unwrap_or_default() == oheap {
                let ctid = crate::track::sift_col_track_ctid(orig_r.as_ptr());
                let trigs = sift_rs_col_hear_find(orig_r, ctid)?;
                let h = sift_rs_col_hear_read(oheap, orig_r, &trigs)?;
                if h[0].ok && h[1].ok {
                    witness[0] = h[0].witness;
                    witness[1] = h[1].witness;
                }
            }
            Ok(())
        })();
        relation_close(orig_r.as_ptr(), ACCESS_SHARE_LOCK);
        res
    }
}
pub(super) fn trk_can_reuse_origin(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    let ctid = unsafe { crate::track::sift_col_track_ctid(index.as_ptr()) };
    Ok(sift_rs_col_swap_origin_evidence(heap, index, ctid)?.is_some_and(|orig| {
        orig.in_service && orig.whole && !orig.tracks_addresses && orig.ctid == ctid && orig.per_event_shape
    }))
}
pub(super) fn trk_install_triggers(heap: &HostRel, index: &HostRel, concurrent: bool) -> Result<bool, SiftError> {
    let idx_p = index.as_ptr();
    unsafe {
        let may = sift_rs_col_hear_may_make(heap, index, concurrent)?;
        pg::run(|eb| pg::raw::track_gate(1, eb))?;
        if !may {
            let fc =
                sift_pg_base::pg::pg_try_call(|| crate::build::pg::choices_par::sift_col_final_name(idx_p.cast()))?;
            let fname = sift_pg_base::cstr::cstr_lossy(fc as *const c_char);
            let rc = sift_pg_base::pg::pg_try_call(|| crate::build::pg::choices_par::sift_col_index_ref(idx_p.cast()))?;
            let iref = sift_pg_base::cstr::cstr_lossy(rc as *const c_char);
            let qc = pg::run(|eb| pg::raw::quote_literal_cstr(idx_p.cast(), eb))?;
            let rk = sift_pg_base::cstr::cstr_lossy(qc as *const c_char);
            let msg = format!(
                "sift_col index \"{fname}\": its track_changes triggers were not made, so its log is not complete"
            );
            let hint = format!("ALTER INDEX {iref} SET (track_changes = 'off'), then SET (track_changes = {rk})");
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
            let heapoid = heap.oid();
            let ctid = crate::track::sift_col_track_ctid(idx_p);
            for tbl in collect_hear_tables(heapoid, ctid)? {
                host_result!(sift_rs_col_drain_writers(tbl, SHARE_ROW_EXCLUSIVE_LOCK))?;
            }
        }
        sift_rs_col_hear_drop_all(index)?;
        sift_rs_col_hear_create(heap, index)?;
        pg::run(|eb| pg::raw::command_counter_increment(eb))?;
        if concurrent {
            let ric = sift_pg_base::pg::pg_try_call(|| {
                u64::from(sift_pg_col::track::swap::sift_col_ric_origin(idx_p.cast()))
            })? as u32;
            if oid_is_valid(ric) {
                sift_rs_col_hear_defer_swap(ric, index)?;
            }
        }
        Ok(true)
    }
}
fn trk_index_notice(index: &HostRel, msg_tail: &str, hint_tail: impl FnOnce(&str) -> String) -> Result<(), SiftError> {
    let idx_p = index.as_ptr();
    let (fname, iref) = unsafe {
        let fc = sift_pg_base::pg::pg_try_call(|| crate::build::pg::choices_par::sift_col_final_name(idx_p.cast()))?;
        let rc = sift_pg_base::pg::pg_try_call(|| crate::build::pg::choices_par::sift_col_index_ref(idx_p.cast()))?;
        (sift_pg_base::cstr::cstr_lossy(fc as *const c_char), sift_pg_base::cstr::cstr_lossy(rc as *const c_char))
    };
    let msg = format!("sift_col index \"{fname}\": {msg_tail}");
    let hint = hint_tail(&iref);
    ereport_b2(PG_NOTICE, 0, &msg, None, Some(&hint))
}
pub(super) fn trk_notice_concurrent_incomplete(index: &HostRel) -> Result<(), SiftError> {
    trk_index_notice(index, "track_changes log is not complete after a concurrent build", |iref| {
        format!("The next VACUUM completes the log; REINDEX INDEX {iref} without CONCURRENTLY does it now.")
    })
}
pub(super) fn trk_notice_ctid_queue(index: &HostRel) -> Result<(), SiftError> {
    trk_index_notice(index, "track_changes = ctid queues about 42 bytes a changed row", |iref| {
        format!("Before a huge UPDATE or DELETE: ALTER INDEX {iref} SET (track_changes = 'off'), then 'ctid' again.")
    })
}
pub(super) fn trk_request_rearm(index: &HostRel) -> Result<(), SiftError> {
    if !trk_async_maint_ok(index) {
        return Ok(());
    }
    unsafe { pg::run(|eb| pg::raw::maint_enqueue_here(index.as_ptr().cast(), eb)) }
}
pub(super) fn trk_rearm_if_missing(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    if !(trk_index_ready(index) && trk_index_is_valid(index)) {
        return Ok(false);
    }
    let (_, plan) = hear_find_and_plan(index, heap)?;
    Ok(!plan.bad && !plan.make.is_empty() && plan.enable.is_empty())
}
fn hear_find_and_plan(index: &HostRel, heap: &HostRel) -> Result<(bool, HearPlan), SiftError> {
    let ctid = unsafe { crate::track::sift_col_track_ctid(index.as_ptr()) };
    let trigs = sift_rs_col_hear_find(index, ctid)?;
    Ok((!trigs.is_empty(), sift_rs_col_hear_plan(heap, index, &trigs)?))
}
pub(super) fn trk_rearmable(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    let (has_trigs, plan) = hear_find_and_plan(index, heap)?;
    if !has_trigs {
        if trk_index_ready(index)
            && unsafe { crate::track::sift_col_track_on(index.as_ptr()) }
            && trk_check_rowkey_valid(heap, index)?
        {
            return Ok(trk_track_deaf(heap)?.is_none());
        }
        return Ok(false);
    }
    let empty = plan.make.is_empty() && plan.enable.is_empty() && plan.drop.is_empty();
    Ok(!plan.bad && !empty)
}
pub(super) fn trk_rearm_apply(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    let (_, plan) = hear_find_and_plan(index, heap)?;
    sift_rs_col_hear_apply(heap, index, &plan)
}
