//! BM25 maintenance ops, read-triggered open-wbuf promotion, background worker
//! orchestration, step failure recording, and parallel/serial range merges
//! (migrated from `src/host_pg/bm25_maint.c`).

use super::maintenance_ops::merge_budget_for_cb;
use super::pg_args;
use super::pg_syms::pg_try;
use crate::bm25_host::sift_store_new_gen;
use crate::runs::runs_api::sift_runs_write;
use crate::runs::runs_segs_api::{
    sift_run_from_segment, sift_seg_read_plan_admit, sift_segs_write,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::build_plan::merge_range_bytes;
use sift_bm25::planner_rules::step_stamp_failure_meta;
use sift_host::SiftError;

use super::seg_sql::open_seg_rs;
use super::step::{claim, merge_next, promote_next, unclaim};
use super::wbuf::wbuf_seal;
use super::wbuf_open::wbuf_summary;
use super::{Bm25PgCall, pg_op};
use crate::SiftSegEntry;
use crate::guard::{host_try, opt_slice};
use crate::host_ops::io_ops::{
    r3_host_bulkdelete_stats_add, r3_host_dir_segs, r3_seg_maint_budget,
};
use crate::host_ops::{
    r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_switch,
};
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

fn with_seg_cx(
    name: &core::ffi::CStr,
    index: *mut c_void,
    entry: &SiftSegEntry,
    f: impl FnOnce(*mut CSiftSegment) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cur = unsafe { r3_host_mcxt_current() };
    let mut cx = ptr::null_mut();
    host_try(|eb| unsafe { r3_host_mcxt_create(cur, name.as_ptr(), false, &raw mut cx, eb) })?;
    let old = unsafe { r3_host_mcxt_switch(cx) };
    let res = open_seg_rs(index, entry, cx, true).and_then(|seg| {
        let _ = pg_op(10, 0, pg_args([]))?;
        let r = f(seg);
        unsafe { sift_seg_close(seg) };
        r
    });
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cx);
    }
    res
}

pub(crate) fn bulkdelete_immutable(
    index: *mut c_void,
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
        host_try(|eb| unsafe {
            sift_rs_r3_seg_bulkdelete(seg, cb_fn, cb_state, &raw mut rem, &raw mut kept, eb)
        })?;
        unsafe { r3_host_bulkdelete_stats_add(stats, kept, rem) };
        Ok(())
    })
}

fn dir_read_entries(
    index: *mut c_void,
) -> Result<(*mut c_void, Vec<SiftSegEntry>, f32, f32), SiftError> {
    let r = pg_op(10, 1, pg_args([index]))?;
    let snap = r.p[1];
    let mut n: c_int = 0;
    let segs_ptr = unsafe { r3_host_dir_segs(snap, &mut n) };
    let segs = unsafe { opt_slice(segs_ptr, n.max(0) as usize) }.to_vec();
    Ok((snap, segs, r.f[0] as f32, r.f[1] as f32))
}

fn dir_free(snap: *mut c_void) -> Result<(), SiftError> {
    let _ = pg_op(10, 2, pg_args([snap]))?;
    Ok(())
}

fn dirty_segment(index: *mut c_void, seg_gen: u64) -> Result<bool, SiftError> {
    let (snap, segs, _, _) = dir_read_entries(index)?;
    let dirty = segs.iter().any(|s| {
        s.seg_gen == seg_gen && s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_DIRTY) != 0
    });
    dir_free(snap)?;
    Ok(dirty)
}

