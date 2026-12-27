//! BM25 maintenance ops, read-triggered open-wbuf promotion, background worker
//! orchestration, step failure recording, and parallel/serial range merges
//! (migrated from `src/host_pg/bm25_maint.c`).

use super::hook_dispatch;
use super::host;
use super::pg_syms::pg_try;
use super::sql_workers;
use crate::bm25::sift_store_new_gen;
use crate::planner_maintenance::maintenance;
use crate::runs::entry::sift_runs_write;
use crate::runs::segs_api::sift_run_from_segment;
use crate::runs::segs_api::sift_seg_read_plan_admit;
use crate::runs::segs_api::sift_segs_write;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use maintenance::merge_budget_for_cb;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::build_plan::merge_range_bytes;

use sift_host::SiftError;

use super::seg_sql::open_seg_rs;
use super::step::{claim, merge_next, promote_next, unclaim};
use super::wbuf::wbuf_seal;
use super::wbuf_open::wbuf_summary;
use crate::SiftSegEntry;
use crate::dispatch::io::pg_bulkdelete_stats_add;
use crate::dispatch::io::pg_dir_segs;
use crate::dispatch::io::seg_maint_budget;
use crate::dispatch::pg_mcxt_create;
use crate::dispatch::pg_mcxt_current;
use crate::dispatch::pg_mcxt_delete;
use crate::dispatch::pg_mcxt_switch;
use crate::guard::opt_slice;
use crate::liveness::{sift_rs_r3_seg_bulkdelete, sift_rs_r3_seg_refresh_dead};
use crate::livestream::sift_rs_r3_seg_live_stats;
use crate::seg_abi::{CSiftScoreRef, CSiftSegment};
use crate::segment::sift_seg_close;

pub(crate) use crate::consts::SIFT_STEP_IDLE;
pub use sift_abi::engine::SIFT_STEP_FAILED;
pub(crate) use sift_pg_base::abi::consts::SIFT_STEP_DONE;
pub(crate) const SIFT_STEP_BUSY: i32 = 3;

pub(crate) use sift_abi::engine::SIFT_GOAL_BACKGROUND;
pub(crate) use sift_abi::engine::SIFT_GOAL_VACUUM;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::SIFT_GOAL_ANY;

use crate::consts::{
    MAX_MERGE_FANIN, MAX_RANGES, RANGES_PER_PARTICIPANT, SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN,
};
pub const SIFT_JOB_PROMOTE: i32 = 1;
const SIFT_WK_BM25_MAINT: i32 = 0;
use sift_pg_base::abi::engine::SIFT_WK_BM25_READ_PROMOTE;
const WBUF_WALK_PRICE: f64 = 250.0;
const WBUF_PROMOTE_PRICE: f64 = 55000.0;
const WBUF_PROMOTE_HALF: f64 = 0.5;
const WBUF_READ_MIN_DOCS: u64 = 2000;

thread_local! {
    static WBUF_LOOKED: RefCell<([(u32, i64); 8], usize)> = const { RefCell::new(([(0, 0); 8], 0)) };
}

pub(super) fn with_temp_segment<T>(
    parent: *mut sift_abi::HostMemCtx,
    name: &core::ffi::CStr,
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntry,
    f: impl FnOnce(*mut CSiftSegment) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut cx = ptr::null_mut();
    host_status!(pg_mcxt_create, parent, name.as_ptr(), false, &raw mut cx)?;
    let result = open_seg_rs(index, entry, cx, true).and_then(|seg| {
        let result = f(seg);
        unsafe { sift_seg_close(seg) };
        result
    });
    unsafe { pg_mcxt_delete(cx) };
    result
}

fn with_seg_cx(
    name: &core::ffi::CStr,
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntry,
    f: impl FnOnce(*mut CSiftSegment) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cur = unsafe { pg_mcxt_current() };
    let mut cx = ptr::null_mut();
    host_status!(pg_mcxt_create, cur, name.as_ptr(), false, &raw mut cx)?;
    let old = unsafe { pg_mcxt_switch(cx) };
    let res = open_seg_rs(index, entry, cx, true).and_then(|seg| {
        maintenance::delay()?;
        let r = f(seg);
        unsafe { sift_seg_close(seg) };
        r
    });
    unsafe {
        pg_mcxt_switch(old);
        pg_mcxt_delete(cx);
    }
    res
}

