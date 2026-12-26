//! Flat `sift_f1b3_op` / `sift_f1b3_q` PG leaf helpers, C->Rust callback dispatchers,
//! `RollupSharedC` / `sift_cpg_rollup_op` orchestration, and SQL SRF/tuple handlers
//! for Format 1 Slice B Group 3.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CStr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_arg_i32, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_dir_free,
    sift_cpg_dir_read, sift_cpg_index_close, sift_cpg_maint_lock, sift_cpg_maint_unlock,
    sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_rel_oid, sift_cpg_result_row, sift_cpg_srf_init,
    sift_cpg_srf_put,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::leaf_b1::sift_r3_dir_segs;
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q, pg_sqlstate};
use crate::r3_f1_bm_ffi::maint::b2_mrg_exports::{sift_col_merge_segments, sift_col_open_index};
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::root::c_logic_ffi::{
    RollupDoneC, RollupReqC, sift_rs_col_rollup_find_finish, sift_rs_col_rollup_find_pop,
    sift_rs_col_rollup_is_done,
};
use crate::r3_f1_bm_ffi::root::rollup_driver::{
    sift_rs_col_caps_entry, sift_rs_col_f1_refresh, sift_rs_col_rollup_worker_main,
};
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::{
    sift_rs_col_rollup_count_db, sift_rs_col_rollup_drop_busy, sift_rs_col_rollup_new_gen,
    sift_rs_col_rollup_release_worker,
};
use crate::r3_f1_ws_ffi::wbuf::arena::sift_rs_col_arena_status_vals;
use crate::r3_f1_ws_ffi::wbuf::pending::sift_rs_wbuf_count_rows;

use crate::abi::consts::{ERRCODE_INVALID_PARAMETER_VALUE, ROW_EXCLUSIVE_LOCK, SIFT_JOB_ROLLUP};
use crate::r3_f1_bm_ffi::abi::SIFT_COL_FORMAT_TAGS;
const ROLLUP_QUEUE: usize = 64;
const ROLLUP_DONE: usize = 256;
const ROLLUP_WORKERS: usize = 8;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct RollupSharedC {
    pub lock: u8,
    pub _pad0: [u8; 3],
    pub nreq: c_int,
    pub ndone: c_int,
    pub donepos: c_int,
    pub nworkers: c_int,
    pub worker_db: [u32; ROLLUP_WORKERS],
    pub _pad1: [u8; 4],
    pub last_launch: [i64; ROLLUP_WORKERS],
    pub requested: i64,
    pub refreshed: i64,
    pub skipped: i64,
    pub dropped: i64,
    pub req: [RollupReqC; ROLLUP_QUEUE],
    pub done: [RollupDoneC; ROLLUP_DONE],
}

