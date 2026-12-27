//! Rust driver for `maint_merge_next`, `sift_col_merge_switch`, and `maint_scope_merge_step`,
//! split from `merge_driver.rs` to stay cleanly under the 1,000 LOC module limit.

use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_CPOINT_BUILD_ROWS, SIFT_SEG_IMMUTABLE};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mcxt_switch;
use crate::maint::merge::dispatch as merge;
use crate::maint::merge::driver::MERGE_GOAL_REWRITE;
use crate::maint::merge::driver::ROLL_PIECES;
use crate::maint::merge::driver::SIFT_DIR_WIDE_MAX;
use crate::maint::merge::driver::SIFT_STEP_DONE;
use crate::maint::merge::driver::SIFT_STEP_IDLE;
use crate::maint::merge::driver::dir_free;
use crate::maint::merge::driver::dir_read;
use crate::maint::merge::driver::merge_switch_impl;
use crate::maint::merge::driver::par_bytes;
use crate::maint::merge::driver::pass_limit;
use crate::maint::merge::driver::pick_merge_impl;
use crate::maint::merge::driver::pick_rewrite_impl;
use crate::maint::merge::driver::read_env;
use crate::maint::merge::driver::scope_merge_step_impl;
use crate::maint::merge::exec::merge_segments_simple;
use crate::maint::merge::exec::roll_write_rs_cb;
use crate::maint::merge::orch::sift_rs_maint_roll_merge;
use crate::maint::ops::sift_rs_col_adopt_partitions;
use crate::maint::orch::{sift_rs_maint_merge_filter_snap, sift_rs_maint_merge_par_plan};
use crate::maint::pick_orch::RollStepC;
use crate::maint::scope_refill::scope_refill_rs;
use crate::maint::{
    maint_after_build, maint_force_bounded, maint_merge_workers, maint_part_kb, maint_pass_bytes,
    maint_redecided,
};
use sift_pg_core::sys::root::range::SiftBound;

/// Rust driver for `sift_col_merge_switch`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_merge_switch_idx(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    out_segs: *const SiftSegEntry,
    nout: c_int,
    start: i64,
    pf: c_int,
    pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; SIFT_BOUND_BYTES],
) -> Result<(), sift_host::SiftError> {
    merge_switch_impl(index, in_segs, n, out_segs, nout, start, pf, pn, lo0, known)
}

