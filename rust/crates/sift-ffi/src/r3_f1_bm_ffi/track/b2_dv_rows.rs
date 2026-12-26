#![allow(unused_imports, dead_code)]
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

use super::b2_trk::*;

pub(crate) unsafe fn sift_r3_trk_rechain_rel(relid: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut tbls = [0u32; 512];
    let mut lc = CpgCall::default();
    lc.b[0] = false;
    lc.u[0] = u64::from(relid);
    lc.p[1] = tbls.as_mut_ptr().cast();
    lc.i[1] = tbls.len() as i64;
    let st = unsafe { b2_op(143, &mut lc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let nt = lc.u[0] as usize;
    for &tbl in &tbls[..nt] {
        let mut oc = CpgCall::default();
        oc.u[0] = u64::from(tbl);
        oc.i[1] = i64::from(ACCESS_SHARE_LOCK);
        let st = unsafe { b2_op(72, &mut oc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let heap = oc.u[0] as usize as *mut c_void;
        if heap.is_null() {
            continue;
        }
        let mut out_st = SiftStatus::Ok;
        if unsafe { sift_cpg_rel_kind(heap) } as u8 == b'r' {
            let mut idx_oids = [0u32; 256];
            let mut ilc = CpgCall::default();
            ilc.b[0] = true;
            ilc.p[0] = heap;
            ilc.p[1] = idx_oids.as_mut_ptr().cast();
            ilc.i[1] = idx_oids.len() as i64;
            let st = unsafe { b2_op(143, &mut ilc, eb) };
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                for &ioid in &idx_oids[..(ilc.u[0] as usize)] {
                    let mut idx = ptr::null_mut();
                    let st = unsafe { sift_cpg_index_open(ioid, ROW_EXCLUSIVE_LOCK, &mut idx, eb) };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    let mut qc = CpgCall::default();
                    qc.p[0] = idx;
                    unsafe { b2_q(21, &mut qc) };
                    if qc.b[1] {
                        let (mut log, mut chan) = (ptr::null_mut(), SiftTombChanC::default());
                        let st =
                            unsafe { sift_r3_trk_log_get(idx, false, &mut log, &mut chan, eb) };
                        if st != SiftStatus::Ok {
                            out_st = st;
                        } else {
                            let ctid =
                                unsafe { crate::r3_f1_bm_ffi::track::sift_col_track_ctid(idx) };
                            let mut trigs = ptr::null_mut();
                            let st = unsafe { sift_rs_col_hear_find(idx, ctid, &mut trigs, eb) };
                            if st != SiftStatus::Ok {
                                out_st = st;
                            } else {
                                let (mut w0, mut w1, mut ok0, mut ok1) = (0u32, 0u32, false, false);
                                let _ = unsafe {
                                    sift_rs_col_hear_all_ok(trigs, 0, &mut w0, &mut ok0, eb)
                                };
                                let _ = unsafe {
                                    sift_rs_col_hear_all_ok(trigs, 1, &mut w1, &mut ok1, eb)
                                };
                                let vouched = !log.is_null()
                                    && chan.flags == SIFT_TOMB_CURRENT
                                    && ok0
                                    && ok1
                                    && w0 == chan.witness[0]
                                    && w1 == chan.witness[1];
                                let mut plan = HearPlanC::default();
                                let st = unsafe {
                                    sift_rs_col_hear_plan(
                                        heap,
                                        idx,
                                        trigs,
                                        (&raw mut plan).cast(),
                                        eb,
                                    )
                                };
                                if st != SiftStatus::Ok {
                                    out_st = st;
                                } else {
                                    let mut why: *const c_char = ptr::null();
                                    let _ = unsafe { sift_r3_trk_track_deaf(heap, &mut why, eb) };
                                    let mut applied = false;
                                    let heard = why.is_null()
                                        && !plan.bad
                                        && unsafe {
                                            sift_rs_col_hear_apply(
                                                heap,
                                                idx,
                                                (&raw const plan).cast(),
                                                &mut applied,
                                                eb,
                                            ) == SiftStatus::Ok
                                                && applied
                                        };
                                    if vouched {
                                        let mut nch = SiftTombChanC::default();
                                        if heard {
                                            let mut tr2 = ptr::null_mut();
                                            let _ = unsafe {
                                                sift_rs_col_hear_find(idx, ctid, &mut tr2, eb)
                                            };
                                            nch = chan;
                                            let _ = unsafe {
                                                sift_rs_col_hear_witness(
                                                    tr2,
                                                    0,
                                                    &mut nch.witness[0],
                                                    eb,
                                                )
                                            };
                                            let _ = unsafe {
                                                sift_rs_col_hear_witness(
                                                    tr2,
                                                    1,
                                                    &mut nch.witness[1],
                                                    eb,
                                                )
                                            };
                                        }
                                        let st =
                                            unsafe { sift_r3_trk_log_set_chan(idx, log, &nch, eb) };
                                        if st != SiftStatus::Ok {
                                            out_st = st;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    unsafe { sift_cpg_index_close(idx, 0) };
                    if out_st != SiftStatus::Ok {
                        break;
                    }
                }
            }
        }
        unsafe { sift_cpg_rel_close(heap, 0) };
        if out_st != SiftStatus::Ok {
            return out_st;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_trk_reconcile_remove(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblocks = 0u32;
    let st = unsafe { sift_cpg_rel_nblocks(index, &mut nblocks, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let (mut log, mut chan) = (ptr::null_mut(), SiftTombChanC::default());
    if nblocks != 0 {
        let st = unsafe { sift_r3_trk_log_get(index, false, &mut log, &mut chan, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let st = unsafe { sift_rs_col_hear_remove(index, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !log.is_null() && chan.flags != 0 {
        let zero = SiftTombChanC::default();
        return unsafe { sift_r3_trk_log_set_chan(index, log, &zero, eb) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_trk_open_heap_briefly(
    index: *mut c_void,
    lockmode: c_int,
    what: *const c_char,
    out_heap: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = what.cast_mut().cast();
    c.i[1] = i64::from(lockmode);
    let st = unsafe { b2_op(74, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_heap = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_table_close(
    rel: *mut c_void,
    lockmode: c_int,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_close(rel, lockmode) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_index_open(
    oid: u32,
    lockmode: c_int,
    out_idx: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_index_open(oid, lockmode, out_idx, eb) }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_index_close(
    rel: *mut c_void,
    lockmode: c_int,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_index_close(rel, lockmode) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_trk_hear_has_any(
    index: *mut c_void,
    out_has: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut trigs = ptr::null_mut();
    let st = unsafe { sift_rs_col_hear_find(index, false, &mut trigs, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_has = !trigs.is_null() };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_catmemo_begin(_ring: *mut c_void) -> u64 {
    let mut c = CpgCall::default();
    unsafe { b2_q(10, &mut c) }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_catmemo_valid(_ring: *mut c_void, memo_gen: u64) -> bool {
    let mut c = CpgCall::default();
    c.u[0] = memo_gen;
    unsafe { b2_q(11, &mut c) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_trk_catmemo_slot(_ring: *mut c_void, _n: c_int) -> c_int {
    let mut c = CpgCall::default();
    unsafe { b2_q(12, &mut c) as c_int }
}

pub(crate) unsafe fn sift_r3_trk_snap_check(
    indexoid: u32,
    heapoid: u32,
    snap: *mut c_void,
    base_xid: u32,
    own: bool,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ends = false;
    let st =
        unsafe { crate::r3_f1_bm_ffi::root::am::sift_rs_col_ends_rows(heapoid, &mut ends, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if ends {
        unsafe { *out_ok = false };
        return SiftStatus::Ok;
    }
    let mut c = CpgCall::default();
    c.p[0] = snap;
    c.u[0] = u64::from(indexoid);
    c.u[2] = u64::from(base_xid);
    c.b[0] = own;
    let st = unsafe { b2_op(130, &mut c, eb) };
    if st == SiftStatus::Ok {
        let mut ok = c.u[0] != 0;
        if ok && !own {
            ok = unsafe { sift_cpg_xid_state(base_xid) } == 1;
        }
        unsafe { *out_ok = ok };
    }
    st
}

pub(crate) unsafe fn sift_r3_trk_test_hold_gate(
    gate_kind: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[1] = 7;
    c.i[2] = i64::from(gate_kind);
    unsafe { b2_op(116, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_trk_check_err(
    heap: *mut c_void,
    is_ctid: bool,
    why: *const c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = unsafe { CStr::from_ptr(sift_cpg_rel_name(heap)) }.to_string_lossy();
    let msg = if is_ctid {
        format!("track_changes: table \"{rname}\" is not a heap table")
    } else {
        format!("track_changes: table \"{rname}\" cannot be tracked")
    };
    let detail = if is_ctid {
        "track_changes = 'ctid' tombstones the heap address of a row version.".to_string()
    } else {
        let w = if why.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(why) }.to_str().unwrap_or("")
        };
        format!("{w}.")
    };
    unsafe {
        ereport_b2(
            PG_ERROR,
            ERRCODE_FEATURE_NOT_SUPPORTED,
            &msg,
            Some(&detail),
            Some(
                "WITH (track_changes = 'off') builds the index without it: reads of the index check the heap.",
            ),
            eb,
        )
    }
}

// =========================================================================
// `sift_r3_dv_*` & `sift_r3_rows_*` drop-in replacements
// =========================================================================

pub(crate) unsafe fn sift_r3_dv_init(
    index: *mut c_void,
    old_rel: *mut c_void,
    out: *mut DvCutInitC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut xid = 0u32;
    let st = unsafe { sift_cpg_cur_xid(&mut xid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cid = 0u32;
    let st = unsafe { sift_r3_trk_stmt_cid(&mut cid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = old_rel;
    let st = unsafe { b2_op(118, &mut c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let wb = unsafe { sift_cpg_mem_budget(0, 1, 1) };
    let flush_at = ((wb / 4).min(4 * 1024 * 1024) / 8).max(64) as u32;
    let mut cut_leaf = c.i[1] as c_int;
    let cut_att = c.i[2] as i16;
    if cut_leaf >= 0 && cut_att == 0 {
        cut_leaf = -1;
    }
    unsafe {
        *out = DvCutInitC {
            flush_at,
            xid,
            cid,
            cut_leaf,
            cut_att,
            cut_name: c.b[0],
            _pad: 0,
            cut_def_ptr: c.p[2],
        };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_dv_slot_cut_val(
    slot: *mut c_void,
    upto: i16,
    cut_att: i16,
    cut_def: *const c_void,
    cut_name: bool,
    out_isnull: *mut bool,
    out_val: *mut i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = slot;
    c.p[1] = cut_def.cast_mut();
    c.i[1] = i64::from(upto);
    c.i[2] = i64::from(cut_att);
    c.b[1] = cut_name;
    let st = unsafe { b2_op(131, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_isnull = c.b[0];
            if !c.b[0] {
                *out_val = c.i[0];
            }
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_dv_dir_read(
    index: *mut c_void,
    cut_leaf: c_int,
    has_val: bool,
    has_null: bool,
    lo: i64,
    hi: i64,
    out_snap: *mut *mut c_void,
    out_partial: *mut bool,
    out_segs: *mut *mut TrackSegInfoC,
    out_nsegs: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.i[1] = i64::from(cut_leaf);
    c.i[2] = lo;
    c.i[3] = hi;
    c.b[0] = has_val;
    c.b[1] = has_null;
    let st = unsafe { b2_op(132, &mut c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let snap = c.u[0] as usize as *mut c_void;
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    let partial = unsafe { (*snap.cast::<CSiftDirSnapshot>()).partial };
    let mut arr = ptr::null_mut();
    if nsegs > 0 {
        let sz = (nsegs as usize) * core::mem::size_of::<TrackSegInfoC>();
        let st = unsafe { sift_cpg_palloc(ptr::null_mut(), sz, false, &mut arr, eb) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_dir_free(snap) };
            return st;
        }
        let dst = arr.cast::<TrackSegInfoC>();
        for i in 0..(nsegs as usize) {
            let e = unsafe { &*segs.add(i) };
            unsafe {
                *dst.add(i) = TrackSegInfoC {
                    seg_gen: e.seg_gen,
                    ndocs: e.ndocs,
                    kind: e.kind,
                    format: e.format,
                    flags: e.flags,
                    has_xstamp: false,
                    _pad0: [0; 3],
                    xstamp: 0,
                    _pad1: 0,
                    entry_ptr: (e as *const SiftSegEntry).cast(),
                };
            }
        }
    }
    unsafe {
        *out_snap = snap;
        *out_partial = partial;
        *out_segs = arr.cast();
        *out_nsegs = nsegs;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_dv_dir_free(snap: *mut c_void, segs: *mut TrackSegInfoC) {
    if !segs.is_null() {
        unsafe { sift_cpg_pfree(segs.cast()) };
    }
    if !snap.is_null() {
        unsafe { sift_cpg_dir_free(snap) };
    }
}

pub(crate) unsafe fn sift_r3_dv_append_many(
    index: *mut c_void,
    log: *mut c_void,
    ents: *const SiftTombC,
    n: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = log;
    c.p[2] = ents.cast_mut().cast();
    c.i[1] = i64::from(n);
    unsafe { b2_op(20, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_dv_lock_tomb(
    index: *mut c_void,
    lock: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if lock {
        unsafe { sift_cpg_lock_page(index, SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK, eb) }
    } else {
        unsafe { sift_cpg_unlock_page(index, SIFT_TOMB_LOCK_BLKNO, SHARE_LOCK) };
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_dv_stamp_format(
    index: *mut c_void,
    log: *mut c_void,
    fmt: u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `SiftTombLog.cxt` is at offset 0, `dir` (`SiftDirSnapshot **`) is at offset 8.
    let (cxt, dir_slot) = unsafe {
        let p = log.cast::<*mut c_void>();
        (*p, *p.add(1))
    };
    let st = unsafe { sift_rs_f1_dir_reload(index, dir_slot.cast(), cxt.cast(), eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let cur_dir = unsafe { *dir_slot.cast::<*const c_void>() };
    let e = unsafe { sift_cpg_tomb_find_seg(cur_dir) };
    if !e.is_null() && unsafe { (*e).format } < fmt {
        let mut c = CpgCall::default();
        c.p[0] = index;
        c.u[0] = u64::from(fmt);
        return unsafe { b2_op(22, &mut c, eb) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_dv_encode_into(
    slots_ptr: *mut *mut SiftTombC,
    nslots: *mut u32,
    capslots: *mut u32,
    mcxt: *mut HostMemCtx,
    seg_gen: u64,
    unit: u32,
    xid: u32,
    cid: u32,
    rows: *const u32,
    nrows: u32,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_dv_encode` (allocates in `mcxt` via host alloc).
    unsafe {
        let _ = sift_dv_encode(
            slots_ptr.cast(),
            nslots,
            capslots,
            mcxt.cast(),
            seg_gen,
            unit,
            xid,
            cid,
            rows,
            nrows,
        );
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_dv_addr_idx_make(
    keys: *const u64,
    n: u32,
    mcxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = keys.cast_mut().cast();
    c.p[1] = mcxt.cast();
    c.u[0] = u64::from(n);
    let st = unsafe { b2_op(133, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn sift_r3_dv_mem_begin(
    mt: *mut SiftMemTrackerC,
    mcxt: *mut HostMemCtx,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let budget = unsafe { sift_cpg_mem_budget(0, 1, 1) };
    unsafe { sift_r3_mem_init_sub(mt, c"col_dead_keys".as_ptr(), mcxt, budget, eb) }
}

pub(crate) unsafe fn sift_r3_dv_mem_check(
    mt: *mut SiftMemTrackerC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_mem_assert_within(mt, eb) }
}

pub(crate) unsafe fn sift_r3_dv_test_phase_wait(eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[1] = 8;
    unsafe { b2_op(116, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_rows_register_hooks(eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    unsafe { b2_op(144, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_rows_test_no_track() -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    unsafe { b2_q(25, &mut c) };
    c.b[0]
}

pub(crate) unsafe fn sift_r3_rows_test_no_supersede() -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    unsafe { b2_q(25, &mut c) };
    c.b[1]
}

pub(crate) unsafe fn sift_r3_rows_trigger_index(
    tg_oid: u32,
    out_idx: *mut u32,
    out_h0: *mut u32,
    out_h1: *mut u32,
    out_live: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut idx = INVALID_OID;
    let st = unsafe { sift_rs_col_track_trigger_index(tg_oid, &mut idx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut c = CpgCall::default();
    c.u[0] = u64::from(idx);
    let st = unsafe { b2_op(134, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_idx = idx;
            *out_h0 = c.u[1] as u32;
            *out_h1 = c.u[2] as u32;
            *out_live = c.u[0] != 0;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_rows_orphan_fired(eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_orphan_fired(eb) }
}

pub(crate) unsafe fn sift_r3_rows_index_live(
    indexoid: u32,
    out_live: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(indexoid);
    let st = unsafe { b2_op(135, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_live = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_rows_quarantine_skips(index: *mut c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = index;
    unsafe { b2_q(13, &mut c) != 0 }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rows_finish_row_trigger(
    index: *mut c_void,
    tg_rel: *mut c_void,
    tg_tuple: *mut c_void,
    hot: bool,
    trig_is_heap_only: bool,
    blk: u32,
    off: u16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = tg_rel;
    c.p[2] = tg_tuple;
    c.b[0] = hot;
    c.b[1] = trig_is_heap_only;
    c.u[0] = u64::from(blk);
    c.u[1] = u64::from(off);
    unsafe { b2_op(136, &mut c, eb) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rows_stmt_superseded(
    index: *mut c_void,
    heap: *mut c_void,
    old_rel: *mut c_void,
    updatedcols: *mut c_void,
    fired_by_update: bool,
    out_superseded: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = heap;
    c.p[2] = old_rel;
    c.p[3] = updatedcols;
    c.b[0] = fired_by_update;
    let st = unsafe { b2_op(137, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_superseded = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_rows_track_old_keys(
    index: *mut c_void,
    heap: *mut c_void,
    old_rel: *mut c_void,
    old_rows: *mut c_void,
    tombstone: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = heap;
    c.p[2] = old_rel;
    c.p[3] = old_rows;
    c.b[0] = tombstone;
    unsafe { b2_op(138, &mut c, eb) }
}

#[inline]
pub(crate) unsafe fn sift_r3_rows_table_open(
    oid: u32,
    lockmode: c_int,
    out_rel: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_open(oid, lockmode, out_rel, eb) }
}

pub(crate) unsafe fn sift_r3_rows_trigger_protocol_err(eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        ereport_b2(
            PG_ERROR,
            ERRCODE_TRIGGER_PROTOCOL,
            "sift.col_track_old_rows is the trigger of an index option: AFTER UPDATE or DELETE, FOR EACH STATEMENT with an old table, or FOR EACH ROW",
            None,
            None,
            eb,
        )
    }
}
