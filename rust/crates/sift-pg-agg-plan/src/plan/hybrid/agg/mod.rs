//! Full Rust execution driver for `Sift Hybrid Aggregate` (serial & parallel),
//! driven directly against `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

#[cfg(feature = "host-pg")]
pub mod dispatch;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::hybrid_scan::{
    INVALID_BLOCK_NUMBER, SIFT_OFFMASK_WORDS, hybrid_par_chunk_budget, hybrid_par_morsel_blocks,
    hybrid_par_plan_units,
};

use crate::guard::opt_slice;
use crate::hooks::pg_op;
use crate::hooks::sift_agg_group_mode;
use crate::plan::par::coord::sift_agg_par_strategy_name;
use crate::plan::s1::host::{S1Io, s1_ast_6, s1_exec, s1_exec_6, s1_exec_q};

use crate::plan::hybrid::bitmask::{
    CHybridParHdr, hybrid_par_hdr_init_core, hybrid_par_hdr_publish_core,
    hybrid_par_hdr_totals_core,
};
use crate::plan::hybrid::exec::{
    check_interrupts, hyb_fold_sink_impl, hyb_par_iter_hit_impl, hyb_point_fold_loop_impl,
    setup_point_cols,
};
use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::state::{
    CSiftAggFoldCol, CSiftHybridStats, INVALID_DSA_POINTER, RustHybPar, RustHybState,
    SIFT_HYB_ADAPTIVE, SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_HYB_HOST_TABLE,
    SIFT_HYB_OR, hyb_explain_bool, hyb_explain_int, hyb_explain_text, hyb_matches_ptr,
    hyb_or_taken_max, hyb_plan_recheck_needed, hyb_pm_ptr, hyb_run_stats, hyb_shell_ptrs,
    hyb_start_or_tail, hyb_state_ptr,
};
use crate::plan::hybrid::store::{
    hybrid_bind, hybrid_bind_candidates, hybrid_close, hybrid_explain_strategy, hybrid_finish,
    hybrid_open_visibility, hybrid_runtime_route,
};

use crate::plan::consts::PAGES_PER_SUPERBLOCK as SIFT_SB_PAGES;
use crate::plan::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES;
use crate::plan::consts::SIFT_TIDB_POINT_MAX;
const SIFT_HYB_PAR_MAGIC: u32 = 0x5348_5041;

/* ---- Hybrid Aggregate ---- */

fn agg_fold_begin(
    sh: u64,
    ops: u64,
    spec: u64,
    group: u64,
    heap: u64,
    store_index: u64,
) -> Result<[u64; 4], SiftError> {
    let mut fio = S1Io {
        a: [sh, ops, 0, spec, group, heap],
        i: [22, 0, store_index as i64, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut fio)?;
    Ok(fio.out)
}

fn hyb_run_point_fold(sh: u64, ptr: *mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (has_rank, has_mit, p3) = (
            (*ptr).rank != 0,
            !(*hyb_matches_ptr(ptr)).it.is_null(),
            (*ptr).plan,
        );
        if !has_rank && !has_mit {
            let rk = s1_exec_6(50, [sh, p3, 0, 2, 0, 0], 11, 0)?[0];
            (*ptr).rank = rk;
        }
        hyb_point_fold_loop_impl(sh, ptr, false)?;
        (*ptr).point_rows = true;
        Ok(())
    }
}

