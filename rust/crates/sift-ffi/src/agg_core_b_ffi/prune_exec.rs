//! Direct Rust implementations replacing `src/host_pg/agg_exec_prune.c`:
//! `sift_agg_part_prune_{plan,exec,pack,unpack,packed,at_start,start_share}`.
//!
//! All partition-pruning orchestration, loops, array element iteration, and
//! recursive `match_level` traversal execute in Rust; pure outcome/share math
//! delegates to `sift_planner::r3_plan_core::part_prune_outcome` and
//! `sift_cost::r3_plan_cost::part_prune_start_share`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_cost::r3_plan_cost::part_prune_start_share;
use sift_host::SiftError;
use sift_planner::r3_plan_core::part_prune_outcome;

use crate::c_host::sift_host_check_interrupts;
use crate::guard::host_try;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use super::{
    SiftCoreBArgs, cb_prune, pg_bms_count, pg_bms_next, pg_list_len, pg_list_nth, pg_run_void,
};

const EXEC_FLAG_EXPLAIN_ONLY: c_int = 0x0001;
const EXEC_FLAG_EXPLAIN_GENERIC: c_int = 0x0002;
const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
const SAGG_J_RIGHT_EQUI: u32 = 6;
const SAGG_J_FULL_EQUI: u32 = 7;

// `sift_cb_prune_op` flat PG leaf opcodes
pub(crate) const PRUNE_OP_PLAN_INIT: u32 = 1;
pub(crate) const PRUNE_OP_PLAN_QUAL_REWRITE: u32 = 2;
pub(crate) const PRUNE_OP_MAKE_PRUNEINFO: u32 = 3;
pub(crate) const PRUNE_OP_FINISH_PRUNE_REL: u32 = 4;
pub(crate) const PRUNE_OP_PLAN_OPT_NEXT: u32 = 5;
pub(crate) const PRUNE_OP_PLAN_OPT_APPEND: u32 = 6;
pub(crate) const PRUNE_OP_KEEP_CAN_RUN: u32 = 7;
pub(crate) const PRUNE_OP_KEEP_BEGIN: u32 = 8;
pub(crate) const PRUNE_OP_KEEP_OPEN_LEVELS: u32 = 9;
pub(crate) const PRUNE_OP_KEEP_INIT_LEVEL: u32 = 10;
pub(crate) const PRUNE_OP_KEEP_MATCH_STEP: u32 = 11;
pub(crate) const PRUNE_OP_KEEP_ARRAY_PREP: u32 = 12;
pub(crate) const PRUNE_OP_KEEP_END: u32 = 13;
pub(crate) const PRUNE_OP_OPT_LIST_LEN: u32 = 14;
pub(crate) const PRUNE_OP_OPT_EVAL: u32 = 15;
pub(crate) const PRUNE_OP_BMS_OP: u32 = 16;
pub(crate) const PRUNE_OP_EXEC_COMPACT: u32 = 17;
pub(crate) const PRUNE_OP_PACK: u32 = 18;
pub(crate) const PRUNE_OP_UNPACK: u32 = 19;
pub(crate) const PRUNE_OP_AT_START: u32 = 20;
pub(crate) const PRUNE_OP_START_SHARE_INFO: u32 = 21;

#[inline]
const fn star_preserves_dim(mode: u32) -> bool {
    mode == SAGG_J_RIGHT_EQUI || mode == SAGG_J_FULL_EQUI
}

fn bms_is_empty(bms: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_bms_count(bms)? == 0)
}

fn bms_intersect(a_bms: *mut c_void, b_bms: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = SiftCoreBArgs {
        p0: a_bms,
        p1: b_bms,
        ..SiftCoreBArgs::default()
    };
    cb_prune(PRUNE_OP_BMS_OP, &mut a)?;
    Ok(a.p0)
}