pub(crate) fn refresh_dead_tables(index: *mut c_void) -> Result<(), SiftError> {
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
                let _ = claim(index, s.seg_gen, true)?;
                let inner = (|| -> Result<(), SiftError> {
                    if dirty_segment(index, s.seg_gen)? {
                        with_seg_cx(c"sift dead refresh segment", index, s, |seg| {
                            host_try(|eb| unsafe {
                                sift_rs_r3_seg_refresh_dead(seg, &raw const rf, eb)
                            })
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

pub(crate) fn open_buffer_due(index: *mut c_void, reads_paid: bool) -> Result<bool, SiftError> {
    let (snap, segs, _, _) = dir_read_entries(index)?;
    let res = (|| -> Result<bool, SiftError> {
        for s in &segs {
            if s.kind != SIFT_SEG_WBUF_OPEN {
                continue;
            }
            let dec = pg_op(10, 4, pg_args([index, snap]).uints([s.seg_gen]))?;
            let paid = (dec.u[1] as f64) * WBUF_WALK_PRICE;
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
    index: *mut c_void,
    seg_gen: u64,
    docs: u64,
    ndocs: u64,
) -> Result<(), SiftError> {
    if docs == 0 || ndocs < WBUF_READ_MIN_DOCS {
        return Ok(());
    }
    let st = pg_op(10, 5, pg_args([index]).uints([seg_gen, docs]))?;
    if !st.b[0] {
        return Ok(());
    }
    let relid = st.u[2] as u32;
    let now = st.i[1];
    let nap_us = st.i[2] * 1000;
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
        let _ = pg_op(
            10,
            6,
            pg_args([index]).ints([i64::from(SIFT_WK_BM25_READ_PROMOTE)]),
        )?;
    }
    Ok(())
}

pub(crate) fn worker_step(
    indexoid: u32,
    start: i64,
    lockblk: u32,
    job: i32,
) -> Result<i32, SiftError> {
    let beg = pg_op(
        11,
        0,
        pg_args([]).uints([u64::from(indexoid), u64::from(lockblk)]),
    )?;
    let cx = beg.p[0];
    let old = beg.p[1];
    let mt = beg.p[2];
    let index = beg.p[3];
    let locked = beg.b[0];
    let is_bm25 = beg.b[1];
    let began = beg.i[1];
    let mut r = SIFT_STEP_IDLE;
    if !index.is_null() {
        if locked {
            let mut busy = 0u64;
            let step_res = if job == SIFT_JOB_PROMOTE {
                promote_next(index, false, &mut busy)
            } else {
                merge_next(index, false, SIFT_GOAL_BACKGROUND, false, &mut busy)
            };
            let _ = pg_op(11, 1, pg_args([index]));
            r = step_res?;
            if r == SIFT_STEP_DONE {
                let _ = pg_op(
                    11,
                    2,
                    pg_args([index])
                        .ints([i64::from(job), began, i64::from(SIFT_WK_BM25_MAINT)])
                        .flags([job == SIFT_JOB_PROMOTE]),
                )?;
            } else if r == SIFT_STEP_IDLE && busy != 0 {
                r = SIFT_STEP_BUSY;
            }
        } else if is_bm25 {
            r = SIFT_STEP_BUSY;
        }
        if r == SIFT_STEP_FAILED {
            let _ = pg_op(11, 3, pg_args([index]).ints([start]))?;
        }
    }
    let _ = pg_op(11, 4, pg_args([index, mt, old, cx]))?;
    Ok(r)
}

pub(crate) fn worker_main(main_arg: u64, promote: bool) -> Result<(), SiftError> {
    let conn = pg_op(
        11,
        5,
        pg_args([]).uints([main_arg]).ints([i64::from(if promote {
            SIFT_WK_BM25_READ_PROMOTE
        } else {
            SIFT_WK_BM25_MAINT as u32
        })]),
    )?;
    if !conn.b[0] {
        return Ok(());
    }
    let indexoid = conn.u[1] as u32;
    let start = conn.i[2];
    if promote {
        let tx = pg_op(11, 6, pg_args([]).uints([u64::from(indexoid)]))?;
        if !tx.p[0].is_null() && tx.b[0] && open_buffer_due(tx.p[0], false)? {
            let _ = wbuf_seal(tx.p[0], true)?;
        }
        let _ = pg_op(11, 7, pg_args([tx.p[0]]))?;
    }
    let _ = pg_op(
        11,
        8,
        pg_args([])
            .uints([u64::from(indexoid)])
            .ints([start])
            .flags([promote]),
    )?;
    Ok(())
}

pub(crate) fn stamp_failure_cb(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (flags, total) = step_stamp_failure_meta(c.u[0] as u32, c.u[1] as u32);
    c.u[0] = u64::from(flags);
    c.u[1] = u64::from(total);
    Ok(())
}

pub(crate) fn record_meta_failure(
    index: *mut c_void,
    err_data: *mut c_void,
) -> Result<(), SiftError> {
    let _ = pg_op(12, 0, pg_args([index, err_data]))?;
    Ok(())
}

pub(crate) fn maint_worker_failed_after_abort(
    kind: *const c_void,
    indexoid: u32,
    name: *const c_void,
    err_data: *mut c_void,
) -> Result<(), SiftError> {
    let info = pg_op(
        12,
        1,
        pg_args([kind.cast_mut(), name.cast_mut(), err_data]).uints([u64::from(indexoid)]),
    )?;
    if !info.b[0] {
        let _ = pg_op(12, 2, pg_args([err_data]).uints([u64::from(indexoid)]))?;
    }
    let _ = pg_op(12, 3, pg_args([err_data]))?;
    Ok(())
}

pub(crate) fn run_step(
    index: *mut c_void,
    propagate: bool,
    step_fn: *mut c_void,
    arg: *mut c_void,
    rethrow_err_out: &mut *mut c_void,
) -> Result<i32, SiftError> {
    let res = pg_op(12, 4, pg_args([index, step_fn, arg]).flags([propagate]))?;
    let err = res.p[3];
    if err.is_null() {
        return Ok(SIFT_STEP_DONE);
    }
    if propagate || res.b[1] {
        *rethrow_err_out = err;
        return Ok(SIFT_STEP_FAILED);
    }
    if res.b[2] {
        let _ = pg_op(12, 5, pg_args([index, err]))?;
        return Ok(SIFT_STEP_FAILED);
    }
    let _ = pg_op(12, 6, pg_args([index, err]))?;
    record_meta_failure(index, err)?;
    let _ = pg_op(12, 3, pg_args([err]))?;
    Ok(SIFT_STEP_FAILED)
}

/* ---- Parallel & serial range merge (`bm25_maint.c` lines 555-828) ---- */

pub(crate) fn merge_range_workers() -> Result<i32, SiftError> {
    let r = pg_op(13, 0, pg_args([]))?;
    if r.b[0] {
        return Ok(0);
    }
    Ok((r.i[1] as i32).min(MAX_RANGES as i32 - 1))
}

fn open_live(
    index: *mut c_void,
    ins: &[SiftSegEntry],
    mcxt: *mut c_void,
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
        let lr =
            host_try(|eb| unsafe { sift_rs_r3_seg_live_stats(seg, &raw mut d, &raw mut dl, eb) });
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
    index: *mut c_void,
    wt: *mut c_void,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    let beg = pg_op(13, 3, pg_args([]).flags([true]))?;
    let cx = beg.p[0];
    let old = beg.p[1];
    let mt = beg.p[2];
    let budget = beg.u[0];
    let res = (|| -> Result<i32, SiftError> {
        let mut runs = Vec::with_capacity(ins.len());
        for e in ins {
            let mut scx = ptr::null_mut();
            host_try(|eb| unsafe {
                r3_host_mcxt_create(cx, c"sift segment dump".as_ptr(), false, &raw mut scx, eb)
            })?;
            let rr = open_seg_rs(index, e, scx, true).and_then(|seg| {
                let run = pg_try(|| unsafe { sift_run_from_segment(seg, rf, cx) });
                unsafe { sift_seg_close(seg) };
                run
            });
            unsafe { r3_host_mcxt_delete(scx) };
            let run = rr?;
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
    let _ = pg_op(13, 3, pg_args([cx, old, mt]).flags([false]).uints([budget]));
    res
}

fn merge_alone(
    index: *mut c_void,
    wt: *mut c_void,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    let beg = pg_op(13, 3, pg_args([]).flags([true, true]))?;
    let cx = beg.p[0];
    let old = beg.p[1];
    let mt = beg.p[2];
    let bas = beg.p[3];
    let budget = beg.u[0];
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
    let _ = pg_op(13, 3, pg_args([cx, old, mt]).flags([false]).uints([budget]));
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
    index: *mut c_void,
    wt: *mut c_void,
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
    let ctx = pg_op(13, 6, pg_args([]))?;
    let cxt = ctx.p[0];
    let bas = ctx.p[1];
    let (segs, ndocs, sum_dl) = open_live(index, ins, cxt, bas)?;
    if segs.is_empty() {
        unsafe { r3_host_mcxt_delete(cxt) };
        return Ok(0);
    }
    let budget = unsafe { r3_seg_maint_budget() };
    let rknob = pg_op(13, 7, pg_args([]))?.i[1] as c_int;
    let rbytes = merge_range_bytes(budget, rknob);
    let max_ranges = (MAX_RANGES as i32).min(RANGES_PER_PARTICIPANT * (nworkers + 1));
    let cut_res = pg_op(
        13,
        8,
        pg_args([cxt, segs.as_ptr().cast_mut().cast()])
            .ints([segs.len() as i64, i64::from(max_ranges)])
            .uints([rbytes]),
    )?;
    let ncuts = cut_res.i[3] as i32;
    let cuts = cut_res.p[2];
    let needs_field_stats = cut_res.b[0];
    if ncuts == 0 {
        close_live(&segs);
        unsafe { r3_host_mcxt_delete(cxt) };
        return merge_alone(index, wt, ins, rf, neu);
    }
    nworkers = nworkers.min(ncuts);
    let live_entries: Vec<SiftSegEntry> = segs.iter().map(|&s| unsafe { (*s).entry }).collect();
    close_live(&segs);
    let par = pg_op(
        13,
        10,
        pg_args([index, wt, live_entries.as_ptr().cast_mut().cast(), cuts]).ints([
            live_entries.len() as i64,
            i64::from(ncuts),
            i64::from(nworkers),
        ]),
    )?;
    if !par.b[0] {
        unsafe { r3_host_mcxt_delete(cxt) };
        return merge_alone(index, wt, ins, rf, neu);
    }
    let ldr = par.p[4];
    let shared = par.p[5];
    let seg_gen = par.u[0];
    let old = unsafe { r3_host_mcxt_switch(cxt) };
    let res = (|| -> Result<(), SiftError> {
        let avgdl = (sum_dl as f64 / ndocs as f64) as f32;
        let _ = pg_op(
            13,
            11,
            pg_args([
                index,
                wt,
                shared,
                segs.as_ptr().cast_mut().cast(),
                rf.cast_mut().cast(),
                cxt,
                neu.cast(),
            ])
            .ints([segs.len() as i64, i64::from(ncuts), i64::from(nworkers)])
            .uints([seg_gen])
            .floats([f64::from(avgdl)])
            .flags([needs_field_stats]),
        )?;
        Ok(())
    })();
    unsafe { r3_host_mcxt_switch(old) };
    let _ = pg_op(13, 12, pg_args([ldr, shared, cxt]).flags([res.is_err()]))?;
    res?;
    Ok(1)
}

pub(crate) fn dispatch_entry(id: i32, c: &mut Bm25PgCall) -> Result<(), SiftError> {
    match id {
        40 => bulkdelete_immutable(c.p[0], unsafe { &*c.p[1].cast() }, c.p[2], c.p[3], c.p[4]),
        41 => refresh_dead_tables(c.p[0]),
        42 => {
            c.b[0] = open_buffer_due(c.p[0], true)?;
            Ok(())
        }
        43 => maint_wbuf_walked(c.p[0], c.u[0], c.u[1], c.u[2]),
        44 => {
            c.i[0] = i64::from(worker_step(
                c.u[0] as u32,
                c.i[1],
                c.u[1] as u32,
                c.i[2] as i32,
            )?);
            Ok(())
        }
        45 => worker_main(c.u[0], c.b[0]),
        46 => stamp_failure_cb(c),
        47 => maint_worker_failed_after_abort(c.p[0], c.u[0] as u32, c.p[1], c.p[2]),
        48 => {
            let mut rethrow = ptr::null_mut();
            c.i[0] = i64::from(run_step(c.p[0], c.b[0], c.p[1], c.p[2], &mut rethrow)?);
            c.p[3] = rethrow;
            Ok(())
        }
        49 => {
            c.i[0] = i64::from(merge_range_workers()?);
            Ok(())
        }
        50 => {
            let ins = unsafe { opt_slice(c.p[2].cast::<SiftSegEntry>(), c.i[1].max(0) as usize) };
            c.i[0] = i64::from(merge_ranges(
                c.p[0],
                c.p[1],
                ins,
                c.p[3].cast(),
                c.p[4].cast(),
            )?);
            Ok(())
        }
        _ => super::step::dispatch_entry(id, c),
    }
}