fn fold_rows(sh: u64, ptr: *mut RustHybState, cols_p: u64, ncols: usize) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (_, p) = hyb_shell_ptrs(sh)?;
        let wm_kb = p[19] as i64;
        let (dir, reads_score, exact_quals, res_st, ex_st, hints_exact) = {
            let st = &*ptr;
            (
                st.dir,
                st.reads_score,
                st.exact_quals,
                st.residual_state,
                st.exists_state,
                st.hints_exact,
            )
        };
        let (host, is_table, or_col_empty, heap, text_index, plan, cxt) = {
            let st = &*ptr;
            (
                st.host,
                st.is_table,
                st.or_col_empty,
                st.heap,
                st.text_index,
                st.plan,
                st.cxt,
            )
        };
        let recheck_all = !(exact_quals && res_st == 0 && (ex_st == 0 || hints_exact));
        if dir == SIFT_HYB_OR {
            if !setup_point_cols(sh, ptr, cols_p, ncols)? {
                return Err(SiftError::InvalidParam {
                msg: "sift: an OR folded into groups reads columns of the types the heap rows are folded from".into(),
            });
            }
            let _ = s1_exec_6(
                50,
                [
                    sh,
                    7,
                    u64::from(host),
                    u64::from(is_table),
                    u64::from(exact_quals),
                    0,
                ],
                28,
                0,
            )?;
            let dv = s1_exec_6(50, [sh, 13, plan, 0, 0, 0], 29, 0)?[0];
            let _ = s1_exec_6(50, [sh, 10, heap, text_index, dv, 0], 28, 0)?;

            (*ptr).recheck_all = recheck_all;
            (*ptr).scan_columns = true;
            (*ptr).or_taken_max = hyb_or_taken_max(wm_kb);
            (*ptr).or_taken.clear();
            (*ptr).vis_open = true;

            hyb_start_or_tail(sh, ptr, or_col_empty, true)?;
            hyb_point_fold_loop_impl(sh, ptr, true)?;
            let agg_it = {
                (*ptr).point_rows = true;
                let it = (*ptr).agg_it;
                (*ptr).agg_it = 0;
                it
            };
            if agg_it != 0 {
                let _ = s1_exec_6(50, [sh, 15, agg_it, 0, 0, 0], 29, 0)?;
            }
            return Ok(());
        }
        if !hybrid_runtime_route(sh, true)? {
            return Ok(());
        }
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let _ = s1_exec_6(
            50,
            [
                sh,
                7,
                u64::from(host),
                u64::from(is_table),
                u64::from(exact_quals),
                0,
            ],
            28,
            0,
        )?;
        let run = s1_exec_6(
            50,
            [sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 1, 0],
            13,
            0,
        )?[0];
        let (cur_dir, plan2) = {
            (*ptr).recheck_all = recheck_all;
            (*ptr).run = run;
            ((*ptr).dir, (*ptr).plan)
        };
        let plan_docs = crate::plan::hybrid::state::hyb_plan_docs(sh, plan2)?;
        let pc_ok = setup_point_cols(sh, ptr, cols_p, ncols)?;
        if cur_dir == SIFT_HYB_COL_TO_BM25 {
            let a_run = s1_exec_6(
                50,
                [sh, cxt, u64::from(SIFT_HYB_COL_TO_BM25), budget, 0, 0],
                13,
                0,
            )?[0];
            let ar = s1_exec_6(50, [sh, a_run, 0, 0, 0, 0], 14, 0)?;
            let cand = ar[0];
            let is_empty = (ar[1] & 1) != 0;
            let is_point = (ar[1] & 2) != 0;
            if !is_empty {
                hybrid_bind_candidates(sh, cand, reads_score)?;
                hybrid_open_visibility(sh)?;
                if pc_ok && is_point {
                    hyb_run_point_fold(sh, ptr)?;
                } else if reads_score {
                    let p3 = (*ptr).plan;
                    let rk = s1_exec_6(50, [sh, p3, 0, 1, 0, 0], 11, 0)?[0];
                    (*ptr).rank = rk;
                    let _ = s1_exec_6(50, [sh, run, 3, 0, 1, 0], 15, 0)?;
                } else {
                    let _ = s1_exec_6(50, [sh, run, 3, 1, 0, 0], 15, 0)?;
                }
            }
            hybrid_finish(sh)?;
            let ast = hyb_run_stats(sh, a_run)?;
            (*ptr).a_stats = ast;
            let _ = s1_exec_6(50, [sh, 11, a_run, 0, 0, 0], 29, 0)?;
            return Ok(());
        }
        hybrid_open_visibility(sh)?;
        if pc_ok && plan_docs <= SIFT_TIDB_POINT_MAX {
            hyb_run_point_fold(sh, ptr)?;
        } else if reads_score || hyb_plan_recheck_needed(plan2) {
            let rk = s1_exec_6(50, [sh, plan2, 0, 1, 0, 0], 11, 0)?[0];
            (*ptr).rank = rk;
            let _ = s1_exec_6(50, [sh, run, 3, 0, u64::from(reads_score), 0], 15, 0)?;
        } else {
            let it = s1_exec_6(50, [sh, plan2, 0, 0, 0, 0], 12, 0)?[0];
            (*ptr).agg_it = it;
            let _ = s1_exec_6(50, [sh, run, 4, 0, 0, 0], 15, 0)?;
            let _ = s1_exec_6(50, [sh, 15, it, 0, 0, 0], 29, 0)?;
            (*ptr).agg_it = 0;
        }
        Ok(())
    }
}