pub(crate) fn bulkdelete_immutable(
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntry,
    cb: *mut c_void,
    cb_state: *mut c_void,
    stats: *mut c_void,
) -> Result<(), SiftError> {
    with_seg_cx(c"sift bulkdelete segment", index, entry, |seg| {
        let mut rem = 0i64;
        let mut kept = 0i64;
        let cb_fn: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool =
            unsafe { ptr::read((&raw const cb).cast()) };
        host_status!(
            sift_rs_r3_seg_bulkdelete,
            seg,
            cb_fn,
            cb_state,
            &raw mut rem,
            &raw mut kept
        )?;
        unsafe { pg_bulkdelete_stats_add(stats, kept, rem) };
        Ok(())
    })
}

fn dir_read_entries(
    index: *mut sift_abi::HostRel,
) -> Result<(*mut c_void, Vec<SiftSegEntry>, f32, f32), SiftError> {
    let r = maintenance::read_dir(index)?;
    let snap = r.snap;
    let mut n: c_int = 0;
    let segs_ptr = unsafe { pg_dir_segs(snap, &mut n) };
    let segs = unsafe { opt_slice(segs_ptr, n.max(0) as usize) }.to_vec();
    Ok((snap.cast(), segs, r.k1 as f32, r.b as f32))
}

fn dir_free(snap: *mut c_void) -> Result<(), SiftError> {
    maintenance::free_dir(snap.cast())?;
    Ok(())
}

fn dirty_segment(index: *mut sift_abi::HostRel, seg_gen: u64) -> Result<bool, SiftError> {
    let (snap, segs, _, _) = dir_read_entries(index)?;
    let dirty = segs.iter().any(|s| {
        s.seg_gen == seg_gen && s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_DIRTY) != 0
    });
    dir_free(snap)?;
    Ok(dirty)
}

pub(crate) fn refresh_dead_tables(index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    let (snap, segs, k1, b) = dir_read_entries(index)?;
    let rf = CSiftScoreRef {
        k1,
        b,
        avgdl: 0.0,
        avgdl_ref: [0.0; 14],
    };
    let res = (|| -> Result<(), SiftError> {
        for s in &segs {
            if s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_DIRTY) != 0 {
                claim(index, s.seg_gen, true)?;
                let inner = (|| -> Result<(), SiftError> {
                    if dirty_segment(index, s.seg_gen)? {
                        with_seg_cx(c"sift dead refresh segment", index, s, |seg| {
                            host_status!(sift_rs_r3_seg_refresh_dead, seg, &raw const rf)
                        })?;
                    }
                    Ok(())
                })();
                let _ = unclaim(index, s.seg_gen);
                inner?;
            }
        }
        Ok(())
    })();
    let _ = dir_free(snap);
    res
}

pub(crate) fn open_buffer_due(
    index: *mut sift_abi::HostRel,
    reads_paid: bool,
) -> Result<bool, SiftError> {
    let (snap, segs, _, _) = dir_read_entries(index)?;
    let res = (|| -> Result<bool, SiftError> {
        for s in &segs {
            if s.kind != SIFT_SEG_WBUF_OPEN {
                continue;
            }
            let dec = host::decoded(index, snap.cast(), s.seg_gen);
            let paid = (dec as f64) * WBUF_WALK_PRICE;
            if reads_paid
                && paid < WBUF_PROMOTE_HALF * WBUF_PROMOTE_PRICE * (WBUF_READ_MIN_DOCS as f64)
            {
                continue;
            }
            let (ndocs, _, _) = wbuf_summary(index, s)?;
            if ndocs >= WBUF_READ_MIN_DOCS
                && (!reads_paid || paid >= WBUF_PROMOTE_HALF * WBUF_PROMOTE_PRICE * (ndocs as f64))
            {
                return Ok(true);
            }
        }
        Ok(false)
    })();
    let _ = dir_free(snap);
    res
}

