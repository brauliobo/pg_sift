use crate::abi::bm::{SiftColFillC, SiftConnStampC};
use crate::col::pg_prim::sift_cpg_palloc;
use crate::conn::pg::dispatch::*;
use crate::core::SiftColBatchC;
use crate::leaf::pg;
use crate::seg::SiftColSegmentC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftConnPred;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::{pg_rs_call, pg_rs_call_out};
pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
use crate::conn::pg::probe::{
    SiftConnProbeFn, conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs,
    conn_probe_key_rs, conn_probe_keys_rs, conn_probe_open_rs, conn_probe_reads_rs,
    conn_scan_pairs_rs, conn_slot_word_rs,
};
pub(crate) unsafe fn conn_fill_batch_rs(
    hook: *mut SiftColFillC,
    view: *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (f, nrows) = unsafe { (&mut *hook.cast::<SiftConnFillC>(), (*view).nrows) };
    for i in 0..(f.nconn.max(0) as usize) {
        let fc = &mut f.c[i];
        if fc.probe.is_null() {
            continue;
        }
        let kv = unsafe { &*(*view).col.add(fc.fk_leaf as usize) };
        if nrows > fc.one_cap {
            let new_one = if fc.one.is_null() {
                let mut raw = ptr::null_mut();
                crate::try_status!(unsafe {
                    sift_cpg_palloc(f.cx, nrows as usize, false, &mut raw, &mut *err)
                });
                raw
            } else {
                let raw = unsafe {
                    sift_pg_agg_exec::sift_host_realloc_huge(
                        fc.one.cast(),
                        nrows as usize,
                        &mut *err,
                    )
                };
                if raw.is_null() {
                    return SiftStatus::ErrOom;
                }
                raw.cast()
            };
            fc.one = new_one.cast();
            fc.one_cap = nrows;
        }
        let mut s = SiftConnProbeScanC {
            heap: ptr::null_mut(),
            idx: ptr::null_mut(),
            ix: [0; 10],
        };
        unsafe { conn_probe_reads_rs(&mut *fc.probe, 0, 0) };
        crate::try_status!(unsafe {
            crate::guard::run_ffi(err, || conn_probe_open_rs(fc.probe, &mut s))
        });
        let st = unsafe {
            crate::conn::keys_probe::sift_rs_conn_probe_batch_loop(
                fc.probe.cast(),
                (&raw mut s).cast(),
                (*fc.probe).seen.cast(),
                kv.key,
                kv.nulls,
                nrows,
                fc.one,
                err,
            )
        };
        let _ = unsafe { conn_probe_close_rs(&mut s) };
        sift_pg_base::try_status!(st);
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
                    let kc = crate::pg_value!(unsafe {
                        pg::raw::conn_keyset_has_one(
                            fc.keys.cast(),
                            *kv.key.add(row as usize),
                            &mut *err,
                        )
                    });
                    one = kc != 0;
                } else {
                    one = unsafe { *fc.one.add(row as usize) };
                }
                fc.orphans |= !one;
            }
            crate::pg_value!(unsafe {
                pg::raw::cfound_put(view.cast(), i64::from(fc.found), !one, &mut *err)
            });
        }
    }
    SiftStatus::Ok
}
pub unsafe extern "C" fn sift_rs_conn_fill_stamp_cb(
    hook: *const SiftColFillC,
    i: c_int,
) -> SiftConnStampC {
    sift_pg_base::ffi_catch_or!(
        SiftConnStampC {
            lineage: 0,
            xmin: 0,
            reserved: 0
        },
        {
            let fc = unsafe { &(*hook.cast::<SiftConnFillC>()).c[i as usize] };
            crate::conn::driver::sift_rs_conn_fill_stamp_finalize(fc.stamp, fc.orphans)
        }
    )
}
pub(crate) unsafe fn conn_fill_end_rs(hook: *mut SiftColFillC, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let f = &mut *hook.cast::<SiftConnFillC>();
        let snap = f.snap;
        f.snap = ptr::null_mut();
        if !snap.is_null() {
            return crate::guard::run_ffi(err, || sift_r3_scope_snap_end(snap));
        }
        SiftStatus::Ok
    }
}
unsafe fn conn_probe_oid(
    key: i16,
    parent: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let c = pg::checked(unsafe {
        pg::raw::col_row_key_unique(parent.cast(), i64::from(key), &mut *err)
    })?;
    Ok(c as u32)
}
unsafe fn open_conn_ctx<T>(
    indrelid: u32,
    mcxt: *mut HostMemCtx,
    register: bool,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut T, (*mut sift_abi::HostSnap, bool)), SiftStatus> {
    let heap = unsafe { crate::leaf::helpers::b1_open_rel(indrelid, &mut *err)? };
    let ptr_t =
        match unsafe { crate::leaf::helpers::cpg_palloc_typed::<T>(mcxt, 1, true, &mut *err) } {
            Ok(p) => p,
            Err(st) => {
                unsafe { crate::leaf::helpers::b1_close_heap(heap.cast()) };
                return Err(st);
            }
        };
    let (st, sc) = if register {
        unsafe { pg::raw::register_transaction_snapshot(err) }
    } else {
        let (st, snap) = unsafe { pg::raw::transaction_snapshot(err) };
        (st, (snap, false))
    };
    if st != SiftStatus::Ok {
        unsafe { crate::leaf::helpers::b1_close_heap(heap.cast()) };
        return Err(st);
    }
    Ok((heap, ptr_t, sc))
}
pub(crate) unsafe fn conn_fill_begin_rs(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    rows: u64,
    out: *mut *mut SiftColFillC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = crate::pg_value!(unsafe { pg::raw::col_is_index(index.cast(), mcxt, &mut *err) });
    let nconn = c.0 as c_int;
    if nconn == 0 {
        unsafe { *out = ptr::null_mut() };
        return SiftStatus::Ok;
    }
    let rel_p = c.1;
    let specs = c.2;
    let indrelid = c.3 as u32;
    let (heap, f, sc) =
        match unsafe { open_conn_ctx::<SiftConnFillC>(indrelid, mcxt, true, &mut *err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    unsafe {
        pg::conn_fill_begin_rs(f.cast());
        (*f).cx = mcxt;
        (*f).nconn = nconn;
    }
    let is_par = sc.1;
    let snap = sc.0;
    let mut probing = false;
    let mut out_st = SiftStatus::Ok;
    for i in 0..(nconn as usize) {
        let rc = match pg::checked(unsafe {
            pg::raw::conn_index_column(heap.cast(), index.cast(), rel_p, specs, i as i64, &mut *err)
        }) {
            Ok(c) => c,
            Err(st) => {
                out_st = st;
                break;
            }
        };
        let pidx = rc.0 as u32;
        let parent = rc.1;
        let fc = unsafe { &mut (*f).c[i] };
        fc.found = rc.2 as c_int;
        fc.fk_leaf = rc.3 as c_int;
        if pidx != 0 {
            let key = rc.4 as i16;
            let parent_rows = rc.5;
            match pg::checked(unsafe { pg::raw::index_open(u64::from(pidx), &mut *err) }) {
                Err(st) => out_st = st,
                Ok(ic) => {
                    let pindex = core::ptr::with_exposed_provenance_mut::<c_void>(ic as usize);
                    let (st, tc) = unsafe { pg::raw::col_test_inval(index.cast(), &mut *err) };
                    if st != SiftStatus::Ok {
                        out_st = st;
                    } else {
                        let no_hz = tc != 0;
                        let mut want_probe = false;
                        let st = unsafe {
                            crate::guard::run_ffi(err, || {
                                crate::conn::driver::sift_rs_conn_fill_one(
                                    index.cast(),
                                    mcxt,
                                    rows,
                                    parent.cast(),
                                    pindex.cast(),
                                    snap.cast(),
                                    key,
                                    parent_rows,
                                    no_hz,
                                    &mut fc.stamp,
                                    &mut fc.keys,
                                    &mut want_probe,
                                )
                            })
                        };
                        if st != SiftStatus::Ok {
                            out_st = st;
                        } else if want_probe {
                            match unsafe { conn_probe_oid(key, parent.cast(), &mut *err) } {
                                Err(st) => out_st = st,
                                Ok(u0) => {
                                    let st = unsafe {
                                        crate::guard::run_ffi(err, || {
                                            fc.probe = conn_probe_begin_on_rs(
                                                mcxt,
                                                parent.cast(),
                                                u0,
                                                key,
                                                snap.cast(),
                                            )?;
                                            Ok(())
                                        })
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
                    let mut eb2 = SiftErrBuf::default();
                    unsafe { pg::raw::index_close(pindex.cast(), &mut eb2) };
                }
            }
        }
        unsafe { crate::leaf::helpers::b1_close_heap(parent.cast()) };
        if out_st != SiftStatus::Ok {
            break;
        }
    }
    if is_par {
        unsafe { (*f).snap = ptr::null_mut() };
    } else if probing && out_st == SiftStatus::Ok {
        unsafe { (*f).snap = snap.cast() };
    } else {
        let _ = unsafe { sift_r3_scope_snap_end(snap.cast()) };
    }
    unsafe { crate::leaf::helpers::b1_close_heap(heap.cast()) };
    if out_st == SiftStatus::Ok {
        unsafe { *out = f.cast() };
    }
    out_st
}
pub(crate) unsafe fn conn_stale_begin_rs(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    out: &mut *mut SiftConnStaleC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = crate::pg_value!(unsafe { pg::raw::col_is_index(index.cast(), mcxt, &mut *err) });
    let n = c.0 as c_int;
    if n == 0 {
        *out = ptr::null_mut();
        return SiftStatus::Ok;
    }
    let specs = c.2;
    let indrelid = c.3 as u32;
    let (heap, s, sc) =
        match unsafe { open_conn_ctx::<SiftConnStaleC>(indrelid, mcxt, false, &mut *err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let snap = sc.0;
    let sr = unsafe { &mut *s };
    sr.n = n;
    sr.snap = snap.cast();
    let mut out_st = SiftStatus::Ok;
    for i in 0..(n as usize) {
        let rc = match pg::checked(unsafe {
            pg::raw::conn_route_serving(index, heap.cast(), specs, i as i64, snap.cast(), &mut *err)
        }) {
            Ok(c) => c,
            Err(st) => {
                out_st = st;
                break;
            }
        };
        sr.heap[i] = rc.1.cast();
        sr.index[i] = rc.2.cast();
        sr.vouches[i] = rc.0 != 0;
        sr.lineage[i] = rc.3;
        sr.horizon[i] = rc.4 as u32;
        sr.rows[i] = rc.5;
    }
    unsafe { crate::leaf::helpers::b1_close_heap(heap.cast()) };
    if out_st == SiftStatus::Ok {
        *out = s;
    }
    out_st
}
pub(crate) unsafe fn conn_stale_rs(
    s: *mut SiftConnStaleC,
    seg: *const SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &*s;
        let segr = &*seg;
        crate::guard::run_ffi(err, || {
            crate::conn::driver::sift_rs_conn_stale_check(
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
            )
        })
    }
}
pub(crate) unsafe fn conn_stale_end_rs(s: *mut SiftConnStaleC, err: &mut SiftErrBuf) -> SiftStatus {
    let sr = unsafe { &*s };
    for i in 0..(sr.n.max(0) as usize) {
        if !sr.index[i].is_null() {
            crate::pg_value!(unsafe { pg::raw::index_close(sr.index[i].cast(), &mut *err) });
        }
        crate::pg_value!(unsafe { pg::raw::table_close(sr.heap[i].cast(), &mut *err) });
    }
    SiftStatus::Ok
}
pub unsafe extern "C" fn sift_conn_slot_word(
    slot: *mut sift_abi::HostSlot,
    att: i16,
    w: *mut i64,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |ok| {
            if let Some(v) = conn_slot_word_rs(slot, att)? {
                *w = v;
                *ok = true;
            }
            Ok(())
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_conn_scan_pairs(
    rel: *mut HostRel,
    pred_index: u32,
    key: i16,
    km1: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    key2: i16,
    km2: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut HostSnap,
    f: SiftConnKeyFn,
    arg: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            conn_scan_pairs_rs(rel, pred_index, key, km1, key2, km2, snap, f, arg)
        });
    }
}
pub unsafe fn sift_conn_probe_begin(
    cx: *mut HostMemCtx,
    parent: *mut sift_abi::HostRel,
    key: i16,
    snap: *mut HostSnap,
) -> *mut SiftConnProbeC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(parent, ptr::null_mut(), |out| {
            let uc = pg::run(|eb| pg::raw::col_row_key_unique(parent.cast(), i64::from(key), eb))?;
            *out = conn_probe_begin_on_rs(cx, parent.cast(), uc as u32, key, snap)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_probe_begin_on(
    cx: *mut HostMemCtx,
    parent: *mut sift_abi::HostRel,
    btree: u32,
    key: i16,
    snap: *mut HostSnap,
) -> *mut SiftConnProbeC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(parent, ptr::null_mut(), |out| {
            *out = conn_probe_begin_on_rs(cx, parent.cast(), btree, key, snap)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_probe_reads(p: *mut SiftConnProbeC, a: i16, b: i16) {
    unsafe { conn_probe_reads_rs(&mut *p, a, b) };
}
pub unsafe extern "C" fn sift_conn_probe_codec(
    p: *mut SiftConnProbeC,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) {
    unsafe { conn_probe_codec_rs(p, km) };
}
pub unsafe extern "C" fn sift_conn_probe_open(p: *mut SiftConnProbeC, s: *mut SiftConnProbeScanC) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || conn_probe_open_rs(p, s)) };
}
pub unsafe extern "C" fn sift_conn_probe_key(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            conn_probe_key_rs(p, s, key, each, arg)
        });
    }
}
pub unsafe extern "C" fn sift_conn_probe_close(s: *mut SiftConnProbeScanC) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || conn_probe_close_rs(s)) };
}
pub unsafe fn sift_conn_probe_batch(
    p: *mut SiftConnProbeC,
    keys: *const i64,
    nulls: *const u64,
    nrows: u32,
    one: *mut bool,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            let mut s = SiftConnProbeScanC {
                heap: ptr::null_mut(),
                idx: ptr::null_mut(),
                ix: [0; 10],
            };
            conn_probe_reads_rs(&mut *p, 0, 0);
            conn_probe_open_rs(p, &mut s)?;
            let res =
                sift_pg_base::host_result!(crate::conn::keys_probe::sift_rs_conn_probe_batch_loop(
                    p.cast(),
                    (&raw mut s).cast(),
                    (*p).seen.cast(),
                    keys,
                    nulls,
                    nrows,
                    one
                ));
            let _ = conn_probe_close_rs(&mut s);
            res
        });
    }
}
pub unsafe extern "C" fn sift_conn_rows_of(rel: *mut HostRel) -> f64 {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(0.0f64, |out| {
            *out = sift_r3_scope_parent_rows(rel)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_fill_begin(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    rows: u64,
) -> *mut SiftColFillC {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            conn_fill_begin_rs(index, mcxt, rows, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_conn_fill_end(fill: *mut SiftColFillC) {
    unsafe {
        if !fill.is_null() {
            if let Some(end) = (*fill).end {
                end(fill);
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_begin(pr: *mut SiftConnPred, btree: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::raw::expression_index_open(pr, u64::from(btree), eb).0
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_test(
    pr: *const SiftConnPred,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let (st, c) = pg::raw::get_per_tuple_expr_context(pr.cast_mut(), slot, eb);
            ok = c != 0;
            st
        });
    }
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_end(pr: *mut SiftConnPred) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg::raw::free_executor_state(pr, eb).0) };
}
pub unsafe extern "C" fn sift_conn_probe_keys(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    keys: *const i64,
    n: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            conn_probe_keys_rs(
                &*p,
                s,
                sift_pg_base::guard::opt_slice(keys, n as usize),
                n,
                each,
                arg,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_21_pg_fill: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_conn_probe_codec as *const (),
    sift_conn_pred_begin as *const (),
    sift_conn_pred_test as *const (),
    sift_conn_pred_end as *const (),
    sift_conn_probe_keys as *const (),
]);