fn agg_par_publish(sh: u64, ptr: *mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: short-lived check.
    let (hdr, run, stats, gs, gsk) = unsafe {
        let Some(par) = (*ptr).agg_par.as_mut() else {
            return Ok(());
        };
        if par.hdr.is_null() || par.published {
            return Ok(());
        }
        par.published = true;
        (
            par.hdr,
            (*ptr).run,
            (*ptr).stats,
            (*ptr).granules_seen,
            (*ptr).granules_skipped,
        )
    };
    let rs = if run != 0 {
        hyb_run_stats(sh, run)?
    } else {
        stats
    };
    let fs = s1_exec_6(50, [sh, 4, 0, 0, 0, 0], 28, 0)?;
    let is_worker = s1_exec_6(50, [sh, 3, 0, 0, 0, 0], 28, 0)?[1] != 0;
    // SAFETY: `hdr` is a valid aligned `CHybridParHdr *`.
    unsafe {
        hybrid_par_hdr_publish_core(
            hdr,
            rs.chunks,
            rs.bridge_tids,
            gs,
            gsk,
            fs[0],
            fs[1],
            is_worker,
        );
    }
    Ok(())
}

fn agg_par_shutdown(sh: u64, ptr: *mut RustHybState, is_rescan: bool) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (has_par, run, agg_hdr, hdr, have_total, dir_dp, dir_buf) = {
            let Some(par) = (*ptr).agg_par.as_ref() else {
                return Ok(());
            };
            (
                true,
                par.run,
                par.agg_hdr,
                par.hdr,
                par.have_total,
                par.dir_dp,
                par.dir_buf,
            )
        };
        if !has_par {
            return Ok(());
        }
        let end_res = s1_exec_6(50, [sh, 3, run, agg_hdr, 0, 0], 28, 0)?;
        let escalated = end_res[0] != 0;
        let is_worker = end_res[1] != 0;
        {
            if let Some(par) = (*ptr).agg_par.as_mut() {
                par.run = 0;
                if is_rescan {
                    par.published = false;
                    par.have_total = false;
                    return Ok(());
                }
                if !hdr.is_null() && !have_total {
                    hybrid_par_hdr_totals_core(hdr, &mut par.totals);
                    if agg_hdr != 0 {
                        par.escalated = escalated;
                    }
                    par.have_total = true;
                    par.hdr = ptr::null_mut();
                    par.agg_hdr = 0;
                }
            }
        }
        if !is_worker {
            if dir_dp != INVALID_DSA_POINTER {
                let _ = s1_exec_6(50, [sh, 1, dir_dp, 0, 0, 0], 25, 0)?;
            }
            if dir_buf != 0 {
                let _ = s1_exec_q(1, dir_buf, 0, 0, 0, 9)?;
            }
            {
                if let Some(par) = (*ptr).agg_par.as_mut() {
                    par.dir_dp = INVALID_DSA_POINTER;
                    par.dir_buf = 0;
                    par.dir_len = 0;
                }
                (*ptr).shared_dir = 0;
            }
        }
        Ok(())
    }
}

