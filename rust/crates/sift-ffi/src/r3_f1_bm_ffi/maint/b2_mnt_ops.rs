#![allow(unused_imports, dead_code)]
//! Rust orchestration for Format 1 maintenance ops (`sift_cpg_mnt_op`,
//! `sift_cpg_mnt_*` callbacks, `sift_col_dv_settle_*`, `sift_col_net_write`,
//! `r3_rebaseline_step`, `sift_rs_maint_worker_step`) moved out of `f1_pg_maint.c`
//! and `f1_pg_maint_fold.c`.

use core::mem::size_of;
use core::ptr;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::f1_tbl_dml_ffi::f1_tomb_dv::{
    sift_dv_decode, sift_dv_or_bits, sift_dv_rekey_slots, sift_dv_rows,
};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::sift_cbatch_create;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip2_f1::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk};
use crate::flip2_f1::xstamp::{SiftXStampC, SiftXWaitC};
use crate::flip7_core_root::extent::SiftExtent;
use crate::flip7_core_root::range::{SiftBound, sift_bound_clear, sift_bound_pack};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_index_close, sift_cpg_lock_page,
    sift_cpg_log_maint, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_now_ts,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid,
    sift_cpg_rel_nblocks, sift_cpg_rel_oid, sift_cpg_rel_open, sift_cpg_table_close,
    sift_cpg_table_open, sift_cpg_wt_begin, sift_cpg_wt_finish, sift_cpg_xid_state,
    sift_host_pg_mcxt_delete,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::{SIFT_SCOPE_MAX, SIFT_SEG_IMMUTABLE};
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_pagg_rewrite;
use crate::r3_f1_bm_ffi::leaf_b1::{
    sift_r3_dir_segs, sift_r3_dir_segs_raw_ptr, sift_r3_sw_begin, sift_r3_sw_finish,
    sift_r3_sw_write, sift_r3_wt_write_seghdr,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q, seg_set_xstamp_entry, seg_xstamp_of_entry};
use crate::r3_f1_bm_ffi::maint::dv_net_orch::{
    sift_rs_dv_settle_free, sift_rs_dv_settle_new, sift_rs_dv_settle_rec_keys,
    sift_rs_dv_settle_rec_live, sift_rs_net_split_extents,
};
use crate::r3_f1_bm_ffi::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::r3_f1_bm_ffi::maint::inspect_orch::R3ExtRowC;
use crate::r3_f1_bm_ffi::maint::merge_driver::{
    sift_rs_maint_rewrite_due_idx, sift_rs_maint_wbuf_read_due_idx,
    sift_rs_maint_wbuf_share_due_idx,
};
use crate::r3_f1_bm_ffi::maint::merge_step::{
    sift_rs_maint_merge_next, sift_rs_maint_scope_merge_step,
};
use crate::r3_f1_bm_ffi::maint::scope_refill::{
    sift_rs_maint_scope_refill, sift_rs_maint_scope_run_add, sift_rs_maint_scope_run_batch,
    sift_rs_maint_scope_run_begin, sift_rs_maint_scope_run_end, sift_rs_maint_scope_run_write_wrap,
};
use crate::r3_f1_bm_ffi::maint::sql_worker::PromotePrepC;
use crate::r3_f1_bm_ffi::maint::{maint_part_kb, sift_col_unit_floor};
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::scope::SiftScopeStampsC;
use crate::r3_f1_bm_ffi::scope::fill::sift_scope_fill_stamps;
use crate::r3_f1_bm_ffi::scope::floor_sample::sift_rs_scope_floor_lower;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::net_ffi::{sift_rs_cseg_net_finish, sift_rs_cseg_net_pages};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read;
use crate::r3_f1_bm_ffi::track::SiftTombC;
use crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_clean_orphans;
use crate::r3_f1_bm_ffi::track::track::{
    sift_rs_col_track_rearm, sift_rs_col_track_rearmable, sift_rs_col_track_rebaseline,
};
use crate::r3_f1_ct_ffi::core_f1_eng::{sift_xstamp_make, sift_xstamp_settle};
use crate::r3_f1_ws_ffi::wbuf::arena::sift_rs_cwbuf_arena_drop;
use crate::r3_f1_ws_ffi::wbuf::lookup::{sift_rs_cwbuf_pages, sift_rs_cwbuf_summary};
use crate::r3_f1_ws_ffi::wbuf::pending::{sift_rs_cwbuf_flag_sealed, sift_rs_cwbuf_seal};
use crate::r3_f1_ws_ffi::wbuf::stream::{
    SiftCWbufStreamC, sift_cwbuf_stream_batches, sift_cwbuf_stream_rows,
    sift_rs_cwbuf_stream_close, sift_rs_cwbuf_stream_next, sift_rs_cwbuf_stream_open,
    sift_rs_cwbuf_stream_rewind,
};