unsafe fn plan_prune_unit_rs(
    root: *mut c_void,
    parent: *mut c_void,
    subpaths: *mut c_void,
    quals: *mut c_void,
) -> Result<(bool, *mut c_void, *mut c_void, *mut c_void), SiftError> {
    let nq = pg_list_len(quals)?;

    let mut array = ptr::null_mut();
    let mut q_list = ptr::null_mut();
    for idx in 0..nq {
        let mut rw = SiftCoreBArgs {
            p0: root,
            p1: parent,
            p2: quals,
            p3: q_list,
            p4: array,
            i0: idx as i64,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_PLAN_QUAL_REWRITE, &mut rw)?;
        q_list = rw.p3;
        array = rw.p4;
    }

    let mut mp = SiftCoreBArgs {
        p0: root,
        p1: parent,
        p2: subpaths,
        p3: q_list,
        ..SiftCoreBArgs::default()
    };
    cb_prune(PRUNE_OP_MAKE_PRUNEINFO, &mut mp)?;
    // p0 = prune, i0 = n_levels
    let prune = mp.p0;
    if prune.is_null() {
        return Ok((false, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()));
    }
    let n_levels = mp.i0.max(0) as usize;
    let mut rels = ptr::null_mut();
    let mut used_array = ptr::null_mut();
    let mut has_initial = false;
    for l_idx in 0..n_levels {
        let mut fr = SiftCoreBArgs {
            p0: root,
            p1: prune,
            p2: rels,
            p3: array,
            i0: l_idx as i64,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_FINISH_PRUNE_REL, &mut fr)?;
        rels = fr.p2;
        if fr.b0 {
            used_array = array;
        }
        has_initial |= fr.b1;
    }
    Ok((has_initial, prune, rels, used_array))
}

/// Plans partition pruning for `parent`/`leaves` into `spec` (`sift_agg_part_prune_plan`).
///
/// # Safety
/// `root`, `parent`, `leaves`, and `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_plan(
    root: *mut c_void,
    parent: *mut c_void,
    leaves: *mut c_void,
    spec: *mut CSiftAggSpec,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut init = SiftCoreBArgs {
            p0: root,
            p1: parent,
            p2: leaves,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_PLAN_INIT, &mut init)?;
        if !init.b0 {
            return Ok(());
        }
        let quals = init.p0;
        let subpaths = init.p1;
        let ordered = init.p2;
        let n_ord = init.i0.max(0) as usize;

        let (_, prune, rels, arr) = plan_prune_unit_rs(root, parent, subpaths, quals)?;
        let sp = &mut *spec;
        sp.prune = prune;
        sp.prune_rels = rels;
        sp.prune_array = arr;

        for idx in 0..n_ord {
            let mut opt = SiftCoreBArgs {
                p0: root,
                p1: ordered,
                i0: idx as i64,
                ..SiftCoreBArgs::default()
            };
            cb_prune(PRUNE_OP_PLAN_OPT_NEXT, &mut opt)?;
            if opt.i0 == 1 {
                break;
            }
            if opt.i0 != 2 {
                continue;
            }
            let (has_init, opt_prune, opt_rels, opt_arr) =
                plan_prune_unit_rs(root, parent, subpaths, opt.p1)?;
            if has_init {
                let mut app = SiftCoreBArgs {
                    p0: sp.prune_opt,
                    p1: opt.p0,
                    p2: opt_prune,
                    p3: opt_rels,
                    p4: opt_arr,
                    ..SiftCoreBArgs::default()
                };
                cb_prune(PRUNE_OP_PLAN_OPT_APPEND, &mut app)?;
                sp.prune_opt = app.p0;
            }
        }
        Ok(())
    });
}

