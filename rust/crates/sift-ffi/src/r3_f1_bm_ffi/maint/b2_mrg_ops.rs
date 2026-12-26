#![allow(unused_imports, dead_code)]
//! Rust orchestration for Format 1 merge PG hooks (`sift_cpg_mrg_op`,
//! `sift_cpg_mrg_exec_op`, `sift_cpg_mrg_rel_info`, `view_open`, `sift_cpg_mrg_*`)
//! and direct C-ABI maint/merge exports moved out of `f1_pg_maint.c` and
//! `f1_pg_maint_fold.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip7_core_root::range::SiftBound;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_rel_oid,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX};
use crate::r3_f1_bm_ffi::conn::pg_ops::{
    conn_fill_begin_rs, conn_stale_begin_rs, conn_stale_end_rs, conn_stale_rs, sift_conn_fill_end,
};
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_auto_keys_merge;
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_auto_keys_report;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_auto_redecide;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_redecide_busy;
use crate::r3_f1_bm_ffi::leaf_b1::{
    sift_r3_dir_copy, sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q};
use crate::r3_f1_bm_ffi::maint::b2_mnt::{R3DirMutArg, R3RefillArg, maint_use_partitions_rs};
use crate::r3_f1_bm_ffi::maint::fold::sift_rs_col_dv_fold;
use crate::r3_f1_bm_ffi::maint::fold::sift_rs_col_fold_due;
use crate::r3_f1_bm_ffi::maint::maint_part_kb;
use crate::r3_f1_bm_ffi::maint::merge_driver::{
    sift_rs_maint_mostly_dead_idx, sift_rs_maint_wbuf_read_due_idx,
    sift_rs_maint_wbuf_share_due_idx,
};
use crate::r3_f1_bm_ffi::maint::merge_exec::{
    MergeRelInfoC, MergeSliceC, sift_rs_maint_merge_segments,
};
use crate::r3_f1_bm_ffi::maint::merge_orch::sift_rs_maint_view_open_segs;
use crate::r3_f1_bm_ffi::maint::merge_step::sift_rs_col_merge_switch_idx;
use crate::r3_f1_bm_ffi::maint::ops::{
    sift_rs_col_adopt_partitions, sift_rs_col_build_merge, sift_rs_col_f1_track_step,
    sift_rs_col_maint_sql, sift_rs_col_maint_worker, sift_rs_col_stats,
    sift_rs_scope_stamp_concurrent,
};
use crate::r3_f1_bm_ffi::maint::orch::sift_rs_maint_keycut_spans;
use crate::r3_f1_bm_ffi::maint::pick::SbSpansC;
use crate::r3_f1_bm_ffi::maint::pick_orch::RewriteViewC;
use crate::r3_f1_bm_ffi::order::streams::sift_rs_colk_recorded;
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::scope::SiftScopeStampsC;
use crate::r3_f1_bm_ffi::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_carry, sift_scope_fill_hook,
    sift_scope_fill_stamps,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_sb_spans;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read;
use crate::r3_f1_ws_ffi::wbuf::arena::sift_rs_cwbuf_arena_asked_back;

use super::b2_mrg::*;

