#![allow(unused_imports, dead_code)]
use super::pg_ops::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::pg_prim::sift_cpg_palloc;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SiftColFillC, SiftConnStampC,
};
use crate::r3_f1_bm_ffi::leaf_b1::{
    b1_op, b1_q, maintenance_work_mem, pg_prng_seed, pg_prng_uint64_range,
};
use crate::r3_f1_bm_ffi::scope::SiftScopeStampsC;
use crate::r3_f1_bm_ffi::scope::fill::{ScopeSrcC, SiftScopeFillHeadC};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_ct_ffi::core_f1_store_ops::{CSiftDirSnapshot, dir_read_rs};

use sift_abi::pg::{INT2OID, INT4OID, TEXTOID, UUIDOID};

pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
pub(crate) type SiftConnProbeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;

use super::pg_probe::*;

// =========================================================================
// Scope PG hooks (replacing `sift_r3_scope_*` in `f1_pg_scope.c`)
// =========================================================================

use super::pg_probe::{
    conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs, conn_probe_key_rs,
    conn_probe_keys_rs, conn_probe_open_rs, conn_probe_reads_rs, conn_scan_pairs_rs,
    conn_slot_code_rs, conn_slot_word_rs,
};

pub(crate) unsafe fn conn_fill_batch_rs(
    hook: *mut SiftColFillC,
    view: *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `hook` is offset 0 of `SiftConnFillC`.
    let f = unsafe { &mut *hook.cast::<SiftConnFillC>() };
    let nrows = unsafe { (*view).nrows };
    for i in 0..(f.nconn.max(0) as usize) {
        let fc = &mut f.c[i];
        if fc.probe.is_null() {
            continue;
        }
        // SAFETY: reads `view->col[fk_leaf]`.
        let kv = unsafe { &*(*view).col.add(fc.fk_leaf as usize) };
        if nrows > fc.one_cap {
            let new_one = if fc.one.is_null() {
                let mut raw = ptr::null_mut();
                let st = unsafe { sift_cpg_palloc(f.cx, nrows as usize, false, &mut raw, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
                raw
            } else {
                let raw = unsafe {
                    crate::flip5_agg_exec::sift_host_realloc_huge(
                        fc.one.cast(),
                        nrows as usize,
                        err,
                    )
                };
                if raw.is_null() {
                    return SiftStatus::ErrOom;
                }
                raw
            };
            fc.one = new_one.cast();
            fc.one_cap = nrows;
        }
        let mut s = SiftConnProbeScanC {
            heap: ptr::null_mut(),
            idx: ptr::null_mut(),
            ix: [0; 14],
        };
        unsafe { conn_probe_reads_rs(fc.probe, 0, 0) };
        let st = unsafe { conn_probe_open_rs(fc.probe, &mut s, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe {
            crate::r3_f1_bm_ffi::conn::keys_probe::sift_rs_conn_probe_batch_loop(
                fc.probe.cast(),
                (&raw mut s).cast(),
                (*fc.probe).seen,
                kv.key,
                kv.nulls,
                nrows,
                fc.one,
                err,
            )
        };
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { conn_probe_close_rs(&mut s, &mut eb2) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    for row in 0..nrows {
        for i in 0..(f.nconn.max(0) as usize) {
            let fc = &mut f.c[i];
            let kv = unsafe { &*(*view).col.add(fc.fk_leaf as usize) };
            let mut one = false;
            let is_null = !kv.nulls.is_null()
                && unsafe { ((*kv.nulls.add((row / 64) as usize) >> (row % 64)) & 1) != 0 };
            if (!fc.keys.is_null() || !fc.probe.is_null()) && !is_null {
                if !fc.keys.is_null() {
                    let mut kc = CpgCall::default();
                    kc.i[0] = 4;
                    kc.i[1] = unsafe { *kv.key.add(row as usize) };
                    kc.p[0] = fc.keys;
                    let st = unsafe { b1_op(69, &mut kc, err) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    one = kc.u[0] != 0;
                } else {
                    one = unsafe { *fc.one.add(row as usize) };
                }
                fc.orphans |= !one;
            }
            let mut pc = CpgCall::default();
            pc.i[0] = 3;
            pc.i[1] = i64::from(fc.found);
            pc.p[0] = view.cast();
            pc.b[0] = !one;
            let st = unsafe { b1_op(69, &mut pc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_fill_stamp_cb(
    hook: *const SiftColFillC,
    i: c_int,
) -> SiftConnStampC {
    // SAFETY: `hook` is offset 0 of `SiftConnFillC`.
    let fc = unsafe { &(*hook.cast::<SiftConnFillC>()).c[i as usize] };
    crate::r3_f1_bm_ffi::conn::conn_driver::sift_rs_conn_fill_stamp_finalize(fc.stamp, fc.orphans)
}

pub(crate) unsafe fn conn_fill_end_rs(hook: *mut SiftColFillC, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `hook` is offset 0 of `SiftConnFillC`.
    let f = unsafe { &mut *hook.cast::<SiftConnFillC>() };
    let snap = f.snap;
    f.snap = ptr::null_mut();
    if !snap.is_null() {
        return unsafe { sift_r3_scope_snap_end(snap, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn conn_fill_begin_rs(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
    out: *mut *mut SiftColFillC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = index;
    c.p[1] = mcxt.cast();
    let st = unsafe { b1_op(69, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let nconn = c.u[0] as c_int;
    if nconn == 0 {
        // SAFETY: valid out pointer.
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    let rel_p = c.p[2];
    let specs = c.p[3];
    let indrelid = c.u[1] as u32;
    let mut hc = CpgCall::default();
    hc.i[0] = 0;
    hc.u[0] = u64::from(indrelid);
    let st = unsafe { b1_op(62, &mut hc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap = hc.u[0] as usize as *mut c_void;
    let mut raw = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(mcxt, size_of::<SiftConnFillC>(), true, &mut raw, err) };
    if st != SiftStatus::Ok {
        let mut cc = CpgCall::default();
        cc.i[0] = 1;
        cc.p[0] = heap;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
        return st;
    }
    let f = raw.cast::<SiftConnFillC>();
    let mut q = CpgCall::default();
    q.p[0] = f.cast();
    // SAFETY: initializes `SiftColFill` vtable.
    unsafe { b1_q(20, &mut q) };
    unsafe {
        (*f).cx = mcxt;
        (*f).nconn = nconn;
    }
    let mut sc = CpgCall::default();
    sc.i[0] = 4;
    let st = unsafe { b1_op(60, &mut sc, err) };
    if st != SiftStatus::Ok {
        let mut cc = CpgCall::default();
        cc.i[0] = 1;
        cc.p[0] = heap;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
        return st;
    }
    let is_par = sc.b[0];
    let snap = sc.u[0] as usize as *mut c_void;
    let mut probing = false;
    let mut out_st = SiftStatus::Ok;
    for i in 0..(nconn as usize) {
        let mut rc = CpgCall::default();
        rc.i[0] = 1;
        rc.i[1] = i as i64;
        rc.p[0] = heap;
        rc.p[1] = index;
        rc.p[2] = rel_p;
        rc.p[3] = specs;
        let st = unsafe { b1_op(69, &mut rc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let pidx = rc.u[0] as u32;
        let parent = rc.p[4];
        // SAFETY: `f` is freshly allocated.
        let fc = unsafe { &mut (*f).c[i] };
        fc.found = rc.i[0] as c_int;
        fc.fk_leaf = rc.i[1] as c_int;
        if pidx != 0 {
            let key = rc.i[2] as i16;
            let parent_rows = rc.d[0];
            let mut ic = CpgCall::default();
            ic.i[0] = 2;
            ic.u[0] = u64::from(pidx);
            let st = unsafe { b1_op(62, &mut ic, err) };
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                let pindex = ic.u[0] as usize as *mut c_void;
                let mut tc = CpgCall::default();
                tc.i[0] = 6;
                tc.p[0] = index;
                let st = unsafe { b1_op(69, &mut tc, err) };
                if st != SiftStatus::Ok {
                    out_st = st;
                } else {
                    let no_hz = tc.u[0] != 0;
                    let mut want_probe = false;
                    let st = unsafe {
                        crate::r3_f1_bm_ffi::conn::conn_driver::sift_rs_conn_fill_one(
                            index,
                            mcxt,
                            rows,
                            parent,
                            pindex,
                            snap,
                            key,
                            parent_rows,
                            no_hz,
                            &mut fc.stamp,
                            &mut fc.keys,
                            &mut want_probe,
                            err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        out_st = st;
                    } else if want_probe {
                        let mut uc = CpgCall::default();
                        uc.i[0] = 2;
                        uc.i[1] = i64::from(key);
                        uc.p[0] = parent;
                        let st = unsafe { b1_op(69, &mut uc, err) };
                        if st != SiftStatus::Ok {
                            out_st = st;
                        } else {
                            let st = unsafe {
                                conn_probe_begin_on_rs(
                                    mcxt,
                                    parent,
                                    uc.u[0] as u32,
                                    key,
                                    snap,
                                    &mut fc.probe,
                                    err,
                                )
                            };
                            if st != SiftStatus::Ok {
                                out_st = st;
                            } else {
                                probing = true;
                            }
                        }
                    }
                }
                let mut clc = CpgCall::default();
                clc.i[0] = 3;
                clc.p[0] = pindex;
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = unsafe { b1_op(62, &mut clc, &mut eb2) };
            }
        }
        let mut pcc = CpgCall::default();
        pcc.i[0] = 1;
        pcc.p[0] = parent;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b1_op(62, &mut pcc, &mut eb2) };
        if out_st != SiftStatus::Ok {
            break;
        }
    }
    if is_par {
        unsafe { (*f).snap = ptr::null_mut() };
    } else if probing && out_st == SiftStatus::Ok {
        unsafe { (*f).snap = snap };
    } else {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { sift_r3_scope_snap_end(snap, &mut eb2) };
    }
    let mut cc = CpgCall::default();
    cc.i[0] = 1;
    cc.p[0] = heap;
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
    if out_st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = f.cast() };
    }
    out_st
}

pub(crate) unsafe fn conn_stale_begin_rs(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftConnStaleC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = index;
    c.p[1] = mcxt.cast();
    let st = unsafe { b1_op(69, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let n = c.u[0] as c_int;
    if n == 0 {
        // SAFETY: valid out pointer.
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    let specs = c.p[3];
    let indrelid = c.u[1] as u32;
    let mut hc = CpgCall::default();
    hc.i[0] = 0;
    hc.u[0] = u64::from(indrelid);
    let st = unsafe { b1_op(62, &mut hc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap = hc.u[0] as usize as *mut c_void;
    let mut raw = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(mcxt, size_of::<SiftConnStaleC>(), true, &mut raw, err) };
    if st != SiftStatus::Ok {
        let mut cc = CpgCall::default();
        cc.i[0] = 1;
        cc.p[0] = heap;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
        return st;
    }
    let s = raw.cast::<SiftConnStaleC>();
    let mut sc = CpgCall::default();
    sc.i[0] = 5;
    let st = unsafe { b1_op(60, &mut sc, err) };
    if st != SiftStatus::Ok {
        let mut cc = CpgCall::default();
        cc.i[0] = 1;
        cc.p[0] = heap;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
        return st;
    }
    let snap = sc.u[0] as usize as *mut c_void;
    // SAFETY: initializes freshly allocated `SiftConnStaleC`.
    let sr = unsafe { &mut *s };
    sr.n = n;
    sr.snap = snap;
    let mut out_st = SiftStatus::Ok;
    for i in 0..(n as usize) {
        let mut rc = CpgCall::default();
        rc.i[0] = 5;
        rc.i[1] = i as i64;
        rc.p[0] = index;
        rc.p[1] = heap;
        rc.p[2] = specs;
        rc.p[5] = snap;
        let st = unsafe { b1_op(69, &mut rc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        sr.heap[i] = rc.p[3];
        sr.index[i] = rc.p[4];
        sr.vouches[i] = rc.u[0] != 0;
        sr.lineage[i] = rc.u[1];
        sr.horizon[i] = rc.u[2] as u32;
        sr.rows[i] = rc.d[0];
    }
    let mut cc = CpgCall::default();
    cc.i[0] = 1;
    cc.p[0] = heap;
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
    if out_st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = s };
    }
    out_st
}

pub(crate) unsafe fn conn_stale_rs(
    s: *mut SiftConnStaleC,
    seg: *const SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid `SiftConnStaleC` and `SiftColSegmentC`.
    unsafe {
        let sr = &*s;
        let segr = &*seg;
        crate::r3_f1_bm_ffi::conn::conn_driver::sift_rs_conn_stale_check(
            sr.n,
            sr.heap.as_ptr(),
            sr.index.as_ptr(),
            sr.snap,
            sr.vouches.as_ptr(),
            sr.lineage.as_ptr(),
            sr.horizon.as_ptr(),
            sr.rows.as_ptr(),
            segr.nconn,
            segr.conn.as_ptr(),
            out,
            err,
        )
    }
}

pub(crate) unsafe fn conn_stale_end_rs(s: *mut SiftConnStaleC, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: closes opened parent indexes and heaps.
    let sr = unsafe { &*s };
    for i in 0..(sr.n.max(0) as usize) {
        if !sr.index[i].is_null() {
            let mut ic = CpgCall::default();
            ic.i[0] = 3;
            ic.p[0] = sr.index[i];
            let st = unsafe { b1_op(62, &mut ic, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let mut hc = CpgCall::default();
        hc.i[0] = 1;
        hc.p[0] = sr.heap[i];
        let st = unsafe { b1_op(62, &mut hc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

// =========================================================================
// Direct C-ABI exports (replacing C trampolines in `f1_pg_scope.c`)
// =========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_slot_word(slot: *mut c_void, att: i16, w: *mut i64) -> bool {
    let mut ok = false;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            conn_slot_word_rs(slot, att, w, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_conn_scan_pairs(
    rel: *mut c_void,
    pred_index: u32,
    key: i16,
    km1: *mut c_void,
    key2: i16,
    km2: *mut c_void,
    snap: *mut c_void,
    f: SiftConnKeyFn,
    arg: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            conn_scan_pairs_rs(rel, pred_index, key, km1, key2, km2, snap, f, arg, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_begin(
    cx: *mut HostMemCtx,
    parent: *mut c_void,
    key: i16,
    snap: *mut c_void,
) -> *mut SiftConnProbeC {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(parent, |eb| {
            let mut uc = CpgCall::default();
            uc.i[0] = 2;
            uc.i[1] = i64::from(key);
            uc.p[0] = parent;
            let st = b1_op(69, &mut uc, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            conn_probe_begin_on_rs(cx, parent, uc.u[0] as u32, key, snap, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_begin_on(
    cx: *mut HostMemCtx,
    parent: *mut c_void,
    btree: u32,
    key: i16,
    snap: *mut c_void,
) -> *mut SiftConnProbeC {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(parent, |eb| {
            conn_probe_begin_on_rs(cx, parent, btree, key, snap, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_reads(p: *mut SiftConnProbeC, a: i16, b: i16) {
    // SAFETY: non-throwing struct field update.
    unsafe { conn_probe_reads_rs(p, a, b) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_codec(p: *mut SiftConnProbeC, km: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| conn_probe_codec_rs(p, km, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_open(p: *mut SiftConnProbeC, s: *mut SiftConnProbeScanC) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| conn_probe_open_rs(p, s, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_key(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            conn_probe_key_rs(p, s, key, each, arg, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_close(s: *mut SiftConnProbeScanC) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| conn_probe_close_rs(s, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_batch(
    p: *mut SiftConnProbeC,
    keys: *const i64,
    nulls: *const u64,
    nrows: u32,
    one: *mut bool,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut s = SiftConnProbeScanC {
                heap: ptr::null_mut(),
                idx: ptr::null_mut(),
                ix: [0; 14],
            };
            conn_probe_reads_rs(p, 0, 0);
            let st = conn_probe_open_rs(p, &mut s, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = crate::r3_f1_bm_ffi::conn::keys_probe::sift_rs_conn_probe_batch_loop(
                p.cast(),
                (&raw mut s).cast(),
                (*p).seen,
                keys,
                nulls,
                nrows,
                one,
                eb,
            );
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = conn_probe_close_rs(&mut s, &mut eb2);
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_rows_of(rel: *mut c_void) -> f64 {
    let mut out = 0.0f64;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_r3_scope_parent_rows(rel, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_fill_begin(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
) -> *mut SiftColFillC {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            conn_fill_begin_rs(index, mcxt, rows, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_fill_end(fill: *mut SiftColFillC) {
    if !fill.is_null() {
        // SAFETY: invokes vtable `end` callback when present.
        if let Some(end) = unsafe { (*fill).end } {
            unsafe { end(fill) };
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_begin(pr: *mut c_void, btree: u32) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.i[0] = 0;
            c.p[0] = pr;
            c.u[0] = u64::from(btree);
            b1_op(68, &mut c, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_test(pr: *const c_void, slot: *mut c_void) -> bool {
    let mut ok = false;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.i[0] = 1;
            c.p[0] = pr.cast_mut();
            c.p[1] = slot;
            let st = b1_op(68, &mut c, eb);
            ok = c.u[0] != 0;
            st
        });
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_end(pr: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.i[0] = 2;
            c.p[0] = pr;
            b1_op(68, &mut c, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_probe_keys(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    keys: *const i64,
    n: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            conn_probe_keys_rs(p, s, keys, n, each, arg, eb)
        })
    };
}
