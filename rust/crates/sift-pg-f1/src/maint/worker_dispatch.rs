//! Rust orchestration for Format 1 maintenance ops (`sift_cpg_mnt_op`,
//! `sift_cpg_mnt_*` callbacks, `sift_col_dv_settle_*`, `sift_col_net_write`,
//! `r3_rebaseline_step`, `sift_rs_maint_worker_step`) moved out of `f1_pg_maint.c`
//! and `f1_pg_maint_fold.c`.

use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use core::mem::size_of;
use core::ptr;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_index_close, sift_cpg_log_maint,
    sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc,
    sift_cpg_rel_close, sift_cpg_rel_indrelid, sift_cpg_rel_nblocks, sift_cpg_rel_open,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_wt_begin, sift_cpg_wt_finish,
};
use crate::core::batch::sift_cbatch_create;
use crate::leaf::maintenance_callbacks::{seg_set_xstamp_entry, seg_xstamp_of_entry};
use crate::leaf::segment_callbacks::sift_r3_dir_segs;
use crate::maint::inspect_orch::R3ExtRowC;
use crate::maint::merge_driver::sift_rs_maint_rewrite_due_idx;
use crate::maint::merge_step::sift_rs_maint_scope_merge_step;
use crate::maint::scope_refill::{
    sift_rs_maint_scope_refill, sift_rs_maint_scope_run_add, sift_rs_maint_scope_run_batch,
    sift_rs_maint_scope_run_begin, sift_rs_maint_scope_run_end, sift_rs_maint_scope_run_write_wrap,
};
use crate::maint::sql_worker::PromotePrepC;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::sift_scope_fill_stamps;
use crate::scope::floor_sample::sift_rs_scope_floor_lower;
use crate::seg::seg_core_exports::sift_rs_col_dir_read;
use crate::store::eng::{sift_xstamp_make, sift_xstamp_settle};
use crate::table::col::api::SiftColSchema;
use crate::track::drop::sift_rs_col_track_clean_orphans;
use crate::track::track::{
    sift_rs_col_track_rearm, sift_rs_col_track_rearmable, sift_rs_col_track_rebaseline,
};
use crate::wbuf::arena::sift_rs_cwbuf_arena_drop;
use crate::wbuf::lookup::{sift_rs_cwbuf_pages, sift_rs_cwbuf_summary};
use crate::wbuf::pending::sift_rs_cwbuf_flag_sealed;
use crate::wbuf::stream::{
    sift_cwbuf_stream_batches, sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_close,
    sift_rs_cwbuf_stream_next, sift_rs_cwbuf_stream_open, sift_rs_cwbuf_stream_rewind,
};
use sift_pg_core::sys::root::extent::SiftExtent;

use super::maintenance_hooks::*;