pub(crate) fn maint_wbuf_walked(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    docs: u64,
    ndocs: u64,
) -> Result<(), SiftError> {
    if docs == 0 || ndocs < WBUF_READ_MIN_DOCS {
        return Ok(());
    }
    let st = host::note_decoded(index, seg_gen, docs)?;
    if !st.enabled {
        return Ok(());
    }
    let relid = st.oid as u32;
    let now = st.now;
    let nap_us = st.naptime * 1000;
    let throttled = WBUF_LOOKED.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some(pos) = guard.0.iter().position(|&(oid, _)| oid == relid) {
            if now - guard.0[pos].1 < nap_us {
                return true;
            }
            guard.0[pos].1 = now;
            return false;
        }
        let slot = guard.1;
        guard.1 = (slot + 1) % 8;
        guard.0[slot] = (relid, now);
        false
    });
    if throttled {
        return Ok(());
    }
    if open_buffer_due(index, true)? {
        maintenance::register_worker(index, i64::from(SIFT_WK_BM25_READ_PROMOTE))?;
    }
    Ok(())
}

pub(crate) fn worker_step(
    indexoid: u32,
    start: i64,
    lockblk: u32,
    job: i32,
) -> Result<i32, SiftError> {
    let beg = sql_workers::begin_step(u64::from(indexoid), u64::from(lockblk))?;
    let cx = beg.context;
    let old = beg.previous;
    let mt = beg.tracker;
    let index = beg.index;
    let locked = beg.locked;
    let is_bm25 = beg.bm25;
    let began = beg.start;
    let mut r = SIFT_STEP_IDLE;
    if !index.is_null() {
        if locked {
            let mut busy = 0u64;
            let step_res = if job == SIFT_JOB_PROMOTE {
                promote_next(index, false, &mut busy)
            } else {
                merge_next(index, false, SIFT_GOAL_BACKGROUND, false, &mut busy)
            };
            let _ = maintenance::unlock_index(index);
            r = step_res?;
            if r == SIFT_STEP_DONE {
                maintenance::worker_ok(
                    index,
                    i64::from(job),
                    began,
                    i64::from(SIFT_WK_BM25_MAINT),
                    job == SIFT_JOB_PROMOTE,
                )?;
            } else if r == SIFT_STEP_IDLE && busy != 0 {
                r = SIFT_STEP_BUSY;
            }
        } else if is_bm25 {
            r = SIFT_STEP_BUSY;
        }
        if r == SIFT_STEP_FAILED {
            maintenance::log_step(index, start)?;
        }
    }
    maintenance::finish_step(index, mt, old, cx)?;
    Ok(r)
}

pub(crate) fn worker_main(main_arg: u64, promote: bool) -> Result<(), SiftError> {
    let conn = host::worker_connect(
        main_arg,
        i64::from(if promote {
            SIFT_WK_BM25_READ_PROMOTE
        } else {
            SIFT_WK_BM25_MAINT as u32
        }),
    )?;
    if !conn.stay {
        return Ok(());
    }
    let indexoid = conn.relid as u32;
    let start = conn.start;
    if promote {
        let tx = sql_workers::open_step(u64::from(indexoid))?;
        if !tx.index.is_null() && tx.valid && open_buffer_due(tx.index, false)? {
            wbuf_seal(tx.index, true)?;
        }
        maintenance::commit_step(tx.index)?;
    }
    maintenance::worker_stay(u64::from(indexoid), start, promote)?;
    Ok(())
}

pub(crate) fn record_meta_failure(
    index: *mut sift_abi::HostRel,
    err_data: *mut sift_abi::PgErrorData,
) -> Result<(), SiftError> {
    super::pg_syms::pg_try(|| host::record_failure(index, err_data))?;
    Ok(())
}

pub(crate) fn maint_worker_failed_after_abort(
    kind: *const c_void,
    indexoid: u32,
    name: *const c_void,
    err_data: *mut sift_abi::PgErrorData,
) -> Result<(), SiftError> {
    let info = hook_dispatch::worker_failure(
        kind.cast_mut(),
        name.cast_mut(),
        err_data,
        u64::from(indexoid),
    )?;
    if !info {
        sql_workers::report_failure(err_data, u64::from(indexoid))?;
    }
    maintenance::free_error(err_data)?;
    Ok(())
}

