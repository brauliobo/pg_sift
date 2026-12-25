//! Rust driver for `maint_merge_next`, `sift_col_merge_switch`, and `maint_scope_merge_step`,
//! split from `merge_driver.rs` to stay cleanly under the 1,000 LOC module limit.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip7_core_root::range::SiftBound;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_mcxt_switch, sift_host_pg_mcxt_delete};
use crate::r3_f1_bm_ffi::abi::{SIFT_CPOINT_BUILD_ROWS, SIFT_SEG_IMMUTABLE};
use crate::r3_f1_bm_ffi::maint::merge_driver::{
    MRG_OP_AUTO_KEYS, MRG_OP_DIR_FREE, MRG_OP_REDECIDE, MRG_OP_SCOPE_REFILL_DUE, MRG_OP_STEP_BEGIN,
    MRG_OP_TRY_PAR_MERGE, ROLL_PIECES, SIFT_DIR_WIDE_MAX, SIFT_GOAL_REWRITE, SIFT_STEP_DONE,
    SIFT_STEP_IDLE, dir_free, dir_read, merge_switch_impl, mrg_op, par_bytes, pass_limit,
    pick_merge_impl, pick_rewrite_impl, read_env, scope_merge_step_impl,
};
use crate::r3_f1_bm_ffi::maint::merge_exec::{merge_segments_simple, roll_write_rs_cb};
use crate::r3_f1_bm_ffi::maint::merge_orch::sift_rs_maint_roll_merge;
use crate::r3_f1_bm_ffi::maint::ops::sift_rs_col_adopt_partitions;
use crate::r3_f1_bm_ffi::maint::orch::{
    sift_rs_maint_merge_filter_snap, sift_rs_maint_merge_par_plan,
};
use crate::r3_f1_bm_ffi::maint::pick_orch::RollStepC;
use crate::r3_f1_bm_ffi::maint::scope_refill::scope_refill_rs;
use crate::r3_f1_bm_ffi::maint::{
    maint_after_build, maint_force_bounded, maint_merge_workers, maint_part_kb, maint_pass_bytes,
    maint_redecided,
};

/// Rust driver for `sift_col_merge_switch`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_merge_switch_idx(
    index: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    out_segs: *const SiftSegEntry,
    nout: c_int,
    start: i64,
    pf: c_int,
    pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; SIFT_BOUND_BYTES],
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        merge_switch_impl(index, in_segs, n, out_segs, nout, start, pf, pn, lo0, known)
    })
}