pub(super) unsafe fn sift_cpg_mnt_op_hi(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        20 => unsafe { mnt_op_worker_run(cr, eb) },
        21 => {
            let (st, oc) = unsafe { pg::raw::inspect_expect(cr.u[0], cr.p[0], eb) };
            if st == SiftStatus::Ok {
                cr.p[0] = oc as usize as *mut c_void;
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
    let mut nsegs = 0;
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
            crate::try_status!(unsafe { ma.apply(index, eb) });
        }
    }
    if cr.i[1] < 0 {
        return SiftStatus::Ok;
    }
    let s = unsafe { segs.add(cr.i[1] as usize) };
    let cur = unsafe { sift_cpg_mcxt_current() };
    let mut cx = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_cpg_mcxt_create(cur, c"sift_col promote".as_ptr(), false, &mut cx, eb)
    });
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let rc = crate::pg_value!(unsafe { pg::raw::private_relation(index, true, cx.cast(), eb) });
    let schema = rc.2.cast::<SiftColSchema>();
    let policy = rc.3;
    let pagg_ptr = rc.4.cast::<SiftCPaggSpecC>();
    let cut = rc.5.cast::<c_int>();
    let ncut = rc.7 as c_int;
    let key_cut = rc.10;
    let track = rc.11;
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
    crate::try_status!(unsafe { sift_rs_cwbuf_flag_sealed(index, s.cast(), eb) });
    let mut bpages = 0u64;
    crate::try_status!(unsafe {
        sift_rs_cwbuf_summary(index, s.cast(), &mut ps.records, &mut bpages, eb)
    });
    let st =
        unsafe { sift_rs_cwbuf_stream_open(index, s.cast(), schema, &mut ps.xw, &mut ps.st, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    ps.nb = unsafe { sift_cwbuf_stream_batches(ps.st) };
    ps.ba = unsafe { sift_cbatch_create(cx, schema) };
    if ps.nb > 0 {
        crate::try_status!(unsafe { sift_cpg_wt_begin(index, 1, &mut ps.wt, eb) });
        let rows = unsafe { sift_cwbuf_stream_rows(ps.st) };
        crate::try_status!(unsafe {
            crate::maint::merge_hooks::maint_scope_fill_begin_rs(
                index,
                cx,
                rows,
                &mut ps.sf,
                &mut ps.fill,
                eb,
            )
        });
    }
    let mut ufloor = 0u32;
    let _ = unsafe { maint_floor_rows_rs(index, &mut ufloor, eb) };
    let (_, ac) = unsafe { pg::raw::colk_aim_rows(index, eb) };
    let qc = unsafe { crate::leaf::helpers::maintenance_index_info(index) };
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
            is_index: qc.8,
            key_cut,
            cut,
            ncut,
            unit_floor: ufloor,
            aim: ac as u32,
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
        crate::try_status!(unsafe {
            sift_rs_maint_scope_run_begin(ps.index, ps.sf, ps.cx, &mut run, eb)
        });
        crate::try_status!(unsafe { sift_rs_cwbuf_stream_rewind(ps.st, eb) });
        loop {
            let mut got = false;
            crate::try_status!(unsafe { sift_rs_cwbuf_stream_next(ps.st, ps.ba, &mut got, eb) });
            if !got {
                break;
            }
            crate::try_status!(unsafe { sift_rs_maint_scope_run_batch(run, ps.ba, eb) });
            let nr = unsafe { (*ps.ba).nrows };
            crate::try_status!(unsafe { sift_rs_maint_scope_run_add(run, ps.ba, 0, nr, eb) });
        }
        let mut nw = 0;
        crate::try_status!(unsafe {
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
        });
        ps.nneu += nw;
        crate::try_status!(unsafe { sift_rs_maint_scope_run_end(run, eb) });
        for i in 1..(ps.nneu as usize) {
            ps.neu[i].flags |= ps.neu[0].flags & B2_SEG_ROOTS;
        }
        unsafe { sift_scope_fill_stamps(ps.sf.cast(), &mut ps.stamps) };
    }
    unsafe { crate::conn::pg_ops::sift_conn_fill_end(ps.fill.cast()) };
    if ps.track {
        seg_set_xstamp_entry(&mut ps.neu[0], unsafe {
            sift_xstamp_make((&raw mut ps.xw).cast())
        });
    }
    unsafe { sift_cpg_wt_finish(ps.wt, eb) }
}

