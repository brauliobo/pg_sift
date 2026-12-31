pub(super) use crate::abi::consts::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INSUFFICIENT_PRIVILEGE, PG_NOTICE,
    ROW_EXCLUSIVE_LOCK, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
};
pub(super) use crate::abi::consts_shared::PG_ERROR;
use crate::col::pg_prim::{
    sift_cpg_cur_cid, sift_cpg_cur_xid, sift_cpg_now_ts, sift_cpg_rel_close, sift_cpg_rel_indrelid, sift_cpg_rel_kind,
    sift_cpg_rel_nblocks, sift_cpg_rel_oid, sift_cpg_tomb_append, sift_cpg_tomb_set_chan, sift_cpg_xid_state,
};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
use crate::col::track::hear::{
    sift_rs_col_hear_create, sift_rs_col_hear_drop_all, sift_rs_col_hear_find, sift_rs_col_hear_plan,
    sift_rs_col_hear_read, sift_rs_col_hear_tables,
};
use crate::col::track::swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make, sift_rs_col_swap_origin_evidence,
    sift_rs_col_track_deaf,
};
use crate::common::host_out;
use crate::leaf::pg;
pub(super) use crate::store::host::SIFT_TOMB_LOCK_BLKNO;
use crate::table::col_am::lock::sift_rs_col_drain_writers;
use crate::track::{HearC, INVALID_OID, SIFT_TOMB_DELETE, SiftTombChanC, oid_is_valid};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostF1Log, HostRel};
pub(crate) use sift_f1_store::track_transaction_hooks_records::OrphanDbSlotC;
pub(super) use sift_f1_store::track_transaction_hooks_records::{
    ORPHAN_CLAIM_LEASE_US, ORPHAN_PENDING_XIDS, OrphanShmC,
};
use sift_host::SiftError;
use sift_pg_base::host_result;
use std::ffi::CString;
pub(super) const ERRCODE_TRIGGER_PROTOCOL: u32 = crate::abi::consts::ERRCODE_TRIGGER_VIOLATED;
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
        Self { make: ptr::null_mut(), enable: ptr::null_mut(), drop: ptr::null_mut(), bad: false }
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
    Ok(unsafe { pg::run(|eb| pg::raw::col_stmt_cid(eb))? } as u32)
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
    unsafe { pg::relam(rel.as_ptr()) != 0 }
}
#[inline]
pub(super) fn trk_index_is_valid(index: &HostRel) -> bool {
    unsafe { pg::indisvalid(index.as_ptr().cast()) != 0 }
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
    unsafe { sift_cpg_now_ts() }
}
#[inline]
pub(super) fn sift_r3_trk_naptime_ms() -> i32 {
    unsafe { pg::trk_naptime_ms() as i32 }
}
#[inline]
pub(super) fn trk_async_maint_ok(index: &HostRel) -> bool {
    unsafe { pg::is_parallel_worker(index.as_ptr().cast()) != 0 }
}
#[inline]
pub(super) fn trk_track_deaf(heap: &HostRel) -> Result<*const c_char, SiftError> {
    let mut why = ptr::null();
    unsafe { sift_rs_col_track_deaf(heap, &mut why)? };
    Ok(why)
}
pub(super) fn trk_track_deaf_msg(heap: &HostRel) -> Result<Option<String>, SiftError> {
    let why = trk_track_deaf(heap)?;
    if why.is_null() {
        return Ok(None);
    }
    Ok(Some(unsafe { CStr::from_ptr(why) }.to_string_lossy().into_owned()))
}
pub(super) fn trk_check_rowkey_valid(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    Ok(unsafe { pg::run(|eb| pg::raw::track_info(index.as_ptr().cast(), heap.as_ptr(), eb))? } != 0)
}
pub(super) fn trk_log_get(
    index: &HostRel,
    header_only: bool,
) -> Result<Option<(*mut HostF1Log, SiftTombChanC)>, SiftError> {
    let log = unsafe { pg::run(|eb| pg::raw::col_log_header(header_only, index.as_ptr().cast(), eb))? };
    let Some(log_r) = (unsafe { log.as_ref() }) else {
        return Ok(None);
    };
    Ok(Some((log, trk_log_read_chan(log_r))))
}
#[inline]
pub(super) fn trk_log_set_chan(index: &HostRel, log: &HostF1Log, chan: &SiftTombChanC) -> Result<(), SiftError> {
    unsafe { host_result!(sift_cpg_tomb_set_chan(index.as_ptr(), log.as_ptr().cast(), ptr::from_ref(chan).cast())) }
}
pub(super) fn trk_log_read_chan(log: &HostF1Log) -> SiftTombChanC {
    let mut chan = SiftTombChanC::default();
    unsafe { pg::dvecs(log.as_ptr(), (&raw mut chan).cast()) };
    chan
}
pub(super) fn trk_hear_channel(heap: &HostRel, index: &HostRel) -> Result<[HearC; 2], SiftError> {
    let mut out_h = [HearC::default(); 2];
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index.as_ptr());
        let trigs = host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_find(index, ctid, o, eb))?;
        let heapoid = sift_cpg_rel_oid(heap.as_ptr());
        host_result!(sift_rs_col_hear_read(heapoid, index, trigs, out_h.as_mut_ptr().cast()))?;
    }
    Ok(out_h)
}
pub(super) fn trk_baseline(index: &HostRel, heap: &HostRel, log: &HostF1Log) -> Result<(), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::track_wait(eb))?;
        let nblocks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(heap.as_ptr(), o, eb))?;
        let xid = host_out(0u32, |o, eb| sift_cpg_cur_xid(o, eb))?;
        let cid = host_out(0u32, |o, eb| sift_cpg_cur_cid(true, o, eb))?;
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
                        index.as_ptr(),
                        log.as_ptr().cast(),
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
pub(super) fn trk_repack_witness(heap: &HostRel, index: &HostRel, witness: &mut [u32; 2]) -> Result<(), SiftError> {
    unsafe {
        let oheap =
            host_out(INVALID_OID, |o, eb| crate::root::rowkey::sift_rs_col_repack_origin(heap.as_ptr(), o, eb))?;
        let oindex =
            host_out(INVALID_OID, |o, eb| crate::root::rowkey::sift_rs_col_repack_origin(index.as_ptr(), o, eb))?;
        if !oid_is_valid(oheap) || !oid_is_valid(oindex) {
            return Ok(());
        }
        let orig = pg::run(|eb| pg::raw::try_relation_open(u64::from(oindex), i64::from(ACCESS_SHARE_LOCK), eb))?;
        let Some(orig_r) = orig.cast::<HostRel>().as_ref() else {
            return Ok(());
        };
        let res = (|| -> Result<(), SiftError> {
            if sift_cpg_rel_kind(orig_r.as_ptr()) as u8 == b'i' && sift_cpg_rel_indrelid(orig_r.as_ptr()) == oheap {
                let ctid = crate::track::sift_col_track_ctid(orig_r.as_ptr());
                let trigs = host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_find(orig_r, ctid, o, eb))?;
                let mut h = [HearC::default(); 2];
                host_result!(sift_rs_col_hear_read(oheap, orig_r, trigs, h.as_mut_ptr().cast()))?;
                if h[0].ok && h[1].ok {
                    witness[0] = h[0].witness;
                    witness[1] = h[1].witness;
                }
            }
            Ok(())
        })();
        sift_cpg_rel_close(orig_r.as_ptr(), ACCESS_SHARE_LOCK);
        res
    }
}
pub(super) fn trk_can_reuse_origin(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    let mut orig = SwapOriginC::default();
    let mut got = false;
    let ctid = unsafe {
        let ctid = crate::track::sift_col_track_ctid(index.as_ptr());
        sift_rs_col_swap_origin_evidence(heap, index, ctid, (&raw mut orig).cast(), &mut got)?;
        ctid
    };
    Ok(got && orig.in_service && orig.whole && !orig.tracks_addresses && orig.ctid == ctid && orig.per_event_shape)
}
pub(super) fn trk_install_triggers(heap: &HostRel, index: &HostRel, concurrent: bool) -> Result<bool, SiftError> {
    let idx_p = index.as_ptr();
    unsafe {
        let mut may = false;
        sift_rs_col_hear_may_make(heap, index, concurrent, &mut may)?;
        pg::run(|eb| pg::raw::track_gate(1, eb))?;
        if !may {
            let fc = pg::run(|eb| pg::raw::col_final_name(idx_p.cast(), eb))?;
            let fname = sift_pg_base::cstr::cstr_lossy(fc as *const c_char);
            let rc = pg::run(|eb| pg::raw::col_index_ref(idx_p.cast(), eb))?;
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
            let heapoid = sift_cpg_rel_oid(heap.as_ptr());
            let ctid = crate::track::sift_col_track_ctid(idx_p);
            let tbls = host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_tables(heapoid, ctid, o, eb))?;
            for tbl in sift_pg_base::pg::list_oids(tbls.cast()) {
                host_result!(sift_rs_col_drain_writers(tbl, SHARE_ROW_EXCLUSIVE_LOCK))?;
            }
        }
        sift_rs_col_hear_drop_all(index)?;
        sift_rs_col_hear_create(heap, index)?;
        pg::run(|eb| pg::raw::command_counter_increment(eb))?;
        if concurrent {
            let ric = pg::run(|eb| pg::raw::col_ric_origin(idx_p.cast(), eb))? as u32;
            if oid_is_valid(ric) {
                sift_rs_col_hear_defer_swap(ric, idx_p.cast())?;
            }
        }
        Ok(true)
    }
}
fn trk_index_notice(index: &HostRel, msg_tail: &str, hint_tail: impl FnOnce(&str) -> String) -> Result<(), SiftError> {
    let idx_p = index.as_ptr();
    let (fname, iref) = unsafe {
        let fc = pg::run(|eb| pg::raw::col_final_name(idx_p.cast(), eb))?;
        let rc = pg::run(|eb| pg::raw::col_index_ref(idx_p.cast(), eb))?;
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
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index.as_ptr());
        let trigs = host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_find(index, ctid, o, eb))?;
        let mut plan = HearPlanC::default();
        let res = host_result!(sift_rs_col_hear_plan(heap, index, trigs, (&raw mut plan).cast()));
        let _ = pg::run(|eb| pg::raw::list_free_deep(trigs.cast(), eb));
        res?;
        Ok(!plan.bad && !plan.make.is_null() && plan.enable.is_null())
    }
}
fn hear_find_and_plan(index: &HostRel, heap: &HostRel) -> Result<(bool, HearPlanC), SiftError> {
    unsafe {
        let ctid = crate::track::sift_col_track_ctid(index.as_ptr());
        let trigs = host_out(ptr::null_mut(), |o, eb| sift_rs_col_hear_find(index, ctid, o, eb))?;
        let mut plan = HearPlanC::default();
        host_result!(sift_rs_col_hear_plan(heap, index, trigs, (&raw mut plan).cast()))?;
        Ok((!trigs.is_null(), plan))
    }
}
pub(super) fn trk_rearmable(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    let (has_trigs, plan) = hear_find_and_plan(index, heap)?;
    if !has_trigs {
        if trk_index_ready(index)
            && unsafe { crate::track::sift_col_track_on(index.as_ptr()) }
            && trk_check_rowkey_valid(heap, index)?
        {
            return Ok(trk_track_deaf(heap)?.is_null());
        }
        return Ok(false);
    }
    let empty = plan.make.is_null() && plan.enable.is_null() && plan.drop.is_null();
    Ok(!plan.bad && !empty)
}
pub(super) fn trk_rearm_apply(index: &HostRel, heap: &HostRel) -> Result<bool, SiftError> {
    let (_, plan) = hear_find_and_plan(index, heap)?;
    host_out(false, |o, eb| unsafe { sift_rs_col_hear_apply(heap, index, (&raw const plan).cast(), o, eb) })
}
