#![allow(unused_imports, dead_code)]
use super::pg_ops::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f1::abi::bm::{
    SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SiftColFillC, SiftConnStampC,
};
use crate::f1::core::SiftColBatchC;
use crate::f1::leaf::leaf_b1::{
    b1_op, b1_q, maintenance_work_mem, pg_prng_seed, pg_prng_uint64_range,
};
use crate::f1::scope::SiftScopeStampsC;
use crate::f1::scope::fill::{ScopeSrcC, SiftScopeFillHeadC};
use crate::f1::seg::SiftColSegmentC;
use crate::f1::store::store_ops::{CSiftDirSnapshot, dir_read_rs};
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::pg_prim::sift_cpg_palloc;
use crate::r3_core_ffi::pg_rs_call;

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
            crate::f1::conn::keys_probe::sift_rs_conn_probe_batch_loop(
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
                    let kc = crate::f1_cpg_try!(
                        b1_op,
                        69,
                        err,
                        i[0] = 4,
                        i[1] = unsafe { *kv.key.add(row as usize) },
                        p[0] = fc.keys
                    );
                    one = kc.u[0] != 0;
                } else {
                    one = unsafe { *fc.one.add(row as usize) };
                }
                fc.orphans |= !one;
            }
            let pc = crate::f1_cpg_try!(
                b1_op,
                69,
                err,
                i[0] = 3,
                i[1] = i64::from(fc.found),
                p[0] = view.cast(),
                b[0] = !one
            );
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
    crate::f1::conn::conn_driver::sift_rs_conn_fill_stamp_finalize(fc.stamp, fc.orphans)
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