/// Rust driver for `maint_merge_next`.
///
/// # Safety
/// `index`, `out_res` must be valid.
pub unsafe fn sift_rs_maint_merge_next(
    index: *mut HostRel,
    force: bool,
    goal: c_int,
    out_res: *mut c_int,
) -> Result<(), SiftError> {
    loop {
        let sc = merge::begin_step()?;
        let step_cx = sc.context.cast::<HostMemCtx>();
        let old_cx = sc.previous.cast::<HostMemCtx>();
        let step_res = (|| -> Result<(bool, c_int), SiftError> {
            sift_pg_base::guard::result_out(false, |output| unsafe {
                sift_rs_col_adopt_partitions(index, output)
            })?;
            let env = read_env(index)?;
            let (snap, segs, mut nsegs, _) = dir_read(index, false)?;
            let mut sel = vec![SiftSegEntry::default(); (nsegs.max(1)) as usize];
            let mut all = Vec::with_capacity(nsegs.max(0) as usize);
            let mut cut = false;
            let mut paced = false;
            let mut rs: RollStepC = unsafe { MaybeUninit::zeroed().assume_init() };
            let nimm = unsafe { sift_rs_maint_merge_filter_snap(segs, &mut nsegs, force) };
            unsafe { (*snap.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs = nsegs };
            let mut n = if goal == MERGE_GOAL_REWRITE {
                pick_rewrite_impl(
                    index,
                    snap.cast(),
                    segs,
                    nsegs,
                    &env,
                    sel.as_mut_ptr(),
                    &mut cut,
                    &mut paced,
                    &mut rs,
                )?
            } else {
                pick_merge_impl(
                    index,
                    snap.cast(),
                    segs,
                    nsegs,
                    force,
                    &env,
                    sel.as_mut_ptr(),
                )?
            };
            let bounded = goal != MERGE_GOAL_REWRITE && maint_force_bounded.load(Ordering::Relaxed);
            if paced && n > 0 {
                let mut b = 0u64;
                for e in &sel[..(n as usize)] {
                    b += e.bytes;
                }
                let cur_pb = maint_pass_bytes.load(Ordering::Relaxed);
                if cur_pb >= pass_limit(&env) {
                    n = 0;
                } else {
                    maint_pass_bytes.store(cur_pb + b, Ordering::Relaxed);
                }
            }
            if goal != MERGE_GOAL_REWRITE {
                cut = maint_part_kb.load(Ordering::Relaxed) > 0;
            }
            for &e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    all.push(e);
                }
            }
            let mut skip_busy = false;
            if n > 0
                && goal == MERGE_GOAL_REWRITE
                && !maint_after_build.load(Ordering::Relaxed)
                && !maint_redecided.load(Ordering::Relaxed)
            {
                let rc = merge::redecide(index, true)?;
                if rc {
                    skip_busy = true;
                } else {
                    maint_redecided.store(true, Ordering::Relaxed);

                    merge::redecide(index, false)?;
                }
            }
            dir_free(snap);
            let mut again = false;
            let mut res = SIFT_STEP_IDLE;
            if !skip_busy {
                if n > 0 {
                    let keyed = if rs.on {
                        rs.first
                            && merge::auto_keys(index, all.as_mut_ptr().cast(), all.len() as i64)?
                    } else {
                        n == nimm && merge::auto_keys(index, sel.as_mut_ptr().cast(), i64::from(n))?
                    };
                    if goal != MERGE_GOAL_REWRITE
                        && n == nimm
                        && !maint_after_build.load(Ordering::Relaxed)
                    {
                        merge::redecide(index, false)?;
                    }
                    if rs.on {
                        let mut out = vec![
                            SiftSegEntry::default();
                            (rs.parts.max(0) as usize) + ROLL_PIECES + 2
                        ];
                        let (mut nout, mut nlow, mut nwin): (c_int, c_int, c_int) = (0, 0, 0);
                        let start = unsafe { crate::col::pg_prim::sift_cpg_now_ts() };
                        unsafe {
                            sift_rs_maint_roll_merge(
                                index,
                                sel.as_ptr(),
                                n,
                                &rs,
                                roll_write_rs_cb,
                                out.as_mut_ptr(),
                                &mut nout,
                                &mut nlow,
                                &mut nwin,
                            )
                        }?;
                        let lo0 = if rs.win.has_lo {
                            &rs.win.lo as *const SiftBound
                        } else {
                            ptr::null()
                        };
                        merge_switch_impl(
                            index,
                            sel.as_ptr(),
                            n,
                            out.as_ptr(),
                            nout,
                            start,
                            nlow,
                            nwin,
                            lo0,
                            ptr::null(),
                        )?;
                    } else {
                        let mut did_par = false;
                        let after_b = maint_after_build.load(Ordering::Relaxed);
                        let wk = if after_b {
                            maint_merge_workers.load(Ordering::Relaxed)
                        } else {
                            env.max_par_maint
                        };
                        if wk > 0
                            && !env.in_parallel
                            && n >= 2
                            && (cut || !after_b)
                            && env.is_index
                            && env.key_cut
                        {
                            let (mut wk2, mut ns): (c_int, c_int) = (0, 0);
                            let pkb = maint_part_kb.load(Ordering::Relaxed) as u64;
                            if unsafe {
                                sift_rs_maint_merge_par_plan(
                                    sel.as_ptr(),
                                    n,
                                    cut,
                                    wk,
                                    after_b,
                                    pkb,
                                    par_bytes(),
                                    SIFT_DIR_WIDE_MAX as u64,
                                    SIFT_CPOINT_BUILD_ROWS,
                                    &mut wk2,
                                    &mut ns,
                                )
                            } {
                                let pc = merge::parallel_merge(
                                    index,
                                    sel.as_mut_ptr().cast(),
                                    i64::from(n),
                                    i64::from(wk2),
                                    i64::from(ns),
                                    cut && n == nimm,
                                )?;
                                did_par = pc.merged;
                                if pc.recorded {
                                    maint_merge_workers.store(0, Ordering::Relaxed);
                                    #[cfg(feature = "testing")]
                                    crate::build::sift_test_col_merge_slices
                                        .store(ns, Ordering::Relaxed);
                                }
                            }
                        }
                        if !did_par {
                            let pkb = maint_part_kb.load(Ordering::Relaxed) as u64;
                            let _ = merge_segments_simple(
                                index,
                                sel.as_ptr(),
                                n,
                                if cut { pkb * 1024 } else { 0 },
                            )?;
                        }
                    }
                    if keyed {
                        merge::report_keys(index)?;
                    }
                }
                if n > 0 && bounded {
                    again = true;
                    res = SIFT_STEP_DONE;
                } else if !env.is_index || env.nscope == 0 {
                    res = if n > 0 {
                        SIFT_STEP_DONE
                    } else {
                        SIFT_STEP_IDLE
                    };
                } else if n > 0 {
                    if force {
                        let _ = scope_merge_step_impl(index, true)?;
                    }
                    res = SIFT_STEP_DONE;
                } else {
                    let mut did_refill = false;
                    if goal == MERGE_GOAL_REWRITE {
                        let srd = merge::refill_due(index)?;
                        if srd {
                            did_refill = scope_refill_rs(index, false)?;
                        }
                    }
                    if did_refill {
                        res = SIFT_STEP_DONE;
                    } else {
                        let stepped = scope_merge_step_impl(
                            index,
                            force || maint_after_build.load(Ordering::Relaxed),
                        )?;
                        res = if stepped {
                            SIFT_STEP_DONE
                        } else {
                            SIFT_STEP_IDLE
                        };
                    }
                }
            }
            Ok((again, res))
        })();
        unsafe { sift_cpg_mcxt_switch(old_cx) };
        let _ = unsafe { host_mcxt_delete(step_cx) };
        let (again, res) = step_res?;
        if !again {
            unsafe { *out_res = res };
            return Ok(());
        }
    }
}

/// Rust driver for `maint_scope_merge_step`.
///
/// # Safety
/// `index`, `out_prog`, `eb` must be valid.
pub unsafe fn sift_rs_maint_scope_merge_step(
    index: *mut HostRel,
    force: bool,
    out_prog: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            let p = scope_merge_step_impl(index, force)?;
            *out_prog = p;
            Ok(())
        })
    }
}