unsafe extern "C" {
    pub(crate) fn sift_f1b3_op(op: u32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f1b3_q(op: u32, c: *mut CpgCall) -> u64;
    #[cfg(feature = "testing")]
    static mut sift_test_col_rollup_panic_armed: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_col_refresh_sleep_armed: c_int;
    pub(crate) static mut sift_col_hf_taken: i64;
    pub(crate) static mut sift_col_hf_asked: i64;
    pub(crate) static mut sift_col_segments_opened: i64;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_col_gkept_stat: [u64; 4];
}

#[inline]
pub(crate) unsafe fn b3_op(op: u32, c: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f1b3_op` guards all throwing PG calls inside `SIFT_HOST_TRY`.
    unsafe { sift_f1b3_op(op, c, eb) }
}

#[inline]
pub(crate) unsafe fn b3_q(op: u32, c: &mut CpgCall) -> u64 {
    // SAFETY: `sift_f1b3_q` executes only non-throwing PG accessors.
    unsafe { sift_f1b3_q(op, c) }
}

#[inline]
pub(crate) unsafe fn b3_spin(lock_ptr: *mut c_void, acquire: bool) {
    let mut c = CpgCall::default();
    c.p[0] = lock_ptr;
    c.i[0] = if acquire { 0 } else { 1 };
    // SAFETY: `b2_q(18)` acquires/releases any PG `slock_t *`.
    unsafe { b2_q(18, &mut c) };
}

unsafe fn rollup_shared_ptr(eb: *mut SiftErrBuf) -> Result<*mut RollupSharedC, SiftStatus> {
    let mut q = CpgCall::default();
    q.i[0] = 2;
    let p = unsafe { b3_q(18, &mut q) } as usize as *mut RollupSharedC;
    if !p.is_null() {
        return Ok(p);
    }
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.u[0] = size_of::<RollupSharedC>() as u64;
    let st = unsafe { b3_op(59, &mut c, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c.u[0] as usize as *mut RollupSharedC)
}

unsafe fn rollup_remember_done(
    index: u32,
    seg_gen: u64,
    hash: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = match unsafe { rollup_shared_ptr(eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    unsafe {
        b3_spin(sh.cast(), true);
        let pos = (*sh).donepos as usize;
        (*sh).done[pos] = RollupDoneC {
            index,
            _pad0: 0,
            seg_gen,
            hash,
            _pad1: 0,
        };
        (*sh).donepos = ((pos + 1) % ROLLUP_DONE) as c_int;
        (*sh).ndone = ((*sh).ndone + 1).min(ROLLUP_DONE as c_int);
        b3_spin(sh.cast(), false);
    }
    SiftStatus::Ok
}

/// Central void C->Rust callback trampoline for `f1_leaf_b3.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_cb_void(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    _p2: *mut c_void,
    a: u64,
    b: u64,
) {
    match id {
        4 => {
            // worker_exit_cb(code, db)
            let mut q = CpgCall::default();
            q.i[0] = 2;
            let sh = unsafe { b3_q(18, &mut q) } as usize as *mut RollupSharedC;
            if sh.is_null() {
                return;
            }
            let db = b as u32;
            let mut lq = CpgCall::default();
            lq.i[0] = 5;
            let lim = unsafe { b3_q(18, &mut lq) } as c_int;
            let lim = if lim > 0 {
                lim
            } else {
                ROLLUP_WORKERS as c_int
            };
            unsafe {
                b3_spin(sh.cast(), true);
                (*sh).skipped +=
                    sift_rs_col_rollup_drop_busy((*sh).req.as_mut_ptr(), &mut (*sh).nreq, db);
                sift_rs_col_rollup_release_worker(
                    (*sh).worker_db.as_mut_ptr(),
                    (*sh).last_launch.as_mut_ptr(),
                    &mut (*sh).nworkers,
                    lim,
                    db,
                );
                b3_spin(sh.cast(), false);
            }
        }
        6 => unsafe { super::b3_wbuf::wbuf_or_ovf_cb_rs(p0, p1) },
        7 => unsafe { super::b3_wbuf::wbuf_set_ref_cb_rs(p0, p1) },
        9 => unsafe { super::b3_wbuf::wbuf_arena_init_cb_rs(p0, a as c_int) },
        10 => {
            // rollup_init zeroing
            unsafe { ptr::write_bytes(p0.cast::<u8>(), 0, size_of::<RollupSharedC>()) };
        }
        _ => {}
    }
}

/// Central u64-returning C->Rust callback trampoline for `f1_leaf_b3.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_cb_u64(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    a: u64,
    b: u64,
) -> u64 {
    match id {
        2 => unsafe { super::b3_scan::dv_unit_cb_rs(p0, p1, a as u32) as usize as u64 },
        3 => unsafe {
            u64::from(super::b3_hooks_a2::bound_keys_cb_rs(
                a as i64 as c_int,
                p0,
                p1.cast(),
                p2.cast(),
                b as usize as *mut bool,
            ))
        },
        5 => {
            // rollup_is_done_cb(index, gen, hash)
            let mut done = false;
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    let sh = match rollup_shared_ptr(eb) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    let idx_oid = sift_cpg_rel_oid(p0);
                    b3_spin(sh.cast(), true);
                    done = sift_rs_col_rollup_is_done(
                        (*sh).done.as_ptr(),
                        (*sh).ndone,
                        idx_oid,
                        a,
                        b as u32,
                    );
                    b3_spin(sh.cast(), false);
                    SiftStatus::Ok
                });
            }
            u64::from(done)
        }
        8 => {
            // has_rows_cb (a==1) / quarter_unit_cb (a==0)
            let first_only = a != 0;
            let mut rows = 0u64;
            unsafe {
                pg_rs_call(p0, |eb| {
                    sift_rs_wbuf_count_rows(p0, p1.cast(), first_only, &mut rows, eb)
                });
            }
            if first_only {
                u64::from(rows > 0)
            } else {
                u64::from(rows >= 74496 / 4)
            }
        }
        _ => 0,
    }
}