unsafe fn conn_fill_step(
    mode: i64,
    i: usize,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    p3: *mut c_void,
    p5: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<CpgCall, SiftStatus> {
    unsafe {
        crate::f1::leaf::helpers::b1_call(
            69,
            |c| {
                c.i[0] = mode;
                c.i[1] = i as i64;
                c.p[0] = p0;
                c.p[1] = p1;
                c.p[2] = p2;
                c.p[3] = p3;
                c.p[5] = p5;
            },
            err,
        )
    }
}

unsafe fn conn_probe_oid(
    key: i16,
    parent: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let c = unsafe {
        crate::f1::leaf::helpers::b1_call(
            69,
            |c| {
                c.i[0] = 2;
                c.i[1] = i64::from(key);
                c.p[0] = parent;
            },
            err,
        )?
    };
    Ok(c.u[0] as u32)
}

unsafe fn open_conn_ctx<T>(
    indrelid: u32,
    mcxt: *mut HostMemCtx,
    snap_mode: i64,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut T, CpgCall), SiftStatus> {
    let heap = unsafe { crate::f1::leaf::helpers::b1_open_rel(indrelid, err)? };
    let ptr_t = match unsafe { crate::f1::leaf::helpers::cpg_palloc_typed::<T>(mcxt, 1, true, err) }
    {
        Ok(p) => p,
        Err(st) => {
            unsafe { crate::f1::leaf::helpers::b1_close_heap(heap) };
            return Err(st);
        }
    };
    let (st, sc) = crate::f1_cpg_op!(b1_op, 60, err, i[0] = snap_mode);
    if st != SiftStatus::Ok {
        unsafe { crate::f1::leaf::helpers::b1_close_heap(heap) };
        return Err(st);
    }
    Ok((heap, ptr_t, sc))
}

pub(crate) unsafe fn conn_fill_begin_rs(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
    out: *mut *mut SiftColFillC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = crate::f1_cpg_try!(b1_op, 69, err, i[0] = 0, p[0] = index, p[1] = mcxt.cast());
    let nconn = c.u[0] as c_int;
    if nconn == 0 {
        // SAFETY: valid out pointer.
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    let rel_p = c.p[2];
    let specs = c.p[3];
    let indrelid = c.u[1] as u32;
    let (heap, f, sc) = match unsafe { open_conn_ctx::<SiftConnFillC>(indrelid, mcxt, 4, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let (_, _) = crate::f1_cpg_q!(b1_q, 20, p[0] = f.cast());
    unsafe {
        (*f).cx = mcxt;
        (*f).nconn = nconn;
    }
    let is_par = sc.b[0];
    let snap = sc.u[0] as usize as *mut c_void;
    let mut probing = false;
    let mut out_st = SiftStatus::Ok;
    for i in 0..(nconn as usize) {
        let rc = match unsafe {
            conn_fill_step(1, i, heap, index, rel_p, specs, ptr::null_mut(), err)
        } {
            Ok(c) => c,
            Err(st) => {
                out_st = st;
                break;
            }
        };
        let pidx = rc.u[0] as u32;
        let parent = rc.p[4];
        // SAFETY: `f` is freshly allocated.
        let fc = unsafe { &mut (*f).c[i] };
        fc.found = rc.i[0] as c_int;
        fc.fk_leaf = rc.i[1] as c_int;
        if pidx != 0 {
            let key = rc.i[2] as i16;
            let parent_rows = rc.d[0];
            match unsafe {
                crate::f1::leaf::helpers::b1_call(
                    62,
                    |c| {
                        c.i[0] = 2;
                        c.u[0] = u64::from(pidx);
                    },
                    err,
                )
            } {
                Err(st) => out_st = st,
                Ok(ic) => {
                    let pindex = ic.u[0] as usize as *mut c_void;
                    let (st, tc) = crate::f1_cpg_op!(b1_op, 69, err, i[0] = 6, p[0] = index);
                    if st != SiftStatus::Ok {
                        out_st = st;
                    } else {
                        let no_hz = tc.u[0] != 0;
                        let mut want_probe = false;
                        let st = unsafe {
                            crate::f1::conn::conn_driver::sift_rs_conn_fill_one(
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
                            match unsafe { conn_probe_oid(key, parent, err) } {
                                Err(st) => out_st = st,
                                Ok(u0) => {
                                    let st = unsafe {
                                        conn_probe_begin_on_rs(
                                            mcxt,
                                            parent,
                                            u0,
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
                    }
                    let mut eb2 = SiftErrBuf::zeroed();
                    let _ = crate::f1_cpg_op!(b1_op, 62, &mut eb2, i[0] = 3, p[0] = pindex);
                }
            }
        }
        unsafe { crate::f1::leaf::helpers::b1_close_heap(parent) };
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
    unsafe { crate::f1::leaf::helpers::b1_close_heap(heap) };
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
    let c = crate::f1_cpg_try!(b1_op, 69, err, i[0] = 0, p[0] = index, p[1] = mcxt.cast());
    let n = c.u[0] as c_int;
    if n == 0 {
        // SAFETY: valid out pointer.
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    let specs = c.p[3];
    let indrelid = c.u[1] as u32;
    let (heap, s, sc) = match unsafe { open_conn_ctx::<SiftConnStaleC>(indrelid, mcxt, 5, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let snap = sc.u[0] as usize as *mut c_void;
    // SAFETY: initializes freshly allocated `SiftConnStaleC`.
    let sr = unsafe { &mut *s };
    sr.n = n;
    sr.snap = snap;
    let mut out_st = SiftStatus::Ok;
    for i in 0..(n as usize) {
        let rc =
            match unsafe { conn_fill_step(5, i, index, heap, specs, ptr::null_mut(), snap, err) } {
                Ok(c) => c,
                Err(st) => {
                    out_st = st;
                    break;
                }
            };
        sr.heap[i] = rc.p[3];
        sr.index[i] = rc.p[4];
        sr.vouches[i] = rc.u[0] != 0;
        sr.lineage[i] = rc.u[1];
        sr.horizon[i] = rc.u[2] as u32;
        sr.rows[i] = rc.d[0];
    }
    unsafe { crate::f1::leaf::helpers::b1_close_heap(heap) };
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
        crate::f1::conn::conn_driver::sift_rs_conn_stale_check(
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
            let ic = crate::f1_cpg_try!(b1_op, 62, err, i[0] = 3, p[0] = sr.index[i]);
        }
        let hc = crate::f1_cpg_try!(b1_op, 62, err, i[0] = 1, p[0] = sr.heap[i]);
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
            let st = crate::f1::conn::keys_probe::sift_rs_conn_probe_batch_loop(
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