pub(super) unsafe fn mnt_op_promote_commit(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let ps = unsafe { Box::from_raw(cr.p[0].cast::<PromoteState>()) };
    crate::try_status!(unsafe { sift_rs_cwbuf_stream_close(ps.st, eb) });
    if cr.b[0] {
        let (mut npages, mut pages) = (0, ptr::null_mut());
        crate::try_status!(unsafe {
            sift_rs_cwbuf_pages(ps.index, ps.s.cast(), &mut npages, &mut pages, eb)
        });
        if ps.stamps.n > 0 {
            crate::try_status!(unsafe { sift_rs_scope_floor_lower(ps.index, &ps.stamps, eb) });
        }
        crate::pg_value!(unsafe {
            pg::raw::maint_promote_n(
                ps.index,
                (*ps.s).seg_gen,
                ps.records,
                ps.neu.as_ptr().cast_mut().cast(),
                if ps.nb > 0 { i64::from(ps.nneu) } else { 0 },
                pages.cast(),
                i64::from(npages),
                ps.start,
                cr.u[0],
                eb,
            )
        });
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
        crate::pg_value!(unsafe {
            pg::raw::directory_change(
                index,
                core::ptr::null_mut(),
                (&raw mut ext).cast(),
                1,
                0,
                true,
                eb,
            )
        });
    }
    let mc = crate::pg_value!(unsafe { pg::raw::merge_transaction(i64::from(workers), index, eb) });
    if mc != 0 || gapn > 0 {
        crate::try_status!(unsafe { sift_cpg_maint_lock(index, true, eb) });
        let _ = unsafe { pg::raw::recycle(index, eb) };
        let _ = unsafe { pg::raw::maint_orphan_sweep(index, eb) }.0;
        let _ = unsafe { pg::raw::col_options(index, eb) }.0;
        return unsafe { sift_cpg_maint_unlock(index, eb) };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_track_step(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let index = cr.p[0];
    let start = unsafe { sift_cpg_now_ts() };
    let mut step = 0i64; // SIFT_MSTEP_DONE
    let in_rec = unsafe { pg::recovery_in_progress() != 0 };
    let q = unsafe { pg::index_state(index) };
    let ready = q.1 && unsafe { pg::index_ready(index) != 0 && pg::indisvalid(index) != 0 };
    let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
    if !in_rec && ready && heapoid != 0 {
        let mut heap = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb)
        });
        if !unsafe { crate::track::sift_col_track_on(index) } {
            let mut cl = false;
            let _ = unsafe { sift_rs_col_track_clean_orphans(heapoid, &mut cl, eb) };
            step = if cl { 0 } else { 2 };
        } else {
            let mut rable = false;
            let _ = unsafe { sift_rs_col_track_rearmable(index, heap, &mut rable, eb) };
            if rable {
                let (_, lkc) = unsafe {
                    pg::raw::conditional_lock_relation_oid(
                        u64::from(heapoid),
                        i64::from(SHARE_ROW_EXCLUSIVE_LOCK),
                        eb,
                    )
                };
                let mut armed = false;
                if lkc != 0 {
                    let _ = unsafe { sift_rs_col_track_rearm(index, heap, &mut armed, eb) };
                }
                let log_and_note = |msg: &'static core::ffi::CStr| {
                    let _ = unsafe { sift_cpg_log_maint(index, msg.as_ptr(), start, -1, -1, eb) };
                    unsafe { pg::raw::worker_ok(index, 3, start, eb) };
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
                    unsafe { pg::raw::worker_ok(index, 3, start, eb) };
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
    let cc = crate::pg_value!(unsafe {
        pg::raw::maint_worker_connect(cr.u[0], errctx.as_mut_ptr().cast(), eb)
    });
    let indexoid = cc as u32;
    let cx = unsafe { sift_cpg_mcxt_current() };
    let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
    let mut name: *const c_char = oid_s.as_ptr();
    if kind == 2 {
        return unsafe {
            pg::raw::worker_transaction(
                u64::from(indexoid),
                cx.cast(),
                (&raw mut name).cast(),
                core::ptr::null_mut(),
                2,
                eb,
            )
            .0
        };
    }
    let (st, sc) = unsafe {
        pg::raw::maint_stay_begin(u64::from(indexoid), if kind == 1 { 3 } else { 2 }, eb)
    };
    if st != SiftStatus::Ok || sc == 0 {
        return st;
    }
    let wc = crate::pg_value!(unsafe {
        pg::raw::worker_transaction(
            u64::from(indexoid),
            cx.cast(),
            (&raw mut name).cast(),
            core::ptr::null_mut(),
            i64::from(kind),
            eb,
        )
    });
    if wc == 0 {
        return unsafe { pg::raw::maint_worker_stay(u64::from(indexoid), start, eb).0 };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn mnt_op_dir_read(cr: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let index = cr.p[0];
    let (mut snap, mut segs, mut nsegs) = (ptr::null_mut(), ptr::null_mut(), 0);
    if cr.b[0] {
        crate::try_status!(unsafe {
            sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut snap, eb)
        });
        segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    } else {
        let (mut ver, mut meta) = (0u64, ptr::null_mut());
        crate::try_status!(unsafe {
            sift_cpg_dir_read(
                index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
            )
        });
    }
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(index) };
    let mut sc_ptr = ptr::null_mut();
    let mut ncols = 0u64;
    if q.8 {
        let (_, rc) = unsafe { pg::raw::private_relation(index, false, core::ptr::null_mut(), eb) };
        sc_ptr = rc.2;
        if !sc_ptr.is_null() {
            ncols = unsafe { (*sc_ptr.cast::<SiftColSchema>()).ncols as u64 };
        }
    }
    let mut nblocks = 0u32;
    let _ = unsafe { sift_cpg_rel_nblocks(index, &mut nblocks, eb) };
    let (_, tc) = unsafe { pg::raw::tomb_find_seg(snap, index, eb) };
    let mq = unsafe { pg::maint_requested_at(snap) };
    let (hw, sb_blk, last_sh) = (mq.1 as u32, mq.2 as u32, mq.3);
    let (_, sbc) = (sift_abi::SiftStatus::Ok, unsafe {
        pg::shrink_block_name(i64::from(sb_blk))
    });
    cr.p[0] = snap;
    cr.p[1] = segs.cast();
    cr.p[2] = sbc;
    cr.p[3] = sc_ptr;
    cr.i[0] = i64::from(nsegs);
    cr.i[1] = i64::from(nblocks);
    cr.i[2] = i64::from(hw);
    cr.i[3] = i64::from(sb_blk);
    cr.i[4] = last_sh;
    cr.i[5] = tc as i64;
    cr.u[0] = ncols;
    cr.b[0] = unsafe { pg::recovery_in_progress() != 0 };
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
            crate::try_status!(unsafe { sift_rs_maint_rewrite_due_idx(index, &mut why, eb) });
            cr.p[0] = why.cast_mut().cast();
            if !cr.b[0] {
                let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
                let mut heap = ptr::null_mut();
                crate::try_status!(unsafe {
                    sift_cpg_rel_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb)
                });
                let CpgDirRead { snap, meta, .. } = match unsafe { cpg_dir_read(index, eb) } {
                    Ok(d) => d,
                    Err(st) => {
                        unsafe { sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK) };
                        return st;
                    }
                };
                let (_, rc) = unsafe { pg::raw::col_index_ref(index, eb) };
                let (_, tc) = unsafe { pg::raw::pgstat_fetch_stat_tabentry(heap, eb) };
                let env = unsafe { pg::worker_env() };

                cr.p[1] = rc;
                cr.u[0] = u64::from(heapoid);
                let mq = unsafe { pg::maint_requested_at(meta) };
                cr.i[3] = mq.4;
                cr.b[0] = tc.0 != 0;
                cr.b[1] = env.5;
                cr.b[2] = unsafe { pg::recovery_in_progress() != 0 };
                cr.b[3] = unsafe { pg::relpersistence(index) != 0 };
                if cr.b[0] {
                    cr.i[0] = tc.1;
                    cr.i[1] = tc.2;
                    cr.i[2] = tc.3;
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
                unsafe { pg::isnull(cr.p[0]) };
                return SiftStatus::Ok;
            }
            if cr.i[1] == 2 {
                let (st, ac) = unsafe { pg::raw::construct_array(cr.p[0], cr.i[0], eb) };
                if st == SiftStatus::Ok {
                    cr.u[0] = ac;
                }
                return st;
            }
            crate::pg_value!(unsafe {
                pg::raw::prevent_command_if_read_only(
                    c"sift.col_maintain()".as_ptr().cast_mut().cast(),
                    eb,
                )
            });
            let oc = crate::pg_value!(unsafe { pg::raw::mops_open_maintain(cr.u[0], eb) });
            let idx = oc;
            let (st, rc) = unsafe { pg::raw::mops_rewrite(idx, eb) };
            unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
            if st == SiftStatus::Ok {
                cr.b[0] = rc != 0;
            }
            st
        }
        27 => {
            if cr.b[0] {
                crate::pg_value!(unsafe {
                    pg::raw::prevent_command_if_read_only(
                        c"sift.col_repair()".as_ptr().cast_mut().cast(),
                        eb,
                    )
                });
                let oc = crate::pg_value!(unsafe { pg::raw::mops_open_maintain(cr.u[0], eb) });
                let idx = oc;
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
                let ac = crate::pg_value!(unsafe { pg::raw::dir_alloc(cr.i[0], eb) });
                let plain = ac;
                let fc = crate::pg_value!(unsafe { pg::raw::store_free_stats(index, eb) });
                let mut nsegs = 0;
                let segs = unsafe { sift_r3_dir_segs(plain, &mut nsegs) };

                let in_rec = unsafe { pg::recovery_in_progress() != 0 };
                let mut bc = 0;
                let _ = if !in_rec {
                    unsafe {
                        {
                            let (status, value) = pg::raw::maintenance_busy(index, eb);
                            bc = value;
                            status
                        }
                    }
                } else {
                    SiftStatus::Ok
                };
                cr.p[0] = plain;
                cr.p[1] = segs.cast();
                cr.p[2] = unsafe {
                    (&raw mut (*plain.cast::<crate::store::store_ops::CSiftDirSnapshot>()).nsegs)
                        .cast()
                };
                cr.p[3] = fc.0 as usize as *mut c_void;
                cr.i[0] = fc.1;
                cr.i[1] = fc.2;
                cr.i[2] = fc.3;
                cr.i[3] = fc.4;
                cr.b[0] = in_rec;
                cr.b[1] = !in_rec && bc != 0;
            } else {
                let plain = cr.p[0];
                let uc = unsafe { pg::cseg_dir_units(plain) };
                unsafe { sift_cpg_dir_free(plain) };
                cr.i[0] = uc as i64;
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
            let (st, _) =
                unsafe { pg::raw::store_extent_map(cr.p[0], false, (&raw mut rs).cast(), eb) };
            if st == SiftStatus::Ok {
                cr.p[1] = rs.row.cast();
                cr.i[0] = i64::from(rs.n);
            }
            st
        }
        30 => {
            let mut t = R3SpaceC::default();
            crate::pg_value!(unsafe {
                pg::raw::store_extent_map(cr.p[0], true, (&raw mut t).cast(), eb)
            });
            let sc = crate::pg_value!(unsafe { pg::raw::maint_shrink_target(cr.p[0], eb) });
            cr.u[2] = sc.0;
            cr.p[1] = t.tail_what.cast_mut().cast();
            cr.i[0] = t.used;
            cr.i[1] = t.reusable;
            cr.i[2] = t.pending;
            cr.i[3] = i64::from(t.extents);
            cr.i[4] = t.largest;
            cr.i[5] = sc.1;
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
                let lc = crate::pg_value!(unsafe {
                    pg::raw::col_leaf_path(index, (*sc).cols.add(k).cast(), eb)
                });
                unsafe {
                    *paths.add(k) = lc.0.cast();
                    *types.add(k) = lc.1.cast();
                }
            }
            SiftStatus::Ok
        }
        32 => {
            crate::pg_value!(unsafe { pg::raw::fill_wait(eb) });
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
            let wc = crate::pg_value!(unsafe {
                pg::raw::worker_transaction(
                    u64::from(indexoid),
                    cx.cast(),
                    (&raw mut name).cast(),
                    (&raw mut ws).cast(),
                    3,
                    eb,
                )
            });
            cr.i[0] = i64::from(if wc != 0 { 2 } else { ws.res });
            SiftStatus::Ok
        }
        34 => {
            let indexoid = cr.u[0] as u32;
            let cut = cr.i[0] != 0;
            let mut freed = 0i64;
            let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
            if !idx.is_null() {
                let q = unsafe { pg::index_state(idx) };
                if q.1 && unsafe { pg::recovery_in_progress() == 0 } {
                    if cut {
                        unsafe { pg::raw::mops_cut_free_end(idx, eb) };
                    } else if unsafe { sift_cpg_maint_lock(idx, false, eb) == SiftStatus::Ok } {
                        let (_, swc) = unsafe { pg::raw::maint_orphan_sweep(idx, eb) };
                        freed = swc as i64;
                        let _ = unsafe { sift_cpg_maint_unlock(idx, eb) };
                        if freed > 0 {
                            let rname = unsafe { CStr::from_ptr(q.3.cast()) }.to_string_lossy();
                            let msg = format!(
                                "sift: returned {freed} blocks that no segment lists to index \"{rname}\""
                            );

                            let _ = unsafe {
                                let m = CString::new(msg).unwrap_or_default();

                                // LOG

                                pg::raw::report(15, 0, m.as_ptr().cast_mut().cast(), c"A rewrite or merge that was shut down or failed had written them.".as_ptr().cast_mut().cast(), core::ptr::null_mut(), eb).0
                            };
                        }
                    }
                }
                unsafe { sift_cpg_index_close(idx, ROW_EXCLUSIVE_LOCK) };
            }
            let (st, _) = unsafe { pg::raw::commit_transaction_command(eb) };
            cr.i[1] = freed;
            st
        }
        _ => SiftStatus::Ok,
    }
}
