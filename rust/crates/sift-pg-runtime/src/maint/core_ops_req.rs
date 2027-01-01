use super::pacer::sift_pacer_running_backends;
use super::runtime::{sift_maint_table, sift_maint_wake_here};
use super::vacuum::cut_free_end;
use super::{
    RELPERSISTENCE_TEMP, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_MODE_LAUNCHER, SIFT_WK_BM25_READ_PROMOTE,
    SIFT_WK_COL_READ_PROMOTE, SIFT_WK_TBL_SETTLE, maint_opts, maintenance_reads, my_db_id, now_ts, pg_call,
    recovery_in_progress, sift_maint_context,
};
use super::{err_wrong_index, mops_of};
use crate::crt::progress_ops::sift_progress_step;
use crate::crt::worker::{sift_worker_in_queue, sift_worker_stays};
use crate::f1::store::types::{CSiftExtent, CSiftSegEntry};
use crate::maint::core::{
    CDirectoryHead, CMaintSwitch, CMetaPageHead, SIFT_META_FAILURES_MASK, SIFT_STEP_DONE, ops_head,
};
use crate::maint::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::engine::SIFT_STEP_FAILED;
use sift_abi::{HostMaintOps, HostRel};
use sift_f1_store::wire::SIFT_DIR_WIDE_MAX;
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_MAINT_TIER_DEFAULT;
use sift_maint::sched::request::CMaintReq;
use sift_maint::shm_defer::SIFT_MK_BM25_MERGE;
use sift_pg_agg_plan::plan::bridge::support::err_limit;
use sift_pg_agg_plan_cold::plan::maint::orch::sift_rs_maint_add_written;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::{sift_maint_async_enabled, sift_rs_maint_count_sealed};
use sift_pg_agg_plan_cold::plan::maint::step::{
    sift_rs_maint_eval_request_worker, sift_rs_maint_f1_backoff_ms, sift_rs_maint_f1_in_backoff,
    sift_rs_maint_stay_next_nap, sift_rs_maint_switch_segments,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{LockMode, OpenRel, RelFields};
fn step_yields() -> Result<bool, SiftError> {
    pg::check_for_interrupts()?;
    Ok(crate::crt::worker::sift_worker_should_yield(0))
}
fn begin_forced_steps() -> Result<(), SiftError> {
    pg::test_wait()?;
    let _ = pg::set_locktag_advisory(0, 0, 2)?;
    Ok(())
}
/* ---- Segment switch & publish ---- */
pub unsafe extern "C" fn sift_rs_maint_switch_segments_cb(
    meta: *mut CMetaPageHead,
    dir: *mut CDirectoryHead,
    arg: *mut c_void,
) {
    unsafe {
        pg_call(|| {
            let (m, d, sw) = (&mut *meta, &mut *dir, &*arg.cast::<CMaintSwitch>());
            let k = if !sw.neu.is_null() { 1 + sw.nmore } else { 0 };
            let cur = opt_slice(d.segs.as_ptr(), usize::from(d.nsegs));
            let old_gens = opt_slice(sw.old, sw.nold.max(0) as usize);
            let neu = sw.neu.as_ref();
            let more = if neu.is_some() { opt_slice(sw.more, sw.nmore.max(0) as usize) } else { &[] };
            let (out, outcome) = sift_rs_maint_switch_segments(cur, SIFT_DIR_WIDE_MAX, old_gens, neu, more);
            if !out.is_empty() {
                sift_pg_base::guard::write_slice(d.segs.as_mut_ptr(), &out);
            }
            m.ndocs = m.ndocs.wrapping_sub(outcome.sub_ndocs).wrapping_add(outcome.add_ndocs);
            m.sum_dl = m.sum_dl.wrapping_sub(outcome.sub_sum_dl).wrapping_add(outcome.add_sum_dl);
            if outcome.overflow {
                return Err(err_limit(
                    &format!("the directory has no room for the {k} segments this merge wrote"),
                    "Merge the segments first (sift.merge(), or sift.col_merge() for a sift_col index), or raise maintenance_work_mem so that a rewrite cuts fewer partitions.",
                ));
            }
            if neu.is_some() {
                pg::dir_part_replace(arg.cast(), d, outcome.insert_at as c_int, k)?;
            }
            d.nsegs = outcome.new_len as u16;
            m.inserted = m.inserted.wrapping_add(sw.inserted);
            m.flags &= !SIFT_META_FAILURES_MASK;
            Ok(())
        });
    }
}

fn replace_n(
    index: &HostRel,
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
            let ops = mops_of(index).ok_or_else(|| err_wrong_index(index, "has no segments to switch"))?;
            let mut bytes = 0u64;
            for i in 0..(nneu.max(0) as usize) {
                bytes += (*neu.add(i)).bytes;
            }
            sift_rs_maint_add_written(bytes);
            sift_progress_step(nold as i64, bytes);
            pg::switching(ops, index, old, i64::from(nold))?;
            pg::dir_publish(index, &raw mut sw, release, wt, nrelease, nneu.max(1))?;
            pg::switched(ops, index)?;
            pg::log_maint(index, what, start, docs, false, false, bytes)
        });
    }
}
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
        // SAFETY: C passes an open index.
        unsafe { &*index },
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
        // SAFETY: C passes an open index.
        unsafe { &*index },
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
        // SAFETY: C passes an open index.
        unsafe { &*index },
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
pub unsafe extern "C" fn sift_maint_kind_backoff_ms(meta: *const CMetaPageHead, p0: bool) -> i64 {
    let nap = maintenance_reads::maintenance_naptime() as i64;
    let lim = maintenance_reads::limit_or() as i64;
    sift_rs_maint_f1_backoff_ms(unsafe { (*meta).flags }, nap, p0, lim)
}
pub unsafe extern "C" fn backoff_ms(meta: *const CMetaPageHead) -> i64 {
    unsafe { sift_maint_kind_backoff_ms(meta, false) }
}
pub fn sift_maint_in_kind_backoff(m: &CMetaPageHead, p0: bool) -> bool {
    let nap = maintenance_reads::maintenance_naptime() as i64;
    let lim = maintenance_reads::limit_or() as i64;
    sift_rs_maint_f1_in_backoff(now_ts(), m.maint_requested_at, m.flags, nap, p0, lim)
}
pub unsafe extern "C" fn in_backoff(meta: *const CMetaPageHead) -> bool {
    unsafe { sift_maint_in_kind_backoff(&*meta, false) }
}
pub unsafe extern "C" fn sift_maint_f1_has_sealed(index: *mut sift_abi::HostRel) -> bool {
    // SAFETY: C passes an open index.
    let index = unsafe { &*index };
    let mut has = false;
    pg_call(|| {
        has = sift_rs_maint_count_sealed(pg::dir_read(index)?.segs()) > 0;
        Ok(())
    });
    has
}
pub unsafe extern "C" fn sift_mops_cut_free_end(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel) {
    // SAFETY: C passes its operation table and the open index.
    let (ops, index) = unsafe { (&*ops, &*index) };
    cut_free_end(ops, index, false);
}
/* ---- Index open & worker stay helpers ---- */
fn open_index_table_first(
    indexoid: u32,
    table_lock: c_int,
    index_lock: c_int,
    missing_ok: bool,
) -> Result<*mut sift_abi::HostRel, SiftError> {
    loop {
        let (rel, retry) =
            unsafe { pg::rel_missing(i64::from(table_lock), i64::from(index_lock), indexoid, missing_ok)? };
        if !retry {
            return Ok(rel);
        }
    }
}
pub unsafe extern "C" fn sift_try_open_index(indexoid: u32, lock: c_int) -> *mut sift_abi::HostRel {
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = open_index_table_first(indexoid, lock, lock, true)?;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_try_open_index_under(indexoid: u32, table_lock: c_int, index_lock: c_int) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = open_index_table_first(indexoid, table_lock, index_lock, true)?;
        Ok(())
    });
    out.cast()
}
/// Opens an index of the access method of `ops`, its table first. The caller closes what comes back.
fn mops_open_impl(ops: &HostMaintOps, indexoid: u32, lock: c_int, maint: bool) -> Result<&'static HostRel, SiftError> {
    let idx = open_index_table_first(indexoid, lock, lock, false)?;
    // SAFETY: the relation stays open until the caller closes it.
    let index = unsafe { &*idx };
    if !pg::is_index(ops, index)? {
        // SAFETY: the name of an operation table is a static string.
        let on = unsafe { sift_pg_base::cstr::cstr_lossy(ops_head(ops).name) };
        return Err(err_wrong_index(index, &format!("is not a {on} index")));
    }
    pg::refuse_partitioned_index(index, maint)?;
    Ok(index)
}
pub unsafe extern "C" fn sift_mops_open(ops: *const HostMaintOps, indexoid: u32, lock: c_int) -> *mut c_void {
    // SAFETY: C passes its operation table.
    let ops = unsafe { &*ops };
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = mops_open_impl(ops, indexoid, lock, false)?.as_ptr().cast();
        Ok(())
    });
    out
}
pub(crate) fn open_maintain(ops: &HostMaintOps, indexoid: u32) -> Result<OpenRel<HostRel>, SiftError> {
    let raw = mops_open_impl(ops, indexoid, ROW_EXCLUSIVE_LOCK as i32, true)?.as_ptr();
    // SAFETY: `mops_open_impl` opened the index with `ROW_EXCLUSIVE_LOCK`.
    unsafe { OpenRel::from_raw(raw, LockMode::ROW_EXCLUSIVE) }
        .ok_or_else(|| SiftError::invariant("mops_open_impl returned null"))
}
pub unsafe extern "C" fn sift_mops_open_maintain(ops: *const HostMaintOps, indexoid: u32) -> *mut c_void {
    // SAFETY: C passes its operation table.
    let ops = unsafe { &*ops };
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = mops_open_impl(ops, indexoid, ROW_EXCLUSIVE_LOCK as i32, true)?.as_ptr().cast();
        Ok(())
    });
    out
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_register_worker_oid(indexoid: u32, kind: u32, subject: *const c_char) -> bool {
    let mut ok = false;
    pg_call(|| {
        ok = unsafe { pg::worker_register(subject, None, kind as i32, indexoid)? };
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn sift_maint_register_worker(index: *mut sift_abi::HostRel, kind: u32) -> bool {
    let mut ok = false;
    pg_call(|| {
        // SAFETY: C passes an open index.
        let index = unsafe { &*index };
        ok = unsafe { pg::worker_register(ptr::null(), Some(index), kind as i32, index.oid())? };
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn sift_maint_stay_begin(indexoid: u32, kind: u32) -> bool {
    let mut ok = false;
    pg_call(|| {
        ok = pg::set_locktag_advisory(i64::from(kind), indexoid, 1)?;
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn sift_maint_schedule_f1_retry(index: *mut HostRel, not_before: i64) {
    // SAFETY: C passes an open index.
    schedule_f1_retry(unsafe { &*index }, not_before);
}
pub(super) fn schedule_f1_retry(index: &HostRel, not_before: i64) {
    if index.persistence() == RELPERSISTENCE_TEMP
        || recovery_in_progress()
        || mops_of(index).is_none()
        || !maint_opts(index).enabled
    {
        return;
    }
    let Some(table) = sift_maint_table() else { return };
    let req = CMaintReq {
        db: my_db_id(),
        rel: index.oid(),
        kind: SIFT_MK_BM25_MERGE,
        tier: SIFT_MAINT_TIER_DEFAULT,
        not_before,
        ..CMaintReq::default()
    };
    table.enqueue(&req);
    if !sift_maint_async_enabled() {
        return;
    }
    if maintenance_reads::async_maintenance() != 0 || sift_worker_in_queue() {
        sift_maint_wake_here();
    } else if table.counters().launcher_async.load(Ordering::Relaxed) != 0 {
        table.dispatch(SIFT_MAINT_MODE_LAUNCHER, 0);
    }
}
pub(super) fn request_worker_impl(index: &HostRel, kind: u32) -> Result<bool, SiftError> {
    let now = now_ts();
    let stays = sift_worker_stays(kind as i32);
    let p0 = matches!(kind, SIFT_WK_COL_READ_PROMOTE | SIFT_WK_BM25_READ_PROMOTE | SIFT_WK_TBL_SETTLE);
    if !maint_opts(index).enabled {
        return Ok(false);
    }
    if stays && pg::set_locktag_advisory(i64::from(kind), index.oid(), 0)? {
        return Ok(false);
    }
    let d = pg::dir_read(index)?;
    let (flags, req_at) = (d.meta().flags, d.meta().maint_requested_at);
    let index_out = pg::index_out(index, flags)?;
    drop(d);
    let mut retry_at = 0i64;
    let nap = maintenance_reads::maintenance_naptime() as i64;
    let bo_lim = maintenance_reads::limit_or() as i64;
    let started =
        sift_rs_maint_eval_request_worker(sift_pg_agg_plan_cold::plan::maint::step::SiftRsMaintEvalRequestWorkerArgs {
            now_us: now,
            maint_requested_at: req_at,
            meta_flags: flags,
            naptime_ms: nap,
            stays,
            p0,
            backoff_limit_ms: bo_lim,
            index_out,
            retry_at_out: &mut retry_at,
        });
    if !started {
        if retry_at > 0 {
            schedule_f1_retry(index, retry_at);
        }
        return Ok(false);
    }
    let mut ts = now;
    pg::meta_update(index, &mut ts)?;
    // SAFETY: no subject of its own, the index names it.
    unsafe { pg::worker_register(ptr::null(), Some(index), kind as i32, index.oid()) }
}
pub unsafe extern "C" fn sift_maint_request_worker(index: *mut sift_abi::HostRel, kind: u32) -> bool {
    // SAFETY: C passes an open index.
    let index = unsafe { &*index };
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
pub unsafe extern "C" fn sift_maint_worker_connect(main_arg: usize, errctx: *mut c_void) -> u32 {
    let oid = main_arg as u32;
    unsafe { sift_maint_context(errctx.cast(), oid) };
    oid
}
pub unsafe extern "C" fn sift_maint_worker_stay(indexoid: u32, start: i64, step: *const c_void) {
    pg_call(|| {
        let mut look = 100i64;
        let mut idle: c_int = 0;
        let mut yielded = false;
        let mut r = 0u32;
        let call_step = |final_pass: bool| -> Result<u32, SiftError> {
            unsafe {
                sift_pg_base::pg::pg_try_call(|| {
                    let f: unsafe extern "C" fn(u32, i64, bool) -> u32 = *(&raw const step).cast();
                    f(indexoid, start, final_pass)
                })
            }
        };
        loop {
            let nap_guc = maintenance_reads::maintenance_naptime() as i64;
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
            if !sift_rs_maint_stay_next_nap(&mut look, &mut idle, worked, r, left, yielded, &mut nap_ms) {
                break;
            }
            unsafe {
                sift_pg_base::pg::pg_try_call(|| crate::crt::worker::sift_worker_nap(nap_ms))?;
            }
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
pub struct SiftFnTbl14C([*const c_void; 6]);
// SAFETY: `SiftFnTbl14C` holds only immutable static function pointers.
unsafe impl Sync for SiftFnTbl14C {}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_14_core_ops_req: SiftFnTbl14C = SiftFnTbl14C([
    sift_maint_promote_n as *const c_void,
    sift_mops_cut_free_end as *const c_void,
    sift_mops_open as *const c_void,
    sift_maint_register_worker as *const c_void,
    sift_maint_stay_begin as *const c_void,
    sift_maint_worker_stay as *const c_void,
]);
