//! Rust orchestration for Format 1 change-tracking, DV batching, trigger rows,
//! orphan worker/SHM, and direct C-ABI exports (replacing `f1_pg_track.c` and
//! `f1_pg_track_drop.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_encode;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_arg_oid, sift_cpg_cur_cid, sift_cpg_cur_xid, sift_cpg_dir_free,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_lock_page, sift_cpg_mem_budget,
    sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid,
    sift_cpg_rel_kind, sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_rel_open, sift_cpg_result_row, sift_cpg_table_close, sift_cpg_table_open,
    sift_cpg_tomb_append, sift_cpg_tomb_find_seg, sift_cpg_tomb_set_chan, sift_cpg_unlock_page,
    sift_cpg_xid_state,
};
use crate::r3_col_ffi::track_hear::{
    sift_rs_col_hear_all_ok, sift_rs_col_hear_create, sift_rs_col_hear_drop_all,
    sift_rs_col_hear_find, sift_rs_col_hear_plan, sift_rs_col_hear_read, sift_rs_col_hear_tables,
    sift_rs_col_hear_witness,
};
use crate::r3_col_ffi::track_swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make,
    sift_rs_col_hear_remove, sift_rs_col_swap_origin_evidence, sift_rs_col_track_deaf,
    sift_rs_col_track_function, sift_rs_col_track_legacy_trigger_index,
    sift_rs_col_track_trigger_index,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::leaf_b1::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q, pg_sqlstate};
use crate::r3_f1_bm_ffi::track::dv::DvCutInitC;
use crate::r3_f1_bm_ffi::track::{
    HearC, INVALID_OID, SIFT_TOMB_CURRENT, SIFT_TOMB_DELETE, SiftTombC, SiftTombChanC,
    TrackSegInfoC, TrackTriggerC, oid_is_valid, xid_is_normal, xid_is_valid,
};
use crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot;
use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_dir_reload;
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_drain_writers;

pub(super) use crate::abi::consts::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, ERRCODE_FEATURE_NOT_SUPPORTED,
    ERRCODE_INSUFFICIENT_PRIVILEGE, PG_NOTICE, ROW_EXCLUSIVE_LOCK, SHARE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK,
};
pub(super) use crate::col::track::hear::SHARE_ROW_EXCLUSIVE_LOCK;
pub(super) use crate::r3_f1_ct_ffi::f1_host::SIFT_TOMB_LOCK_BLKNO;
pub(super) use crate::sys::crt::entry_pg_ops::PG_ERROR;
pub(super) const ORPHAN_SHM_SLOTS: usize = 64;
pub(super) const ORPHAN_PENDING_XIDS: usize = 8;
pub(super) const ORPHAN_CLAIM_LEASE_US: i64 = 30 * 1_000_000;
pub(super) const ERRCODE_TRIGGER_PROTOCOL: u32 = crate::abi::consts::ERRCODE_TRIGGER_VIOLATED;

#[repr(C)]
pub(super) struct OrphanDbSlotC {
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
    pub(crate) make: *mut c_void,
    pub(crate) enable: *mut c_void,
    pub(crate) drop: *mut c_void,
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
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let m = CString::new(msg).unwrap_or_default();
    let d = detail.and_then(|s| CString::new(s).ok());
    let h = hint.and_then(|s| CString::new(s).ok());
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = i64::from(errcode);
    c.i[2] = i64::from(elevel);
    c.p[0] = m.as_ptr().cast_mut().cast();
    c.p[1] = d
        .as_ref()
        .map_or(ptr::null_mut(), |x| x.as_ptr().cast_mut().cast());
    c.p[2] = h
        .as_ref()
        .map_or(ptr::null_mut(), |x| x.as_ptr().cast_mut().cast());
    // SAFETY: guarded in `sift_f1b2_op`.
    unsafe { b2_op(161, &mut c, eb) }
}

// =========================================================================
// `sift_r3_trk_*` drop-in replacements (replacing `f1_pg_track.c`)
// =========================================================================

