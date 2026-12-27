//! Rust replacement for `maint_core_pg.c`:
//! Maintenance page locks,
//! segment switch/replace/promote, F1 backoff, index open, worker request & stay loop.

use super::maintenance_pg::{self, Request};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_host::SiftError;

use crate::crt::progress_ops::sift_progress_step;
use crate::crt::worker::{sift_worker_in_queue, sift_worker_stays};
use crate::f1::store::types::{CSiftExtent, CSiftSegEntry};
use crate::shm::maint_kick::sift_maint_dispatch;
use crate::shm::maint_sched::sift_maint_enqueue;
use crate::shm::maint_types::{
    CMaintReq, SIFT_ENQ_UNAVAILABLE, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_BM25_MERGE,
};
use sift_pg_agg_plan::plan::bridge::pg_common::err_limit;
use sift_pg_agg_plan::plan::maint::entry::sift_mops_of;
use sift_pg_agg_plan::plan::maint::orch::sift_rs_maint_add_written;
use sift_pg_agg_plan::plan::maint::orch_ext::{
    sift_maint_async_enabled, sift_rs_maint_count_sealed,
};
use sift_pg_agg_plan::plan::maint::step::{
    sift_rs_maint_eval_request_worker, sift_rs_maint_f1_backoff_ms, sift_rs_maint_f1_in_backoff,
    sift_rs_maint_stay_next_nap, sift_rs_maint_switch_segments,
};

use super::pacer::sift_pacer_running_backends;
use super::runtime::{sift_maint_table, sift_maint_wake_here};
use super::vacuum::cut_free_end;
use super::{
    RELPERSISTENCE_TEMP, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_MODE_LAUNCHER, SIFT_WK_BM25_READ_PROMOTE,
    SIFT_WK_COL_READ_PROMOTE, SIFT_WK_TBL_SETTLE, fetch_shmem_ptrs, leaf_q, maint_opts, my_db_id,
    now_ts, pg_call, recovery_in_progress, rel_id, server_host_ptr, sift_dir_free,
    sift_maint_context,
};

use super::core_ops::{
    CDirectoryHead, CMaintOpsHead, CMaintSwitch, CMetaPageHead, SIFT_META_FAILURES_MASK,
    SIFT_STEP_DONE,
};
use super::err_wrong_index;
use sift_abi::engine::SIFT_STEP_FAILED;
use sift_f1_store::wire::SIFT_DIR_WIDE_MAX;

fn step_yields() -> Result<bool, SiftError> {
    let mut a = maintenance_pg::CheckForInterrupts::default();
    a.execute()?;
    Ok(crate::crt::worker::sift_worker_should_yield(0))
}

fn begin_forced_steps() -> Result<(), SiftError> {
    let mut a = maintenance_pg::TestWait::default();
    a.execute()?;
    let mut b = maintenance_pg::SetLocktagAdvisory {
        value0: 0,
        value1: 2,
        ..Default::default()
    };
    b.execute()
}