unsafe fn part_prune_keep_unit(
    nparts: c_int,
    prune: *mut c_void,
    prune_rels: *mut c_void,
    prune_array: *mut c_void,
    ps: *mut c_void,
    eflags: c_int,
) -> Result<Option<*mut c_void>, SiftError> {
    if prune.is_null() || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
        return Ok(None);
    }
    if (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 && !prune_array.is_null() {
        let mut chk = SiftCoreBArgs {
            p0: prune_array,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_KEEP_CAN_RUN, &mut chk)?;
        if !chk.b0 {
            return Ok(None);
        }
    }
    let mut bg = SiftCoreBArgs {
        p0: prune,
        p1: prune_array,
        p2: ps,
        ..SiftCoreBArgs::default()
    };
    cb_prune(PRUNE_OP_KEEP_BEGIN, &mut bg)?;
    // p0 = keep_ctx, i0 = n_groups, i1 = arr_len, b0 = has_slot
    let kctx = bg.p0;
    let n_groups = bg.i0.max(0) as usize;
    let arr_len = bg.i1.max(0) as usize;
    let has_slot = bg.b0;

    let run_res: Result<*mut c_void, SiftError> = (|| {
        let mut rel_idx: usize = 0;
        for g_idx in 0..n_groups {
            let mut ol = SiftCoreBArgs {
                p0: kctx,
                p1: prune,
                p2: prune_rels,
                p3: ps,
                i0: g_idx as i64,
                i1: rel_idx as i64,
                ..SiftCoreBArgs::default()
            };
            cb_prune(PRUNE_OP_KEEP_OPEN_LEVELS, &mut ol)?;
            // p0 = lv, i0 = nlv, i1 = next_rel_idx, u0 = keep_count
            let lv = ol.p0;
            let nlv = ol.i0.max(0) as usize;
            rel_idx = ol.i1.max(0) as usize;
            if (ol.u0 as c_int) >= nparts {
                continue;
            }
            for j in 0..nlv {
                let mut il = SiftCoreBArgs {
                    p0: kctx,
                    p1: lv,
                    p2: ps,
                    i0: j as i64,
                    b0: !prune_array.is_null(),
                    ..SiftCoreBArgs::default()
                };
                cb_prune(PRUNE_OP_KEEP_INIT_LEVEL, &mut il)?;
            }
            if prune_array.is_null() {
                let mut ms = SiftCoreBArgs {
                    p0: kctx,
                    p1: lv,
                    b0: false,
                    ..SiftCoreBArgs::default()
                };
                cb_prune(PRUNE_OP_KEEP_MATCH_STEP, &mut ms)?;
            } else if has_slot {
                for i in 0..arr_len {
                    host_try(|e| unsafe { sift_host_check_interrupts(e) })?;
                    let mut ap = SiftCoreBArgs {
                        p0: kctx,
                        p1: lv,
                        p2: ps,
                        i0: i as i64,
                        i1: nlv as i64,
                        ..SiftCoreBArgs::default()
                    };
                    cb_prune(PRUNE_OP_KEEP_ARRAY_PREP, &mut ap)?;
                    if !ap.b0 {
                        continue;
                    }
                    let mut ms = SiftCoreBArgs {
                        p0: kctx,
                        p1: lv,
                        p2: ps,
                        b0: true,
                        ..SiftCoreBArgs::default()
                    };
                    cb_prune(PRUNE_OP_KEEP_MATCH_STEP, &mut ms)?;
                    if (ms.u0 as c_int) >= nparts {
                        break;
                    }
                }
            }
        }
        let mut end_a = SiftCoreBArgs {
            p0: kctx,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_KEEP_END, &mut end_a)?;
        Ok(end_a.p0)
    })();

    match run_res {
        Ok(kept) => Ok(Some(kept)),
        Err(e) => {
            let mut end_a = SiftCoreBArgs {
                p0: kctx,
                b0: false,
                ..SiftCoreBArgs::default()
            };
            let _ = cb_prune(PRUNE_OP_KEEP_END, &mut end_a);
            Err(e)
        }
    }
}

unsafe fn part_prune_keep_all_rs(
    nparts: c_int,
    prune: *mut c_void,
    prune_rels: *mut c_void,
    prune_array: *mut c_void,
    prune_opt: *mut c_void,
    ps: *mut c_void,
    eflags: c_int,
) -> Result<Option<*mut c_void>, SiftError> {
    if (prune.is_null() && prune_opt.is_null()) || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
        return Ok(None);
    }
    let mut keep = ptr::null_mut();
    let mut ran = false;
    if let Some(k) =
        unsafe { part_prune_keep_unit(nparts, prune, prune_rels, prune_array, ps, eflags)? }
    {
        keep = k;
        ran = true;
    }
    if !prune_opt.is_null() {
        let nopt = pg_list_len(prune_opt)?;
        for idx in 0..nopt {
            if ran && bms_is_empty(keep)? {
                break;
            }
            let mut ev = SiftCoreBArgs {
                p0: prune_opt,
                p1: ps,
                i0: idx as i64,
                ..SiftCoreBArgs::default()
            };
            cb_prune(PRUNE_OP_OPT_EVAL, &mut ev)?;
            if !ev.b0 {
                continue;
            }
            if let Some(ok) =
                unsafe { part_prune_keep_unit(nparts, ev.p0, ev.p1, ev.p2, ps, eflags)? }
            {
                keep = if ran { bms_intersect(keep, ok)? } else { ok };
                ran = true;
            }
        }
    }
    Ok(ran.then_some(keep))
}

