//! BM25 maintenance ops, read-triggered open-wbuf promotion, background worker
//! orchestration, step failure recording, and parallel/serial range merges
//! (migrated from `src/host_pg/bm25_maint.c`).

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
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_bulkdelete_stats_add, r3_host_dir_segs, r3_seg_maint_budget,
};
use crate::r3_bm25_ffi::host_ops::{
    r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_switch,
};
use crate::r3_bm25_ffi::liveness::{sift_rs_r3_seg_bulkdelete, sift_rs_r3_seg_refresh_dead};
use crate::r3_bm25_ffi::livestream::sift_rs_r3_seg_live_stats;
use crate::r3_bm25_ffi::seg_abi::{CSiftScoreRef, CSiftSegment};
use crate::r3_bm25_ffi::segment::sift_seg_close;

pub(crate) const SIFT_STEP_IDLE: i32 = 0;
pub(crate) const SIFT_STEP_DONE: i32 = 1;
pub(crate) const SIFT_STEP_FAILED: i32 = 2;
pub(crate) const SIFT_STEP_BUSY: i32 = 3;

pub(crate) const SIFT_GOAL_ANY: i32 = 0;
pub(crate) const SIFT_GOAL_BACKGROUND: i32 = 1;
pub(crate) const SIFT_GOAL_VACUUM: i32 = 2;

const SIFT_SEG_WBUF_OPEN: u8 = 2;
const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_JOB_PROMOTE: i32 = 1;
const SIFT_JOB_MERGE: i32 = 2;
const SIFT_WK_BM25_MAINT: i32 = 0;
const SIFT_WK_BM25_READ_PROMOTE: i32 = 1;
const WBUF_WALK_PRICE: f64 = 250.0;
const WBUF_PROMOTE_PRICE: f64 = 55000.0;
const WBUF_PROMOTE_HALF: f64 = 0.5;
const WBUF_READ_MIN_DOCS: u64 = 2000;
const MAX_MERGE_FANIN: usize = 256;
const MAX_RANGES: i32 = 64;
const RANGES_PER_PARTICIPANT: i32 = 4;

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
        let _ = pg_op(10, 0, |_| {})?;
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
    let r = pg_op(10, 1, |c| c.p[0] = index)?;
    let snap = r.p[1];
    let mut n = 0 as c_int;
    let segs_ptr = unsafe { r3_host_dir_segs(snap, &mut n) };
    let segs = unsafe { opt_slice(segs_ptr, n.max(0) as usize) }.to_vec();
    Ok((snap, segs, r.f[0] as f32, r.f[1] as f32))
}

fn dir_free(snap: *mut c_void) -> Result<(), SiftError> {
    let _ = pg_op(10, 2, |c| c.p[0] = snap)?;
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
            let dec = pg_op(10, 4, |c| {
                c.p[0] = index;
                c.p[1] = snap;
                c.u[0] = s.seg_gen;
            })?;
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
    let st = pg_op(10, 5, |c| {
        c.p[0] = index;
        c.u[0] = seg_gen;
        c.u[1] = docs;
    })?;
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
        let _ = pg_op(10, 6, |c| {
            c.p[0] = index;
            c.i[1] = i64::from(SIFT_WK_BM25_READ_PROMOTE);
        })?;
    }
    Ok(())
}

pub(crate) fn worker_step(
    indexoid: u32,
    start: i64,
    lockblk: u32,
    job: i32,
) -> Result<i32, SiftError> {
    let beg = pg_op(11, 0, |c| {
        c.u[0] = u64::from(indexoid);
        c.u[1] = u64::from(lockblk);
    })?;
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
            let _ = pg_op(11, 1, |c| c.p[0] = index);
            r = step_res?;
            if r == SIFT_STEP_DONE {
                let _ = pg_op(11, 2, |c| {
                    c.p[0] = index;
                    c.i[1] = i64::from(job);
                    c.i[2] = began;
                    c.b[0] = job == SIFT_JOB_PROMOTE;
                    c.i[3] = i64::from(SIFT_WK_BM25_MAINT);
                })?;
            } else if r == SIFT_STEP_IDLE && busy != 0 {
                r = SIFT_STEP_BUSY;
            }
        } else if is_bm25 {
            r = SIFT_STEP_BUSY;
        }
        if r == SIFT_STEP_FAILED {
            let _ = pg_op(11, 3, |c| {
                c.p[0] = index;
                c.i[1] = start;
            })?;
        }
    }
    let _ = pg_op(11, 4, |c| {
        c.p[0] = index;
        c.p[1] = mt;
        c.p[2] = old;
        c.p[3] = cx;
    })?;
    Ok(r)
}