use super::b2_mnt::*;

#[repr(C)]
struct R3HeapDeadRs {
    scan: *mut c_void,
    slot: *mut c_void,
    nblocks: u32,
    _pad: u32,
    snap: *mut c_void,
    ord: *mut c_int,
    scx: *mut HostMemCtx,
}
use super::b2_mnt_ops2::{
    mnt_op_build_merge, mnt_op_promote_commit, mnt_op_promote_post, mnt_op_promote_prep,
    mnt_op_track_step,
};

pub(crate) unsafe fn sift_cpg_mnt_op(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        1 => {
            let index = cr.p[0];
            let cur = unsafe { sift_cpg_mcxt_current() };
            let mut cx = ptr::null_mut();
            let st = unsafe {
                sift_cpg_mcxt_create(
                    cur,
                    c"sift_col adopt partitions".as_ptr(),
                    true,
                    &mut cx,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let old = unsafe { sift_cpg_mcxt_switch(cx) };
            cr.p[4] = cx.cast();
            cr.p[5] = old.cast();
            cr.p[1] = ptr::null_mut();
            cr.b[0] = false;
            let mut q = CpgCall::default();
            q.p[0] = index;
            unsafe { b2_q(22, &mut q) };
            let mut q2 = CpgCall::default();
            q2.i[0] = 1;
            unsafe { b2_q(25, &mut q2) };
            if q.b[0] && q.b[1] && q2.b[2] {
                let mut snap = ptr::null_mut();
                let st =
                    unsafe { sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut snap, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let st = unsafe { maint_use_partitions_rs(snap, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let ver = unsafe {
                    (*snap.cast::<crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot>())
                        .version
                };
                let myoid = unsafe { sift_cpg_rel_oid(index) };
                if maint_part_kb.load(core::sync::atomic::Ordering::Relaxed) != 0
                    && !(cr.u[0] as u32 == myoid && cr.u[1] == u64::from(ver))
                {
                    let mut pc = CpgCall::default();
                    pc.p[0] = index;
                    pc.p[1] = snap;
                    let st = unsafe { b2_op(1, &mut pc, eb) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    if pc.u[0] == 0 {
                        let mut cxc = CpgCall::default();
                        let st = unsafe { b2_op(108, &mut cxc, eb) };
                        if st != SiftStatus::Ok {
                            return st;
                        }
                        let mut nsegs = 0 as c_int;
                        let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
                        cr.p[0] = segs.cast();
                        cr.p[1] = cxc.u[0] as usize as *mut c_void;
                        cr.p[2] = snap;
                        cr.i[0] = i64::from(nsegs);
                        cr.u[0] = u64::from(myoid);
                        cr.u[1] = u64::from(ver);
                        cr.b[0] = true;
                    }
                }
            }
            SiftStatus::Ok
        }
        2 => {
            let index = cr.p[0];
            let snap = cr.p[1];
            let idx = cr.p[2].cast::<c_int>();
            let los = cr.p[3].cast::<SiftBound>();
            let np = cr.i[0] as usize;
            let mut nsegs = 0 as c_int;
            let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
            let mut gens = vec![0u64; np.max(1)];
            let mut neu = vec![SiftSegEntry::default(); np.max(1)];
            let mut lo_buf = vec![[0u8; 40]; np.max(1)];
            for k in 0..np {
                let mut em = SiftBound::default();
                unsafe { sift_bound_clear(&mut em) };
                neu[k] = unsafe { *segs.add(*idx.add(k) as usize) };
                gens[k] = neu[k].seg_gen;
                let src_b = if k == 0 {
                    &raw const em
                } else {
                    unsafe { los.add(k) }
                };
                unsafe { sift_bound_pack(src_b, lo_buf[k].as_mut_ptr()) };
            }
            let mut a = R3Adopt {
                n: np as c_int,
                gens: gens.as_mut_ptr(),
                neu: neu.as_mut_ptr(),
                lo: lo_buf.as_mut_ptr(),
            };
            let mut ma = R3DirMutArg {
                kind: 0,
                data: (&raw mut a).cast(),
            };
            let mut uc = CpgCall::default();
            uc.p[0] = index;
            uc.p[1] = (&raw mut ma).cast();
            unsafe { b2_op(6, &mut uc, eb) }
        }
        4 => {
            let index = cr.p[0];
            let log = cr.p[1];
            let mut wc = CpgCall::default();
            wc.p[0] = index;
            wc.u[0] = cr.u[1];
            let st = unsafe { b2_op(29, &mut wc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut dv_st = ptr::null_mut();
            let st = unsafe { dv_settle_begin_rs(index, &mut dv_st, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let ws = Box::into_raw(Box::new(R3DvWalkState {
                index,
                log,
                st: dv_st,
                walk: [0; SIFT_TOMB_WALK_BYTES / 8],
                buf: [SiftTombC::default(); B2_TOMB_CAP],
                cur: ptr::null_mut(),
                cur_n: 0,
                hz: cr.u[0] as u32,
            }));
            let mut tc = CpgCall::default();
            tc.p[0] = unsafe { (&raw mut (*ws).walk).cast() };
            tc.p[1] = log;
            let st = unsafe { b2_op(13, &mut tc, eb) };
            if st != SiftStatus::Ok {
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = unsafe { dv_settle_end_rs(dv_st, &mut eb2) };
                unsafe { drop(Box::from_raw(ws)) };
                return st;
            }
            cr.p[2] = ws.cast();
            cr.p[3] = unsafe { (*dv_st).rs };
            SiftStatus::Ok
        }
        5 => {
            let ws = unsafe { &mut *cr.p[0].cast::<R3DvWalkState>() };
            let foldable_only = cr.b[0];
            cr.b[0] = false;
            loop {
                let mut nc = CpgCall::default();
                nc.p[0] = (&raw mut ws.walk).cast();
                nc.p[1] = ws.buf.as_mut_ptr().cast();
                let st = unsafe { b2_op(15, &mut nc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let e = nc.u[0] as usize as *mut SiftTombC;
                let n = nc.u[1] as u32;
                if e.is_null() {
                    break;
                }
                let exid = unsafe { (*e).xid };
                if n == 1
                    || (foldable_only
                        && !(exid >= 3
                            && unsafe {
                                crate::r3_f1_bm_ffi::maint::b2_fold::xid_precedes(exid, ws.hz)
                            }
                            && unsafe { sift_cpg_xid_state(exid) } == SIFT_XID_COMMITTED))
                {
                    continue;
                }
                let rec = unsafe { (*ws.st).rec };
                ws.cur = e;
                ws.cur_n = n;
                unsafe { sift_dv_decode(e.cast(), n, rec.cast()) };
                let r = unsafe { &*rec.cast::<crate::f1_tbl_dml_ffi::f1_tomb_dv::CSiftDvRec>() };
                cr.p[1] = rec.cast();
                cr.u[0] = r.generation;
                cr.u[1] = u64::from(r.desc.part);
                cr.u[2] = u64::from(r.desc.row_lo);
                cr.u[3] = u64::from(r.desc.span);
                cr.u[4] = u64::from(r.desc.count);
                cr.b[0] = true;
                cr.b[1] = r.xid >= 3 && unsafe { sift_cpg_xid_state(r.xid) } == SIFT_XID_ABORTED;
                break;
            }
            SiftStatus::Ok
        }
        6 | 9 => {
            let ws = unsafe { Box::from_raw(cr.p[0].cast::<R3DvWalkState>()) };
            let mut wc = CpgCall::default();
            wc.p[0] = (&raw const ws.walk).cast_mut().cast();
            let st = unsafe { b2_op(16, &mut wc, eb) };
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { dv_settle_end_rs(ws.st, &mut eb2) };
            if st != SiftStatus::Ok {
                return st;
            }
            if op == 6 && cr.u[0] > 0 {
                let mut uc = CpgCall::default();
                uc.p[0] = ws.index;
                return unsafe { b2_op(6, &mut uc, eb) };
            }
            SiftStatus::Ok
        }
        7 => {
            let index = cr.p[0];
            let st = unsafe { sift_cpg_lock_page(index, SIFT_TOMB_LOCK_BLKNO, EXCLUSIVE_LOCK, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut lc = CpgCall::default();
            lc.p[0] = index;
            lc.b[0] = false;
            let st = unsafe { b2_op(10, &mut lc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let log = lc.u[0] as usize as *mut c_void;
            let has_dv = if log.is_null() {
                false
            } else {
                let mut ch = crate::r3_f1_bm_ffi::track::SiftTombChanC::default();
                let mut q = CpgCall::default();
                q.i[0] = 0;
                q.p[0] = log;
                q.p[1] = (&raw mut ch).cast();
                unsafe { b2_q(23, &mut q) > 0 }
            };
            cr.b[0] = has_dv;
            if has_dv {
                let mut dv_st = ptr::null_mut();
                let st = unsafe { dv_settle_begin_rs(index, &mut dv_st, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let ws = Box::into_raw(Box::new(R3DvWalkState {
                    index,
                    log,
                    st: dv_st,
                    walk: [0; SIFT_TOMB_WALK_BYTES / 8],
                    buf: [SiftTombC::default(); B2_TOMB_CAP],
                    cur: ptr::null_mut(),
                    cur_n: 0,
                    hz: 0,
                }));
                let mut tc = CpgCall::default();
                tc.p[0] = unsafe { (&raw mut (*ws).walk).cast() };
                tc.p[1] = log;
                let st = unsafe { b2_op(13, &mut tc, eb) };
                if st != SiftStatus::Ok {
                    let mut eb2 = SiftErrBuf::zeroed();
                    let _ = unsafe { dv_settle_end_rs(dv_st, &mut eb2) };
                    unsafe { drop(Box::from_raw(ws)) };
                    return st;
                }
                cr.p[1] = ws.cast();
                cr.p[2] = unsafe { (*dv_st).rs };
            }
            SiftStatus::Ok
        }
        8 => {
            let ws = unsafe { &mut *cr.p[0].cast::<R3DvWalkState>() };
            if cr.b[0] {
                let mut cp = vec![SiftTombC::default(); ws.cur_n as usize];
                unsafe {
                    ptr::copy_nonoverlapping(ws.cur, cp.as_mut_ptr(), ws.cur_n as usize);
                    sift_dv_rekey_slots(cp.as_mut_ptr().cast(), ws.cur_n, cr.u[0], cr.u[1] as u32);
                }
                let mut ac = CpgCall::default();
                ac.p[0] = ws.index;
                ac.p[1] = ws.log;
                ac.p[2] = cp.as_mut_ptr().cast();
                ac.i[1] = i64::from(ws.cur_n);
                unsafe { b2_op(20, &mut ac, eb) }
            } else {
                let at = cr.p[1].cast::<u64>();
                let rec = unsafe { (*ws.st).rec };
                let (rxid, rcid) = unsafe {
                    (
                        ptr::read_unaligned(rec.add(8).cast::<u32>()),
                        ptr::read_unaligned(rec.add(12).cast::<u32>()),
                    )
                };
                let nm = cr.u[0] as usize;
                let mut mk = vec![SiftTombC::default(); nm.max(1)];
                for i in 0..nm {
                    mk[i] = SiftTombC {
                        key: unsafe { *at.add(i) },
                        xid: rxid,
                        cid: rcid,
                        succ: 0,
                        kind: SIFT_TOMB_DELETE,
                        flags: 0,
                        seq: 0,
                    };
                }
                let mut ac = CpgCall::default();
                ac.p[0] = ws.index;
                ac.p[1] = ws.log;
                ac.p[2] = mk.as_mut_ptr().cast();
                ac.i[1] = nm as i64;
                unsafe { b2_op(20, &mut ac, eb) }
            }
        }
        10 => {
            let index = cr.p[0];
            let mut q1 = CpgCall::default();
            q1.p[0] = index;
            let in_rec = unsafe { b2_q(1, &mut q1) != 0 };
            let is_temp = unsafe { b2_q(3, &mut q1) != 0 };
            let mut q2 = CpgCall::default();
            q2.i[0] = 1;
            unsafe { b2_q(25, &mut q2) };
            cr.b[0] = !(in_rec || is_temp || !q2.b[3]);
            if cr.b[0] {
                let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0 as c_int,
                    0u64,
                    ptr::null_mut(),
                );
                let st = unsafe {
                    sift_cpg_dir_read(
                        index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut cxc = CpgCall::default();
                let st = unsafe { b2_op(108, &mut cxc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                cr.p[0] = cxc.u[0] as usize as *mut c_void;
                cr.p[1] = segs.cast();
                cr.p[2] = snap;
                cr.i[0] = i64::from(nsegs);
            }
            SiftStatus::Ok
        }
        12 => {
            let (index, heap) = (cr.p[0], cr.p[1]);
            let mut oc = CpgCall::default();
            oc.p[0] = index;
            let st = unsafe { b2_op(91, &mut oc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.b[0] = oc.u[0] != 0;
            if cr.b[0] {
                let mut fc = CpgCall::default();
                fc.p[0] = heap;
                let st = unsafe { b2_op(113, &mut fc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let scan = fc.u[0] as usize as *mut c_void;
                let dead_cb = fc.p[1];
                let mut slot = ptr::null_mut();
                let st = unsafe {
                    crate::r3_col_ffi::pg_prim::sift_cpg_slot_create(heap, &mut slot, eb)
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut nblocks = 0u32;
                let st = unsafe { sift_cpg_rel_nblocks(heap, &mut nblocks, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0 as c_int,
                    0u64,
                    ptr::null_mut(),
                );
                let st = unsafe {
                    sift_cpg_dir_read(
                        index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut ord_p = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_palloc(
                        ptr::null_mut(),
                        (nsegs.max(1) as usize) * size_of::<c_int>(),
                        false,
                        &mut ord_p,
                        eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut cxc = CpgCall::default();
                let st = unsafe { b2_op(108, &mut cxc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let scx = cxc.u[0] as usize as *mut HostMemCtx;
                let h = Box::into_raw(Box::new(R3HeapDeadRs {
                    scan,
                    slot,
                    nblocks,
                    _pad: 0,
                    snap,
                    ord: ord_p.cast(),
                    scx,
                }));
                let n = unsafe {
                    crate::am_table_ffi::f1_live::sift_rs_dir_clear_order(
                        segs.cast(),
                        nsegs,
                        ord_p.cast(),
                    )
                };
                cr.p[0] = scx.cast();
                cr.p[1] = segs.cast();
                cr.p[2] = ord_p;
                cr.p[3] = dead_cb;
                cr.p[4] = h.cast();
                cr.i[0] = i64::from(n);
            }
            SiftStatus::Ok
        }
        13 => {
            let h = unsafe { Box::from_raw(cr.p[0].cast::<R3HeapDeadRs>()) };
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { sift_host_pg_mcxt_delete(h.scx, &mut eb2) };
            unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_slot_drop(h.slot) };
            let mut fc = CpgCall::default();
            fc.p[0] = h.scan;
            let _ = unsafe { b2_op(114, &mut fc, &mut eb2) };
            unsafe {
                sift_cpg_pfree(h.ord.cast());
                sift_cpg_dir_free(h.snap);
            }
            SiftStatus::Ok
        }
        14 => {
            let (index, heap, gens, ngens, nd) = (
                cr.p[0],
                cr.p[1],
                cr.p[2].cast::<u64>(),
                cr.i[0] as c_int,
                cr.u[0],
            );
            let st_ts = unsafe { sift_cpg_now_ts() };
            let mut q = CpgCall::default();
            q.p[0] = index;
            let has_j = unsafe { b2_q(24, &mut q) != 0 };
            let mut found = false;
            if has_j {
                let mut rc = CpgCall::default();
                rc.p[0] = index;
                rc.p[1] = heap;
                let st = unsafe { b2_op(112, &mut rc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                found = rc.u[0] != 0;
            }
            if !found {
                let mut rg = R3RootsG { gens, n: ngens };
                let mut ma = R3DirMutArg {
                    kind: 3,
                    data: (&raw mut rg).cast(),
                };
                let mut uc = CpgCall::default();
                uc.p[0] = index;
                uc.p[1] = (&raw mut ma).cast();
                let st = unsafe { b2_op(6, &mut uc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                return unsafe {
                    sift_cpg_log_maint(
                        index,
                        c"flagged the string roots of".as_ptr(),
                        st_ts,
                        nd as i64,
                        0,
                        eb,
                    )
                };
            }
            SiftStatus::Ok
        }
        15 => unsafe { mnt_op_promote_prep(cr, eb) },
        16 => unsafe { mnt_op_promote_post(cr, eb) },
        17 => unsafe { mnt_op_promote_commit(cr, eb) },
        18 => unsafe { mnt_op_build_merge(cr, eb) },
        19 => unsafe { mnt_op_track_step(cr, eb) },
        _ => unsafe { super::b2_mnt_ops2::sift_cpg_mnt_op_hi(op, c, eb) },
    }
}

pub(crate) unsafe fn run_worker_body_rs(
    arg: *mut c_void,
    cx: *mut c_void,
    name_slot: *mut c_void,
    indexoid: u32,
    mode: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = cx.cast::<HostMemCtx>();
    let name = name_slot.cast::<*const c_char>();
    if mode == 2 || mode == 0 || mode == 1 {
        let mut r = false;
        let st = unsafe { rebaseline_step_rs(indexoid, cx, name, &mut r, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if r {
            let st = unsafe { rebaseline_step_rs(indexoid, cx, name, &mut r, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if mode == 2 {
            return SiftStatus::Ok;
        }
        let start_pass = if mode == 1 { 0 } else { 1 };
        for pass in start_pass..2 {
            let mut tx = CpgCall::default();
            let st = unsafe { b2_op(63, &mut tx, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut oc = CpgCall::default();
            oc.u[0] = u64::from(indexoid);
            oc.i[1] = i64::from(ROW_EXCLUSIVE_LOCK);
            let st = unsafe { b2_op(70, &mut oc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let idx = oc.u[0] as usize as *mut c_void;
            if !idx.is_null() {
                let mut qc = CpgCall::default();
                qc.p[0] = idx;
                unsafe { b2_q(21, &mut qc) };
                let mut dup = CpgCall::default();
                dup.p[0] = cx.cast();
                dup.p[1] = qc.p[1];
                let _ = unsafe { b2_op(109, &mut dup, eb) };
                unsafe { *name = dup.u[0] as usize as *const c_char };
                if qc.b[0] {
                    if pass == 0 {
                        let (mut rd, mut sd) = (false, false);
                        let _ = unsafe { sift_rs_maint_wbuf_read_due_idx(idx, &mut rd, eb) };
                        if !rd {
                            let _ = unsafe { sift_rs_maint_wbuf_share_due_idx(idx, &mut sd, eb) };
                        }
                        if rd || sd {
                            let mut sg = 0u64;
                            let _ = unsafe { sift_rs_cwbuf_seal(idx, true, &mut sg, eb) };
                        }
                    } else {
                        let mut fd = false;
                        let _ = unsafe { sift_rs_col_fold_due(idx, &mut fd, eb) };
                        if fd {
                            let fs = unsafe { sift_cpg_now_ts() };
                            let mut rem = 0u64;
                            let st = unsafe { sift_rs_col_fold_marks(idx, &mut rem, eb) };
                            if st != SiftStatus::Ok {
                                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                                return st;
                            }
                            if rem > 0 {
                                let _ = unsafe {
                                    sift_cpg_log_maint(
                                        idx,
                                        c"folded the marks of the log into".as_ptr(),
                                        fs,
                                        rem as i64,
                                        -1,
                                        eb,
                                    )
                                };
                                let mut wc = CpgCall::default();
                                wc.p[0] = idx;
                                wc.i[1] = 3;
                                wc.i[2] = fs;
                                let _ = unsafe { b2_op(48, &mut wc, eb) };
                            }
                        }
                    }
                }
                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
            }
            let mut cc = CpgCall::default();
            let st = unsafe { b2_op(64, &mut cc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        return SiftStatus::Ok;
    }
    let ws = unsafe { &mut *arg.cast::<WorkerStepArg>() };
    let mut tx = CpgCall::default();
    let st = unsafe { b2_op(63, &mut tx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut oc = CpgCall::default();
    oc.u[0] = u64::from(indexoid);
    oc.i[1] = i64::from(ROW_EXCLUSIVE_LOCK);
    let st = unsafe { b2_op(70, &mut oc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let idx = oc.u[0] as usize as *mut c_void;
    if !idx.is_null() {
        let mut qc = CpgCall::default();
        qc.p[0] = idx;
        unsafe { b2_q(21, &mut qc) };
        if qc.b[0] {
            let began = unsafe { sift_cpg_now_ts() };
            let mut dup = CpgCall::default();
            dup.p[0] = cx.cast();
            dup.p[1] = qc.p[1];
            let _ = unsafe { b2_op(109, &mut dup, eb) };
            unsafe { *name = dup.u[0] as usize as *const c_char };
            let mut pc = CpgCall::default();
            pc.p[0] = idx;
            let st = unsafe { b2_op(56, &mut pc, eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                return st;
            }
            if (pc.u[0] as i64) > 0 {
                ws.res = 1;
                let mut wc = CpgCall::default();
                wc.p[0] = idx;
                wc.i[1] = 0;
                wc.i[2] = began;
                let _ = unsafe { b2_op(48, &mut wc, eb) };
            } else {
                let mut mc = CpgCall::default();
                mc.p[0] = idx;
                let st = unsafe { b2_op(57, &mut mc, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                    return st;
                }
                if mc.u[0] != 0 {
                    ws.res = 1;
                    let mut wc = CpgCall::default();
                    wc.p[0] = idx;
                    wc.i[1] = 1;
                    wc.i[2] = began;
                    let _ = unsafe { b2_op(48, &mut wc, eb) };
                } else {
                    let st_lk = unsafe { sift_cpg_maint_lock(idx, false, eb) };
                    if st_lk != SiftStatus::Ok {
                        ws.res = 3;
                    } else {
                        let _ = unsafe { sift_cpg_maint_unlock(idx, eb) };
                        if ws.last && ws.worked {
                            let mut cc = CpgCall::default();
                            cc.p[0] = idx;
                            let _ = unsafe { b2_op(58, &mut cc, eb) };
                        }
                    }
                }
            }
        }
        unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
    }
    let mut cc = CpgCall::default();
    unsafe { b2_op(64, &mut cc, eb) }
}
