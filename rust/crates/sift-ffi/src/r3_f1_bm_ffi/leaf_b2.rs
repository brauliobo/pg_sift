//! Flat `sift_f1b2_op` / `sift_f1b2_q` PG leaf helpers, C->Rust callback dispatchers,
//! `maint_col_ops` vtable callbacks, and `sift_rs_col_stamps_sql` for Slice B Group 2.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::xstamp::SiftXStampC;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_arg_oid, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_index_close,
    sift_cpg_srf_init, sift_cpg_srf_put,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::maint::b2_fold::fold_dead_cb_rs;
use crate::r3_f1_bm_ffi::maint::b2_mnt::{
    ExtRowsC, R3DirMutArg, R3NetStepC, R3SpaceC, col_net_write_rs, maint_adopt_switch_rs,
    maint_refill_switch_rs, maint_set_roots_rs, maint_stamp_settled_rs, run_worker_body_rs,
};
use crate::r3_f1_bm_ffi::maint::b2_mrg::{
    maint_buffer_request_rs, maint_wbuf_read_due_rs, mrg_mostly_dead_rs,
};
use crate::r3_f1_bm_ffi::maint::inspect_orch::R3ExtRowC;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_bm_ffi::track::b2_drop::still_orphan_rs;

use crate::r3_f1_ct_ffi::core_f1_eng::{SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP};

unsafe extern "C" {
    pub(crate) fn sift_f1b2_op(op: u32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f1b2_q(op: u32, c: *mut CpgCall) -> u64;
}

/// Computes PostgreSQL `MAKE_SQLSTATE` for a 5-char ASCII SQLSTATE code.
#[inline]
pub(crate) const fn pg_sqlstate(code: &[u8; 5]) -> i64 {
    let c0 = (code[0].wrapping_sub(b'0') & 0x3F) as i64;
    let c1 = (code[1].wrapping_sub(b'0') & 0x3F) as i64;
    let c2 = (code[2].wrapping_sub(b'0') & 0x3F) as i64;
    let c3 = (code[3].wrapping_sub(b'0') & 0x3F) as i64;
    let c4 = (code[4].wrapping_sub(b'0') & 0x3F) as i64;
    c0 + (c1 << 6) + (c2 << 12) + (c3 << 18) + (c4 << 24)
}

#[inline]
pub(crate) unsafe fn b2_op(op: u32, c: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f1b2_op` guards all throwing PG calls inside `SIFT_HOST_TRY`.
    unsafe { sift_f1b2_op(op, c, eb) }
}

#[inline]
pub(crate) unsafe fn b2_q(op: u32, c: &mut CpgCall) -> u64 {
    // SAFETY: `sift_f1b2_q` only executes non-throwing PG accessors.
    unsafe { sift_f1b2_q(op, c) }
}

/// Central void C->Rust callback dispatcher for `f1_leaf_b2.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_cb_void(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    u0: u64,
    u1: u64,
) {
    match id {
        0 => {
            // SAFETY: `r3_dir_mut_cb` dispatches based on `R3DirMutArg.kind`.
            let arg = unsafe { &*c.cast::<R3DirMutArg>() };
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| match arg.kind {
                    0 => maint_adopt_switch_rs(b, arg.data, eb),
                    1 => maint_stamp_settled_rs(b, arg.data),
                    2 => maint_refill_switch_rs(a, b, arg.data, eb),
                    _ => maint_set_roots_rs(b, arg.data),
                });
            }
        }
        1 => {
            // SAFETY: `r3_net_write_cb` writes net pre-aggregates for one segment.
            unsafe {
                pg_rs_call(a, |eb| {
                    let st = &mut *c.cast::<R3NetStepC>();
                    let cur = crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_current();
                    let mut seg = ptr::null_mut();
                    let s = sift_rs_cseg_open(a, st.entry, cur, &mut seg, eb);
                    if s != SiftStatus::Ok {
                        return s;
                    }
                    let mut ne: c_int = 0;
                    let mut written: u64 = 0;
                    let s = col_net_write_rs(b, seg, st.entry, st.net, &mut ne, &mut written, eb);
                    if s != SiftStatus::Ok {
                        let mut eb2 = SiftErrBuf::zeroed();
                        let _ = sift_rs_cseg_close(seg, &mut eb2);
                        return s;
                    }
                    st.written = written;
                    if written == 0 {
                        let mut eb2 = SiftErrBuf::zeroed();
                        let _ = sift_rs_cseg_close(seg, &mut eb2);
                        let msg = std::ffi::CString::new(format!(
                            "the net pre-aggregates need {ne} extents, the header holds 500"
                        ))
                        .unwrap_or_default();
                        let mut ec = CpgCall::default();
                        ec.i[0] = 0;
                        ec.i[1] = pg_sqlstate(b"54000"); // ERRCODE_PROGRAM_LIMIT_EXCEEDED
                        ec.i[2] = 21; // ERROR
                        ec.p[0] = msg.as_ptr().cast_mut().cast();
                        ec.p[2] = c"Merge the segments first (sift.col_merge) so that the segment is written in fewer extents."
                            .as_ptr()
                            .cast_mut()
                            .cast();
                        return b2_op(161, &mut ec, eb);
                    }
                    sift_rs_cseg_close(seg, eb)
                });
            }
        }
        _ => {
            // SAFETY: `case 69` PG_TRY worker body wrapper.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    run_worker_body_rs(a, b, c, u0 as u32, u1 as c_int, eb)
                });
            }
        }
    }
}