pub(crate) fn worker_main(main_arg: u64, promote: bool) -> Result<(), SiftError> {
    let conn = pg_op(11, 5, |c| {
        c.u[0] = main_arg;
        c.i[1] = i64::from(if promote {
            SIFT_WK_BM25_READ_PROMOTE
        } else {
            SIFT_WK_BM25_MAINT
        });
    })?;
    if !conn.b[0] {
        return Ok(());
    }
    let indexoid = conn.u[1] as u32;
    let start = conn.i[2];
    if promote {
        let tx = pg_op(11, 6, |c| c.u[0] = u64::from(indexoid))?;
        if !tx.p[0].is_null() && tx.b[0] && open_buffer_due(tx.p[0], false)? {
            let _ = wbuf_seal(tx.p[0], true)?;
        }
        let _ = pg_op(11, 7, |c| c.p[0] = tx.p[0])?;
    }
    let _ = pg_op(11, 8, |c| {
        c.u[0] = u64::from(indexoid);
        c.i[1] = start;
        c.b[0] = promote;
    })?;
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
    let _ = pg_op(12, 0, |c| {
        c.p[0] = index;
        c.p[1] = err_data;
    })?;
    Ok(())
}

pub(crate) fn maint_worker_failed_after_abort(
    kind: *const c_void,
    indexoid: u32,
    name: *const c_void,
    err_data: *mut c_void,
) -> Result<(), SiftError> {
    let info = pg_op(12, 1, |c| {
        c.p[0] = kind.cast_mut();
        c.u[0] = u64::from(indexoid);
        c.p[1] = name.cast_mut();
        c.p[2] = err_data;
    })?;
    if !info.b[0] {
        let _ = pg_op(12, 2, |c| {
            c.u[0] = u64::from(indexoid);
            c.p[0] = err_data;
        })?;
    }
    let _ = pg_op(12, 3, |c| c.p[0] = err_data)?;
    Ok(())
}

pub(crate) fn run_step(
    index: *mut c_void,
    propagate: bool,
    step_fn: *mut c_void,
    arg: *mut c_void,
    rethrow_err_out: &mut *mut c_void,
) -> Result<i32, SiftError> {
    let res = pg_op(12, 4, |c| {
        c.p[0] = index;
        c.p[1] = step_fn;
        c.p[2] = arg;
        c.b[0] = propagate;
    })?;
    let err = res.p[3];
    if err.is_null() {
        return Ok(SIFT_STEP_DONE);
    }
    if propagate || res.b[1] {
        *rethrow_err_out = err;
        return Ok(SIFT_STEP_FAILED);
    }
    if res.b[2] {
        let _ = pg_op(12, 5, |c| {
            c.p[0] = index;
            c.p[1] = err;
        })?;
        return Ok(SIFT_STEP_FAILED);
    }
    let _ = pg_op(12, 6, |c| {
        c.p[0] = index;
        c.p[1] = err;
    })?;
    record_meta_failure(index, err)?;
    let _ = pg_op(12, 3, |c| c.p[0] = err)?;
    Ok(SIFT_STEP_FAILED)
}

/* ---- Parallel & serial range merge (`bm25_maint.c` lines 555-828) ---- */

pub(crate) fn merge_range_workers() -> Result<i32, SiftError> {
    let r = pg_op(13, 0, |_| {})?;
    if r.b[0] {
        return Ok(0);
    }
    Ok((r.i[1] as i32).min(MAX_RANGES - 1))
}

fn open_live(
    index: *mut c_void,
    ins: &[SiftSegEntry],
    mcxt: *mut c_void,
    bas: *mut c_void,
) -> Result<(Vec<*mut c_void>, u64, u64), SiftError> {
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
        segs.push(seg.cast());
        ndocs += d;
        sum_dl += dl;
    }
    Ok((segs, ndocs, sum_dl))
}

fn close_live(segs: &[*mut c_void]) -> Result<(), SiftError> {
    for &seg in segs {
        unsafe { sift_seg_close(seg.cast::<CSiftSegment>()) };
    }
    Ok(())
}

fn merge_stream_runs(
    index: *mut c_void,
    wt: *mut c_void,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    let beg = pg_op(13, 3, |c| c.b[0] = true)?;
    let cx = beg.p[0];
    let old = beg.p[1];
    let mt = beg.p[2];
    let budget = beg.u[0];
    let res = (|| -> Result<i32, SiftError> {
        let mut runs: Vec<*mut c_void> = Vec::with_capacity(ins.len());
        for e in ins {
            let mut scx = ptr::null_mut();
            host_try(|eb| unsafe {
                r3_host_mcxt_create(cx, c"sift segment dump".as_ptr(), false, &raw mut scx, eb)
            })?;
            let rr = open_seg_rs(index, e, scx, true).and_then(|seg| {
                let r = pg_op(13, 4, |c| {
                    c.i[1] = 0;
                    c.p[0] = seg.cast();
                    c.p[1] = rf.cast_mut().cast();
                    c.p[2] = cx;
                });
                unsafe { sift_seg_close(seg) };
                r.map(|x| x.p[3])
            });
            unsafe { r3_host_mcxt_delete(scx) };
            let run = rr?;
            if !run.is_null() {
                runs.push(run);
            }
        }
        if !runs.is_empty() {
            let _ = pg_op(13, 4, |c| {
                c.i[1] = 1;
                c.p[0] = index;
                c.p[1] = wt;
                c.p[2] = runs.as_ptr().cast_mut().cast();
                c.i[2] = runs.len() as i64;
                c.p[3] = rf.cast_mut().cast();
                c.p[4] = neu.cast();
            })?;
        }
        Ok(i32::from(!runs.is_empty()))
    })();
    let _ = pg_op(13, 3, |c| {
        c.b[0] = false;
        c.p[0] = cx;
        c.p[1] = old;
        c.p[2] = mt;
        c.u[0] = budget;
    });
    res
}

