//! Rust replacement for `maint_core_pg.c`:
//! Maintenance page locks, direct Rust host hooks for `r3_ajsp_ffi::maint_orch`,
//! segment switch/replace/promote, F1 backoff, index open, worker request & stay loop.

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_maint_orch::{
    sift_tbl_bulk_load_pending, sift_tbl_bulk_load_publish,
};
use crate::plan_pg_ffi::{err_limit, err_sqlstate};
use crate::r3_ajsp_ffi::maint_orch::{DirSnapInfo, sift_rs_maint_add_written};
use crate::r3_ajsp_ffi::maint_orch_ext::{
    sift_maint_async_enabled, sift_rs_maint_count_sealed, sift_rs_maint_room_segments,
};
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_mops_of;
use crate::r3_ajsp_ffi::maint_step::{
    sift_rs_maint_eval_request_worker, sift_rs_maint_f1_backoff_ms, sift_rs_maint_f1_in_backoff,
    sift_rs_maint_f1_retry_at, sift_rs_maint_stay_next_nap, sift_rs_maint_switch_segments,
};
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_core_ffi::progress_ops::{sift_progress_end, sift_progress_step};
use crate::r3_core_ffi::worker::{sift_worker_in_queue, sift_worker_stays};
use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry};
use crate::tbc_rest_ffi::maint_kick::sift_maint_dispatch;
use crate::tbc_rest_ffi::maint_sched::sift_maint_enqueue;
use crate::tbc_rest_ffi::maint_types::{
    CMaintReq, SIFT_ENQ_UNAVAILABLE, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_BM25_MERGE,
};

use super::pacer::sift_pacer_running_backends;
use super::runtime::{sift_maint_table, sift_maint_wake_here};
use super::vacuum::cut_free_end;
use super::{
    EXCLUSIVE_LOCK, RELPERSISTENCE_TEMP, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_MODE_LAUNCHER,
    SIFT_WK_BM25_READ_PROMOTE, SIFT_WK_COL_READ_PROMOTE, SIFT_WK_TBL_SETTLE, SiftPmLeafArgs,
    fetch_shmem_ptrs, leaf_op, leaf_op_st, leaf_q, maint_opts, my_db_id, now_ts, pg_call,
    recovery_in_progress, rel_id, server_host_ptr, sift_dir_free, sift_maint_context,
};

use super::core_ops::{
    CDirectoryHead, CMaintOpsHead, CMaintSwitch, CMetaPageHead, SIFT_DIR_WIDE_MAX,
    SIFT_META_FAILURES_MASK, SIFT_STEP_DONE, SIFT_STEP_FAILED, sift_maint_lock, sift_maint_unlock,
};
use super::err_wrong_index;