pub(crate) fn run_step(
    index: *mut sift_abi::HostRel,
    propagate: bool,
    step_fn: *mut c_void,
    arg: *mut c_void,
    rethrow_err_out: &mut *mut sift_abi::PgErrorData,
) -> Result<i32, SiftError> {
    let res = hook_dispatch::step_transaction(index, step_fn, arg)?;
    let err = res.error;
    if err.is_null() {
        return Ok(SIFT_STEP_DONE);
    }
    if propagate || res.rethrow {
        *rethrow_err_out = err;
        return Ok(SIFT_STEP_FAILED);
    }
    if res.damaged {
        maintenance::damage(index, err)?;
        return Ok(SIFT_STEP_FAILED);
    }
    host::warn_index(index, err)?;
    record_meta_failure(index, err)?;
    maintenance::free_error(err)?;
    Ok(SIFT_STEP_FAILED)
}

/* ---- Parallel & serial range merge (`bm25_maint.c` lines 555-828) ---- */

pub(crate) fn merge_range_workers() -> Result<i32, SiftError> {
    let r = host::worker_limits();
    if r.restricted {
        return Ok(0);
    }
    Ok((r.workers as i32).min(MAX_RANGES as i32 - 1))
}

fn open_live(
    index: *mut sift_abi::HostRel,
    ins: &[SiftSegEntry],
    mcxt: *mut sift_abi::HostMemCtx,
    bas: *mut c_void,
) -> Result<(Vec<*mut CSiftSegment>, u64, u64), SiftError> {
    let mut segs = Vec::with_capacity(ins.len());
    let mut ndocs = 0u64;
    let mut sum_dl = 0u64;
    for e in ins {
        let seg = open_seg_rs(index, e, mcxt, true)?;
        unsafe { (*seg).sr.bas = bas };
        let mut d = 0u64;
        let mut dl = 0u64;
        let lr = host_status!(sift_rs_r3_seg_live_stats, seg, &raw mut d, &raw mut dl);
        if lr.is_err() || d == 0 {
            unsafe { sift_seg_close(seg) };
            lr?;
            continue;
        }
        segs.push(seg);
        ndocs += d;
        sum_dl += dl;
    }
    Ok((segs, ndocs, sum_dl))
}

fn close_live(segs: &[*mut CSiftSegment]) {
    for &seg in segs {
        unsafe { sift_seg_close(seg) };
    }
}

fn merge_stream_runs(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    let beg = sql_workers::merge_context(false)?;
    let cx = beg.context;
    let old = beg.previous;
    let mt = beg.tracker;
    let budget = beg.budget;
    let res = (|| -> Result<i32, SiftError> {
        let mut runs = Vec::with_capacity(ins.len());
        for e in ins {
            let run = with_temp_segment(cx, c"sift segment dump", index, e, |seg| {
                pg_try(|| unsafe { sift_run_from_segment(seg, rf, cx) })
            })?;
            if !run.is_null() {
                runs.push(run);
            }
        }
        if !runs.is_empty() {
            pg_try(|| unsafe {
                sift_runs_write(
                    runs.as_mut_ptr(),
                    runs.len() as c_int,
                    wt,
                    sift_store_new_gen(index),
                    rf,
                    neu,
                )
            })?;
        }
        Ok(i32::from(!runs.is_empty()))
    })();
    let _ = sql_workers::finish_context(cx, old, mt, budget);
    res
}

fn merge_alone(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    let beg = sql_workers::merge_context(true)?;
    let cx = beg.context;
    let old = beg.previous;
    let mt = beg.tracker;
    let bas = beg.strategy;
    let budget = beg.budget;
    let res = (|| -> Result<i32, SiftError> {
        let (mut segs, _, _) = open_live(index, ins, cx, bas)?;
        let wr = if !segs.is_empty() {
            pg_try(|| unsafe {
                sift_segs_write(
                    segs.as_mut_ptr(),
                    segs.len() as c_int,
                    budget as usize,
                    wt,
                    sift_store_new_gen(index),
                    rf,
                    neu,
                )
            })
            .map(|_| 1)
        } else {
            Ok(0)
        };
        close_live(&segs);
        wr
    })();
    let _ = sql_workers::finish_context(cx, old, mt, budget);
    res
}