/// Rust driver for `maint_merge_next`.
///
/// # Safety
/// `index`, `out_res`, `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_merge_next(
    index: *mut c_void,
    force: bool,
    goal: c_int,
    out_res: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        loop {
            let mut sc = CpgCall::default();
            mrg_op(MRG_OP_STEP_BEGIN, &mut sc)?;
            let step_cx = sc.p[0].cast::<HostMemCtx>();
            let old_cx = sc.p[1].cast::<HostMemCtx>();
            let step_res = (|| -> Result<(bool, c_int), SiftError> {
                let mut adopted = false;
                host_try(|heb| unsafe { sift_rs_col_adopt_partitions(index, &mut adopted, heb) })?;
                let env = read_env(index)?;
                let (snap, segs, mut nsegs, _) = dir_read(index, false)?;
                let mut sel = vec![SiftSegEntry::default(); (nsegs.max(1)) as usize];
                let mut all = Vec::with_capacity(nsegs.max(0) as usize);
                let mut cut = false;
                let mut paced = false;
                let mut rs: RollStepC = unsafe { MaybeUninit::zeroed().assume_init() };
                let nimm = unsafe { sift_rs_maint_merge_filter_snap(segs, &mut nsegs, force) };
                let mut uc = CpgCall::default();
                uc.p[0] = snap;
                uc.i[0] = i64::from(nsegs);
                uc.b[0] = true;
                mrg_op(MRG_OP_DIR_FREE, &mut uc)?;
                let mut n = if goal == SIFT_GOAL_REWRITE {
                    pick_rewrite_impl(
                        index,
                        snap,
                        segs,
                        nsegs,
                        &env,
                        sel.as_mut_ptr(),
                        &mut cut,
                        &mut paced,
                        &mut rs,
                    )?
                } else {
                    pick_merge_impl(index, snap, segs, nsegs, force, &env, sel.as_mut_ptr())?
                };
                let bounded =
                    goal != SIFT_GOAL_REWRITE && maint_force_bounded.load(Ordering::Relaxed);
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
                if goal != SIFT_GOAL_REWRITE {
                    cut = maint_part_kb.load(Ordering::Relaxed) > 0;
                }
                for i in 0..(nsegs.max(0) as usize) {
                    let e = unsafe { *segs.add(i) };
                    if e.kind == SIFT_SEG_IMMUTABLE {
                        all.push(e);
                    }
                }
                let mut skip_busy = false;
                if n > 0
                    && goal == SIFT_GOAL_REWRITE
                    && !maint_after_build.load(Ordering::Relaxed)
                    && !maint_redecided.load(Ordering::Relaxed)
                {
                    let mut rc = CpgCall::default();
                    rc.p[0] = index;
                    rc.b[0] = true;
                    mrg_op(MRG_OP_REDECIDE, &mut rc)?;
                    if rc.b[0] {
                        skip_busy = true;
                    } else {
                        maint_redecided.store(true, Ordering::Relaxed);
                        let mut rc2 = CpgCall::default();
                        rc2.p[0] = index;
                        rc2.b[0] = false;
                        mrg_op(MRG_OP_REDECIDE, &mut rc2)?;
                    }
                }
                dir_free(snap);
                let mut again = false;
                let mut res = SIFT_STEP_IDLE;
                if !skip_busy {
                    if n > 0 {
                        let mut ak = CpgCall::default();
                        ak.p[0] = index;
                        if rs.on {
                            if rs.first {
                                ak.p[1] = all.as_mut_ptr().cast();
                                ak.i[0] = all.len() as i64;
                                ak.b[0] = false;
                                mrg_op(MRG_OP_AUTO_KEYS, &mut ak)?;
                            }
                        } else if n == nimm {
                            ak.p[1] = sel.as_mut_ptr().cast();
                            ak.i[0] = i64::from(n);
                            ak.b[0] = false;
                            mrg_op(MRG_OP_AUTO_KEYS, &mut ak)?;
                        }
                        let keyed = ak.b[0];
                        if goal != SIFT_GOAL_REWRITE
                            && n == nimm
                            && !maint_after_build.load(Ordering::Relaxed)
                        {
                            let mut rc = CpgCall::default();
                            rc.p[0] = index;
                            rc.b[0] = false;
                            mrg_op(MRG_OP_REDECIDE, &mut rc)?;
                        }
                        if rs.on {
                            let mut out = vec![
                                SiftSegEntry::default();
                                (rs.parts.max(0) as usize) + ROLL_PIECES + 2
                            ];
                            let (mut nout, mut nlow, mut nwin): (c_int, c_int, c_int) = (0, 0, 0);
                            let mut tc = CpgCall::default();
                            tc.b[0] = true;
                            mrg_op(MRG_OP_STEP_BEGIN, &mut tc)?;
                            let start = tc.i[0];
                            host_try(|heb| unsafe {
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
                                    heb,
                                )
                            })?;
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
                                        SIFT_DIR_WIDE_MAX,
                                        SIFT_CPOINT_BUILD_ROWS,
                                        &mut wk2,
                                        &mut ns,
                                    )
                                } {
                                    let mut pc = CpgCall::default();
                                    pc.p[0] = index;
                                    pc.p[1] = sel.as_mut_ptr().cast();
                                    pc.i[0] = i64::from(n);
                                    pc.i[1] = i64::from(wk2);
                                    pc.i[2] = i64::from(ns);
                                    pc.b[0] = cut && n == nimm;
                                    mrg_op(MRG_OP_TRY_PAR_MERGE, &mut pc)?;
                                    did_par = pc.b[0];
                                    if pc.b[1] {
                                        maint_merge_workers.store(0, Ordering::Relaxed);
                                        #[cfg(feature = "testing")]
                                        crate::r3_f1_bm_ffi::build::sift_test_col_merge_slices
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
                            let mut rk = CpgCall::default();
                            rk.p[0] = index;
                            rk.b[0] = true;
                            mrg_op(MRG_OP_AUTO_KEYS, &mut rk)?;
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
                        if goal == SIFT_GOAL_REWRITE {
                            let mut srd = CpgCall::default();
                            srd.p[0] = index;
                            mrg_op(MRG_OP_SCOPE_REFILL_DUE, &mut srd)?;
                            if srd.b[0] {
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
            let _ = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(step_cx, heb) });
            let (again, res) = step_res?;
            if !again {
                unsafe { *out_res = res };
                return Ok(());
            }
        }
    })
}

/// Rust driver for `maint_scope_merge_step`.
///
/// # Safety
/// `index`, `out_prog`, `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_merge_step(
    index: *mut c_void,
    force: bool,
    out_prog: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let p = scope_merge_step_impl(index, force)?;
        unsafe { *out_prog = p };
        Ok(())
    })
}