fn agg_par_init_or_reinit(
    sh: u64,
    ptr: *mut RustHybState,
    pcxt: u64,
    chunk: u64,
    reinit: bool,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (heap, text_index, mcx, prev_run, prev_dp, prev_buf) = {
            let par = (*ptr)
                .agg_par
                .as_ref()
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: "sift: missing parallel agg state".into(),
                })?;
            (
                (*ptr).heap,
                (*ptr).text_index,
                par.mcx,
                par.run,
                par.dir_dp,
                par.dir_buf,
            )
        };
        if reinit {
            if prev_run != 0 {
                let _ = s1_exec_6(50, [sh, 3, prev_run, 0, 0, 0], 28, 0)?;
            }
            if prev_dp != INVALID_DSA_POINTER {
                let _ = s1_exec_6(50, [sh, 1, prev_dp, 0, 0, 0], 25, 0)?;
            }
            if prev_buf != 0 {
                let _ = s1_exec_q(1, prev_buf, 0, 0, 0, 9)?;
            }
            let nb = s1_exec_6(50, [sh, 6, heap, pcxt, 0, 0], 28, 0)?;
            let nblocks = nb[0] as u32;
            let (step, units) = hybrid_par_plan_units(nblocks, nb[1] as c_int, SIFT_SB_PAGES);
            {
                if let Some(par) = (*ptr).agg_par.as_mut() {
                    par.run = 0;
                    par.dir_dp = INVALID_DSA_POINTER;
                    par.dir_buf = 0;
                    par.dir_len = 0;
                    par.nblocks = nblocks;
                    par.blk_step = step;
                    par.n_units = units;
                }
                (*ptr).shared_dir = 0;
            }
        }
        let (mut dir_buf, mut dir_len, n_units, blk_step, nblocks) = {
            let par = (*ptr).agg_par.as_ref().unwrap();
            (
                par.dir_buf,
                par.dir_len,
                par.n_units,
                par.blk_step,
                par.nblocks,
            )
        };
        if dir_buf == 0 {
            let ex = s1_exec_6(50, [sh, 1, text_index, 0, 0, 0], 28, 0)?;
            dir_buf = ex[0];
            dir_len = ex[1] as usize;
            {
                if let Some(par) = (*ptr).agg_par.as_mut() {
                    par.dir_buf = dir_buf;
                    par.dir_len = dir_len;
                }
            }
        }
        let mut dp = INVALID_DSA_POINTER;
        if dir_buf != 0 && dir_len > 0 {
            let da = s1_exec_6(50, [sh, 0, dir_buf, dir_len as u64, 0, 0], 25, 0)?;
            if da[0] != INVALID_DSA_POINTER {
                dp = da[0];
                let _ = s1_exec_q(1, dir_buf, 0, 0, 0, 9)?;
                {
                    if let Some(par) = (*ptr).agg_par.as_mut() {
                        par.dir_buf = 0;
                        par.dir_dp = dp;
                    }
                    (*ptr).shared_dir = da[1];
                }
            }
        }
        let mut io = S1Io {
            a: [
                sh,
                pcxt,
                chunk,
                u64::from(n_units),
                if reinit { mcx } else { 0 },
                0,
            ],
            i: [26, 0, core::mem::size_of::<CHybridParHdr>() as i64, 0],
            f: [0.0; 4],
            out: [0; 4],
        };
        let _ = s1_exec(50, &mut io)?;
        let hdr = io.out[0] as usize as *mut CHybridParHdr;
        let agg_hdr = io.out[1];
        let agg_off = io.out[2] as usize;
        {
            if !reinit {
                (*hdr).magic = SIFT_HYB_PAR_MAGIC;
                (*hdr).agg_off = agg_off;
            }
            (*hdr).n_units = n_units;
            (*hdr).blk_step = blk_step;
            (*hdr).nblocks = nblocks;
            (*hdr).dir_dp = dp;
            hybrid_par_hdr_init_core(hdr);
            if let Some(par) = (*ptr).agg_par.as_mut() {
                par.hdr = hdr;
                par.agg_hdr = agg_hdr;
                par.published = false;
                par.have_total = false;
            }
        }
        Ok(())
    }
}

pub use crate::plan::hybrid::agg::dispatch::dispatch;