pub(crate) unsafe fn sift_r3_trk_current_xid(out: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: direct `col_pg_prim` call.
    unsafe { sift_cpg_cur_xid(out, eb) }
}

pub(crate) unsafe fn sift_r3_trk_stmt_cid(out: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    let st = unsafe { b2_op(32, &mut c, eb) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_xid_is_current(xid: u32) -> bool {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(xid);
    unsafe { b2_q(9, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_xid_state(
    xid: u32,
    out: *mut c_int,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct `col_pg_prim` call.
    unsafe { *out = sift_cpg_xid_state(xid) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_recovery_in_progress() -> bool {
    let mut c = CpgCall::default();
    unsafe { b2_q(1, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_is_heap_am(rel: *mut c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    unsafe { b2_q(2, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_rel_is_temp(rel: *mut c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    unsafe { b2_q(3, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_rel_nblocks(
    rel: *mut c_void,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct `col_pg_prim` call.
    unsafe { sift_cpg_rel_nblocks(rel, out, eb) }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_index_is_valid(index: *mut c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = index;
    unsafe { b2_q(4, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_index_ready(index: *mut c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = index;
    unsafe { b2_q(5, &mut c) != 0 }
}

pub(crate) unsafe fn sift_r3_trk_index_get_relation(
    indexoid: u32,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(indexoid);
    c.b[0] = false;
    let st = unsafe { b2_op(73, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_now_us() -> i64 {
    unsafe { sift_cpg_now_ts() }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_naptime_ms() -> i32 {
    let mut c = CpgCall::default();
    unsafe { b2_q(7, &mut c) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_async_maint_ok(index: *mut c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = index;
    unsafe { b2_q(8, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_track_deaf(
    heap: *mut c_void,
    out_why: *mut *const c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_col_track_deaf`.
    unsafe { sift_rs_col_track_deaf(heap, out_why, eb) }
}

pub(crate) unsafe fn sift_r3_trk_check_rowkey_valid(
    heap: *mut c_void,
    index: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = heap;
    let st = unsafe { b2_op(119, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_ok = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_trk_log_get(
    index: *mut c_void,
    header_only: bool,
    out_log: *mut *mut c_void,
    out_chan: *mut SiftTombChanC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.b[0] = header_only;
    let st = unsafe { b2_op(10, &mut c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let log = c.u[0] as usize as *mut c_void;
    unsafe {
        *out_log = log;
        if log.is_null() {
            *out_chan = SiftTombChanC::default();
        } else {
            sift_r3_trk_log_read_chan(log, out_chan);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_trk_log_create(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    unsafe { b2_op(11, &mut c, eb) }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_log_set_chan(
    index: *mut c_void,
    log: *mut c_void,
    chan: *const SiftTombChanC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_tomb_set_chan(index, log, chan.cast(), eb) }
}

pub(crate) unsafe fn sift_r3_trk_log_read_chan(log: *const c_void, out_chan: *mut SiftTombChanC) {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = log.cast_mut();
    c.p[1] = out_chan.cast();
    unsafe { b2_q(23, &mut c) };
}

pub(crate) unsafe fn sift_r3_trk_hear_channel(
    heap: *mut c_void,
    index: *mut c_void,
    out_h: *mut HearC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(index) };
    let mut trigs = ptr::null_mut();
    let st = unsafe { sift_rs_col_hear_find(index, ctid, &mut trigs, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heapoid = unsafe { sift_cpg_rel_oid(heap) };
    unsafe { sift_rs_col_hear_read(heapoid, index, trigs, out_h.cast(), eb) }
}

pub(crate) unsafe fn sift_r3_trk_baseline(
    index: *mut c_void,
    heap: *mut c_void,
    log: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tc = CpgCall::default();
    tc.i[1] = 10;
    let st = unsafe { b2_op(116, &mut tc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut nblocks = 0u32;
    let st = unsafe { sift_cpg_rel_nblocks(heap, &mut nblocks, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut xid = 0u32;
    let st = unsafe { sift_cpg_cur_xid(&mut xid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cid = 0u32;
    let st = unsafe { sift_cpg_cur_cid(true, &mut cid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut vmbuf: i64 = 0;
    let mut offs = [0u16; 300];
    let mut out_st = SiftStatus::Ok;
    for blk in 0..nblocks {
        let mut c = CpgCall::default();
        c.p[0] = heap;
        c.p[1] = offs.as_mut_ptr().cast();
        c.i[1] = vmbuf;
        c.u[0] = u64::from(blk);
        let st = unsafe { b2_op(142, &mut c, eb) };
        vmbuf = c.i[1];
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let n = c.u[0] as usize;
        for &off in &offs[..n] {
            let key = (u64::from(blk) << 16) | u64::from(off);
            let st = unsafe {
                sift_cpg_tomb_append(index, log, key, xid, cid, SIFT_TOMB_DELETE as u8, 0, 0, eb)
            };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
        }
        if out_st != SiftStatus::Ok {
            break;
        }
    }
    if vmbuf != 0 {
        let mut rc = CpgCall::default();
        rc.i[1] = vmbuf;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b2_op(111, &mut rc, &mut eb2) };
    }
    out_st
}

pub(crate) unsafe fn sift_r3_trk_repack_witness(
    heap: *mut c_void,
    index: *mut c_void,
    witness: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut oheap, mut oindex) = (INVALID_OID, INVALID_OID);
    let st = unsafe {
        crate::r3_f1_bm_ffi::root::rowkey::sift_rs_col_repack_origin(heap, &mut oheap, eb)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        crate::r3_f1_bm_ffi::root::rowkey::sift_rs_col_repack_origin(index, &mut oindex, eb)
    };
    if st != SiftStatus::Ok || !oid_is_valid(oheap) || !oid_is_valid(oindex) {
        return st;
    }
    let mut oc = CpgCall::default();
    oc.u[0] = u64::from(oindex);
    oc.i[1] = i64::from(ACCESS_SHARE_LOCK);
    let st = unsafe { b2_op(72, &mut oc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let orig = oc.u[0] as usize as *mut c_void;
    if orig.is_null() {
        return SiftStatus::Ok;
    }
    let mut out_st = SiftStatus::Ok;
    let rk = unsafe { sift_cpg_rel_kind(orig) } as u8;
    if rk == b'i' && unsafe { sift_cpg_rel_indrelid(orig) } == oheap {
        let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(orig) };
        let mut trigs = ptr::null_mut();
        let st = unsafe { sift_rs_col_hear_find(orig, ctid, &mut trigs, eb) };
        if st != SiftStatus::Ok {
            out_st = st;
        } else {
            let mut h = [HearC::default(); 2];
            let st =
                unsafe { sift_rs_col_hear_read(oheap, orig, trigs, h.as_mut_ptr().cast(), eb) };
            if st != SiftStatus::Ok {
                out_st = st;
            } else if h[0].ok && h[1].ok {
                unsafe {
                    *witness = h[0].witness;
                    *witness.add(1) = h[1].witness;
                }
            }
        }
    }
    unsafe { sift_cpg_rel_close(orig, ACCESS_SHARE_LOCK) };
    out_st
}

pub(crate) unsafe fn sift_r3_trk_can_reuse_origin(
    heap: *mut c_void,
    index: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(index) };
    let mut orig = SwapOriginC::default();
    let mut got = false;
    let st = unsafe {
        sift_rs_col_swap_origin_evidence(heap, index, ctid, (&raw mut orig).cast(), &mut got, eb)
    };
    if st == SiftStatus::Ok {
        unsafe {
            *out_ok = got
                && orig.in_service
                && orig.whole
                && !orig.tracks_addresses
                && orig.ctid == ctid
                && orig.per_event_shape;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_trk_install_triggers(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
    out_made: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut may = false;
    let st = unsafe { sift_rs_col_hear_may_make(heap, index, concurrent, &mut may, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut tc = CpgCall::default();
    tc.i[1] = 7;
    tc.i[2] = 1;
    let st = unsafe { b2_op(116, &mut tc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !may {
        let mut fc = CpgCall::default();
        fc.p[0] = index;
        let _ = unsafe { b2_op(94, &mut fc, eb) };
        let fname = unsafe { CStr::from_ptr(fc.u[0] as usize as *const c_char) }.to_string_lossy();
        let mut rc = CpgCall::default();
        rc.p[0] = index;
        let _ = unsafe { b2_op(93, &mut rc, eb) };
        let iref = unsafe { CStr::from_ptr(rc.u[0] as usize as *const c_char) }.to_string_lossy();
        let mut qc = CpgCall::default();
        qc.p[0] = index;
        let _ = unsafe { b2_op(126, &mut qc, eb) };
        let rk = unsafe { CStr::from_ptr(qc.u[0] as usize as *const c_char) }.to_string_lossy();
        let msg = format!(
            "sift_col index \"{fname}\": its track_changes triggers were not made, so its log is not complete"
        );
        let hint = format!(
            "ALTER INDEX {iref} SET (track_changes = 'off'), then SET (track_changes = {rk})"
        );
        let st = unsafe {
            ereport_b2(
                PG_NOTICE,
                0,
                &msg,
                Some(
                    "Another statement holds the table, or a table above it, and a REINDEX does not wait for it. The maintenance worker makes missing triggers; ALTER INDEX makes any other.",
                ),
                Some(&hint),
                eb,
            )
        };
        if st == SiftStatus::Ok {
            unsafe { *out_made = false };
        }
        return st;
    }
    if concurrent {
        let heapoid = unsafe { sift_cpg_rel_oid(heap) };
        let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(index) };
        let mut tbls = ptr::null_mut();
        let st = unsafe { sift_rs_col_hear_tables(heapoid, ctid, &mut tbls, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let n = if tbls.is_null() {
            0
        } else {
            unsafe { *(tbls.cast::<u8>().add(4).cast::<c_int>()) }
        };
        let cells = if tbls.is_null() {
            ptr::null()
        } else {
            unsafe { *(tbls.cast::<u8>().add(16).cast::<*const u64>()) }
        };
        for i in 0..(n.max(0) as usize) {
            let tbl = unsafe { *cells.add(i) } as u32;
            let st = unsafe { sift_rs_col_drain_writers(tbl, SHARE_ROW_EXCLUSIVE_LOCK, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let st = unsafe { sift_rs_col_hear_drop_all(index, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { sift_rs_col_hear_create(heap, index, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cc = CpgCall::default();
    let st = unsafe { b2_op(65, &mut cc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if concurrent {
        let mut rc = CpgCall::default();
        rc.p[0] = index;
        let st = unsafe { b2_op(125, &mut rc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let ric = rc.u[0] as u32;
        if oid_is_valid(ric) {
            let st = unsafe { sift_rs_col_hear_defer_swap(ric, index, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    unsafe { *out_made = true };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_trk_notice_concurrent_incomplete(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fc = CpgCall::default();
    fc.p[0] = index;
    let st = unsafe { b2_op(94, &mut fc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut rc = CpgCall::default();
    rc.p[0] = index;
    let st = unsafe { b2_op(93, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let fname = unsafe { CStr::from_ptr(fc.u[0] as usize as *const c_char) }.to_string_lossy();
    let iref = unsafe { CStr::from_ptr(rc.u[0] as usize as *const c_char) }.to_string_lossy();
    let msg = format!(
        "sift_col index \"{fname}\": track_changes log is not complete after a concurrent build"
    );
    let hint = format!(
        "The next VACUUM completes the log; REINDEX INDEX {iref} without CONCURRENTLY does it now."
    );
    unsafe { ereport_b2(PG_NOTICE, 0, &msg, None, Some(&hint), eb) }
}

pub(crate) unsafe fn sift_r3_trk_notice_ctid_queue(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fc = CpgCall::default();
    fc.p[0] = index;
    let st = unsafe { b2_op(94, &mut fc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut rc = CpgCall::default();
    rc.p[0] = index;
    let st = unsafe { b2_op(93, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let fname = unsafe { CStr::from_ptr(fc.u[0] as usize as *const c_char) }.to_string_lossy();
    let iref = unsafe { CStr::from_ptr(rc.u[0] as usize as *const c_char) }.to_string_lossy();
    let msg = format!(
        "sift_col index \"{fname}\": track_changes = ctid queues about 42 bytes a changed row"
    );
    let hint = format!(
        "Before a huge UPDATE or DELETE: ALTER INDEX {iref} SET (track_changes = 'off'), then 'ctid' again."
    );
    unsafe { ereport_b2(PG_NOTICE, 0, &msg, None, Some(&hint), eb) }
}

pub(crate) unsafe fn sift_r3_trk_request_rearm(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if !unsafe { sift_r3_trk_async_maint_ok(index) } {
        return SiftStatus::Ok;
    }
    let mut c = CpgCall::default();
    c.p[0] = index;
    unsafe { b2_op(49, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_trk_rearm_if_missing(
    index: *mut c_void,
    heap: *mut c_void,
    out_needed: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if !unsafe { sift_r3_trk_index_ready(index) && sift_r3_trk_index_is_valid(index) } {
        unsafe { *out_needed = false };
        return SiftStatus::Ok;
    }
    let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(index) };
    let mut trigs = ptr::null_mut();
    let st = unsafe { sift_rs_col_hear_find(index, ctid, &mut trigs, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut plan = HearPlanC::default();
    let st = unsafe { sift_rs_col_hear_plan(heap, index, trigs, (&raw mut plan).cast(), eb) };
    let mut fc = CpgCall::default();
    fc.p[0] = trigs;
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { b2_op(127, &mut fc, &mut eb2) };
    if st == SiftStatus::Ok {
        unsafe { *out_needed = !plan.bad && !plan.make.is_null() && plan.enable.is_null() };
    }
    st
}

pub(crate) unsafe fn sift_r3_trk_rearmable(
    index: *mut c_void,
    heap: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(index) };
    let mut trigs = ptr::null_mut();
    let st = unsafe { sift_rs_col_hear_find(index, ctid, &mut trigs, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut plan = HearPlanC::default();
    let st = unsafe { sift_rs_col_hear_plan(heap, index, trigs, (&raw mut plan).cast(), eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if trigs.is_null() {
        let mut rk_ok = false;
        let mut why: *const c_char = ptr::null();
        if unsafe {
            sift_r3_trk_index_ready(index) && crate::r3_f1_bm_ffi::track::sift_col_track_on(index)
        } {
            let st = unsafe { sift_r3_trk_check_rowkey_valid(heap, index, &mut rk_ok, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if rk_ok {
                let st = unsafe { sift_r3_trk_track_deaf(heap, &mut why, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            } else {
                why = c"".as_ptr();
            }
        }
        unsafe { *out_ok = rk_ok && why.is_null() };
    } else {
        let empty = plan.make.is_null() && plan.enable.is_null() && plan.drop.is_null();
        unsafe { *out_ok = !plan.bad && !empty };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_trk_rearm_apply(
    index: *mut c_void,
    heap: *mut c_void,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let ctid = unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(index) };
    let mut trigs = ptr::null_mut();
    let st = unsafe { sift_rs_col_hear_find(index, ctid, &mut trigs, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut plan = HearPlanC::default();
    let st = unsafe { sift_rs_col_hear_plan(heap, index, trigs, (&raw mut plan).cast(), eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_rs_col_hear_apply(heap, index, (&raw const plan).cast(), out_ok, eb) }
}

pub(crate) use super::b2_drop::*;
pub(crate) use super::b2_drop_worker::*;
pub(crate) use super::b2_dv_rows::*;
