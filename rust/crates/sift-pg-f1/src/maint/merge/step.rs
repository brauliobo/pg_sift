use crate::abi::bm::{SIFT_CPOINT_BUILD_ROWS, SIFT_SEG_IMMUTABLE};
use crate::bm25::SiftSegEntry;
use crate::maint::merge::dispatch as merge;
use crate::maint::merge::driver::{
    MERGE_GOAL_REWRITE, ROLL_PIECES, SIFT_DIR_WIDE_MAX, SIFT_STEP_DONE, SIFT_STEP_IDLE, dir_free, dir_read,
    merge_switch_impl, par_bytes, pass_limit, pick_merge_impl, pick_rewrite_impl, read_env, scope_merge_step_impl,
};
use crate::maint::merge::exec::merge_segments_simple;
use crate::maint::merge::orch::maint_roll_merge;
use crate::maint::ops::sift_rs_col_adopt_partitions;
use crate::maint::orch::{sift_rs_maint_merge_filter_snap, sift_rs_maint_merge_par_plan};
use crate::maint::pick_orch::RollStepC;
use crate::maint::scope_refill::scope_refill_ref;
use crate::maint::{
    MAINT_FORCE_BOUNDED, MAINT_PART_KB, MAINT_PASS_BYTES, MAINT_REDECIDED, maint_after_build, maint_merge_workers,
};
use core::ffi::c_int;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::externs::GetCurrentTimestamp;
use sift_pg_base::zero::FromZeros;
fn maint_merge_next_ref(index: &HostRel, force: bool, goal: c_int) -> Result<c_int, SiftError> {
    loop {
        let sc = merge::begin_step()?;
        let _step_cx = unsafe { PgMemCtx::from_owned(sc.context.cast::<HostMemCtx>()) };
        let _step_guard = sc.guard;
        let (again, res) = unsafe {
            sift_rs_col_adopt_partitions(index)?;
            let env = read_env(index)?;
            let (snap, segs, mut nsegs, _) = dir_read(index, false)?;
            let mut sel = vec![SiftSegEntry::default(); nsegs.max(1) as usize];
            let (mut cut, mut paced) = (false, false);
            let mut rs: RollStepC = FromZeros::new_zeroed();
            let (nimm, kept) =
                sift_rs_maint_merge_filter_snap(sift_pg_base::guard::opt_slice_mut(segs, nsegs.max(0) as usize), force);
            nsegs = kept;
            (*snap.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs = nsegs;
            let mut n = if goal == MERGE_GOAL_REWRITE {
                let snap_ref = sift_pg_base::pg::borrow::PgRef::from_raw(snap.cast())
                    .ok_or_else(|| SiftError::invariant("missing dir snapshot"))?;
                pick_rewrite_impl(
                    index,
                    snap_ref,
                    opt_slice(segs, nsegs.max(0) as usize),
                    &env,
                    &mut sel,
                    &mut cut,
                    &mut paced,
                    &mut rs,
                )?
            } else {
                let snap_ref = sift_pg_base::pg::borrow::PgRef::from_raw(snap.cast())
                    .ok_or_else(|| SiftError::invariant("missing dir snapshot"))?;
                pick_merge_impl(index, snap_ref, opt_slice(segs, nsegs.max(0) as usize), force, &env, &mut sel)?
            };
            let bounded = goal != MERGE_GOAL_REWRITE && MAINT_FORCE_BOUNDED.load(Ordering::Relaxed);
            if paced && n > 0 {
                let b: u64 = sel[..(n as usize)].iter().map(|e| e.bytes).sum();
                let cur_pb = MAINT_PASS_BYTES.load(Ordering::Relaxed);
                if cur_pb >= pass_limit(&env) {
                    n = 0;
                } else {
                    MAINT_PASS_BYTES.store(cur_pb + b, Ordering::Relaxed);
                }
            }
            if goal != MERGE_GOAL_REWRITE {
                cut = MAINT_PART_KB.load(Ordering::Relaxed) > 0;
            }
            let all: Vec<SiftSegEntry> = opt_slice(segs, nsegs.max(0) as usize)
                .iter()
                .copied()
                .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
                .collect();
            let mut skip_busy = false;
            if n > 0
                && goal == MERGE_GOAL_REWRITE
                && !maint_after_build.load(Ordering::Relaxed)
                && !MAINT_REDECIDED.load(Ordering::Relaxed)
            {
                if merge::redecide(index, true)? {
                    skip_busy = true;
                } else {
                    MAINT_REDECIDED.store(true, Ordering::Relaxed);
                    merge::redecide(index, false)?;
                }
            }
            dir_free(sift_pg_base::pg::borrow::PgRef::from_raw(snap.cast()));
            let (mut again, mut res) = (false, SIFT_STEP_IDLE);
            if !skip_busy {
                if n > 0 {
                    let keyed = if rs.on {
                        rs.first && merge::auto_keys(index, &all)?
                    } else {
                        n == nimm && merge::auto_keys(index, &sel[..n as usize])?
                    };
                    if goal != MERGE_GOAL_REWRITE && n == nimm && !maint_after_build.load(Ordering::Relaxed) {
                        merge::redecide(index, false)?;
                    }
                    if rs.on {
                        let mut out = vec![SiftSegEntry::default(); (rs.parts.max(0) as usize) + ROLL_PIECES + 2];
                        let start = GetCurrentTimestamp();
                        let (nout, nlow, nwin) = maint_roll_merge(index, &sel[..(n as usize)], &rs, &mut out)?;
                        let lo0 = if rs.win.has_lo { Some(&rs.win.lo) } else { None };
                        merge_switch_impl(
                            index,
                            &sel[..n as usize],
                            &out[..nout.max(0) as usize],
                            start,
                            nlow,
                            nwin,
                            lo0,
                            None,
                        )?;
                    } else {
                        let mut did_par = false;
                        let after_b = maint_after_build.load(Ordering::Relaxed);
                        let wk = if after_b { maint_merge_workers.load(Ordering::Relaxed) } else { env.max_par_maint };
                        if wk > 0 && !env.in_parallel && n >= 2 && (cut || !after_b) && env.is_index && env.key_cut {
                            let (mut wk2, mut ns): (c_int, c_int) = (0, 0);
                            let pkb = MAINT_PART_KB.load(Ordering::Relaxed) as u64;
                            if sift_rs_maint_merge_par_plan(
                                &sel[..(n.max(0) as usize)],
                                cut,
                                wk,
                                after_b,
                                pkb,
                                par_bytes(),
                                SIFT_DIR_WIDE_MAX as u64,
                                SIFT_CPOINT_BUILD_ROWS,
                                &mut wk2,
                                &mut ns,
                            ) {
                                let pc = merge::parallel_merge(
                                    index,
                                    &sel[..n as usize],
                                    i64::from(wk2),
                                    i64::from(ns),
                                    cut && n == nimm,
                                )?;
                                did_par = pc.merged;
                                if pc.recorded {
                                    maint_merge_workers.store(0, Ordering::Relaxed);
                                    #[cfg(feature = "testing")]
                                    crate::build::SIFT_TEST_COL_MERGE_SLICES.store(ns, Ordering::Relaxed);
                                }
                            }
                        }
                        if !did_par {
                            let pkb = MAINT_PART_KB.load(Ordering::Relaxed) as u64;
                            let _ = merge_segments_simple(
                                index,
                                &sel[..n.max(0) as usize],
                                if cut { pkb * 1024 } else { 0 },
                            )?;
                        }
                    }
                    if keyed {
                        merge::report_keys(index)?;
                    }
                }
                if n > 0 && bounded {
                    (again, res) = (true, SIFT_STEP_DONE);
                } else if !env.is_index || env.nscope == 0 {
                    res = if n > 0 { SIFT_STEP_DONE } else { SIFT_STEP_IDLE };
                } else if n > 0 {
                    if force {
                        let _ = scope_merge_step_impl(index, true)?;
                    }
                    res = SIFT_STEP_DONE;
                } else {
                    let did_refill =
                        goal == MERGE_GOAL_REWRITE && merge::refill_due(index)? && scope_refill_ref(index, false)?;
                    res = if did_refill
                        || scope_merge_step_impl(index, force || maint_after_build.load(Ordering::Relaxed))?
                    {
                        SIFT_STEP_DONE
                    } else {
                        SIFT_STEP_IDLE
                    };
                }
            }
            (again, res)
        };
        if !again {
            return Ok(res);
        }
    }
}
pub fn sift_rs_maint_merge_next(index: &HostRel, force: bool, goal: c_int) -> Result<c_int, SiftError> {
    maint_merge_next_ref(index, force, goal)
}
pub fn sift_rs_maint_scope_merge_step(index: &HostRel, force: bool) -> Result<bool, SiftError> {
    scope_merge_step_impl(index, force)
}
