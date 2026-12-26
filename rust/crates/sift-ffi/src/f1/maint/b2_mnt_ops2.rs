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
use crate::f1::abi::bm::{SIFT_SCOPE_MAX, SIFT_SEG_IMMUTABLE};
use crate::f1::core::SiftColBatchC;
use crate::f1::core::batch::sift_cbatch_create;
use crate::f1::core::unit_read::{sift_cunit_parse, sift_rs_cunit_chunk};
use crate::f1::core::xstamp::{SiftXStampC, SiftXWaitC};
use crate::f1::dml::tomb_dv::{sift_dv_decode, sift_dv_or_bits, sift_dv_rekey_slots, sift_dv_rows};
use crate::f1::keycols::report::sift_rs_col_pagg_rewrite;
use crate::f1::leaf::leaf_b1::{
    sift_r3_dir_segs, sift_r3_dir_segs_raw_ptr, sift_r3_sw_begin, sift_r3_sw_finish,
    sift_r3_sw_write, sift_r3_wt_write_seghdr,
};
use crate::f1::leaf::leaf_b2::{b2_op, b2_q, seg_set_xstamp_entry, seg_xstamp_of_entry};
use crate::f1::maint::dv_net_orch::{
    sift_rs_dv_settle_free, sift_rs_dv_settle_new, sift_rs_dv_settle_rec_keys,
    sift_rs_dv_settle_rec_live, sift_rs_net_split_extents,
};
use crate::f1::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::f1::maint::inspect_orch::R3ExtRowC;
use crate::f1::maint::merge_driver::{
    sift_rs_maint_rewrite_due_idx, sift_rs_maint_wbuf_read_due_idx,
    sift_rs_maint_wbuf_share_due_idx,
};
use crate::f1::maint::merge_step::{sift_rs_maint_merge_next, sift_rs_maint_scope_merge_step};
use crate::f1::maint::scope_refill::{
    sift_rs_maint_scope_refill, sift_rs_maint_scope_run_add, sift_rs_maint_scope_run_batch,
    sift_rs_maint_scope_run_begin, sift_rs_maint_scope_run_end, sift_rs_maint_scope_run_write_wrap,
};
use crate::f1::maint::sql_worker::PromotePrepC;
use crate::f1::maint::{maint_part_kb, sift_col_unit_floor};
use crate::f1::pagg::types::SiftCPaggSpecC;
use crate::f1::root::am::sift_col_format_minor;
use crate::f1::scope::SiftScopeStampsC;
use crate::f1::scope::fill::sift_scope_fill_stamps;
use crate::f1::scope::floor_sample::sift_rs_scope_floor_lower;
use crate::f1::seg::SiftColSegmentC;
use crate::f1::seg::net_ffi::{sift_rs_cseg_net_finish, sift_rs_cseg_net_pages};
use crate::f1::seg::seg_core_ffi::sift_rs_col_dir_read;
use crate::f1::store::eng::{sift_xstamp_make, sift_xstamp_settle};
use crate::f1::track::SiftTombC;
use crate::f1::track::drop::sift_rs_col_track_clean_orphans;
use crate::f1::track::track::{
    sift_rs_col_track_rearm, sift_rs_col_track_rearmable, sift_rs_col_track_rebaseline,
};
use crate::f1::wbuf::arena::sift_rs_cwbuf_arena_drop;
use crate::f1::wbuf::lookup::{sift_rs_cwbuf_pages, sift_rs_cwbuf_summary};
use crate::f1::wbuf::pending::{sift_rs_cwbuf_flag_sealed, sift_rs_cwbuf_seal};
use crate::f1::wbuf::stream::{
    SiftCWbufStreamC, sift_cwbuf_stream_batches, sift_cwbuf_stream_rows,
    sift_rs_cwbuf_stream_close, sift_rs_cwbuf_stream_next, sift_rs_cwbuf_stream_open,
    sift_rs_cwbuf_stream_rewind,
};
use crate::flip1_bm25::SiftSegEntry;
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