/// Prunes partitions in `spec` at executor startup (`sift_agg_part_prune_exec`).
///
/// # Safety
/// `spec` and `ps` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_exec(
    spec: *mut CSiftAggSpec,
    ps: *mut c_void,
    eflags: c_int,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let sp = &mut *spec;
        let Some(keep) = part_prune_keep_all_rs(
            sp.nparts,
            sp.prune,
            sp.prune_rels,
            sp.prune_array,
            sp.prune_opt,
            ps,
            eflags,
        )?
        else {
            return Ok(());
        };
        let mut preserves = false;
        if !sp.ext.is_null() {
            let ext = &*sp.ext;
            for d in 0..(ext.ndims.max(0) as usize) {
                preserves |= star_preserves_dim(ext.dim[d].mode);
            }
        }
        let kept_cnt = pg_bms_count(keep)?;
        let (parts_none, eff_kept, removed) = part_prune_outcome(kept_cnt, sp.nparts, preserves);
        sp.parts_none = parts_none;
        let ncols = sp.part_ncols.max(0) as usize;
        if kept_cnt == 0 {
            // Single surviving dummy slot 0 already at index 0.
        } else {
            let mut n = 0usize;
            let mut k = pg_bms_next(keep, -1)?;
            while k >= 0 {
                let ku = k as usize;
                *sp.part_index.add(n) = *sp.part_index.add(ku);
                *sp.part_is_table.add(n) = *sp.part_is_table.add(ku);
                if ncols > 0 {
                    ptr::copy(
                        sp.part_attno.add(ku * ncols),
                        sp.part_attno.add(n * ncols),
                        ncols,
                    );
                }
                n += 1;
                k = pg_bms_next(keep, k)?;
            }
        }
        sp.parts_removed = removed;
        sp.nparts = eff_kept;
        Ok(())
    });
}

/// Packs partition pruning lists from `s` (`sift_agg_part_prune_pack`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_pack(s: *const CSiftAggSpec) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let sp = &*s;
        if sp.prune.is_null() && sp.prune_opt.is_null() {
            return Ok(());
        }
        let mut a = SiftCoreBArgs {
            p0: sp.prune,
            p1: sp.prune_rels,
            p2: sp.prune_array,
            p3: sp.prune_opt,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_PACK, &mut a)?;
        out = a.p0;
        Ok(())
    });
    out
}

/// Unpacks partition pruning lists into `s` (`sift_agg_part_prune_unpack`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_unpack(p: *mut c_void, s: *mut CSiftAggSpec) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let sp = &mut *s;
        if p.is_null() {
            sp.prune = ptr::null_mut();
            sp.prune_rels = ptr::null_mut();
            sp.prune_array = ptr::null_mut();
            sp.prune_opt = ptr::null_mut();
            return Ok(());
        }
        let len = pg_list_len(p)?;
        sp.prune = pg_list_nth(p, 0)?;
        sp.prune_rels = pg_list_nth(p, 1)?;
        sp.prune_array = pg_list_nth(p, 2)?;
        sp.prune_opt = if len >= 4 {
            pg_list_nth(p, 3)?
        } else {
            ptr::null_mut()
        };
        Ok(())
    });
}

/// Runs partition pruning directly from a packed list (`sift_agg_part_prune_packed`).
///
/// # Safety
/// `ps` and `k` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_packed(
    p: *mut c_void,
    np: c_int,
    ps: *mut c_void,
    ef: c_int,
    k: *mut *mut c_void,
) -> bool {
    let mut ran = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let (pr, pr_rels, pr_arr, pr_opt) = if p.is_null() {
            (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } else {
            let len = pg_list_len(p)?;
            (
                pg_list_nth(p, 0)?,
                pg_list_nth(p, 1)?,
                pg_list_nth(p, 2)?,
                if len >= 4 {
                    pg_list_nth(p, 3)?
                } else {
                    ptr::null_mut()
                },
            )
        };
        if let Some(keep) = part_prune_keep_all_rs(np, pr, pr_rels, pr_arr, pr_opt, ps, ef)? {
            *k = keep;
            ran = true;
        }
        Ok(())
    });
    ran
}

/// Returns whether `spec` has startup partition pruning steps (`sift_agg_part_prune_at_start`).
///
/// # Safety
/// `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_at_start(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if sp.prune.is_null() {
        return false;
    }
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: sp.prune,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_AT_START, &mut a)?;
        ok = a.b0;
        Ok(())
    });
    ok
}

/// Estimates surviving partition share at scan startup (`sift_agg_part_prune_start_share`).
///
/// # Safety
/// `root` and `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_start_share(
    root: *mut c_void,
    spec: *const CSiftAggSpec,
    nparts: c_int,
) -> f64 {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if sp.prune.is_null() {
        return 1.0;
    }
    let mut share = 1.0;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: root,
            p1: sp.prune,
            p2: sp.prune_array,
            ..SiftCoreBArgs::default()
        };
        cb_prune(PRUNE_OP_START_SHARE_INFO, &mut a)?;
        share = if !a.b0 {
            1.0
        } else {
            part_prune_start_share(
                true,
                nparts,
                a.b1,
                !sp.prune_array.is_null(),
                a.d0,
                DEFAULT_INEQ_SEL,
            )
        };
        Ok(())
    });
    share
}