/// Central u64-returning C->Rust callback dispatcher for `f1_leaf_b2.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_cb_u64(
    id: u32,
    a: *mut c_void,
    b: *const c_void,
    i0: i64,
    u0: u64,
    _c: *mut c_void,
) -> u64 {
    match id {
        0 => {
            let mut o = false;
            // SAFETY: `r3_mrg_mostly_dead`.
            unsafe { pg_rs_call(a, |eb| mrg_mostly_dead_rs(a, b.cast(), &mut o, eb)) };
            u64::from(o)
        }
        1 => {
            let mut o = false;
            // SAFETY: `r3_reads_wbuf_due`.
            unsafe { pg_rs_call(a, |eb| maint_wbuf_read_due_rs(a, &mut o, eb)) };
            u64::from(o)
        }
        2 => {
            let mut o = false;
            // SAFETY: `r3_reads_fold_due`.
            unsafe {
                pg_rs_call(a, |eb| {
                    crate::r3_f1_bm_ffi::maint::fold::sift_rs_col_fold_due(a, &mut o, eb)
                });
            }
            u64::from(o)
        }
        _ => {
            let mut o = false;
            // SAFETY: `still_orphan` inside `r3_drop_worker_drop_one_inner`.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    still_orphan_rs(i0 as u32, u0 as u32, &mut o, eb)
                });
            }
            u64::from(o)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_ext_cb(
    a: *mut c_void,
    w: *const c_char,
    g: u64,
    s: u32,
    nb: u64,
    p: bool,
) {
    // SAFETY: `a` points to `ExtRowsC` allocated by `maint/b2_mnt.rs`.
    unsafe {
        let r = &mut *a.cast::<ExtRowsC>();
        if r.n == r.max {
            r.max = (r.max * 2).max(256);
            let bytes = (r.max as usize) * core::mem::size_of::<R3ExtRowC>();
            let mut eb = SiftErrBuf::zeroed();
            let nr = crate::flip5_agg_exec::sift_host_realloc_huge(r.row.cast(), bytes, &mut eb);
            if nr.is_null() {
                return;
            }
            r.row = nr.cast();
        }
        *r.row.add(r.n as usize) = R3ExtRowC {
            what: w,
            seg_gen: g,
            start: s,
            _pad0: 0,
            nblocks: nb,
            pending: p,
            _pad1: [0; 7],
        };
        r.n += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_tally_cb(
    a: *mut c_void,
    w: *const c_char,
    g: u64,
    s: u32,
    nb: u64,
    p: bool,
) {
    // SAFETY: `a` points to `R3SpaceC` and `w` is a C string.
    unsafe {
        let t = &mut *a.cast::<R3SpaceC>();
        let is_free = !w.is_null() && core::ffi::CStr::from_ptr(w).to_bytes() == b"free extent";
        if is_free {
            if p {
                t.pending += nb as i64;
            } else {
                t.reusable += nb as i64;
            }
            t.extents += 1;
            t.largest = t.largest.max(nb as i64);
            return;
        }
        t.used += nb as i64;
        if u64::from(s) + nb > t.tail_end {
            t.tail_end = u64::from(s) + nb;
            t.tail_what = w;
            t.tail_gen = g;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_fold_dead_cb(
    tid: *mut sift_abi::ffi::CItemPointerData,
    arg: *mut c_void,
) -> bool {
    // SAFETY: delegates to binary search on sorted dead keys in `R3FoldRs`.
    unsafe { fold_dead_cb_rs(tid.cast(), arg) }
}

// ---- `maint_col_ops` vtable callbacks ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_bd_wbuf(
    index: *mut c_void,
    e: *const SiftSegEntry,
    cb: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool,
    st: *mut c_void,
    res: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            let mut tc = CpgCall::default();
            tc.i[1] = 11;
            let s = b2_op(116, &mut tc, eb);
            if s != SiftStatus::Ok || tc.u[0] != 0 {
                return s;
            }
            let mut out = 0i64;
            crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_bulkdelete(
                index,
                e.cast(),
                cb,
                st,
                res,
                &mut out,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_bd_imm(
    index: *mut c_void,
    e: *const SiftSegEntry,
    cb: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool,
    st: *mut c_void,
    res: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            let mut tc = CpgCall::default();
            tc.i[1] = 11;
            let s = b2_op(116, &mut tc, eb);
            if s != SiftStatus::Ok || tc.u[0] != 0 {
                return s;
            }
            let mut cxc = CpgCall::default();
            let s = b2_op(108, &mut cxc, eb);
            if s != SiftStatus::Ok {
                return s;
            }
            let scx = cxc.u[0] as usize as *mut sift_abi::HostMemCtx;
            let mut seg = ptr::null_mut();
            let s = sift_rs_cseg_open(index, e, scx, &mut seg, eb);
            if s != SiftStatus::Ok {
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_delete(scx, &mut eb2);
                return s;
            }
            let mut out = 0i64;
            let s = crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_bulkdelete(
                seg,
                cb as *const c_void,
                st,
                res,
                &mut out,
                eb,
            );
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = sift_rs_cseg_close(seg, &mut eb2);
            let _ = crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_delete(scx, &mut eb2);
            s
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_promote_next(
    index: *mut c_void,
    _prop: bool,
    _busy: *mut u64,
) -> c_int {
    let mut o = 0 as c_int;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::ops::sift_rs_maint_promote_next(index, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_merge_next(
    index: *mut c_void,
    force: bool,
    goal: c_int,
    _prop: bool,
    _busy: *mut u64,
) -> c_int {
    let mut o = 0 as c_int;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::merge_step::sift_rs_maint_merge_next(
                index, force, goal, &mut o, eb,
            )
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_net(index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::ops::sift_rs_maint_net_refresh(index, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_roots(index: *mut c_void, heap: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::ops::sift_rs_maint_roots_verify(index, heap, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_reap(index: *mut c_void, heap: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::ops::sift_rs_maint_reap_overflow(index, heap, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_switching(
    index: *mut c_void,
    old: *const u64,
    nold: c_int,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::ops::sift_rs_col_dv_rekey(
                index,
                old,
                nold,
                ptr::null(),
                0,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_relocated(
    index: *mut c_void,
    g1: u64,
    g2: u64,
    recut: u64,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::ops::sift_rs_maint_relocated(index, g1, g2, recut, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_rewrite_due(index: *mut c_void) -> *const c_char {
    let mut o = ptr::null();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::maint::merge_driver::sift_rs_maint_rewrite_due_idx(
                index, &mut o, eb,
            )
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_rewrite_all(why: *const c_char) -> bool {
    // SAFETY: pure Rust string check.
    unsafe { crate::r3_f1_bm_ffi::maint::sift_rs_maint_rewrite_all(why) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_vac_done(index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe { pg_rs_call(index, |eb| maint_buffer_request_rs(index, eb)) };
}

#[inline]
pub(crate) fn seg_xstamp_get(e: &SiftSegEntry) -> Option<u32> {
    if (e.flags & SIFT_SEG_XSTAMP) != 0 {
        Some(e.reserved)
    } else {
        None
    }
}

#[inline]
pub(crate) fn seg_xstamp_of_entry(e: &SiftSegEntry) -> SiftXStampC {
    if (e.flags & SIFT_SEG_XSTAMP) != 0 {
        SiftXStampC {
            next: e.reserved,
            base: 0,
            open: 0,
        }
    } else if (e.flags & SIFT_SEG_XPENDING) != 0 {
        SiftXStampC {
            next: e.reserved,
            base: e.pad,
            open: e.sum_dl,
        }
    } else {
        SiftXStampC {
            next: 0,
            base: 0,
            open: 0,
        }
    }
}

#[inline]
pub(crate) fn seg_set_xstamp_entry(e: &mut SiftSegEntry, st: SiftXStampC) {
    e.flags &= !(SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING);
    if st.next == 0 {
        return;
    }
    e.reserved = st.next;
    if st.open != 0 {
        e.flags |= SIFT_SEG_XPENDING;
        e.pad = st.base;
        e.sum_dl = u64::from(st.open);
    } else {
        e.flags |= SIFT_SEG_XSTAMP;
        e.pad = 0;
        e.sum_dl = 0;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_stamps_sql(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    // SAFETY: initializes materialized SRF.
    let st = unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let mut oc = CpgCall::default();
    oc.u[0] = u64::from(relid);
    // SAFETY: opens inspectable index via `sift_f1b2_op` case 92.
    let st = unsafe { b2_op(92, &mut oc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let index = oc.u[0] as usize as *mut c_void;
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
        ptr::null_mut(),
        ptr::null_mut(),
        0 as c_int,
        0u64,
        ptr::null_mut(),
    );
    // SAFETY: reads directory snapshot.
    let st = unsafe {
        sift_cpg_dir_read(
            index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_index_close(index, 0) };
        return st;
    }
    let mut out_st = SiftStatus::Ok;
    for i in 0..(nsegs.max(0) as usize) {
        // SAFETY: `segs[i]` within `[0, nsegs)`.
        let e = unsafe { &*segs.add(i) };
        if e.kind != SIFT_SEG_IMMUTABLE {
            continue;
        }
        let x = seg_xstamp_get(e);
        let vals: [usize; 3] = [
            e.seg_gen as usize,
            e.ndocs as usize,
            x.unwrap_or(0) as usize,
        ];
        let nulls = [false, false, x.is_none()];
        // SAFETY: emits row into SRF tuplestore.
        let st = unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
    }
    unsafe {
        sift_cpg_dir_free(snap);
        sift_cpg_index_close(index, 0);
    }
    out_st
}