/// Drop-in Rust implementation of `sift_cpg_rollup_op` (replacing `f1_pg_store_ops.c`).
///
/// # Safety
/// `c` and `eb` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_cpg_rollup_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        0 => {
            let mut rc = CpgCall::default();
            rc.i[0] = 0;
            rc.u[0] = size_of::<RollupSharedC>() as u64;
            let st = unsafe { b3_op(59, &mut rc, eb) };
            if st == SiftStatus::Ok {
                cr.u[0] = rc.u[1];
                cr.b[0] = rc.u[0] != 0;
            }
            st
        }
        1 => {
            let sh = match unsafe { rollup_shared_ptr(eb) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            let idx = unsafe {
                b3_spin(sh.cast(), true);
                let idx = sift_rs_col_rollup_find_pop(
                    (*sh).req.as_ptr(),
                    (*sh).nreq,
                    cr.u[0] as u32,
                    cr.u[1] as u32,
                );
                if idx >= 0 {
                    (*sh).req[idx as usize].busy = true;
                    *cr.p[0].cast::<RollupReqC>() = (*sh).req[idx as usize];
                }
                b3_spin(sh.cast(), false);
                idx
            };
            cr.b[0] = idx >= 0;
            SiftStatus::Ok
        }
        2 => {
            let r = unsafe { &*cr.p[0].cast::<RollupReqC>() };
            let sh = match unsafe { rollup_shared_ptr(eb) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            unsafe {
                b3_spin(sh.cast(), true);
                let idx = sift_rs_col_rollup_find_finish(
                    (*sh).req.as_ptr(),
                    (*sh).nreq,
                    r.db,
                    r.index,
                    r.seg_gen,
                );
                if idx >= 0 {
                    let i = idx as usize;
                    if cr.b[0] {
                        (*sh).refreshed += i64::from((*sh).req[i].units);
                    } else {
                        (*sh).skipped += i64::from((*sh).req[i].units);
                    }
                    (*sh).nreq -= 1;
                    (*sh).req[i] = (*sh).req[(*sh).nreq as usize];
                }
                b3_spin(sh.cast(), false);
            }
            if cr.b[0] && cr.u[0] != 0 {
                return unsafe { rollup_remember_done(r.index, cr.u[0], r.hash, eb) };
            }
            SiftStatus::Ok
        }
        3 => unsafe { rollup_remember_done(cr.u[0] as u32, cr.u[1], cr.u[2] as u32, eb) },
        4 => {
            let r = unsafe { &*cr.p[0].cast::<RollupReqC>() };
            let mut rc = CpgCall::default();
            rc.i[0] = 2;
            rc.u[0] = u64::from(r.index);
            rc.p[0] = cr.p[0];
            let st = unsafe { b3_op(59, &mut rc, eb) };
            if st == SiftStatus::Ok {
                cr.b[0] = rc.b[0];
                cr.b[1] = rc.b[1];
                cr.u[0] = rc.u[1];
            }
            st
        }
        5 => {
            // Start tx + try_open_index + validate
            let mut tc = CpgCall::default();
            let st = unsafe { b2_op(63, &mut tc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut oc = CpgCall::default();
            oc.u[0] = cr.u[0];
            oc.i[1] = i64::from(ROW_EXCLUSIVE_LOCK);
            let st = unsafe { b2_op(70, &mut oc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let index = oc.u[0] as usize as *mut c_void;
            cr.p[2] = index;
            let mut ok = false;
            if !index.is_null() {
                let mut q = CpgCall::default();
                q.p[0] = index;
                unsafe { b2_q(21, &mut q) };
                let mut r_rec = CpgCall::default();
                let in_rec = unsafe { b2_q(1, &mut r_rec) != 0 };
                let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
                if q.b[0] && !in_rec && minor >= i32::from(SIFT_COL_FORMAT_TAGS) {
                    let mut hc = CpgCall::default();
                    hc.i[0] = 10;
                    hc.p[0] = index;
                    let st = unsafe { b3_op(59, &mut hc, eb) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    ok = (hc.u[0] as u32) == (cr.u[1] as u32);
                }
            }
            cr.b[0] = ok;
            if ok {
                cr.i[0] = unsafe { sift_cpg_now_ts() };
                let mut q = CpgCall::default();
                q.p[0] = index;
                unsafe { b2_q(21, &mut q) };
                let mut sc = CpgCall::default();
                sc.p[0] = cr.p[1];
                sc.p[1] = q.p[1];
                let st = unsafe { b2_op(109, &mut sc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe { *cr.p[0].cast::<*const c_char>() = sc.u[0] as usize as *const c_char };
            }
            SiftStatus::Ok
        }
        6 => {
            let index = cr.p[0];
            if cr.b[0] {
                let mut wc = CpgCall::default();
                wc.p[0] = index;
                wc.i[1] = i64::from(SIFT_JOB_ROLLUP);
                wc.i[2] = cr.i[0];
                let st = unsafe { b2_op(48, &mut wc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            if !index.is_null() {
                unsafe { sift_cpg_index_close(index, ROW_EXCLUSIVE_LOCK) };
            }
            let mut cc = CpgCall::default();
            unsafe { b2_op(64, &mut cc, eb) }
        }
        7 => {
            let index = cr.p[0];
            let st = unsafe { sift_cpg_maint_lock(index, true, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut rc = CpgCall::default();
            rc.p[0] = index;
            rc.p[1] = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_current() }.cast();
            rc.b[0] = true;
            let st = unsafe { b2_op(117, &mut rc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
                ptr::null_mut(),
                ptr::null_mut(),
                0 as c_int,
                0u64,
                ptr::null_mut(),
            );
            let st = unsafe {
                sift_cpg_dir_read(
                    index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.p[1] = rc.p[1];
            cr.p[2] = rc.p[2];
            cr.p[3] = rc.p[3];
            cr.p[4] = snap;
            cr.p[5] = segs.cast();
            cr.i[0] = i64::from(nsegs);
            cr.i[1] = i64::from(sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed));
            SiftStatus::Ok
        }
        8 => {
            let index = cr.p[0];
            #[cfg(feature = "testing")]
            {
                let mut tq = CpgCall::default();
                tq.i[0] = 7;
                unsafe {
                    b3_q(18, &mut tq);
                    sift_test_col_rollup_panic_armed = tq.i[1] as c_int;
                    sift_test_col_refresh_sleep_armed = tq.i[2] as c_int;
                }
            }
            let st = unsafe {
                crate::r3_f1_bm_ffi::maint::merge_exec::sift_rs_maint_merge_segments(
                    index,
                    cr.p[1].cast(),
                    cr.p[2],
                    cr.p[3].cast(),
                    cr.p[4].cast(),
                    1,
                    cr.i[0] as c_int,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    1,
                    ptr::null(),
                    ptr::null_mut(),
                    eb,
                )
            };
            #[cfg(feature = "testing")]
            unsafe {
                sift_test_col_refresh_sleep_armed = 0;
            }
            if st != SiftStatus::Ok {
                return st;
            }
            let (mut after, mut asegs, mut ansegs, mut ver, mut meta) = (
                ptr::null_mut(),
                ptr::null_mut(),
                0 as c_int,
                0u64,
                ptr::null_mut(),
            );
            let st = unsafe {
                sift_cpg_dir_read(
                    index,
                    &mut after,
                    &mut asegs,
                    &mut ansegs,
                    &mut ver,
                    &mut meta,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut bn = 0 as c_int;
            let bsegs = unsafe { sift_r3_dir_segs(cr.p[5], &mut bn) };
            cr.u[0] = unsafe { sift_rs_col_rollup_new_gen(bsegs.cast(), bn, asegs.cast(), ansegs) };
            unsafe { sift_cpg_dir_free(after) };
            SiftStatus::Ok
        }
        9 => {
            let st = unsafe { sift_cpg_maint_unlock(cr.p[0], eb) };
            unsafe { sift_cpg_dir_free(cr.p[1]) };
            st
        }
        10 => {
            let mut wc = CpgCall::default();
            wc.p[0] = cr.p[0];
            let st = unsafe { b2_op(95, &mut wc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if cr.b[0] && cr.i[0] < 0 {
                let mut ec = CpgCall::default();
                ec.i[0] = 0;
                ec.i[1] = i64::from(ERRCODE_INVALID_PARAMETER_VALUE);
                ec.i[2] = 21; // ERROR
                ec.p[0] = c"max_segments must not be negative"
                    .as_ptr()
                    .cast_mut()
                    .cast();
                return unsafe { b2_op(161, &mut ec, eb) };
            }
            let mut index = ptr::null_mut();
            let st = unsafe {
                crate::r3_col_ffi::pg_prim::sift_cpg_col_open_index(
                    cr.u[0] as u32,
                    ROW_EXCLUSIVE_LOCK,
                    &mut index,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let relid = unsafe { sift_cpg_rel_oid(index) };
            let mut mc = CpgCall::default();
            mc.i[0] = 12;
            mc.u[0] = u64::from(relid);
            let st = unsafe { b3_op(59, &mut mc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut env = CpgCall::default();
            let db = unsafe { b2_q(19, &mut env) } as u32;
            let mut hc = CpgCall::default();
            hc.i[0] = 10;
            hc.p[0] = index;
            let st = unsafe { b3_op(59, &mut hc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.p[1] = index;
            cr.u[1] = u64::from(db);
            cr.u[2] = hc.u[0];
            cr.u[3] = u64::from(relid);
            SiftStatus::Ok
        }
        11 => {
            if cr.b[0] {
                let mut cc = CpgCall::default();
                cc.i[0] = 8;
                cc.p[0] = cr.p[0];
                let st = unsafe { b3_op(59, &mut cc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            unsafe { sift_cpg_index_close(cr.p[0], ROW_EXCLUSIVE_LOCK) };
            SiftStatus::Ok
        }
        12 => {
            let index = cr.p[0];
            let mut rc = CpgCall::default();
            rc.p[0] = index;
            rc.p[1] = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_current() }.cast();
            rc.b[0] = cr.b[0];
            let st = unsafe { b2_op(117, &mut rc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
                ptr::null_mut(),
                ptr::null_mut(),
                0 as c_int,
                0u64,
                ptr::null_mut(),
            );
            let st = unsafe {
                sift_cpg_dir_read(
                    index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            cr.p[1] = snap;
            cr.p[2] = segs.cast();
            cr.i[0] = i64::from(nsegs);
            cr.p[3] = rc.p[1];
            cr.p[4] = rc.p[3];
            cr.i[1] = i64::from(sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed));
            SiftStatus::Ok
        }
        13 => {
            unsafe { sift_cpg_dir_free(cr.p[0]) };
            SiftStatus::Ok
        }
        14 => {
            let mut cc = CpgCall::default();
            cc.i[0] = 13;
            unsafe { b3_op(59, &mut cc, eb) }
        }
        15 => {
            let mut hc = CpgCall::default();
            hc.i[0] = 10;
            hc.p[0] = cr.p[0];
            let st = unsafe { b3_op(59, &mut hc, eb) };
            if st == SiftStatus::Ok {
                cr.u[0] = hc.u[0];
            }
            st
        }
        _ => SiftStatus::Ok,
    }
}

/// SQL SRF/composite body for `sift_col_rollup_counters`.
///
/// # Safety
/// `fcinfo` and `eb` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_rollup_counters_sql(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = match unsafe { rollup_shared_ptr(eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let mut env = CpgCall::default();
    let db = unsafe { b2_q(19, &mut env) } as u32;
    let (mut waiting, mut busy) = (0 as c_int, 0 as c_int);
    let (req, refr, skip, drop) = unsafe {
        b3_spin(sh.cast(), true);
        sift_rs_col_rollup_count_db((*sh).req.as_ptr(), (*sh).nreq, db, &mut waiting, &mut busy);
        let t = (
            (*sh).requested,
            (*sh).refreshed,
            (*sh).skipped,
            (*sh).dropped,
        );
        b3_spin(sh.cast(), false);
        t
    };
    let v: [usize; 6] = [
        req as usize,
        refr as usize,
        skip as usize,
        drop as usize,
        waiting as u32 as usize,
        busy as u32 as usize,
    ];
    let nulls = [false; 6];
    let mut out = 0usize;
    let st = unsafe { sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_datum = out };
    }
    st
}

/// SQL SRF body for `sift_col_rollup_queue`.
///
/// # Safety
/// `fcinfo` and `eb` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_rollup_queue_sql(
    fcinfo: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = match unsafe { rollup_shared_ptr(eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let mut env = CpgCall::default();
    let db = unsafe { b2_q(19, &mut env) } as u32;
    let mut lim = ROLLUP_QUEUE;
    let mut rsi = ptr::null_mut();
    let st = unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut copy = [RollupReqC {
        db: 0,
        index: 0,
        seg_gen: 0,
        hash: 0,
        units: 0,
        busy: false,
        _pad: [0; 7],
        at: 0,
    }; ROLLUP_QUEUE];
    let mut n = 0usize;
    unsafe {
        b3_spin(sh.cast(), true);
        let nreq = ((*sh).nreq.max(0) as usize).min(ROLLUP_QUEUE);
        for i in 0..nreq {
            if n >= lim {
                break;
            }
            if (*sh).req[i].db == db {
                copy[n] = (*sh).req[i];
                n += 1;
            }
        }
        b3_spin(sh.cast(), false);
    }
    let _ = &mut lim;
    for r in copy.iter().take(n) {
        let mut tc = CpgCall::default();
        tc.i[0] = 11;
        tc.p[0] = if r.busy {
            c"refreshing".as_ptr().cast_mut().cast()
        } else {
            c"queued".as_ptr().cast_mut().cast()
        };
        let st = unsafe { b3_op(59, &mut tc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let v: [usize; 5] = [
            r.index as usize,
            r.seg_gen as usize,
            r.units as usize,
            r.at as usize,
            tc.u[0] as usize,
        ];
        let nulls = [false; 5];
        let st = unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nulls.as_ptr(), eb) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

/// SQL composite body for `sift_col_arena_status`.
///
/// # Safety
/// `fcinfo` and `eb` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b3_arena_status_sql(
    fcinfo: *mut c_void,
    out_datum: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vals = [0i64; 9];
    let st = unsafe { sift_rs_col_arena_status_vals(vals.as_mut_ptr(), eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let v: [usize; 9] = [
        vals[0] as i32 as u32 as usize,
        vals[1] as i32 as u32 as usize,
        vals[2] as usize,
        vals[3] as usize,
        vals[4] as usize,
        vals[5] as usize,
        vals[6] as usize,
        vals[7] as i32 as u32 as usize,
        vals[8] as usize,
    ];
    let nulls = [false; 9];
    let mut out = 0usize;
    let st = unsafe { sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_datum = out };
    }
    st
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rollup_worker_main(_main_arg: usize) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_rollup_worker_main(eb)) };
}

unsafe extern "C" fn leaf_label_rs_cb(
    index: *mut c_void,
    d: *const crate::am_table_ffi::col_api::SiftColDef,
) -> *const c_char {
    let dr = unsafe { &*d };
    if !dr.path.is_null() && unsafe { *dr.path } != 0 {
        return dr.path;
    }
    unsafe { crate::r3_f1_bm_ffi::keycols::pg_ops::sift_r3_kc_leaf_name(index, dr.attno) }
}

unsafe extern "C" fn rollup_is_done_rs_cb(index: *mut c_void, seg_gen: u64, hash: u32) -> bool {
    unsafe {
        sift_rs_b3_cb_u64(
            5,
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            seg_gen,
            u64::from(hash),
        ) != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_caps(
    index: *mut c_void,
    add: crate::r3_f1_bm_ffi::root::rollup_orch::ChoiceFn,
    ctx: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_col_caps_entry(index, leaf_label_rs_cb, add, ctx, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_refresh(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let oid = sift_cpg_arg_oid(fcinfo, 0);
            let max_s = if sift_cpg_arg_isnull(fcinfo, 1) {
                i32::MAX
            } else {
                sift_cpg_arg_i32(fcinfo, 1)
            };
            let (mut done, mut left) = (0 as c_int, 0 as c_int);
            let st =
                sift_rs_col_f1_refresh(oid, max_s, rollup_is_done_rs_cb, &mut done, &mut left, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let v: [usize; 2] = [done as u32 as usize, left as u32 as usize];
            let nulls = [false; 2];
            sift_cpg_result_row(fcinfo, v.as_ptr(), nulls.as_ptr(), &mut out, eb)
        });
    }
    out
}