/* ---- Segment switch & publish ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_switch_segments_cb(
    meta: *mut CMetaPageHead,
    dir: *mut CDirectoryHead,
    arg: *mut c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call(|| {
            let (m, d, sw) = (&mut *meta, &mut *dir, &*arg.cast::<CMaintSwitch>());
            let k = if !sw.neu.is_null() { 1 + sw.nmore } else { 0 };
            let (mut n, mut at): (c_int, c_int) = (0, 0);
            let ok = sift_rs_maint_switch_segments(
                d.segs.as_mut_ptr(),
                c_int::from(d.nsegs),
                SIFT_DIR_WIDE_MAX as c_int,
                sw.old,
                sw.nold,
                sw.neu,
                sw.more,
                sw.nmore,
                &mut n,
                &mut at,
                &mut m.ndocs,
                &mut m.sum_dl,
            );
            if !ok {
                return Err(err_limit(
                    &format!("the directory has no room for the {k} segments this merge wrote"),
                    "Merge the segments first (sift.merge(), or sift.col_merge() for a sift_col index), or raise maintenance_work_mem so that a rewrite cuts fewer partitions.",
                ));
            }
            if !sw.neu.is_null() {
                let mut a = maintenance_pg::DirPartReplace {
                    arg0: (arg),
                    arg1: (d as *mut CDirectoryHead).cast(),
                    number1: i64::from(at),
                    number2: i64::from(k),
                };
                a.execute()?;
            }
            d.nsegs = n as u16;
            m.inserted = m.inserted.wrapping_add(sw.inserted);
            m.flags &= !SIFT_META_FAILURES_MASK;
            Ok(())
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn replace_n(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        pg_call(|| {
            let mut sw = CMaintSwitch {
                part_first,
                part_n,
                part_lo,
                old,
                nold,
                _pad0: 0,
                neu: if nneu > 0 { neu } else { ptr::null() },
                more: if nneu > 1 { neu.add(1) } else { ptr::null() },
                nmore: (nneu - 1).max(0),
                inserted,
            };
            let ops = sift_mops_of(index);
            let mut bytes = 0u64;
            for i in 0..(nneu.max(0) as usize) {
                bytes += (*neu.add(i)).bytes;
            }
            sift_rs_maint_add_written(bytes);
            sift_progress_step(nold as i64, bytes);
            let mut change = maintenance_pg::Switching {
                arg0: (ops.cast_mut()),
                arg1: (index).cast(),
                arg2: (old.cast_mut()).cast(),
                number1: i64::from(nold),
            };
            change.execute()?;
            let mut change = maintenance_pg::DirPublish {
                arg1: (index).cast(),
                arg2: (&raw mut sw).cast(),
                arg3: (release).cast(),
                arg4: wt.cast(),
                number1: i64::from(nrelease),
                number2: i64::from(nneu.max(1)),
            };
            change.execute()?;
            let mut change = maintenance_pg::Switched {
                arg0: (ops.cast_mut()),
                arg1: (index).cast(),
            };
            change.execute()?;
            let mut lg = maintenance_pg::LogMaint {
                arg0: (index).cast(),
                arg1: (what.cast_mut()).cast(),
                number1: start,
                number2: docs,
                value0: 0,
                value1: 0,
                value2: bytes,
            };
            lg.execute()
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_maint_replace_partitions(
    index: *mut sift_abi::HostRel,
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

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_maint_promote_n(
    index: *mut sift_abi::HostRel,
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
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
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

pub unsafe fn sift_maint_in_kind_backoff(meta: *const CMetaPageHead, p0: bool) -> bool {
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
pub unsafe extern "C" fn sift_maint_f1_has_sealed(index: *mut sift_abi::HostRel) -> bool {
    let mut has = false;
    pg_call(|| {
        let mut a = maintenance_pg::DirRead {
            arg0: (index).cast(),
            ..Default::default()
        };
        a.execute()?;
        // SAFETY: `a.arg2` holds `a.number1` segments.
        has = unsafe { sift_rs_maint_count_sealed(a.arg2.cast(), a.number1 as c_int) } > 0;
        // SAFETY: `a.arg1` is a valid snapshot.
        unsafe { sift_dir_free(a.arg1) };
        Ok(())
    });
    has
}

pub unsafe extern "C" fn sift_mops_cut_free_end(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) {
    // SAFETY: `ops` and `index` are valid.
    unsafe { cut_free_end(ops, index, false) };
}

/* ---- Index open & worker stay helpers ---- */