fn merge_alone(
    index: *mut c_void,
    wt: *mut c_void,
    ins: &[SiftSegEntry],
    rf: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> Result<i32, SiftError> {
    let beg = pg_op(13, 3, |c| {
        c.b[0] = true;
        c.b[1] = true;
    })?;
    let cx = beg.p[0];
    let old = beg.p[1];
    let mt = beg.p[2];
    let bas = beg.p[3];
    let budget = beg.u[0];
    let res = (|| -> Result<i32, SiftError> {
        let (segs, _, _) = open_live(index, ins, cx, bas)?;
        let wr = if !segs.is_empty() {
            pg_op(13, 4, |c| {
                c.i[1] = 2;
                c.p[0] = index;
                c.p[1] = wt;
                c.p[2] = segs.as_ptr().cast_mut().cast();
                c.i[2] = segs.len() as i64;
                c.p[3] = rf.cast_mut().cast();
                c.p[4] = neu.cast();
                c.u[0] = budget;
            })
            .map(|_| 1)
        } else {
            Ok(0)
        };
        let _ = close_live(&segs);
        wr
    })();
    let _ = pg_op(13, 3, |c| {
        c.b[0] = false;
        c.p[0] = cx;
        c.p[1] = old;
        c.p[2] = mt;
        c.u[0] = budget;
    });
    res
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
    let mut nworkers = merge_range_workers()?;
    let adm = pg_op(13, 5, |c| {
        c.p[0] = ins.as_ptr().cast_mut().cast();
        c.i[1] = ins.len() as i64;
        c.i[2] = i64::from(nworkers);
    })?;
    nworkers = adm.i[2] as i32;
    let admitted = adm.i[3] as usize;
    if adm.b[0] || admitted < ins.len() {
        return merge_stream_runs(index, wt, ins, rf, neu);
    }
    if nworkers < 1 {
        return merge_alone(index, wt, ins, rf, neu);
    }
    let ctx = pg_op(13, 6, |_| {})?;
    let cxt = ctx.p[0];
    let bas = ctx.p[1];
    let (segs, ndocs, sum_dl) = open_live(index, ins, cxt, bas)?;
    if segs.is_empty() {
        unsafe { r3_host_mcxt_delete(cxt) };
        return Ok(0);
    }
    let budget = unsafe { r3_seg_maint_budget() };
    let rknob = pg_op(13, 7, |_| {})?.i[1] as c_int;
    let rbytes = merge_range_bytes(budget, rknob);
    let max_ranges = MAX_RANGES.min(RANGES_PER_PARTICIPANT * (nworkers + 1));
    let cut_res = pg_op(13, 8, |c| {
        c.p[0] = cxt;
        c.p[1] = segs.as_ptr().cast_mut().cast();
        c.i[1] = segs.len() as i64;
        c.u[0] = rbytes;
        c.i[2] = i64::from(max_ranges);
    })?;
    let ncuts = cut_res.i[3] as i32;
    let cuts = cut_res.p[2];
    let needs_field_stats = cut_res.b[0];
    if ncuts == 0 {
        close_live(&segs)?;
        unsafe { r3_host_mcxt_delete(cxt) };
        return merge_alone(index, wt, ins, rf, neu);
    }
    nworkers = nworkers.min(ncuts);
    let live_entries: Vec<SiftSegEntry> = segs
        .iter()
        .map(|&s| unsafe { (*s.cast::<CSiftSegment>()).entry })
        .collect();
    close_live(&segs)?;
    let par = pg_op(13, 10, |c| {
        c.p[0] = index;
        c.p[1] = wt;
        c.p[2] = live_entries.as_ptr().cast_mut().cast();
        c.i[1] = live_entries.len() as i64;
        c.p[3] = cuts;
        c.i[2] = i64::from(ncuts);
        c.i[3] = i64::from(nworkers);
    })?;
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
        let _ = pg_op(13, 11, |c| {
            c.p[0] = index;
            c.p[1] = wt;
            c.p[2] = shared;
            c.p[3] = segs.as_ptr().cast_mut().cast();
            c.i[1] = segs.len() as i64;
            c.p[4] = rf.cast_mut().cast();
            c.p[5] = cxt;
            c.p[6] = neu.cast();
            c.u[0] = seg_gen;
            c.i[2] = i64::from(ncuts);
            c.i[3] = i64::from(nworkers);
            c.f[0] = f64::from(avgdl);
            c.b[0] = needs_field_stats;
        })?;
        Ok(())
    })();
    unsafe { r3_host_mcxt_switch(old) };
    let _ = pg_op(13, 12, |c| {
        c.p[0] = ldr;
        c.p[1] = shared;
        c.p[2] = cxt;
        c.b[0] = res.is_err();
    })?;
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
