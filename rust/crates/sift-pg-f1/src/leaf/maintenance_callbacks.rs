//! `maint_col_ops` vtable callbacks, and `sift_rs_col_stamps_sql` for Slice B Group 2.

use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_arg_oid, sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_srf_init, sift_cpg_srf_put,
};
use crate::core::xstamp::SiftXStampC;
use crate::maint::fold_hooks::fold_dead_cb_rs;
use crate::maint::inspect_orch::ExtRowC;
use crate::maint::maintenance_hooks::{
    DirMutArg, ExtRowsC, NetStepC, SpaceC, col_net_write_rs, maint_adopt_switch_rs,
    maint_refill_switch_rs, maint_set_roots_rs, maint_stamp_settled_rs, run_worker_body_rs,
};
use crate::maint::merge_hooks::{
    maint_buffer_request_rs, maint_wbuf_read_due_rs, mrg_mostly_dead_rs,
};
use crate::seg::seg_core_exports::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::track::orphan_queue::still_orphan_rs;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::store::eng::{SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP};

unsafe extern "C" {}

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

/// Central void C->Rust callback dispatcher for `f1_pg_maint.c`.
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
            // SAFETY: `dir_mut_cb` dispatches based on `DirMutArg.kind`.
            let arg = unsafe { &*c.cast::<DirMutArg>() };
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
            // SAFETY: `net_write_cb` writes net pre-aggregates for one segment.
            unsafe {
                pg_rs_call(a.cast(), |eb| {
                    let st = &mut *c.cast::<NetStepC>();
                    let cur = crate::col::pg_prim::sift_cpg_mcxt_current();
                    let mut seg = ptr::null_mut();
                    crate::try_status!(sift_rs_cseg_open(a.cast(), st.entry, cur, &mut seg, eb));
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
                        // ERRCODE_PROGRAM_LIMIT_EXCEEDED
                        // ERROR

                        return pg::raw::report(21, pg_sqlstate(b"54000"), msg.as_ptr().cast_mut().cast(), core::ptr::null_mut(), c"Merge the segments first (sift.col_merge) so that the segment is written in fewer extents."
                            .as_ptr()
                            .cast_mut()
                            .cast(), eb).0;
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

/// Central u64-returning C->Rust callback dispatcher for `f1_pg_maint.c`.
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
            // SAFETY: `mrg_mostly_dead`.
            unsafe {
                pg_rs_call(a.cast(), |eb| {
                    mrg_mostly_dead_rs(a.cast(), b.cast(), &mut o, eb)
                })
            };
            u64::from(o)
        }
        1 => {
            let mut o = false;
            // SAFETY: `reads_wbuf_due`.
            unsafe {
                sift_pg_base::pg::frame::pg_result(a.cast(), || {
                    maint_wbuf_read_due_rs(a.cast(), &mut o)
                })
            };
            u64::from(o)
        }
        2 => {
            let mut o = false;
            // SAFETY: `reads_fold_due`.
            unsafe {
                sift_pg_base::pg::frame::pg_result(a.cast(), || {
                    crate::maint::fold::sift_rs_col_fold_due(a.cast(), &mut o)
                });
            }
            u64::from(o)
        }
        _ => {
            let mut o = false;
            // SAFETY: `still_orphan` inside `drop_worker_drop_one_inner`.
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
    // SAFETY: `a` points to `ExtRowsC` allocated by `maint/maintenance_hooks.rs`.
    unsafe {
        let r = &mut *a.cast::<ExtRowsC>();
        if r.n == r.max {
            r.max = (r.max * 2).max(256);
            let bytes = (r.max as usize) * core::mem::size_of::<ExtRowC>();
            let mut eb = SiftErrBuf::zeroed();
            let nr = sift_pg_agg_exec::sift_host_realloc_huge(r.row.cast(), bytes, &mut eb);
            if nr.is_null() {
                return;
            }
            r.row = nr.cast();
        }
        *r.row.add(r.n as usize) = ExtRowC {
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
    // SAFETY: `a` points to `SpaceC` and `w` is a C string.
    unsafe {
        let t = &mut *a.cast::<SpaceC>();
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
    // SAFETY: delegates to binary search on sorted dead keys in `FoldRs`.
    unsafe { fold_dead_cb_rs(tid.cast(), arg) }
}

// ---- `maint_col_ops` vtable callbacks ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_bd_wbuf(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    cb: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool,
    st: *mut c_void,
    res: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            if pg::test_mutant() {
                return SiftStatus::Ok;
            }
            let mut out = 0i64;
            crate::wbuf::lookup::sift_rs_cwbuf_bulkdelete(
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
    index: *mut HostRel,
    e: *const SiftSegEntry,
    cb: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool,
    st: *mut c_void,
    res: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            if pg::test_mutant() {
                return SiftStatus::Ok;
            }
            let cxc = crate::pg_value!(pg::raw::maint_segment_cx(eb));
            let scx = cxc as *mut sift_abi::HostMemCtx;
            let mut seg = ptr::null_mut();
            let s = sift_rs_cseg_open(index, e, scx, &mut seg, eb);
            if s != SiftStatus::Ok {
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = crate::col::pg_prim::sift_host_pg_mcxt_delete(scx, &mut eb2);
                return s;
            }
            let mut out = 0i64;
            let s = sift_pg_base::guard::run_ffi(eb, || {
                crate::seg::maint_exports::sift_rs_cseg_bulkdelete(
                    seg,
                    cb as *const c_void,
                    st,
                    res,
                    &mut out,
                )
            });
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = sift_rs_cseg_close(seg, &mut eb2);
            let _ = crate::col::pg_prim::sift_host_pg_mcxt_delete(scx, &mut eb2);
            s
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_promote_next(
    index: *mut HostRel,
    _prop: bool,
    _busy: *mut u64,
) -> c_int {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result_out(index, 0, |o| {
            crate::maint::ops::sift_rs_maint_promote_next(index, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_merge_next(
    index: *mut HostRel,
    force: bool,
    goal: c_int,
    _prop: bool,
    _busy: *mut u64,
) -> c_int {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result_out(index, 0, |o| {
            crate::maint::merge_step::sift_rs_maint_merge_next(index, force, goal, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_net(index: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::maint::ops::sift_rs_maint_net_refresh(index)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_roots(index: *mut HostRel, heap: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            crate::maint::ops::sift_rs_maint_roots_verify(index, heap)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_reap(index: *mut HostRel, heap: *mut HostRel) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::maint::ops::sift_rs_maint_reap_overflow(index, heap)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_switching(
    index: *mut HostRel,
    old: *const u64,
    nold: c_int,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::maint::ops::sift_rs_col_dv_rekey(index, old, nold, ptr::null(), 0)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_relocated(
    index: *mut HostRel,
    g1: u64,
    g2: u64,
    recut: u64,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::maint::ops::sift_rs_maint_relocated(index, g1, g2, recut)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_rewrite_due(index: *mut HostRel) -> *const c_char {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null(), |o| {
            crate::maint::merge_driver::sift_rs_maint_rewrite_due_idx(index, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_rewrite_all(why: *const c_char) -> bool {
    // SAFETY: pure Rust string check.
    unsafe { crate::maint::sift_rs_maint_rewrite_all(why) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_mops_vac_done(index: *mut HostRel) {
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
    crate::store::eng::seg_xstamp_from_fields(e.flags, e.reserved, e.pad, e.sum_dl)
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
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    // SAFETY: initializes materialized SRF.
    crate::try_status!(unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) });
    let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let (st, oc) = unsafe { pg::raw::inspect_expect(u64::from(relid), core::ptr::null_mut(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let index = oc as usize as *mut c_void;
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { cpg_dir_read(index.cast(), err) } {
        Ok(d) => d,
        Err(st) => {
            unsafe { sift_cpg_index_close(index.cast(), 0) };
            return st;
        }
    };
    let mut out_st = SiftStatus::Ok;
    for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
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
        sift_cpg_index_close(index.cast(), 0);
    }
    out_st
}