fn open_index_table_first(
    indexoid: u32,
    table_lock: c_int,
    index_lock: c_int,
    missing_ok: bool,
) -> Result<*mut sift_abi::HostRel, SiftError> {
    loop {
        let mut a = maintenance_pg::RelMissing {
            number1: i64::from(table_lock),
            number2: i64::from(index_lock),
            value0: u64::from(indexoid),
            value1: u64::from(missing_ok),
            ..Default::default()
        };
        a.execute()?;
        if a.value2 == 0 {
            return Ok(a.arg0.cast());
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_try_open_index(indexoid: u32, lock: c_int) -> *mut sift_abi::HostRel {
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
    out.cast()
}

fn mops_open_impl(
    ops: *const sift_abi::HostMaintOps,
    indexoid: u32,
    lock: c_int,
    maint: bool,
) -> Result<*mut c_void, SiftError> {
    let idx = open_index_table_first(indexoid, lock, lock, false)?;
    let mut is_a = maintenance_pg::IsIndex {
        arg0: ops.cast_mut().cast(),
        arg1: (idx).cast(),
        ..Default::default()
    };
    is_a.execute()?;
    if is_a.value0 == 0 {
        // SAFETY: `ops->name` is a valid C string.
        let on = unsafe { CStr::from_ptr((*ops.cast::<CMaintOpsHead>()).name) }.to_string_lossy();
        return Err(err_wrong_index(idx.cast(), &format!("is not a {on} index")));
    }
    let mut ca = maintenance_pg::RefusePartitionedIndex {
        arg0: (idx).cast(),
        value0: u64::from(maint),
    };
    ca.execute()?;
    Ok(idx.cast())
}

pub unsafe extern "C" fn sift_mops_open(
    ops: *const sift_abi::HostMaintOps,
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
pub unsafe extern "C" fn sift_mops_open_maintain(
    ops: *const sift_abi::HostMaintOps,
    indexoid: u32,
) -> *mut c_void {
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
        let mut a = maintenance_pg::WorkerRegister {
            arg0: (subject.cast_mut()).cast(),
            number1: i64::from(kind),
            value0: u64::from(indexoid),
            ..Default::default()
        };
        a.execute()?;
        ok = a.value0 != 0;
        Ok(())
    });
    ok
}

pub unsafe extern "C" fn sift_maint_register_worker(
    index: *mut sift_abi::HostRel,
    kind: u32,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = maintenance_pg::WorkerRegister {
            arg0: (ptr::null_mut::<c_void>()),
            arg1: (index).cast(),
            number1: i64::from(kind),
            value0: u64::from(rel_id(index.cast())),
        };
        a.execute()?;
        ok = a.value0 != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_stay_begin(indexoid: u32, kind: u32) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = maintenance_pg::SetLocktagAdvisory {
            number1: i64::from(kind),
            value0: u64::from(indexoid),
            value1: 1,
            ..Default::default()
        };
        a.execute()?;
        ok = a.value2 != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_schedule_f1_retry(
    index: *mut sift_abi::HostRel,
    not_before: i64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pers = leaf_q(2, index.cast(), ptr::null(), 16) as u8;
        if pers == RELPERSISTENCE_TEMP
            || recovery_in_progress()
            || sift_mops_of(index).is_null()
            || !(*maint_opts(index.cast())).enabled
        {
            return;
        }
        let m = sift_maint_table();
        if m.is_null() {
            return;
        }
        let req = CMaintReq {
            db: my_db_id(),
            rel: rel_id(index.cast()),
            kind: SIFT_MK_BM25_MERGE,
            tier: SIFT_MAINT_TIER_DEFAULT,
            not_before,
            ..CMaintReq::default()
        };
        let host = server_host_ptr();
        if sift_maint_enqueue(m, host, &req) != SIFT_ENQ_UNAVAILABLE && sift_maint_async_enabled() {
            if leaf_q(2, ptr::null(), ptr::null(), 0) != 0 || sift_worker_in_queue() {
                sift_maint_wake_here();
            } else {
                let ptrs = fetch_shmem_ptrs(m);
                if (*ptrs[72].cast::<AtomicU32>()).load(Ordering::Relaxed) != 0 {
                    sift_maint_dispatch(m, host, SIFT_MAINT_MODE_LAUNCHER, 0);
                }
            }
        }
    }
}

pub(super) fn request_worker_impl(
    index: *mut sift_abi::HostRel,
    kind: u32,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let now = now_ts();
        let stays = sift_worker_stays(kind as c_int);
        let p0 = matches!(
            kind,
            SIFT_WK_COL_READ_PROMOTE | SIFT_WK_BM25_READ_PROMOTE | SIFT_WK_TBL_SETTLE
        );
        if !(*maint_opts(index.cast())).enabled {
            return Ok(false);
        }
        if stays {
            let mut sa = maintenance_pg::SetLocktagAdvisory {
                number1: i64::from(kind),
                value0: u64::from(rel_id(index.cast())),
                value1: 0,
                ..Default::default()
            };
            sa.execute()?;
            if sa.value2 != 0 {
                return Ok(false);
            }
        }
        let mut da = maintenance_pg::DirRead {
            arg0: (index).cast(),
            ..Default::default()
        };
        da.execute()?;
        let (snap, flags, req_at) = (da.arg1, da.value0 as u32, da.value1 as i64);
        let mut oa = maintenance_pg::IndexOut {
            arg0: (index).cast(),
            value0: 0,
            value2: u64::from(flags),
        };
        let io_res = oa.execute();
        sift_dir_free(snap);
        io_res?;
        let mut retry_at = 0i64;
        let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
        let bo_lim = leaf_q(2, ptr::null(), ptr::null(), 6) as i64;
        let started = sift_rs_maint_eval_request_worker(
            now,
            req_at,
            flags,
            nap,
            stays,
            p0,
            bo_lim,
            oa.value0 != 0,
            &mut retry_at,
        );
        if !started {
            if retry_at > 0 {
                sift_maint_schedule_f1_retry(index, retry_at);
            }
            return Ok(false);
        }
        let mut change = maintenance_pg::MetaUpdate {
            arg0: (index).cast(),
            number1: now,
        };
        change.execute()?;
        let mut ra = maintenance_pg::WorkerRegister {
            arg0: (ptr::null_mut::<c_void>()),
            arg1: (index).cast(),
            number1: i64::from(kind),
            value0: u64::from(rel_id(index.cast())),
        };
        ra.execute()?;
        Ok(ra.value0 != 0)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_request_worker(
    index: *mut sift_abi::HostRel,
    kind: u32,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        ok = request_worker_impl(index, kind)?;
        Ok(())
    });
    ok
}

pub fn sift_maint_busy(max_active: c_int) -> bool {
    max_active > 0 && sift_pacer_running_backends(my_db_id()) > max_active
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_connect(main_arg: usize, errctx: *mut c_void) -> u32 {
    let oid = main_arg as u32;
    // SAFETY: `errctx` is caller's `ErrorContextCallback`.
    unsafe { sift_maint_context(errctx, oid) };
    oid
}

pub unsafe extern "C" fn sift_maint_worker_stay(indexoid: u32, start: i64, step: *const c_void) {
    pg_call(|| {
        let mut look = 100i64;
        let mut idle: c_int = 0;
        let mut yielded = false;
        let mut r = 0u32;
        let call_step = |final_pass: bool| -> Result<u32, SiftError> {
            let mut a = maintenance_pg::SiftWorkerStep {
                arg0: (step.cast_mut()),
                number1: start,
                value1: 0,
                value2: u64::from(indexoid),
                value3: u64::from(final_pass),
            };
            a.execute()?;
            Ok(a.value1 as u32)
        };
        loop {
            let nap_guc = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
            let left = nap_guc - ((now_ts() - start) / 1000);
            let mut nap_ms = 0i64;
            let mut worked = false;
            while !yielded {
                r = call_step(false)?;
                if r != SIFT_STEP_DONE as u32 {
                    break;
                }
                worked = true;
                yielded = step_yields()?;
            }
            if !sift_rs_maint_stay_next_nap(
                &mut look,
                &mut idle,
                worked,
                r,
                left,
                yielded,
                &mut nap_ms,
            ) {
                break;
            }
            let mut na = maintenance_pg::WorkerNap { number1: nap_ms };
            na.execute()?;
        }
        begin_forced_steps()?;
        while r != SIFT_STEP_FAILED as u32 && !yielded {
            r = call_step(true)?;
            if r != SIFT_STEP_DONE as u32 {
                break;
            }
            yielded = step_yields()?;
        }
        Ok(())
    });
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl14C([*const core::ffi::c_void; 6]);
unsafe impl Sync for SiftFnTbl14C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_14_core_ops_req: SiftFnTbl14C = SiftFnTbl14C([
    sift_maint_promote_n as *const core::ffi::c_void,
    sift_mops_cut_free_end as *const core::ffi::c_void,
    sift_mops_open as *const core::ffi::c_void,
    sift_maint_register_worker as *const core::ffi::c_void,
    sift_maint_stay_begin as *const core::ffi::c_void,
    sift_maint_worker_stay as *const core::ffi::c_void,
]);