use super::b2_mnt::*;

pub(super) unsafe fn sift_cpg_mnt_op_hi(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        20 => unsafe { mnt_op_worker_run(cr, eb) },
        21 => {
            let (st, oc) = crate::f1_cpg_op!(b2_op, 92, eb, u[0] = cr.u[0], p[0] = cr.p[0]);
            if st == SiftStatus::Ok {
                cr.p[0] = oc.u[0] as usize as *mut c_void;
            }
            st
        }
        22 => {
            unsafe {
                sift_cpg_index_close(
                    cr.p[0],
                    if cr.b[0] {
                        ROW_EXCLUSIVE_LOCK
                    } else {
                        ACCESS_SHARE_LOCK
                    },
                )
            };
            SiftStatus::Ok
        }
        23 => unsafe { mnt_op_dir_read(cr, eb) },
        24 => {
            unsafe { sift_cpg_dir_free(cr.p[0]) };
            SiftStatus::Ok
        }
        25..=34 => unsafe { mnt_op_sql_worker(op, cr, eb) },
        _ => SiftStatus::Ok,
    }
}

pub(super) unsafe fn mnt_op_promote_prep(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let index = cr.p[0];
    let snap = cr.p[1];
    let xpend = cr.p[2].cast::<usize>();
    let pp = cr.p[3].cast::<PromotePrepC>();
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    for k in 0..(cr.i[0] as usize) {
        let e = unsafe { &*segs.add(*xpend.add(k)) };
        let mut chg = R3StampChg {
            seg_gen: e.seg_gen,
            stamp: seg_xstamp_of_entry(e),
        };
        if !unsafe { sift_xstamp_settle(&mut chg.stamp) } || chg.stamp.open == 0 {
            let mut ma = R3DirMutArg {
                kind: 1,
                data: (&raw mut chg).cast(),
            };
            let uc = crate::f1_cpg_try!(b2_op, 6, eb, p[0] = index, p[1] = (&raw mut ma).cast());
        }
    }
    if cr.i[1] < 0 {
        return SiftStatus::Ok;
    }
    let s = unsafe { segs.add(cr.i[1] as usize) };
    let cur = unsafe { sift_cpg_mcxt_current() };
    let mut cx = ptr::null_mut();
    let st = unsafe { sift_cpg_mcxt_create(cur, c"sift_col promote".as_ptr(), false, &mut cx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let rc = crate::f1_cpg_try!(b2_op, 117, eb, p[0] = index, p[1] = cx.cast(), b[0] = true);
    let schema = rc.p[1].cast::<SiftColSchema>();
    let policy = rc.p[2];
    let pagg_ptr = rc.p[3].cast::<SiftCPaggSpecC>();
    let cut = rc.p[4].cast::<c_int>();
    let ncut = rc.i[0] as c_int;
    let key_cut = rc.b[0];
    let track = rc.b[1];
    let mut ps = Box::new(PromoteState {
        index,
        s,
        cx,
        track,
        neu: [SiftSegEntry::default(); 1 + SIFT_SCOPE_MAX],
        nneu: 1,
        nb: 0,
        records: 0,
        start: unsafe { sift_cpg_now_ts() },
        rw: unsafe { *pagg_ptr },
        xw: unsafe { core::mem::zeroed() },
        stamps: SiftScopeStampsC::default(),
        st: ptr::null_mut(),
        ba: ptr::null_mut(),
        wt: ptr::null_mut(),
        fill: ptr::null_mut(),
        sf: ptr::null_mut(),
    });
    let st = unsafe { sift_rs_cwbuf_flag_sealed(index, s.cast(), eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut bpages = 0u64;
    let st = unsafe { sift_rs_cwbuf_summary(index, s.cast(), &mut ps.records, &mut bpages, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st =
        unsafe { sift_rs_cwbuf_stream_open(index, s.cast(), schema, &mut ps.xw, &mut ps.st, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    ps.nb = unsafe { sift_cwbuf_stream_batches(ps.st) };
    ps.ba = unsafe { sift_cbatch_create(cx, schema) };
    if ps.nb > 0 {
        let st = unsafe { sift_cpg_wt_begin(index, 1, &mut ps.wt, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let rows = unsafe { sift_cwbuf_stream_rows(ps.st) };
        let st = unsafe {
            crate::f1::maint::b2_mrg::maint_scope_fill_begin_rs(
                index,
                cx,
                rows,
                &mut ps.sf,
                &mut ps.fill,
                eb,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut ufloor = 0u32;
    let _ = unsafe { maint_floor_rows_rs(index, &mut ufloor, eb) };
    let (_, ac) = crate::f1_cpg_op!(b2_op, 78, eb, p[0] = index);
    let (_, mut qc) = crate::f1_cpg_q!(b2_q, 22, p[0] = index);
    let ps_ptr = Box::into_raw(ps);
    unsafe {
        *pp = PromotePrepC {
            cx,
            old_cx: old,
            wt: (*ps_ptr).wt,
            st: (*ps_ptr).st,
            schema,
            policy,
            pagg: &raw mut (*ps_ptr).rw,
            fill: (*ps_ptr).fill,
            s_flags: (*s).flags,
            is_index: qc.b[0],
            key_cut,
            cut,
            ncut,
            unit_floor: ufloor,
            aim: ac.u[0] as u32,
            budget: sift_cpg_mem_budget(2, 1, 2),
            ba: (*ps_ptr).ba,
            neu0: &raw mut (*ps_ptr).neu[0],
            nb: (*ps_ptr).nb,
            fmt: sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
            ctx_state: ps_ptr.cast(),
        };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_promote_post(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let ps = unsafe { &mut *cr.p[0].cast::<PromoteState>() };
    if !ps.sf.is_null() {
        let mut run = ptr::null_mut();
        let st = unsafe { sift_rs_maint_scope_run_begin(ps.index, ps.sf, ps.cx, &mut run, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe { sift_rs_cwbuf_stream_rewind(ps.st, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        loop {
            let mut got = false;
            let st = unsafe { sift_rs_cwbuf_stream_next(ps.st, ps.ba, &mut got, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if !got {
                break;
            }
            let st = unsafe { sift_rs_maint_scope_run_batch(run, ps.ba, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let nr = unsafe { (*ps.ba).nrows };
            let st = unsafe { sift_rs_maint_scope_run_add(run, ps.ba, 0, nr, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let mut nw = 0 as c_int;
        let st = unsafe {
            sift_rs_maint_scope_run_write_wrap(
                run,
                ps.wt,
                ps.fill,
                cr.u[0],
                cr.i[0] as c_int,
                ps.neu.as_mut_ptr().add(1),
                &mut nw,
                eb,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        ps.nneu += nw;
        let st = unsafe { sift_rs_maint_scope_run_end(run, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        for i in 1..(ps.nneu as usize) {
            ps.neu[i].flags |= ps.neu[0].flags & B2_SEG_ROOTS;
        }
        unsafe { sift_scope_fill_stamps(ps.sf.cast(), &mut ps.stamps) };
    }
    unsafe { crate::f1::conn::pg_ops::sift_conn_fill_end(ps.fill.cast()) };
    if ps.track {
        seg_set_xstamp_entry(&mut ps.neu[0], unsafe {
            sift_xstamp_make((&raw mut ps.xw).cast())
        });
    }
    unsafe { sift_cpg_wt_finish(ps.wt, eb) }
}

pub(super) unsafe fn mnt_op_promote_commit(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let ps = unsafe { Box::from_raw(cr.p[0].cast::<PromoteState>()) };
    let st = unsafe { sift_rs_cwbuf_stream_close(ps.st, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if cr.b[0] {
        let (mut npages, mut pages) = (0 as c_int, ptr::null_mut());
        let st = unsafe { sift_rs_cwbuf_pages(ps.index, ps.s.cast(), &mut npages, &mut pages, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if ps.stamps.n > 0 {
            let st = unsafe { sift_rs_scope_floor_lower(ps.index, &ps.stamps, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let pc = crate::f1_cpg_try!(
            b2_op,
            35,
            eb,
            p[0] = ps.index,
            p[1] = ps.neu.as_ptr().cast_mut().cast(),
            p[2] = pages.cast(),
            u[0] = unsafe { (*ps.s).seg_gen },
            u[1] = ps.records,
            u[2] = cr.u[0],
            i[1] = if ps.nb > 0 { i64::from(ps.nneu) } else { 0 },
            i[2] = i64::from(npages),
            i[3] = ps.start
        );
        return unsafe { sift_rs_cwbuf_arena_drop(ps.index, (*ps.s).seg_gen, eb) };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_build_merge(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let index = cr.p[0];
    let (gap, gapn, workers) = (cr.u[0] as u32, cr.u[1] as u32, cr.i[0] as c_int);
    if gapn > 0 {
        let mut ext = SiftExtent {
            start: gap,
            nblocks: gapn,
        };
        let uc = crate::f1_cpg_try!(
            b2_op,
            6,
            eb,
            p[0] = index,
            p[2] = (&raw mut ext).cast(),
            i[1] = 1,
            b[0] = true
        );
    }
    let mc = crate::f1_cpg_try!(b2_op, 62, eb, p[0] = index, i[1] = i64::from(workers));
    if mc.u[0] != 0 || gapn > 0 {
        let st = unsafe { sift_cpg_maint_lock(index, true, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let (_, mut rc) = crate::f1_cpg_op!(b2_op, 47, eb, p[0] = index);
        let _ = unsafe { b2_op(43, &mut rc, eb) };
        let _ = unsafe { b2_op(44, &mut rc, eb) };
        return unsafe { sift_cpg_maint_unlock(index, eb) };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_track_step(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let index = cr.p[0];
    let start = unsafe { sift_cpg_now_ts() };
    let mut step = 0i64; // SIFT_MSTEP_DONE
    let mut q = CpgCall::default();
    q.p[0] = index;
    let in_rec = unsafe { b2_q(1, &mut q) != 0 };
    unsafe { b2_q(21, &mut q) };
    let ready = q.b[0] && unsafe { b2_q(5, &mut q) != 0 && b2_q(4, &mut q) != 0 };
    let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
    if !in_rec && ready && heapoid != 0 {
        let mut heap = ptr::null_mut();
        let st = unsafe { sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if !unsafe { crate::f1::track::sift_col_track_on(index) } {
            let mut cl = false;
            let _ = unsafe { sift_rs_col_track_clean_orphans(heapoid, &mut cl, eb) };
            step = if cl { 0 } else { 2 };
        } else {
            let mut rable = false;
            let _ = unsafe { sift_rs_col_track_rearmable(index, heap, &mut rable, eb) };
            if rable {
                let (_, lkc) = crate::f1_cpg_op!(
                    b2_op,
                    25,
                    eb,
                    u[0] = u64::from(heapoid),
                    i[1] = i64::from(SHARE_ROW_EXCLUSIVE_LOCK)
                );
                let mut armed = false;
                if lkc.u[0] != 0 {
                    let _ = unsafe { sift_rs_col_track_rearm(index, heap, &mut armed, eb) };
                }
                let log_and_note = |msg: &'static core::ffi::CStr| {
                    let _ = unsafe { sift_cpg_log_maint(index, msg.as_ptr(), start, -1, -1, eb) };
                    let _ = crate::f1_cpg_op!(b2_op, 48, eb, p[0] = index, i[1] = 3, i[2] = start);
                };
                if !armed {
                    step = 2;
                } else {
                    log_and_note(c"column track triggers enabled again");
                    step = 1; // SIFT_MSTEP_MORE
                }
            } else {
                let mut reb = false;
                let _ = unsafe { sift_rs_col_track_rebaseline(index, heap, &mut reb, eb) };
                if reb {
                    let _ = unsafe {
                        sift_cpg_log_maint(
                            index,
                            c"column track re-baseline finished".as_ptr(),
                            start,
                            -1,
                            -1,
                            eb,
                        )
                    };
                    let _ = crate::f1_cpg_op!(b2_op, 48, eb, p[0] = index, i[1] = 3, i[2] = start);
                }
                let mut cl = false;
                let _ = unsafe { sift_rs_col_track_clean_orphans(heapoid, &mut cl, eb) };
                step = if cl { 0 } else { 2 };
            }
        }
        unsafe { sift_cpg_table_close(heap, 0) };
    }
    cr.i[0] = step;
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_worker_run(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let kind = cr.i[0] as c_int;
    let start = unsafe { sift_cpg_now_ts() };
    let mut errctx = [0u64; 4];
    let cc = crate::f1_cpg_try!(
        b2_op,
        40,
        eb,
        u[0] = cr.u[0],
        p[0] = errctx.as_mut_ptr().cast()
    );
    let indexoid = cc.u[0] as u32;
    let cx = unsafe { sift_cpg_mcxt_current() };
    let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
    let mut name: *const c_char = oid_s.as_ptr();
    if kind == 2 {
        let mut wc = CpgCall::default();
        wc.p[1] = cx.cast();
        wc.p[2] = (&raw mut name).cast();
        wc.u[0] = u64::from(indexoid);
        wc.i[1] = 2;
        return unsafe { b2_op(69, &mut wc, eb) };
    }
    let mut sc = CpgCall::default();
    sc.u[0] = u64::from(indexoid);
    sc.i[1] = if kind == 1 { 3 } else { 2 }; // SIFT_WK_COL_READ_PROMOTE / SIFT_WK_COL_MAINT
    let st = unsafe { b2_op(41, &mut sc, eb) };
    if st != SiftStatus::Ok || sc.u[0] == 0 {
        return st;
    }
    let mut wc = crate::f1_cpg_try!(
        b2_op,
        69,
        eb,
        p[1] = cx.cast(),
        p[2] = (&raw mut name).cast(),
        u[0] = u64::from(indexoid),
        i[1] = i64::from(kind)
    );
    if wc.u[0] == 0 {
        let mut stc = CpgCall::default();
        stc.u[0] = u64::from(indexoid);
        stc.i[1] = start;
        return unsafe { b2_op(42, &mut stc, eb) };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_dir_read(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let index = cr.p[0];
    let (mut snap, mut segs, mut nsegs) = (ptr::null_mut(), ptr::null_mut(), 0 as c_int);
    if cr.b[0] {
        let st = unsafe { sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut snap, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    } else {
        let (mut ver, mut meta) = (0u64, ptr::null_mut());
        let st = unsafe {
            sift_cpg_dir_read(
                index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let (_, mut q) = crate::f1_cpg_q!(b2_q, 22, p[0] = index);
    let mut sc_ptr = ptr::null_mut();
    let mut ncols = 0u64;
    if q.b[0] {
        let (_, rc) = crate::f1_cpg_op!(b2_op, 117, eb, p[0] = index, b[0] = false);
        sc_ptr = rc.p[1];
        if !sc_ptr.is_null() {
            ncols = unsafe { (*sc_ptr.cast::<SiftColSchema>()).ncols as u64 };
        }
    }
    let mut nblocks = 0u32;
    let _ = unsafe { sift_cpg_rel_nblocks(index, &mut nblocks, eb) };
    let (_, tc) = crate::f1_cpg_op!(b2_op, 21, eb, p[0] = index, p[1] = snap);
    let (_, mut mq) = crate::f1_cpg_q!(b2_q, 30, p[0] = snap);
    let (hw, sb_blk, last_sh) = (mq.u[1] as u32, mq.u[2] as u32, mq.i[1]);
    let (_, sbc) = crate::f1_cpg_op!(b2_op, 89, eb, i[1] = i64::from(sb_blk));
    cr.p[0] = snap;
    cr.p[1] = segs.cast();
    cr.p[2] = sbc.u[0] as usize as *mut c_void;
    cr.p[3] = sc_ptr;
    cr.i[0] = i64::from(nsegs);
    cr.i[1] = i64::from(nblocks);
    cr.i[2] = i64::from(hw);
    cr.i[3] = i64::from(sb_blk);
    cr.i[4] = last_sh;
    cr.i[5] = tc.u[0] as i64;
    cr.u[0] = ncols;
    cr.b[0] = unsafe { b2_q(1, &mut q) != 0 };
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_sql_worker(
    op: c_int,
    cr: &mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    match op {
        25 => {
            let index = cr.p[0];
            let mut why = ptr::null();
            let st = unsafe { sift_rs_maint_rewrite_due_idx(index, &mut why, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.p[0] = why.cast_mut().cast();
            if !cr.b[0] {
                let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
                let mut heap = ptr::null_mut();
                let st = unsafe { sift_cpg_rel_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let ((snap, segs, nsegs, ver, meta), _) =
                    unsafe { crate::f1::leaf::helpers::cpg_dir_read_raw(index, eb) };
                let (_, rc) = crate::f1_cpg_op!(b2_op, 93, eb, p[0] = index);
                let (_, tc) = crate::f1_cpg_op!(b2_op, 96, eb, p[0] = heap);
                let (_, env) = crate::f1_cpg_q!(b2_q, 19);
                let mut q = CpgCall::default();
                q.p[0] = index;
                cr.p[1] = rc.u[0] as usize as *mut c_void;
                cr.u[0] = u64::from(heapoid);
                let (_, mq) = crate::f1_cpg_q!(b2_q, 30, p[0] = meta);
                cr.i[3] = mq.i[2];
                cr.b[0] = tc.u[0] != 0;
                cr.b[1] = env.b[2];
                cr.b[2] = unsafe { b2_q(1, &mut q) != 0 };
                cr.b[3] = unsafe { b2_q(3, &mut q) != 0 };
                if cr.b[0] {
                    cr.i[0] = tc.i[1];
                    cr.i[1] = tc.i[2];
                    cr.i[2] = tc.i[3];
                }
                unsafe {
                    sift_cpg_dir_free(snap);
                    sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK);
                }
            }
            SiftStatus::Ok
        }
        26 => {
            if cr.i[0] == 1 {
                let (_, mut q) = crate::f1_cpg_q!(b2_q, 25, i[0] = 0, p[0] = cr.p[0]);
                return SiftStatus::Ok;
            }
            if cr.i[1] == 2 {
                let (st, ac) = crate::f1_cpg_op!(b2_op, 97, eb, p[0] = cr.p[0], i[1] = cr.i[0]);
                if st == SiftStatus::Ok {
                    cr.u[0] = ac.u[0];
                }
                return st;
            }
            let pc = crate::f1_cpg_try!(
                b2_op,
                68,
                eb,
                p[0] = c"sift.col_maintain()".as_ptr().cast_mut().cast()
            );
            let oc = crate::f1_cpg_try!(b2_op, 51, eb, u[0] = cr.u[0]);
            let idx = oc.u[0] as usize as *mut c_void;
            let (st, rc) = crate::f1_cpg_op!(b2_op, 59, eb, p[0] = idx);
            unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
            if st == SiftStatus::Ok {
                cr.b[0] = rc.u[0] != 0;
            }
            st
        }
        27 => {
            if cr.b[0] {
                let pc = crate::f1_cpg_try!(
                    b2_op,
                    68,
                    eb,
                    p[0] = c"sift.col_repair()".as_ptr().cast_mut().cast()
                );
                let oc = crate::f1_cpg_try!(b2_op, 51, eb, u[0] = cr.u[0]);
                let idx = oc.u[0] as usize as *mut c_void;
                let st = unsafe { sift_cpg_maint_lock(idx, true, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
                    return st;
                }
                cr.p[0] = idx;
                SiftStatus::Ok
            } else {
                let st = unsafe { sift_cpg_maint_unlock(cr.p[0], eb) };
                unsafe { sift_cpg_index_close(cr.p[0], ROW_EXCLUSIVE_LOCK) };
                st
            }
        }
        28 => {
            if !cr.b[0] {
                let index = cr.p[0];
                let ac = crate::f1_cpg_try!(b2_op, 5, eb, i[1] = cr.i[0]);
                let plain = ac.u[0] as usize as *mut c_void;
                let fc = crate::f1_cpg_try!(b2_op, 87, eb, p[0] = index);
                let mut nsegs = 0 as c_int;
                let segs = unsafe { sift_r3_dir_segs(plain, &mut nsegs) };
                let mut q = CpgCall::default();
                let in_rec = unsafe { b2_q(1, &mut q) != 0 };
                let mut bc = CpgCall::default();
                bc.p[0] = index;
                let _ = if !in_rec {
                    unsafe { b2_op(46, &mut bc, eb) }
                } else {
                    SiftStatus::Ok
                };
                cr.p[0] = plain;
                cr.p[1] = segs.cast();
                cr.p[2] = unsafe {
                    (&raw mut (*plain.cast::<crate::f1::store::store_ops::CSiftDirSnapshot>())
                        .nsegs)
                        .cast()
                };
                cr.p[3] = fc.u[0] as usize as *mut c_void;
                cr.i[0] = fc.i[1];
                cr.i[1] = fc.i[2];
                cr.i[2] = fc.i[3];
                cr.i[3] = fc.i[4];
                cr.b[0] = in_rec;
                cr.b[1] = !in_rec && bc.u[0] != 0;
            } else {
                let plain = cr.p[0];
                let (st, uc) = crate::f1_cpg_op!(b2_op, 106, eb, p[0] = plain);
                unsafe { sift_cpg_dir_free(plain) };
                if st != SiftStatus::Ok {
                    return st;
                }
                cr.i[0] = uc.u[0] as i64;
            }
            SiftStatus::Ok
        }
        29 => {
            let mut buf = ptr::null_mut();
            let st = unsafe {
                sift_cpg_palloc(
                    ptr::null_mut(),
                    256 * size_of::<R3ExtRowC>(),
                    false,
                    &mut buf,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut rs = ExtRowsC {
                row: buf.cast(),
                n: 0,
                max: 256,
            };
            let (st, ec) = crate::f1_cpg_op!(
                b2_op,
                88,
                eb,
                p[0] = cr.p[0],
                p[1] = (&raw mut rs).cast(),
                b[0] = false
            );
            if st == SiftStatus::Ok {
                cr.p[1] = rs.row.cast();
                cr.i[0] = i64::from(rs.n);
            }
            st
        }
        30 => {
            let mut t = R3SpaceC::default();
            let ec = crate::f1_cpg_try!(
                b2_op,
                88,
                eb,
                p[0] = cr.p[0],
                p[1] = (&raw mut t).cast(),
                b[0] = true
            );
            let sc = crate::f1_cpg_try!(b2_op, 45, eb, p[0] = cr.p[0]);
            cr.u[2] = sc.u[0];
            cr.p[1] = t.tail_what.cast_mut().cast();
            cr.i[0] = t.used;
            cr.i[1] = t.reusable;
            cr.i[2] = t.pending;
            cr.i[3] = i64::from(t.extents);
            cr.i[4] = t.largest;
            cr.i[5] = sc.i[1];
            cr.u[0] = t.tail_gen;
            cr.u[1] = t.tail_end;
            SiftStatus::Ok
        }
        31 => {
            let (index, sc) = (cr.p[0], cr.p[1].cast::<SiftColSchema>());
            let (paths, types) = (
                cr.p[2].cast::<*const c_char>(),
                cr.p[3].cast::<*const c_char>(),
            );
            let ncols = unsafe { (*sc).ncols.max(0) as usize };
            for k in 0..ncols {
                let lc = crate::f1_cpg_try!(
                    b2_op,
                    90,
                    eb,
                    p[0] = index,
                    p[1] = unsafe { (*sc).cols.add(k).cast() }
                );
                unsafe {
                    *paths.add(k) = lc.p[2].cast();
                    *types.add(k) = lc.p[3].cast();
                }
            }
            SiftStatus::Ok
        }
        32 => {
            let tc = crate::f1_cpg_try!(b2_op, 116, eb, i[1] = 1);
            let mut rf = false;
            let st = unsafe { sift_rs_maint_scope_refill(cr.p[0], true, &mut rf, eb) };
            if st != SiftStatus::Ok || !rf {
                return st;
            }
            loop {
                let mut more = false;
                let st = unsafe { sift_rs_maint_scope_merge_step(cr.p[0], true, &mut more, eb) };
                if st != SiftStatus::Ok || !more {
                    return st;
                }
            }
        }
        33 => {
            let indexoid = cr.u[0] as u32;
            let cx = unsafe { sift_cpg_mcxt_current() };
            let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
            let mut name: *const c_char = oid_s.as_ptr();
            let mut ws = WorkerStepArg {
                last: cr.b[0],
                worked: cr.b[1],
                res: 0,
            };
            let wc = crate::f1_cpg_try!(
                b2_op,
                69,
                eb,
                p[0] = (&raw mut ws).cast(),
                p[1] = cx.cast(),
                p[2] = (&raw mut name).cast(),
                u[0] = u64::from(indexoid),
                i[1] = 3
            );
            cr.i[0] = i64::from(if wc.u[0] != 0 { 2 } else { ws.res });
            SiftStatus::Ok
        }
        34 => {
            let indexoid = cr.u[0] as u32;
            let cut = cr.i[0] != 0;
            let mut freed = 0i64;
            let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
            if !idx.is_null() {
                let (_, mut q) = crate::f1_cpg_q!(b2_q, 21, p[0] = idx);
                if q.b[0] && unsafe { b2_q(1, &mut q) == 0 } {
                    if cut {
                        let (_, cc) = crate::f1_cpg_op!(b2_op, 58, eb, p[0] = idx);
                    } else if unsafe { sift_cpg_maint_lock(idx, false, eb) == SiftStatus::Ok } {
                        let (_, swc) = crate::f1_cpg_op!(b2_op, 43, eb, p[0] = idx);
                        freed = swc.u[0] as i64;
                        let _ = unsafe { sift_cpg_maint_unlock(idx, eb) };
                        if freed > 0 {
                            let rname = unsafe { CStr::from_ptr(q.p[1].cast()) }.to_string_lossy();
                            let msg = format!(
                                "sift: returned {freed} blocks that no segment lists to index \"{rname}\""
                            );
                            let mut ec = CpgCall::default();
                            let _ = unsafe {
                                let m = CString::new(msg).unwrap_or_default();
                                ec.i[0] = 0;
                                ec.i[1] = 0;
                                ec.i[2] = 15; // LOG
                                ec.p[0] = m.as_ptr().cast_mut().cast();
                                ec.p[1] = c"A rewrite or merge that was shut down or failed had written them.".as_ptr().cast_mut().cast();
                                b2_op(161, &mut ec, eb)
                            };
                        }
                    }
                }
                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
            }
            let (st, cc) = crate::f1_cpg_op!(b2_op, 64, eb);
            cr.i[1] = freed;
            st
        }
        _ => SiftStatus::Ok,
    }
}