pub(crate) unsafe extern "C" fn sift_cpg_mrg_op(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        1 => {
            let index = cr.p[0];
            let p = if cr.i[0] > 0 { cr.i[0] } else { 1 };
            let mut q = CpgCall::default();
            q.p[0] = index;
            q.i[4] = p;
            q.i[5] = 1;
            let bud = unsafe { b2_q(22, &mut q) };
            let mut env = CpgCall::default();
            unsafe { b2_q(19, &mut env) };
            let (mut cut0, mut nscope) = (0i64, 0i64);
            if q.b[0] {
                let mut rc = CpgCall::default();
                rc.p[0] = index;
                rc.b[0] = false;
                let _ = unsafe { b2_op(117, &mut rc, eb) };
                nscope = rc.i[1];
                if q.b[1] {
                    cut0 = i64::from(unsafe { *rc.p[4].cast::<c_int>() });
                }
            }
            cr.u[0] = q.u[1];
            cr.u[1] = bud;
            cr.u[2] = q.u[2];
            cr.u[3] = q.u[3];
            cr.u[4] = u64::from(unsafe { sift_cpg_rel_oid(index) });
            cr.u[5] = q.i[3] as u64;
            cr.i[0] = cut0;
            cr.i[1] = nscope;
            cr.i[2] = q.i[0];
            cr.i[3] = q.i[1];
            cr.i[4] = q.i[2];
            cr.b[0] = q.b[0];
            cr.b[1] = q.b[1];
            cr.b[2] = env.b[3];
            SiftStatus::Ok
        }
        2 => {
            let (mut snap, mut segs, mut nsegs) = (ptr::null_mut(), ptr::null_mut(), 0 as c_int);
            if cr.b[0] {
                let st =
                    unsafe { sift_rs_col_dir_read(cr.p[0], 0, false, ptr::null(), &mut snap, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
            } else {
                let (mut ver, mut meta) = (0u64, ptr::null_mut());
                let st = unsafe {
                    sift_cpg_dir_read(
                        cr.p[0], &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            cr.p[0] = snap;
            cr.p[1] = segs.cast();
            cr.p[2] = snap;
            cr.i[0] = i64::from(nsegs);
            SiftStatus::Ok
        }
        3 => {
            if cr.b[0] {
                unsafe {
                    (*cr.p[0].cast::<crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot>())
                        .nsegs = cr.i[0] as c_int
                };
            } else {
                unsafe { sift_cpg_dir_free(cr.p[0]) };
            }
            SiftStatus::Ok
        }
        4 => {
            let mut v = ptr::null_mut();
            let st = unsafe { view_open_rs(cr.p[0], cr.p[1], cr.p[2].cast(), &mut v, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut uc = CpgCall::default();
            uc.p[0] = cr.p[1];
            let st = unsafe { b2_op(106, &mut uc, eb) };
            if st == SiftStatus::Ok {
                cr.p[0] = v.cast();
                cr.u[0] = uc.u[0];
            }
            st
        }
        5 => {
            let mut pc = CpgCall::default();
            pc.p[0] = cr.p[0];
            pc.p[1] = cr.p[1];
            let st = unsafe { b2_op(102, &mut pc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut uc = CpgCall::default();
            uc.p[0] = cr.p[1];
            let st = unsafe { b2_op(106, &mut uc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let (mut shared_listed, mut shared) = (0u64, 0u64);
            let mut nsegs = 0 as c_int;
            let segs = unsafe { sift_r3_dir_segs(cr.p[1], &mut nsegs) };
            let st = unsafe {
                crate::r3_f1_ct_ffi::core_store::sift_rs_f1_dir_shared_sbs(
                    segs.cast(),
                    nsegs,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut shared_listed,
                    &mut shared,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.u[0] = pc.u[0];
            cr.u[1] = uc.u[0];
            cr.u[2] = shared;
            cr.u[3] = shared_listed;
            SiftStatus::Ok
        }
        6 => unsafe { sift_r3_mem_assert_within(cr.p[0].cast(), eb) },
        7 => {
            let mut cxc = CpgCall::default();
            let st = unsafe { b2_op(108, &mut cxc, eb) };
            if st == SiftStatus::Ok {
                cr.p[0] = cxc.u[0] as usize as *mut c_void;
            }
            st
        }
        8 => {
            let mut pc = CpgCall::default();
            pc.p[0] = cr.p[0];
            pc.p[1] = cr.p[1];
            let st = unsafe { b2_op(1, &mut pc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut polc = CpgCall::default();
            polc.p[0] = cr.p[0];
            polc.i[0] = 3;
            let st = unsafe { b2_op(99, &mut polc, eb) };
            if st == SiftStatus::Ok {
                cr.i[0] = pc.u[0] as i64;
                cr.p[0] = pc.p[0];
                cr.p[1] = pc.p[1];
                cr.p[2] = polc.u[0] as usize as *mut c_void;
            }
            st
        }
        9 | 10 => {
            let mut pc = CpgCall::default();
            pc.p[0] = cr.p[0];
            pc.p[1] = cr.p[1];
            pc.p[2] = cr.p[2];
            pc.b[0] = cr.b[0];
            pc.i[0] = if op == 9 { 1 } else { 2 };
            let st = unsafe { b2_op(99, &mut pc, eb) };
            if st == SiftStatus::Ok {
                cr.i[0] = pc.u[0] as i64;
            }
            st
        }
        11 => {
            let mut ov = ptr::null_mut();
            let st = unsafe { sift_r3_dir_copy(cr.p[0], &mut ov, eb) };
            if st == SiftStatus::Ok {
                let mut nsegs = 0 as c_int;
                let segs = unsafe { sift_r3_dir_segs(ov, &mut nsegs) };
                cr.p[0] = ov;
                cr.p[1] = segs.cast();
                cr.p[2] = unsafe {
                    (&raw mut (*ov
                        .cast::<crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot>())
                    .nsegs)
                        .cast()
                };
            }
            st
        }
        12 => {
            let mut rc = CpgCall::default();
            rc.p[0] = cr.p[0];
            rc.p[1] = cr.p[1];
            rc.p[2] = cr.p[2];
            rc.p[3] = cr.p[3];
            rc.i[1] = cr.i[0];
            rc.i[2] = cr.i[1];
            rc.i[3] = cr.i[2];
            rc.u[0] = cr.i[3] as u64;
            rc.i[4] = cr.i[4];
            rc.i[5] = cr.i[5];
            unsafe { b2_op(36, &mut rc, eb) }
        }
        13 => {
            if cr.b[0] {
                cr.i[0] = unsafe { sift_cpg_now_ts() };
                SiftStatus::Ok
            } else {
                let cur = unsafe { sift_cpg_mcxt_current() };
                let mut step = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_mcxt_create(cur, c"sift col maint step".as_ptr(), true, &mut step, eb)
                };
                if st == SiftStatus::Ok {
                    let old = unsafe { sift_cpg_mcxt_switch(step) };
                    cr.p[0] = step.cast();
                    cr.p[1] = old.cast();
                }
                st
            }
        }
        14 => {
            if cr.b[0] {
                unsafe { sift_rs_col_redecide_busy(cr.p[0], &mut cr.b[0], eb) }
            } else {
                unsafe { sift_rs_col_auto_redecide(cr.p[0], eb) }
            }
        }
        15 => {
            if cr.b[0] {
                unsafe { sift_rs_col_auto_keys_report(cr.p[0], eb) }
            } else {
                unsafe {
                    sift_rs_col_auto_keys_merge(
                        cr.p[0],
                        cr.p[1].cast(),
                        cr.i[0] as c_int,
                        &mut cr.b[0],
                        eb,
                    )
                }
            }
        }
        17 => {
            let mut rec = false;
            let st = unsafe {
                sift_rs_colk_recorded(cr.p[0], cr.p[1].cast(), cr.i[0] as c_int, &mut rec, eb)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.b[1] = rec;
            if rec {
                let mut mc = CpgCall::default();
                mc.p[0] = cr.p[0];
                mc.p[1] = cr.p[1];
                mc.i[1] = cr.i[0];
                mc.i[2] = cr.i[1];
                mc.i[3] = cr.i[2];
                mc.b[0] = cr.b[0];
                let st = unsafe { b2_op(105, &mut mc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                cr.b[0] = mc.u[0] != 0;
            } else {
                cr.b[0] = false;
            }
            SiftStatus::Ok
        }
        18 => {
            let cur = unsafe { sift_cpg_mcxt_current() };
            let mut sc = CpgCall::default();
            sc.p[0] = cr.p[0];
            sc.p[1] = cur.cast();
            let st = unsafe { b2_op(83, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st_p = sc.u[0] as usize as *mut c_void;
            if st_p.is_null() {
                cr.b[0] = false;
                return SiftStatus::Ok;
            }
            let mut fc = CpgCall::default();
            fc.p[0] = st_p;
            let st = unsafe { b2_op(85, &mut fc, eb) };
            let mut ec = CpgCall::default();
            ec.p[0] = st_p;
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { b2_op(86, &mut ec, &mut eb2) };
            if st == SiftStatus::Ok {
                cr.b[0] = fc.u[0] != 0;
            }
            st
        }
        20 => {
            let index = cr.p[0];
            let s = cr.i[0] as usize;
            let mut rc = CpgCall::default();
            rc.p[0] = index;
            rc.b[0] = false;
            let st = unsafe { b2_op(117, &mut rc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.i[0] = i64::from(unsafe { *rc.p[5].cast::<c_int>().add(s) });
            if !cr.b[0] {
                let all = cr.p[1];
                let mut ansegs = 0 as c_int;
                let asegs = unsafe { sift_r3_dir_segs(all, &mut ansegs) };
                let mut ac = CpgCall::default();
                ac.i[1] = i64::from(ansegs);
                let st = unsafe { b2_op(5, &mut ac, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let f = ac.u[0] as usize as *mut c_void;
                let mut fnsegs = 0 as c_int;
                let fsegs = unsafe { sift_r3_dir_segs(f, &mut fnsegs) };
                let mut n = 0usize;
                for i in 0..(ansegs.max(0) as usize) {
                    let e = unsafe { *asegs.add(i) };
                    if (e.flags & SIFT_SEG_SCOPE) != 0 && ((e.flags >> 8) & 3) as usize == s {
                        unsafe { *fsegs.add(n) = e };
                        n += 1;
                    }
                }
                unsafe {
                    (*f.cast::<crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot>()).nsegs =
                        n as c_int
                };
                let st = unsafe { maint_use_partitions_rs(f, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                cr.p[0] = f;
                cr.p[1] = fsegs.cast();
                cr.p[2] = unsafe {
                    (&raw mut (*f
                        .cast::<crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot>())
                    .nsegs)
                        .cast()
                };
            }
            SiftStatus::Ok
        }
        22 => {
            if cr.b[0] {
                let mut cp = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_palloc(ptr::null_mut(), cr.u[0] as usize, false, &mut cp, eb)
                };
                if st == SiftStatus::Ok {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            cr.p[0].cast::<u8>(),
                            cp.cast::<u8>(),
                            cr.u[0] as usize,
                        )
                    };
                    cr.p[0] = cp;
                }
                st
            } else {
                let cur = unsafe { sift_cpg_mcxt_current() };
                let mut cx = ptr::null_mut();
                let st = unsafe { sift_cpg_mcxt_create(cur, cr.p[0].cast(), true, &mut cx, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                cr.p[0] = cx.cast();
                if cr.i[0] == 1 {
                    let mut mt = ptr::null_mut();
                    let st = unsafe {
                        sift_cpg_palloc(
                            ptr::null_mut(),
                            size_of::<crate::r3_f1_bm_ffi::abi::SiftMemTrackerC>(),
                            true,
                            &mut mt,
                            eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    let st = unsafe {
                        sift_r3_mem_init_sub(
                            mt.cast(),
                            c"col_rewrite".as_ptr(),
                            cx,
                            cr.u[0] as usize,
                            eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    cr.p[1] = mt;
                }
                SiftStatus::Ok
            }
        }
        _ => SiftStatus::Ok,
    }
}
