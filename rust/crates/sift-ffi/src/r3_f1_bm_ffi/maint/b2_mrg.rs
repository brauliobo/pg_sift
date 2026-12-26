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

pub(super) use crate::abi::consts::SIFT_SEG_SCOPE;
pub(super) use crate::r3_f1_bm_ffi::abi::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYTID, SIFT_SEG_KEYED};

pub(crate) unsafe fn maint_scope_fill_begin_rs(
    index: *mut c_void,
    cx: *mut HostMemCtx,
    rows: u64,
    sf_out: *mut *mut c_void,
    fill_out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut conn = ptr::null_mut();
    let st = unsafe { conn_fill_begin_rs(index, cx, rows, &mut conn, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut sf = ptr::null_mut();
    let st = unsafe { sift_rs_scope_fill_begin(index, cx, rows, &mut sf, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *sf_out = sf.cast() };
    if !sf.is_null() {
        let mut rc = CpgCall::default();
        rc.p[0] = index;
        rc.p[1] = cx.cast();
        rc.b[0] = true;
        let st = unsafe { b2_op(117, &mut rc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let nconn = rc.i[2] as c_int;
        let hook = unsafe { sift_scope_fill_hook(sf, conn.cast(), nconn) };
        unsafe { *fill_out = hook.cast() };
    } else {
        unsafe { *fill_out = conn.cast() };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn seg_spans_rs(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let idx = unsafe { (*seg).index };
    let mut q = CpgCall::default();
    q.p[0] = idx;
    unsafe { b2_q(22, &mut q) };
    if !(q.b[0] && q.b[1]) {
        let mut r = ptr::null();
        let mut n = 0u32;
        let st = unsafe { sift_rs_cseg_sb_spans(seg, &mut r, &mut n, eb) };
        if st == SiftStatus::Ok {
            let e = unsafe { &(*seg).entry };
            let keyed = (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED;
            let by_tid = keyed && (e.flags & SIFT_SEG_BYTID) != 0;
            unsafe {
                *out = SbSpansC {
                    r: r.cast(),
                    n,
                    by_tid,
                    _pad0: 0,
                    _pad1: [0; 7],
                };
            }
        }
        return st;
    }
    let cur = unsafe { sift_cpg_mcxt_current() };
    unsafe { sift_rs_maint_keycut_spans(seg, cur, out) };
    SiftStatus::Ok
}

unsafe extern "C" fn vo_spans_cb(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_spans_rs(seg, out, eb) }
}

unsafe extern "C" fn vo_conn_cb(
    c: *mut c_void,
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { conn_stale_rs(c.cast(), seg, out, eb) }
}

unsafe extern "C" fn vo_scope_cb(
    s: *mut c_void,
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s;
    c.p[1] = seg.cast();
    let st = unsafe { b2_op(84, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(super) unsafe fn view_open_rs(
    index: *mut c_void,
    snap: *const c_void,
    cx: *mut HostMemCtx,
    out: *mut *mut RewriteViewC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(cx, size_of::<RewriteViewC>(), true, &mut raw, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let v = raw.cast::<RewriteViewC>();
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    let room = nsegs.max(1) as usize;
    let mut q = CpgCall::default();
    q.p[0] = index;
    unsafe { b2_q(22, &mut q) };
    let kc = q.b[0] && q.b[1];
    let mut conn = ptr::null_mut();
    let st = unsafe { conn_stale_begin_rs(index, cx, &mut conn, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut sc_c = CpgCall::default();
    sc_c.p[0] = index;
    sc_c.p[1] = cx.cast();
    let st = unsafe { b2_op(83, &mut sc_c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let scope = sc_c.u[0] as usize as *mut c_void;
    macro_rules! alloc_z {
        ($ty:ty, $n:expr) => {{
            let mut p = ptr::null_mut();
            let s = unsafe { sift_cpg_palloc(cx, ($n) * size_of::<$ty>(), true, &mut p, eb) };
            if s != SiftStatus::Ok {
                return s;
            }
            p.cast::<$ty>()
        }};
    }
    let vr = unsafe { &mut *v };
    vr.imm = alloc_z!(SiftSegEntry, room);
    vr.seg = alloc_z!(*mut SiftColSegmentC, room);
    vr.span = alloc_z!(SbSpansC, room);
    vr.over = alloc_z!(bool, room);
    vr.stale = alloc_z!(bool, room);
    vr.kover = alloc_z!(bool, room);
    vr.klo = alloc_z!(i64, room);
    vr.khi = alloc_z!(i64, room);
    vr.part = alloc_z!(c_int, room);
    for i in 0..room {
        unsafe { *vr.part.add(i) = -1 };
    }
    let units = alloc_z!(u32, room);
    let (mut entries, mut part, mut nrec) = (ptr::null_mut(), ptr::null_mut(), 0 as c_int);
    if maint_part_kb.load(Ordering::Relaxed) > 0 && kc {
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let mut pc = CpgCall::default();
        pc.p[0] = index;
        pc.p[1] = snap.cast_mut();
        let st = unsafe { b2_op(1, &mut pc, eb) };
        if st == SiftStatus::Ok {
            nrec = pc.u[0] as c_int;
            entries = pc.p[0];
            part = pc.p[1];
            vr.lo = alloc_z!(SiftBound, nrec.max(1) as usize);
        }
        unsafe { sift_cpg_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut cut_leaf = 0 as c_int;
    if kc {
        let mut rc = CpgCall::default();
        rc.p[0] = index;
        rc.b[0] = false;
        let _ = unsafe { b2_op(117, &mut rc, eb) };
        cut_leaf = unsafe { *rc.p[4].cast::<c_int>() };
    }
    let st = unsafe {
        sift_rs_maint_view_open_segs(
            index,
            cx,
            segs,
            nsegs,
            v,
            units,
            kc,
            cut_leaf,
            conn.cast(),
            scope,
            vo_spans_cb,
            vo_conn_cb,
            vo_scope_cb,
            entries.cast(),
            part.cast(),
            nrec,
            eb,
        )
    };
    if !conn.is_null() {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { conn_stale_end_rs(conn, &mut eb2) };
    }
    if !scope.is_null() {
        let mut ec = CpgCall::default();
        ec.p[0] = scope;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b2_op(86, &mut ec, &mut eb2) };
    }
    if st == SiftStatus::Ok {
        unsafe { *out = v };
    }
    st
}

// ---- `sift_cpg_mrg_*` drop-in replacements ----

pub(crate) unsafe fn mrg_mostly_dead_rs(
    index: *mut c_void,
    e: *const SiftSegEntry,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_maint_mostly_dead_idx(index, e, out, eb) }
}

pub(crate) unsafe fn maint_wbuf_read_due_rs(
    index: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_maint_wbuf_read_due_idx(index, out, eb) }
}

pub(crate) unsafe fn maint_buffer_request_rs(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut env = CpgCall::default();
    unsafe { b2_q(19, &mut env) };
    let mut q = CpgCall::default();
    q.p[0] = index;
    if !env.b[2] || unsafe { b2_q(1, &mut q) != 0 || b2_q(3, &mut q) != 0 } {
        return SiftStatus::Ok;
    }
    let mut due = false;
    let st = unsafe { sift_rs_maint_wbuf_share_due_idx(index, &mut due, eb) };
    if st != SiftStatus::Ok || !due {
        return st;
    }
    let mut rc = CpgCall::default();
    rc.p[0] = index;
    rc.i[1] = 3; // SIFT_WK_COL_READ_PROMOTE
    unsafe { b2_op(39, &mut rc, eb) }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_same_leaves_cb(
    a: *const SiftColSchema,
    b: *const SiftColSchema,
    idx: *mut c_void,
) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = a.cast_mut().cast();
    c.p[1] = b.cast_mut().cast();
    c.p[2] = idx;
    let mut eb = SiftErrBuf::zeroed();
    unsafe { b2_op(100, &mut c, &mut eb) == SiftStatus::Ok && c.u[0] != 0 }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_wbuf_decoded_cb(
    idx: *mut c_void,
    meta: *const c_void,
    seg_gen: u64,
) -> u64 {
    let mut c = CpgCall::default();
    c.p[0] = idx;
    c.p[1] = meta.cast_mut();
    c.u[0] = seg_gen;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { b2_op(101, &mut c, &mut eb) == SiftStatus::Ok } {
        c.u[0]
    } else {
        0
    }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_spans_cb(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { seg_spans_rs(seg, out, &mut eb) };
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_same_tier_cb(
    pol: *const c_void,
    e: *const SiftSegEntry,
    k: c_int,
) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = pol.cast_mut();
    c.p[1] = e.cast_mut().cast();
    c.i[1] = i64::from(k);
    let mut eb = SiftErrBuf::zeroed();
    unsafe { b2_op(98, &mut c, &mut eb) == SiftStatus::Ok && c.u[0] != 0 }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_mostly_dead_cb(
    idx: *mut c_void,
    e: *const SiftSegEntry,
) -> bool {
    let mut o = false;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { mrg_mostly_dead_rs(idx, e, &mut o, &mut eb) };
    o
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_sw_bound_cb(
    seg: *mut SiftColSegmentC,
    hi: bool,
    b: *mut SiftBound,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = seg.cast();
    c.p[1] = b.cast();
    c.b[0] = hi;
    let st = unsafe { b2_op(77, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *ok = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_cpg_mrg_rel_info(
    idx: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut MergeRelInfoC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = MergeRelInfoC::default() };
    let mut q = CpgCall::default();
    q.p[0] = idx;
    unsafe { b2_q(22, &mut q) };
    if !q.b[0] {
        return SiftStatus::Ok;
    }
    let mut rc = CpgCall::default();
    rc.p[0] = idx;
    rc.p[1] = cx.cast();
    rc.b[0] = true;
    let st = unsafe { b2_op(117, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ac = CpgCall::default();
    ac.p[0] = idx;
    let _ = unsafe { b2_op(78, &mut ac, eb) };
    let mut sc = CpgCall::default();
    sc.p[0] = idx;
    let _ = unsafe { b2_op(79, &mut sc, eb) };
    let o = unsafe { &mut *out };
    o.is_index = true;
    o.r = rc.p[0];
    o.schema = rc.p[1].cast();
    o.policy = rc.p[2];
    o.pagg = rc.p[3].cast();
    o.key_cut = rc.b[0];
    o.ncut = rc.i[0] as c_int;
    o.nscope = rc.i[1] as c_int;
    o.nconn = rc.i[2] as c_int;
    for i in 0..(o.ncut.max(0) as usize).min(SIFT_COL_CUT_MAX) {
        o.cut[i] = unsafe { *rc.p[4].cast::<c_int>().add(i) };
    }
    let scope_cols = rc.u[0] as usize as *const bool;
    for s in 0..(o.nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
        o.scope_leaf[s] = unsafe { *rc.p[5].cast::<c_int>().add(s) };
        o.scope_cols[s] = unsafe { scope_cols.add(s * 128) };
    }
    o.aim_rows = ac.u[0] as u32;
    o.heap_sbs = sc.u[0];
    SiftStatus::Ok
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_exec_op(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        1 => unsafe {
            maint_scope_fill_begin_rs(
                cr.p[0],
                cr.p[1].cast(),
                cr.u[0],
                &mut cr.p[3],
                &mut cr.p[2],
                eb,
            )
        },
        2 => {
            cr.i[1] = i64::from(unsafe {
                crate::r3_f1_bm_ffi::scope::fill::sift_scope_cut(
                    cr.p[0],
                    cr.i[0] as c_int,
                    cr.p[1].cast(),
                )
            });
            SiftStatus::Ok
        }
        3 => {
            let mut sc = CpgCall::default();
            sc.p[0] = cr.p[0];
            sc.p[1] = cr.p[1];
            sc.i[1] = cr.i[0];
            sc.u[0] = cr.u[0];
            sc.u[1] = cr.u[1];
            sc.u[2] = cr.u[2];
            sc.u[3] = cr.u[3];
            unsafe { b2_op(81, &mut sc, eb) }
        }
        4 => {
            let mut stamps = SiftScopeStampsC::default();
            unsafe {
                sift_scope_fill_stamps(cr.p[1].cast(), &mut stamps);
                sift_conn_fill_end(cr.p[2].cast());
            }
            let mut ic = CpgCall::default();
            ic.p[0] = cr.p[0];
            ic.p[1] = cr.p[3];
            ic.i[1] = cr.i[0];
            let st = unsafe { b2_op(37, &mut ic, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut rf = R3RefillArg {
                old: ic.p[0].cast(),
                nold: cr.i[0] as c_int,
                neu: cr.p[4].cast(),
                nneu: cr.i[1] as c_int,
                ents: cr.p[5].cast(),
                nents: cr.i[2] as c_int,
                mine: &stamps,
            };
            let mut ma = R3DirMutArg {
                kind: 2,
                data: (&raw mut rf).cast(),
            };
            let mut uc = CpgCall::default();
            uc.p[0] = cr.p[0];
            uc.p[1] = (&raw mut ma).cast();
            uc.p[2] = ic.p[1];
            uc.i[1] = ic.i[0];
            uc.i[2] = cr.i[1];
            unsafe { b2_op(6, &mut uc, eb) }
        }
        5 => {
            let mut pc = CpgCall::default();
            pc.p[0] = cr.p[0];
            unsafe { b2_op(76, &mut pc, eb) }
        }
        6 => {
            let mut fill = ptr::null_mut();
            let st = unsafe { conn_fill_begin_rs(cr.p[0], cr.p[1].cast(), cr.u[0], &mut fill, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if cr.b[0] {
                let mut sf = ptr::null_mut();
                let st = unsafe {
                    sift_rs_scope_fill_carry(cr.p[0], cr.p[1].cast(), cr.p[2].cast(), &mut sf, eb)
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                fill = unsafe { sift_scope_fill_hook(sf, fill.cast(), cr.i[0] as c_int) }.cast();
            }
            cr.p[3] = fill.cast();
            SiftStatus::Ok
        }
        7 => {
            unsafe { sift_conn_fill_end(cr.p[0].cast()) };
            SiftStatus::Ok
        }
        8 => {
            let mut tc = CpgCall::default();
            tc.i[1] = 2;
            tc.p[0] = cr.p[0];
            unsafe { b2_op(116, &mut tc, eb) }
        }
        9 => {
            let mut tc = CpgCall::default();
            tc.i[1] = if cr.i[0] == 1 {
                3
            } else if cr.i[0] == 2 {
                4
            } else {
                5
            };
            tc.b[0] = cr.b[0];
            unsafe { b2_op(116, &mut tc, eb) }
        }
        10 => {
            if !cr.p[0].is_null() {
                let st = unsafe { sift_r3_mem_assert_within(cr.p[0].cast(), eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            if !cr.p[1].is_null() {
                return unsafe { sift_r3_mem_assert_within(cr.p[1].cast(), eb) };
            }
            SiftStatus::Ok
        }
        11 => {
            let mut ic = CpgCall::default();
            ic.p[0] = cr.p[0];
            ic.p[1] = cr.p[1];
            ic.i[1] = cr.i[0];
            let st = unsafe { b2_op(37, &mut ic, eb) };
            if st == SiftStatus::Ok {
                cr.u[0] = ic.u[0];
            }
            st
        }
        12 => {
            let mut nsegs = 0 as c_int;
            let segs = unsafe { sift_r3_dir_segs(cr.p[0], &mut nsegs) };
            cr.p[1] = segs.cast();
            cr.i[0] = i64::from(nsegs);
            SiftStatus::Ok
        }
        13 => {
            let (mut m1, mut m2, mut m3) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            let sz = size_of::<crate::r3_f1_bm_ffi::abi::SiftMemTrackerC>();
            for dst in [&mut m1, &mut m2, &mut m3] {
                let st = unsafe { sift_cpg_palloc(ptr::null_mut(), sz, true, dst, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            let b = cr.u[0] as usize;
            let st = unsafe {
                sift_r3_mem_init_sub(m1.cast(), c"col_merge".as_ptr(), cr.p[0].cast(), b, eb)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe {
                sift_r3_mem_init_sub(
                    m2.cast(),
                    c"col_merge_inputs".as_ptr(),
                    cr.p[1].cast(),
                    b * 2 / 5,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut pq = CpgCall::default();
            pq.p[0] = m2;
            pq.p[1] = m1;
            unsafe { b2_q(31, &mut pq) };
            let st = unsafe {
                sift_r3_mem_init_sub(
                    m3.cast(),
                    c"col_merge_window".as_ptr(),
                    cr.p[2].cast(),
                    b / 5,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.p[3] = m2;
            cr.p[4] = m3;
            SiftStatus::Ok
        }
        _ => SiftStatus::Ok,
    }
}

pub(crate) use super::b2_mrg_ops::sift_cpg_mrg_op;