pub(super) fn merge_admission(ins: &[SiftSegEntry]) -> Result<(i32, i32, bool), SiftError> {
    let mut nworkers = merge_range_workers()?;
    let mut stream = false;
    let admitted = pg_try(|| unsafe {
        sift_seg_read_plan_admit(
            ins.as_ptr(),
            ins.len() as c_int,
            nworkers,
            merge_budget_for_cb,
            &mut nworkers,
            &mut stream,
        )
    })?;
    Ok((admitted, nworkers, stream))
}

pub(crate) fn merge_ranges(
    index: *mut sift_abi::HostRel,
    wt: *mut sift_abi::HostWriteTarget,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    if ins.len() > MAX_MERGE_FANIN {
        return Err(SiftError::Invariant {
            msg: format!(
                "sift: a merge of {} segments, at most {MAX_MERGE_FANIN} are merged at once",
                ins.len()
            ),
        });
    }
    let (admitted, mut nworkers, stream) = merge_admission(ins)?;
    if stream || (admitted as usize) < ins.len() {
        return merge_stream_runs(index, wt, ins, rf, neu);
    }
    if nworkers < 1 {
        return merge_alone(index, wt, ins, rf, neu);
    }
    let ctx = sql_workers::segment_context()?;
    let cxt = ctx.context;
    let bas = ctx.strategy;
    let (segs, ndocs, sum_dl) = open_live(index, ins, cxt, bas)?;
    if segs.is_empty() {
        unsafe { pg_mcxt_delete(cxt) };
        return Ok(0);
    }
    let budget = seg_maint_budget();
    let rknob = host::range_bytes() as c_int;
    let rbytes = merge_range_bytes(budget, rknob);
    let max_ranges = (MAX_RANGES as i32).min(RANGES_PER_PARTICIPANT * (nworkers + 1));
    let cut_res = maintenance::segment_cuts(
        cxt.cast(),
        segs.as_ptr().cast_mut().cast(),
        rbytes,
        segs.len() as i64,
        i64::from(max_ranges),
    )?;
    let ncuts = cut_res.count as i32;
    let cuts = cut_res.cuts;
    let needs_field_stats = cut_res.fields;
    if ncuts == 0 {
        close_live(&segs);
        unsafe { pg_mcxt_delete(cxt) };
        return merge_alone(index, wt, ins, rf, neu);
    }
    nworkers = nworkers.min(ncuts);
    let live_entries: Vec<SiftSegEntry> = segs.iter().map(|&s| unsafe { (*s).entry }).collect();
    close_live(&segs);
    let par = hook_dispatch::launch_ranges(
        index,
        wt,
        live_entries.as_ptr().cast_mut().cast(),
        cuts,
        live_entries.len() as i64,
        i64::from(ncuts),
        i64::from(nworkers),
    )?;
    if !par.launched {
        unsafe { pg_mcxt_delete(cxt) };
        return merge_alone(index, wt, ins, rf, neu);
    }
    let ldr = par.leader;
    let shared = par.shared;
    let seg_gen = par.generation;
    let old = unsafe { pg_mcxt_switch(cxt) };
    let res = (|| -> Result<(), SiftError> {
        let avgdl = (sum_dl as f64 / ndocs as f64) as f32;
        maintenance::run_ranges(
            index,
            wt,
            shared,
            segs.as_ptr().cast_mut().cast(),
            rf.cast_mut().cast(),
            cxt,
            neu.cast(),
            seg_gen,
            segs.len() as i64,
            i64::from(ncuts),
            i64::from(nworkers),
            f64::from(avgdl),
            needs_field_stats,
        )?;
        Ok(())
    })();
    unsafe { pg_mcxt_switch(old) };
    maintenance::finish_ranges(ldr, shared, cxt, res.is_err())?;
    res?;
    Ok(1)
}