fn leaf_op1_sub14(
    sub: u64,
    i1: i64,
    i2: i64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    p3: *mut c_void,
    p4: *mut c_void,
) -> Result<(), SiftError> {
    let mut a = SiftPmLeafArgs {
        p: [
            p0,
            p1,
            p2,
            p3,
            p4,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        u: [sub, 0, 0, 0, 0, 0, 0, 0],
        i: [14, i1, i2, 0],
    };
    leaf_op(1, &mut a)
}
/* ---- Segment switch & publish ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_switch_segments_cb(
    meta: *mut CMetaPageHead,
    dir: *mut CDirectoryHead,
    arg: *mut c_void,
) {
    pg_call(|| {
        // SAFETY: `meta`, `dir`, `arg` are valid from `sift_dir_publish`.
        let (m, d, sw) = unsafe { (&mut *meta, &mut *dir, &*arg.cast::<CMaintSwitch>()) };
        let k = if !sw.neu.is_null() { 1 + sw.nmore } else { 0 };
        let (mut n, mut at) = (0 as c_int, 0 as c_int);
        // SAFETY: `d.segs` has capacity `SIFT_DIR_WIDE_MAX`.
        let ok = unsafe {
            sift_rs_maint_switch_segments(
                d.segs.as_mut_ptr(),
                c_int::from(d.nsegs),
                SIFT_DIR_WIDE_MAX,
                sw.old,
                sw.nold,
                sw.neu,
                sw.more,
                sw.nmore,
                &mut n,
                &mut at,
                &mut m.ndocs,
                &mut m.sum_dl,
            )
        };
        if !ok {
            return Err(err_limit(
                &format!("the directory has no room for the {k} segments this merge wrote"),
                "Merge the segments first (sift.merge(), or sift.col_merge() for a sift_col index), or raise maintenance_work_mem so that a rewrite cuts fewer partitions.",
            ));
        }
        if !sw.neu.is_null() {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 13;
            a.i[1] = i64::from(at);
            a.i[2] = i64::from(k);
            a.p[0] = arg;
            a.p[1] = (d as *mut CDirectoryHead).cast();
            leaf_op(1, &mut a)?;
        }
        d.nsegs = n as u16;
        m.inserted = m.inserted.wrapping_add(sw.inserted);
        m.flags &= !SIFT_META_FAILURES_MASK;
        Ok(())
    });
}

#[allow(clippy::too_many_arguments)]
fn replace_n(
    index: *mut c_void,
    wt: *mut c_void,
    old: *const u64,
    nold: c_int,
    neu: *const CSiftSegEntry,
    nneu: c_int,
    release: *mut CSiftExtent,
    nrelease: c_int,
    what: *const c_char,
    start: i64,
    docs: i64,
    inserted: u32,
    part_first: c_int,
    part_n: c_int,
    part_lo: *const c_void,
) {
    pg_call(|| {
        let mut sw = CMaintSwitch {
            part_first,
            part_n,
            part_lo,
            old,
            nold,
            _pad0: 0,
            neu: if nneu > 0 { neu } else { ptr::null() },
            more: if nneu > 1 {
                // SAFETY: `nneu > 1`.
                unsafe { neu.add(1) }
            } else {
                ptr::null()
            },
            nmore: (nneu - 1).max(0),
            inserted,
        };
        // SAFETY: `index` is valid.
        let ops = unsafe { sift_mops_of(index) };
        let mut bytes = 0u64;
        for i in 0..(nneu.max(0) as usize) {
            // SAFETY: `neu` holds `nneu` entries.
            bytes += unsafe { (*neu.add(i)).bytes };
        }
        sift_rs_maint_add_written(bytes);
        sift_progress_step(nold as i64, bytes);
        leaf_op1_sub14(
            0,
            i64::from(nold),
            0,
            ops.cast_mut(),
            index,
            old.cast_mut().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        leaf_op1_sub14(
            1,
            i64::from(nrelease),
            i64::from(nneu.max(1)),
            ptr::null_mut(),
            index,
            (&raw mut sw).cast(),
            release.cast(),
            wt,
        )?;
        leaf_op1_sub14(
            2,
            0,
            0,
            ops.cast_mut(),
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        let mut lg = SiftPmLeafArgs {
            p: [
                index,
                what.cast_mut().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            u: [0, 0, bytes, 0, 0, 0, 0, 0],
            i: [12, start, docs, 0],
        };
        leaf_op(1, &mut lg)
    });
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_maint_replace_partitions(
    index: *mut c_void,
    old: *const u64,
    nold: c_int,
    neu: *const CSiftSegEntry,
    nneu: c_int,
    release: *mut CSiftExtent,
    nrelease: c_int,
    what: *const c_char,
    start: i64,
    docs: i64,
    part_first: c_int,
    part_n: c_int,
    part_lo: *const c_void,
) {
    replace_n(
        index,
        ptr::null_mut(),
        old,
        nold,
        neu,
        nneu,
        release,
        nrelease,
        what,
        start,
        docs,
        0,
        part_first,
        part_n,
        part_lo,
    );
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_maint_promote_n(
    index: *mut c_void,
    sealed: u64,
    records: u32,
    neu: *const CSiftSegEntry,
    nneu: c_int,
    release: *mut CSiftExtent,
    nrelease: c_int,
    what: *const c_char,
    start: i64,
    docs: i64,
) {
    replace_n(
        index,
        ptr::null_mut(),
        &sealed,
        1,
        neu,
        nneu,
        release,
        nrelease,
        what,
        start,
        docs,
        records,
        0,
        0,
        ptr::null(),
    );
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_maint_replace(
    index: *mut c_void,
    wt: *mut c_void,
    old: *const u64,
    nold: c_int,
    neu: *const CSiftSegEntry,
    release: *mut CSiftExtent,
    nrelease: c_int,
    what: *const c_char,
    start: i64,
    docs: i64,
) {
    replace_n(
        index,
        wt,
        old,
        nold,
        neu,
        i32::from(!neu.is_null()),
        release,
        nrelease,
        what,
        start,
        docs,
        0,
        0,
        0,
        ptr::null(),
    );
}

/* ---- Backoff helpers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_kind_backoff_ms(meta: *const CMetaPageHead, p0: bool) -> i64 {
    let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
    let lim = leaf_q(2, ptr::null(), ptr::null(), 6) as i64;
    // SAFETY: `meta` is valid.
    sift_rs_maint_f1_backoff_ms(unsafe { (*meta).flags }, nap, p0, lim)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn backoff_ms(meta: *const CMetaPageHead) -> i64 {
    // SAFETY: `meta` is valid.
    unsafe { sift_maint_kind_backoff_ms(meta, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_f1_retry_at(meta: *const CMetaPageHead, p0: bool) -> i64 {
    let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
    let lim = leaf_q(2, ptr::null(), ptr::null(), 6) as i64;
    // SAFETY: `meta` is valid.
    let m = unsafe { &*meta };
    sift_rs_maint_f1_retry_at(m.maint_requested_at, m.flags, nap, p0, lim)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_in_kind_backoff(meta: *const CMetaPageHead, p0: bool) -> bool {
    let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
    let lim = leaf_q(2, ptr::null(), ptr::null(), 6) as i64;
    // SAFETY: `meta` is valid.
    let m = unsafe { &*meta };
    sift_rs_maint_f1_in_backoff(now_ts(), m.maint_requested_at, m.flags, nap, p0, lim)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn in_backoff(meta: *const CMetaPageHead) -> bool {
    // SAFETY: `meta` is valid.
    unsafe { sift_maint_in_kind_backoff(meta, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_f1_has_sealed(index: *mut c_void) -> bool {
    let mut has = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 7;
        a.p[0] = index;
        leaf_op(1, &mut a)?;
        // SAFETY: `a.p[2]` holds `a.i[1]` segments.
        has = unsafe { sift_rs_maint_count_sealed(a.p[2].cast(), a.i[1] as c_int) } > 0;
        // SAFETY: `a.p[1]` is a valid snapshot.
        unsafe { sift_dir_free(a.p[1]) };
        Ok(())
    });
    has
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_cut_free_end(ops: *const c_void, index: *mut c_void) {
    // SAFETY: `ops` and `index` are valid.
    unsafe { cut_free_end(ops, index, false) };
}

/* ---- Index open & worker stay helpers ---- */

fn open_index_table_first(
    indexoid: u32,
    table_lock: c_int,
    index_lock: c_int,
    missing_ok: bool,
) -> Result<*mut c_void, SiftError> {
    loop {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 0;
        a.i[1] = i64::from(table_lock);
        a.i[2] = i64::from(index_lock);
        a.u[0] = u64::from(indexoid);
        a.u[1] = u64::from(missing_ok);
        leaf_op(2, &mut a)?;
        if a.u[2] == 0 {
            return Ok(a.p[0]);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_try_open_index(indexoid: u32, lock: c_int) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = open_index_table_first(indexoid, lock, lock, true)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_try_open_index_under(
    indexoid: u32,
    table_lock: c_int,
    index_lock: c_int,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = open_index_table_first(indexoid, table_lock, index_lock, true)?;
        Ok(())
    });
    out
}

fn mops_open_impl(
    ops: *const c_void,
    indexoid: u32,
    lock: c_int,
    maint: bool,
) -> Result<*mut c_void, SiftError> {
    let idx = open_index_table_first(indexoid, lock, lock, false)?;
    let mut is_a = SiftPmLeafArgs::default();
    is_a.i[0] = 0;
    is_a.p[0] = ops.cast_mut();
    is_a.p[1] = idx;
    leaf_op(1, &mut is_a)?;
    if is_a.u[0] == 0 {
        // SAFETY: `ops->name` is a valid C string.
        let on = unsafe { CStr::from_ptr((*ops.cast::<CMaintOpsHead>()).name) }.to_string_lossy();
        return Err(err_wrong_index(idx, &format!("is not a {on} index")));
    }
    let mut ca = SiftPmLeafArgs::default();
    ca.i[0] = 1;
    ca.p[0] = idx;
    ca.u[0] = u64::from(maint);
    leaf_op(2, &mut ca)?;
    Ok(idx)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_open(
    ops: *const c_void,
    indexoid: u32,
    lock: c_int,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = mops_open_impl(ops, indexoid, lock, false)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_open_maintain(ops: *const c_void, indexoid: u32) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = mops_open_impl(ops, indexoid, ROW_EXCLUSIVE_LOCK as c_int, true)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_register_worker_oid(
    indexoid: u32,
    kind: u32,
    subject: *const c_char,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 5;
        a.i[1] = i64::from(kind);
        a.p[0] = subject.cast_mut().cast();
        a.u[0] = u64::from(indexoid);
        leaf_op(1, &mut a)?;
        ok = a.u[0] != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_register_worker(index: *mut c_void, kind: u32) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 5;
        a.i[1] = i64::from(kind);
        a.p[1] = index;
        a.u[0] = u64::from(rel_id(index));
        leaf_op(1, &mut a)?;
        ok = a.u[0] != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_stay_begin(indexoid: u32, kind: u32) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.i[1] = i64::from(kind);
        a.u[0] = u64::from(indexoid);
        a.u[1] = 1;
        leaf_op(2, &mut a)?;
        ok = a.u[2] != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_schedule_f1_retry(index: *mut c_void, not_before: i64) {
    let pers = leaf_q(2, index, ptr::null(), 16) as u8;
    // SAFETY: `index` is valid.
    if pers == RELPERSISTENCE_TEMP
        || recovery_in_progress()
        || unsafe { sift_mops_of(index) }.is_null()
        || !unsafe { (*maint_opts(index)).enabled }
    {
        return;
    }
    let m = sift_maint_table();
    if m.is_null() {
        return;
    }
    let req = CMaintReq {
        db: my_db_id(),
        rel: rel_id(index),
        kind: SIFT_MK_BM25_MERGE,
        tier: SIFT_MAINT_TIER_DEFAULT,
        not_before,
        ..CMaintReq::default()
    };
    let host = server_host_ptr();
    // SAFETY: `m`, `host`, `req` are valid.
    if unsafe { sift_maint_enqueue(m, host, &req) } != SIFT_ENQ_UNAVAILABLE
        && sift_maint_async_enabled()
    {
        if leaf_q(2, ptr::null(), ptr::null(), 0) != 0 || sift_worker_in_queue() {
            sift_maint_wake_here();
        } else {
            let ptrs = fetch_shmem_ptrs(m);
            // SAFETY: `ptrs[72]` is `&m->launcher_async`.
            if unsafe { (*ptrs[72].cast::<AtomicU32>()).load(Ordering::Relaxed) } != 0 {
                // SAFETY: `m` and `host` are valid.
                unsafe { sift_maint_dispatch(m, host, SIFT_MAINT_MODE_LAUNCHER, 0) };
            }
        }
    }
}

pub(super) fn request_worker_impl(index: *mut c_void, kind: u32) -> Result<bool, SiftError> {
    let now = now_ts();
    let stays = sift_worker_stays(kind as c_int);
    let p0 = matches!(
        kind,
        SIFT_WK_COL_READ_PROMOTE | SIFT_WK_BM25_READ_PROMOTE | SIFT_WK_TBL_SETTLE
    );
    // SAFETY: `maint_opts` returns valid options.
    if !unsafe { (*maint_opts(index)).enabled } {
        return Ok(false);
    }
    if stays {
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 2;
        sa.i[1] = i64::from(kind);
        sa.u[0] = u64::from(rel_id(index));
        sa.u[1] = 0;
        leaf_op(2, &mut sa)?;
        if sa.u[2] != 0 {
            return Ok(false);
        }
    }
    let mut da = SiftPmLeafArgs::default();
    da.i[0] = 7;
    da.p[0] = index;
    leaf_op(1, &mut da)?;
    let (snap, flags, req_at) = (da.p[1], da.u[0] as u32, da.u[1] as i64);
    let mut oa = SiftPmLeafArgs::default();
    oa.i[0] = 6;
    oa.p[0] = index;
    oa.u[2] = u64::from(flags);
    let io_res = leaf_op(1, &mut oa);
    // SAFETY: `snap` is valid.
    unsafe { sift_dir_free(snap) };
    io_res?;
    let mut retry_at = 0i64;
    let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
    let bo_lim = leaf_q(2, ptr::null(), ptr::null(), 6) as i64;
    // SAFETY: `&mut retry_at` is writable.
    let started = unsafe {
        sift_rs_maint_eval_request_worker(
            now,
            req_at,
            flags,
            nap,
            stays,
            p0,
            bo_lim,
            oa.u[0] != 0,
            &mut retry_at,
        )
    };
    if !started {
        if retry_at > 0 {
            // SAFETY: `index` is valid.
            unsafe { sift_maint_schedule_f1_retry(index, retry_at) };
        }
        return Ok(false);
    }
    leaf_op1_sub14(
        6,
        now,
        0,
        index,
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    )?;
    let mut ra = SiftPmLeafArgs::default();
    ra.i[0] = 5;
    ra.i[1] = i64::from(kind);
    ra.p[1] = index;
    ra.u[0] = u64::from(rel_id(index));
    leaf_op(1, &mut ra)?;
    Ok(ra.u[0] != 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_request_worker(index: *mut c_void, kind: u32) -> bool {
    let mut ok = false;
    pg_call(|| {
        ok = request_worker_impl(index, kind)?;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_busy(max_active: c_int) -> bool {
    max_active > 0 && sift_pacer_running_backends(my_db_id()) > max_active
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_connect(main_arg: usize, errctx: *mut c_void) -> u32 {
    let oid = main_arg as u32;
    // SAFETY: `errctx` is caller's `ErrorContextCallback`.
    unsafe { sift_maint_context(errctx, oid) };
    oid
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_stay(indexoid: u32, start: i64, step: *const c_void) {
    pg_call(|| {
        let mut look = 100i64;
        let mut idle = 0 as c_int;
        let mut yielded = false;
        let mut r = 0u32;
        let call_step = |final_pass: bool| -> Result<u32, SiftError> {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 14;
            a.i[1] = start;
            a.p[0] = step.cast_mut();
            a.u[0] = 8;
            a.u[2] = u64::from(indexoid);
            a.u[3] = u64::from(final_pass);
            leaf_op(1, &mut a)?;
            Ok(a.u[1] as u32)
        };
        loop {
            let nap_guc = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
            let left = nap_guc - ((now_ts() - start) / 1000);
            let mut nap_ms = 0i64;
            let mut worked = false;
            while !yielded {
                r = call_step(false)?;
                if r != SIFT_STEP_DONE {
                    break;
                }
                worked = true;
                let mut ca = SiftPmLeafArgs::default();
                ca.i[0] = 14;
                ca.u[0] = 5;
                leaf_op(1, &mut ca)?;
                // SAFETY: checks yield condition.
                yielded = unsafe { crate::r3_core_ffi::worker::sift_worker_should_yield(0) };
            }
            // SAFETY: out pointers are writable.
            if !unsafe {
                sift_rs_maint_stay_next_nap(
                    &mut look,
                    &mut idle,
                    worked,
                    r,
                    left,
                    yielded,
                    &mut nap_ms,
                )
            } {
                break;
            }
            let mut na = SiftPmLeafArgs::default();
            na.i[0] = 14;
            na.i[1] = nap_ms;
            na.u[0] = 7;
            leaf_op(1, &mut na)?;
        }
        let mut ta = SiftPmLeafArgs::default();
        ta.i[0] = 5;
        ta.u[0] = 0;
        leaf_op(2, &mut ta)?;
        let mut ua = SiftPmLeafArgs::default();
        ua.i[0] = 2;
        ua.u[1] = 2;
        leaf_op(2, &mut ua)?;
        while r != SIFT_STEP_FAILED && !yielded {
            r = call_step(true)?;
            if r != SIFT_STEP_DONE {
                break;
            }
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 14;
            ca.u[0] = 5;
            leaf_op(1, &mut ca)?;
            // SAFETY: checks yield condition.
            yielded = unsafe { crate::r3_core_ffi::worker::sift_worker_should_yield(0) };
        }
        Ok(())
    });
}
