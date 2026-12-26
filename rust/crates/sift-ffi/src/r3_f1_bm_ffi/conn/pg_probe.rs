#![allow(unused_imports, dead_code)]
//! Rust orchestration for Format 1 scope/conn PG hooks (`sift_conn_scan_pairs`,
//! `sift_conn_probe_*`, `sift_conn_fill_*`, `sift_conn_stale_*`, `sift_r3_scope_*`)
//! moved out of `f1_pg_scope.c`.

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
const PROBE_IXSCAN_ROW: c_int = -1;

pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
pub(crate) type SiftConnProbeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;

use super::pg_ops::*;

// =========================================================================
// Scope PG hooks (replacing `sift_r3_scope_*` in `f1_pg_scope.c`)
// =========================================================================

// =========================================================================
// Conn slot/scan/probe/fill/stale/pred orchestration (moved from `f1_pg_scope.c`)
// =========================================================================

pub(crate) unsafe fn conn_slot_code_rs(
    slot: *mut c_void,
    att: i16,
    km: *mut c_void,
    k_out: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = i64::from(att);
    c.p[0] = slot;
    let st = unsafe { b1_op(66, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.b[0] {
        // SAFETY: valid out pointer.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let typid = c.u[0] as u32;
    let datum = c.u[1];
    if !km.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 4;
        kc.p[0] = km;
        kc.u[0] = datum;
        let st = unsafe { b1_op(64, &mut kc, err) };
        if st == SiftStatus::Ok {
            // SAFETY: valid out pointers.
            unsafe {
                *ok_out = kc.u[0] != 0;
                if *ok_out {
                    *k_out = kc.i[0];
                }
            }
        }
        return st;
    }
    let mut ic = CpgCall::default();
    ic.i[0] = 1;
    ic.u[0] = u64::from(typid);
    ic.u[1] = datum;
    let st = unsafe { b1_op(66, &mut ic, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *ok_out = ic.u[0] != 0;
            if *ok_out {
                *k_out = ic.i[0];
            }
        }
    }
    st
}

pub(crate) unsafe fn conn_slot_word_rs(
    slot: *mut c_void,
    att: i16,
    w_out: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = i64::from(att);
    c.p[0] = slot;
    let st = unsafe { b1_op(66, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.b[0] {
        // SAFETY: valid out pointer.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let typid = c.u[0] as u32;
    let datum = c.u[1];
    let mut hc = CpgCall::default();
    hc.i[0] = 2;
    hc.u[0] = u64::from(typid);
    hc.u[1] = datum;
    let st = unsafe { b1_op(66, &mut hc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if hc.u[0] != 0 {
        // SAFETY: valid out pointers.
        unsafe {
            *w_out = hc.i[0];
            *ok_out = true;
        }
        return SiftStatus::Ok;
    }
    let mut ic = CpgCall::default();
    ic.i[0] = 1;
    ic.u[0] = u64::from(typid);
    ic.u[1] = datum;
    let st = unsafe { b1_op(66, &mut ic, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *ok_out = ic.u[0] != 0;
            if *ok_out {
                *w_out = ic.i[0];
            }
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn conn_scan_pairs_rs(
    rel: *mut c_void,
    pred_index: u32,
    key: i16,
    km1: *mut c_void,
    key2: i16,
    km2: *mut c_void,
    snap: *mut c_void,
    f: SiftConnKeyFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for km in [km1, km2] {
        if !km.is_null() {
            let mut kc = CpgCall::default();
            kc.i[0] = 2;
            kc.p[0] = km;
            let st = unsafe { b1_op(64, &mut kc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let mut out_st = SiftStatus::Ok;
    if pred_index != 0 {
        let mut ic = CpgCall::default();
        ic.i[0] = 2;
        ic.u[0] = u64::from(pred_index);
        let st = unsafe { b1_op(62, &mut ic, err) };
        if st != SiftStatus::Ok {
            out_st = st;
        } else {
            let idx = ic.u[0] as usize as *mut c_void;
            let atts = [key, key2];
            let natts = if key2 == 0 { 1 } else { 2 };
            let mut ix = [0u64; 14];
            let mut initc = CpgCall::default();
            initc.i[0] = 0;
            initc.i[1] = 0;
            initc.i[2] = natts;
            initc.p[0] = ix.as_mut_ptr().cast();
            initc.p[1] = rel;
            initc.p[2] = idx;
            initc.p[3] = snap;
            initc.p[4] = atts.as_ptr().cast_mut().cast();
            let st = unsafe { b1_op(67, &mut initc, err) };
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                let mut rc = CpgCall::default();
                rc.i[0] = 1;
                rc.p[0] = ix.as_mut_ptr().cast();
                let st = unsafe { b1_op(67, &mut rc, err) };
                if st != SiftStatus::Ok {
                    out_st = st;
                } else {
                    loop {
                        let mut nc = CpgCall::default();
                        nc.i[0] = 2;
                        nc.p[0] = ix.as_mut_ptr().cast();
                        let st = unsafe { b1_op(67, &mut nc, err) };
                        if st != SiftStatus::Ok {
                            out_st = st;
                            break;
                        }
                        let sl = nc.u[0] as usize as *mut c_void;
                        if sl.is_null() {
                            break;
                        }
                        let (mut k1, mut ok1) = (0i64, false);
                        let st = unsafe { conn_slot_code_rs(sl, key, km1, &mut k1, &mut ok1, err) };
                        if st != SiftStatus::Ok {
                            out_st = st;
                            break;
                        }
                        if ok1 {
                            let (mut k2, mut ok2) = (0i64, key2 == 0);
                            if key2 != 0 {
                                let st = unsafe {
                                    conn_slot_code_rs(sl, key2, km2, &mut k2, &mut ok2, err)
                                };
                                if st != SiftStatus::Ok {
                                    out_st = st;
                                    break;
                                }
                            }
                            if ok2 {
                                // SAFETY: callback `f` provided by caller (may be Rust or C).
                                unsafe { f(arg, k1, k2) };
                            }
                        }
                    }
                }
                let mut ec = CpgCall::default();
                ec.i[0] = 3;
                ec.p[0] = ix.as_mut_ptr().cast();
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = unsafe { b1_op(67, &mut ec, &mut eb2) };
            }
            let mut clc = CpgCall::default();
            clc.i[0] = 3;
            clc.p[0] = idx;
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { b1_op(62, &mut clc, &mut eb2) };
        }
    } else {
        let mut bc = CpgCall::default();
        bc.i[0] = 4;
        bc.p[0] = rel;
        bc.p[1] = snap;
        let st = unsafe { b1_op(67, &mut bc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
        } else {
            let scan = bc.u[0] as usize as *mut c_void;
            let mut slc = CpgCall::default();
            slc.i[0] = 2;
            slc.p[1] = rel;
            let st = unsafe { b1_op(60, &mut slc, err) };
            if st != SiftStatus::Ok {
                let mut ec = CpgCall::default();
                ec.i[0] = 2;
                ec.p[0] = scan;
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = unsafe { b1_op(19, &mut ec, &mut eb2) };
                out_st = st;
            } else {
                let tmp_snap = slc.u[0] as usize as *mut c_void;
                let slot = slc.p[1];
                loop {
                    let mut nc = CpgCall::default();
                    nc.i[0] = 1;
                    nc.p[0] = scan;
                    nc.p[1] = slot;
                    let st = unsafe { b1_op(19, &mut nc, err) };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    if nc.u[0] == 0 {
                        break;
                    }
                    let (mut k1, mut ok1) = (0i64, false);
                    let st = unsafe { conn_slot_code_rs(slot, key, km1, &mut k1, &mut ok1, err) };
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    if ok1 {
                        let (mut k2, mut ok2) = (0i64, key2 == 0);
                        if key2 != 0 {
                            let st = unsafe {
                                conn_slot_code_rs(slot, key2, km2, &mut k2, &mut ok2, err)
                            };
                            if st != SiftStatus::Ok {
                                out_st = st;
                                break;
                            }
                        }
                        if ok2 {
                            // SAFETY: invokes caller callback.
                            unsafe { f(arg, k1, k2) };
                        }
                    }
                }
                let mut ec = CpgCall::default();
                ec.i[0] = 2;
                ec.p[0] = scan;
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = unsafe { b1_op(19, &mut ec, &mut eb2) };
                let mut sc2 = CpgCall::default();
                sc2.i[0] = 3;
                sc2.p[0] = tmp_snap;
                sc2.p[1] = slot;
                let _ = unsafe { b1_op(60, &mut sc2, &mut eb2) };
            }
        }
    }
    for km in [km1, km2] {
        if !km.is_null() {
            let mut kc = CpgCall::default();
            kc.i[0] = 3;
            kc.p[0] = km;
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { b1_op(64, &mut kc, &mut eb2) };
        }
    }
    out_st
}

pub(crate) unsafe fn conn_probe_begin_on_rs(
    cx: *mut HostMemCtx,
    parent: *mut c_void,
    btree: u32,
    key: i16,
    snap: *mut c_void,
    out: *mut *mut SiftConnProbeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `SiftConnProbeC` in `cx`.
    let mut raw = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(cx, size_of::<SiftConnProbeC>(), true, &mut raw, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let p = raw.cast::<SiftConnProbeC>();
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.i[1] = i64::from(key);
    c.p[0] = parent;
    c.u[0] = u64::from(btree);
    let st = unsafe { b1_op(67, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut seen = ptr::null_mut();
    let st = unsafe {
        crate::r3_f1_bm_ffi::conn::keys_probe::sift_rs_probe_seen_new(cx, &mut seen, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: initializes freshly allocated probe struct.
    unsafe {
        (*p).parent = c.u[1] as u32;
        (*p).index = btree;
        (*p).pos = c.i[0] as i16;
        (*p).keytype = c.u[0] as u32;
        (*p).snap = snap;
        (*p).cx = cx;
        (*p).seen = seen;
        (*p).nreads = PROBE_IXSCAN_ROW;
        *out = p;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn conn_probe_reads_rs(p: *mut SiftConnProbeC, a: i16, b: i16) {
    // SAFETY: valid probe pointer.
    unsafe {
        (*p).reads[0] = if a != 0 { a } else { b };
        (*p).reads[1] = b;
        (*p).nreads = c_int::from(a != 0) + c_int::from(b != 0);
    }
}

pub(crate) unsafe fn conn_probe_codec_rs(
    p: *mut SiftConnProbeC,
    km: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.p[0] = km;
    let st = unsafe { b1_op(64, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid probe pointer.
        unsafe {
            (*p).km = km;
            (*p).keytype = if c.u[0] as u32 == UUIDOID {
                UUIDOID
            } else {
                TEXTOID
            };
        }
    }
    st
}

pub(crate) unsafe fn conn_probe_open_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid probe pointer.
    let pr = unsafe { &*p };
    let mut hc = CpgCall::default();
    hc.i[0] = 0;
    hc.u[0] = u64::from(pr.parent);
    let st = unsafe { b1_op(62, &mut hc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap = hc.u[0] as usize as *mut c_void;
    let mut ic = CpgCall::default();
    ic.i[0] = 2;
    ic.u[0] = u64::from(pr.index);
    let st = unsafe { b1_op(62, &mut ic, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let idx = ic.u[0] as usize as *mut c_void;
    // SAFETY: initializes `s` and calls `sift_ixscan_init`.
    unsafe {
        (*s).heap = heap;
        (*s).idx = idx;
    }
    let mut xc = CpgCall::default();
    xc.i[0] = 0;
    xc.i[1] = 1;
    xc.i[2] = i64::from(pr.nreads);
    xc.p[0] = unsafe { (&raw mut (*s).ix).cast() };
    xc.p[1] = heap;
    xc.p[2] = idx;
    xc.p[3] = pr.snap;
    xc.p[4] = pr.reads.as_ptr().cast_mut().cast();
    unsafe { b1_op(67, &mut xc, err) }
}

unsafe fn probe_key_datum(
    p: &SiftConnProbeC,
    k: i64,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, u32)>, SiftStatus> {
    if !p.km.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 8;
        kc.i[1] = k;
        kc.p[0] = p.km;
        let st = unsafe { b1_op(64, &mut kc, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let eq = if p.keytype == UUIDOID { 2956 } else { 67 };
        return Ok(Some((kc.u[0], eq)));
    }
    if p.keytype == INT2OID {
        if k < i64::from(i16::MIN) || k > i64::from(i16::MAX) {
            return Ok(None);
        }
        return Ok(Some((k as i16 as u16 as u64, 63)));
    }
    if p.keytype == INT4OID {
        if k < i64::from(i32::MIN) || k > i64::from(i32::MAX) {
            return Ok(None);
        }
        return Ok(Some((k as i32 as u32 as u64, 65)));
    }
    Ok(Some((k as u64, 467)))
}

pub(crate) unsafe fn conn_probe_key_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid probe pointer.
    let pr = unsafe { &*p };
    let Some((d, eq)) = (match unsafe { probe_key_datum(pr, key, err) } {
        Ok(v) => v,
        Err(st) => return st,
    }) else {
        return SiftStatus::Ok;
    };
    let mut coll = 0u32;
    if !pr.km.is_null() {
        let mut cc = CpgCall::default();
        cc.i[0] = 7;
        cc.p[0] = pr.km;
        let st = unsafe { b1_op(64, &mut cc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        coll = cc.u[0] as u32;
    }
    let mut rc = CpgCall::default();
    rc.i[0] = 5;
    rc.i[1] = i64::from(pr.pos);
    rc.p[0] = unsafe { (&raw mut (*s).ix).cast() };
    rc.u[0] = u64::from(coll);
    rc.u[1] = u64::from(eq);
    rc.u[2] = d;
    rc.b[0] = false;
    let st = unsafe { b1_op(67, &mut rc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    loop {
        let mut nc = CpgCall::default();
        nc.i[0] = 2;
        nc.p[0] = unsafe { (&raw mut (*s).ix).cast() };
        let st = unsafe { b1_op(67, &mut nc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let sl = nc.u[0] as usize as *mut c_void;
        if sl.is_null() || !unsafe { each(arg, sl) } {
            break;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn conn_probe_keys_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    keys: *const i64,
    n: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid probe pointer and `keys[..n]`.
    let pr = unsafe { &*p };
    let mut vals = Vec::<usize>::with_capacity(n as usize);
    let mut eq = 467u32;
    for i in 0..(n as usize) {
        let k = unsafe { *keys.add(i) };
        match unsafe { probe_key_datum(pr, k, err) } {
            Ok(Some((d, e))) => {
                vals.push(d as usize);
                eq = e;
            }
            Ok(None) => {}
            Err(st) => return st,
        }
    }
    if vals.is_empty() {
        return SiftStatus::Ok;
    }
    let mut coll = 0u32;
    if !pr.km.is_null() {
        let mut cc = CpgCall::default();
        cc.i[0] = 7;
        cc.p[0] = pr.km;
        let st = unsafe { b1_op(64, &mut cc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        coll = cc.u[0] as u32;
    }
    let mut rc = CpgCall::default();
    rc.i[0] = 5;
    rc.i[1] = i64::from(pr.pos);
    rc.i[2] = vals.len() as i64;
    rc.p[0] = unsafe { (&raw mut (*s).ix).cast() };
    rc.p[1] = vals.as_mut_ptr().cast();
    rc.u[0] = u64::from(coll);
    rc.u[1] = u64::from(eq);
    rc.u[3] = u64::from(pr.keytype);
    rc.b[0] = true;
    let st = unsafe { b1_op(67, &mut rc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    loop {
        let mut nc = CpgCall::default();
        nc.i[0] = 2;
        nc.p[0] = unsafe { (&raw mut (*s).ix).cast() };
        let st = unsafe { b1_op(67, &mut nc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let sl = nc.u[0] as usize as *mut c_void;
        if sl.is_null() || !unsafe { each(arg, sl) } {
            break;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn conn_probe_close_rs(
    s: *mut SiftConnProbeScanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ec = CpgCall::default();
    ec.i[0] = 3;
    ec.p[0] = unsafe { (&raw mut (*s).ix).cast() };
    let st = unsafe { b1_op(67, &mut ec, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ic = CpgCall::default();
    ic.i[0] = 3;
    ic.p[0] = unsafe { (*s).idx };
    let st = unsafe { b1_op(62, &mut ic, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut hc = CpgCall::default();
    hc.i[0] = 1;
    hc.p[0] = unsafe { (*s).heap };
    unsafe { b1_op(62, &mut hc, err) }
}

unsafe extern "C" fn seen_one_cb(arg: *mut c_void, _slot: *mut c_void) -> bool {
    // SAFETY: `arg` points to stack `bool`.
    unsafe { *arg.cast::<bool>() = true };
    false
}

pub(crate) unsafe fn sift_r3_conn_probe_seen_one(
    probe: *mut c_void,
    scan: *mut c_void,
    key: i64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid out pointer.
    unsafe { *found_out = false };
    unsafe {
        conn_probe_key_rs(
            probe.cast(),
            scan.cast(),
            key,
            seen_one_cb,
            found_out.cast(),
            err,
        )
    }
}
