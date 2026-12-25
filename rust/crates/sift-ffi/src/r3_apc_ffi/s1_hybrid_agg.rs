//! Full Rust execution driver for `Sift Hybrid Aggregate` (serial & parallel),
//! driven directly against `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_planner::r3_hybrid::{
    INVALID_BLOCK_NUMBER, SIFT_OFFMASK_WORDS, hybrid_par_chunk_budget, hybrid_par_morsel_blocks,
    hybrid_par_plan_units,
};

use crate::agg1_exec_ffi::group_summary::sift_agg_group_mode;
use crate::guard::opt_slice;
use crate::r3_apv_ffi::par_coord::sift_agg_par_strategy_name;
use crate::r3_apv_ffi::s1_host::{S1Io, s1_ast_6, s1_exec, s1_exec_6, s1_exec_q};
use crate::r3_core_ffi::host_cb::pg_op;

use super::hybrid_core::{
    CHybridParHdr, hybrid_par_hdr_init_core, hybrid_par_hdr_publish_core,
    hybrid_par_hdr_totals_core,
};
use super::hybrid_exec::{
    check_interrupts, hyb_fold_sink_impl, hyb_par_iter_hit_impl, hyb_point_fold_loop_impl,
    setup_point_cols,
};
use super::s1_hybrid_state::{
    CSiftAggFoldCol, CSiftHybridStats, INVALID_DSA_POINTER, RustHybPar, RustHybState,
    SIFT_HYB_ADAPTIVE, SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_HYB_HOST_TABLE,
    SIFT_HYB_OR, hyb_explain_bool, hyb_explain_int, hyb_explain_text, hyb_matches_ptr,
    hyb_or_taken_max, hyb_plan_recheck_needed, hyb_pm_ptr, hyb_run_stats, hyb_shell_ptrs,
    hyb_start_or_tail, hyb_state_ptr,
};
use super::s1_hybrid_store::{
    hybrid_bind, hybrid_bind_candidates, hybrid_close, hybrid_explain_strategy, hybrid_finish,
    hybrid_open, hybrid_open_visibility, hybrid_runtime_route,
};

const SIFT_TIDB_POINT_MAX: f64 = 256.0;
const SIFT_SB_PAGES: u32 = 256;
const SIFT_RADIX_DSM_POOL_MAX_BYTES: usize = 64 * 1024 * 1024;
const SIFT_HYB_PAR_MAGIC: u32 = 0x5348_5041;

/* ---- Hybrid Aggregate ---- */

fn agg_fold_begin(sh: u64, ops: u64, spec: u64, group: u64, heap: u64, store_index: u64) -> Result<[u64; 4], SiftError> {
    let mut fio = S1Io {
        a: [sh, ops, 0, spec, group, heap],
        i: [22, 0, store_index as i64, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut fio)?;
    Ok(fio.out)
}

fn fold_rows(sh: u64, ptr: *mut RustHybState, cols_p: u64, ncols: usize) -> Result<(), SiftError> {
    let (_, p) = hyb_shell_ptrs(sh)?;
    let wm_kb = p[19] as i64;
    // SAFETY: short-lived read.
    let (dir, reads_score, exact_quals, res_st, ex_st, hints_exact, host, is_table, or_col_empty, heap, text_index, plan, cxt) =
        unsafe {
            (
                (*ptr).dir,
                (*ptr).reads_score,
                (*ptr).exact_quals,
                (*ptr).residual_state,
                (*ptr).exists_state,
                (*ptr).hints_exact,
                (*ptr).host,
                (*ptr).is_table,
                (*ptr).or_col_empty,
                (*ptr).heap,
                (*ptr).text_index,
                (*ptr).plan,
                (*ptr).cxt,
            )
        };
    let recheck_all = !(exact_quals && res_st == 0 && (ex_st == 0 || hints_exact));
    if dir == SIFT_HYB_OR {
        if !setup_point_cols(sh, ptr, cols_p, ncols)? {
            return Err(SiftError::InvalidParam {
                msg: "sift: an OR folded into groups reads columns of the types the heap rows are folded from".into(),
            });
        }
        let _ = s1_exec_6(50, [sh, 7, u64::from(host), u64::from(is_table), u64::from(exact_quals), 0], 28, 0)?;
        let dv = s1_exec_6(50, [sh, 13, plan, 0, 0, 0], 29, 0)?[0];
        let _ = s1_exec_6(50, [sh, 10, heap, text_index, dv, 0], 28, 0)?;
        // SAFETY: short-lived update.
        unsafe {
            (*ptr).recheck_all = recheck_all;
            (*ptr).scan_columns = true;
            (*ptr).or_taken_max = hyb_or_taken_max(wm_kb);
            (*ptr).or_taken.clear();
            (*ptr).vis_open = true;
        }
        hyb_start_or_tail(sh, ptr, or_col_empty, true)?;
        hyb_point_fold_loop_impl(sh, ptr, true)?;
        // SAFETY: short-lived read/update.
        let agg_it = unsafe {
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
    let _ = s1_exec_6(50, [sh, 7, u64::from(host), u64::from(is_table), u64::from(exact_quals), 0], 28, 0)?;
    let run = s1_exec_6(50, [sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 1, 0], 13, 0)?[0];
    // SAFETY: short-lived update & read.
    let (cur_dir, plan2) = unsafe {
        (*ptr).recheck_all = recheck_all;
        (*ptr).run = run;
        ((*ptr).dir, (*ptr).plan)
    };
    let plan_docs = if plan2 != 0 {
        let mut io = S1Io { a: [sh, 17, plan2, 0, 0, 0], i: [29, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
        let _ = s1_exec(50, &mut io)?;
        io.f[0]
    } else {
        0.0
    };
    let pc_ok = setup_point_cols(sh, ptr, cols_p, ncols)?;
    if cur_dir == SIFT_HYB_COL_TO_BM25 {
        let a_run = s1_exec_6(50, [sh, cxt, u64::from(SIFT_HYB_COL_TO_BM25), budget, 0, 0], 13, 0)?[0];
        let ar = s1_exec_6(50, [sh, a_run, 0, 0, 0, 0], 14, 0)?;
        let cand = ar[0];
        let is_empty = (ar[1] & 1) != 0;
        let is_point = (ar[1] & 2) != 0;
        if !is_empty {
            hybrid_bind_candidates(sh, cand, reads_score)?;
            hybrid_open_visibility(sh)?;
            if pc_ok && is_point {
                // SAFETY: short-lived read.
                let (has_rank, has_mit, p3) = unsafe { ((*ptr).rank != 0, !(*hyb_matches_ptr(ptr)).it.is_null(), (*ptr).plan) };
                if !has_rank && !has_mit {
                    let rk = s1_exec_6(50, [sh, p3, 0, 2, 0, 0], 11, 0)?[0];
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).rank = rk };
                }
                hyb_point_fold_loop_impl(sh, ptr, false)?;
                // SAFETY: short-lived write.
                unsafe { (*ptr).point_rows = true };
            } else if reads_score {
                // SAFETY: short-lived read.
                let p3 = unsafe { (*ptr).plan };
                let rk = s1_exec_6(50, [sh, p3, 0, 1, 0, 0], 11, 0)?[0];
                // SAFETY: short-lived write.
                unsafe { (*ptr).rank = rk };
                let _ = s1_exec_6(50, [sh, run, 3, 0, 1, 0], 15, 0)?;
            } else {
                let _ = s1_exec_6(50, [sh, run, 3, 1, 0, 0], 15, 0)?;
            }
        }
        hybrid_finish(sh)?;
        let ast = hyb_run_stats(sh, a_run)?;
        // SAFETY: short-lived write.
        unsafe { (*ptr).a_stats = ast };
        let _ = s1_exec_6(50, [sh, 11, a_run, 0, 0, 0], 29, 0)?;
        return Ok(());
    }
    hybrid_open_visibility(sh)?;
    if pc_ok && plan_docs <= SIFT_TIDB_POINT_MAX {
        // SAFETY: short-lived read.
        let (has_rank, has_mit, p3) = unsafe { ((*ptr).rank != 0, !(*hyb_matches_ptr(ptr)).it.is_null(), (*ptr).plan) };
        if !has_rank && !has_mit {
            let rk = s1_exec_6(50, [sh, p3, 0, 2, 0, 0], 11, 0)?[0];
            // SAFETY: short-lived write.
            unsafe { (*ptr).rank = rk };
        }
        hyb_point_fold_loop_impl(sh, ptr, false)?;
        // SAFETY: short-lived write.
        unsafe { (*ptr).point_rows = true };
    } else if reads_score || hyb_plan_recheck_needed(plan2) {
        let rk = s1_exec_6(50, [sh, plan2, 0, 1, 0, 0], 11, 0)?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).rank = rk };
        let _ = s1_exec_6(50, [sh, run, 3, 0, u64::from(reads_score), 0], 15, 0)?;
    } else {
        let it = s1_exec_6(50, [sh, plan2, 0, 0, 0, 0], 12, 0)?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).agg_it = it };
        let _ = s1_exec_6(50, [sh, run, 4, 0, 0, 0], 15, 0)?;
        let _ = s1_exec_6(50, [sh, 15, it, 0, 0, 0], 29, 0)?;
        // SAFETY: short-lived write.
        unsafe { (*ptr).agg_it = 0 };
    }
    Ok(())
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
        (par.hdr, (*ptr).run, (*ptr).stats, (*ptr).granules_seen, (*ptr).granules_skipped)
    };
    let rs = if run != 0 { hyb_run_stats(sh, run)? } else { stats };
    let fs = s1_exec_6(50, [sh, 4, 0, 0, 0, 0], 28, 0)?;
    let is_worker = s1_exec_6(50, [sh, 3, 0, 0, 0, 0], 28, 0)?[1] != 0;
    // SAFETY: `hdr` is a valid aligned `CHybridParHdr *`.
    unsafe {
        hybrid_par_hdr_publish_core(hdr, rs.chunks, rs.bridge_tids, gs, gsk, fs[0], fs[1], is_worker);
    }
    Ok(())
}

fn agg_par_shutdown(sh: u64, ptr: *mut RustHybState, is_rescan: bool) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let (has_par, run, agg_hdr, hdr, have_total, dir_dp, dir_buf) = unsafe {
        let Some(par) = (*ptr).agg_par.as_ref() else {
            return Ok(());
        };
        (true, par.run, par.agg_hdr, par.hdr, par.have_total, par.dir_dp, par.dir_buf)
    };
    if !has_par {
        return Ok(());
    }
    let end_res = s1_exec_6(50, [sh, 3, run, agg_hdr, 0, 0], 28, 0)?;
    let escalated = end_res[0] != 0;
    let is_worker = end_res[1] != 0;
    // SAFETY: short-lived update.
    unsafe {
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
        // SAFETY: short-lived reset.
        unsafe {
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

fn agg_par_init_or_reinit(
    sh: u64,
    ptr: *mut RustHybState,
    pcxt: u64,
    chunk: u64,
    reinit: bool,
) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let (heap, text_index, mcx, prev_run, prev_dp, prev_buf) = unsafe {
        let par = (*ptr).agg_par.as_ref().ok_or_else(|| SiftError::InvalidParam {
            msg: "sift: missing parallel agg state".into(),
        })?;
        ((*ptr).heap, (*ptr).text_index, par.mcx, par.run, par.dir_dp, par.dir_buf)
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
        // SAFETY: short-lived update.
        unsafe {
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
    // SAFETY: short-lived read.
    let (mut dir_buf, mut dir_len, n_units, blk_step, nblocks) = unsafe {
        let par = (*ptr).agg_par.as_ref().unwrap();
        (par.dir_buf, par.dir_len, par.n_units, par.blk_step, par.nblocks)
    };
    if dir_buf == 0 {
        let ex = s1_exec_6(50, [sh, 1, text_index, 0, 0, 0], 28, 0)?;
        dir_buf = ex[0];
        dir_len = ex[1] as usize;
        // SAFETY: short-lived update.
        unsafe {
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
            // SAFETY: short-lived update.
            unsafe {
                if let Some(par) = (*ptr).agg_par.as_mut() {
                    par.dir_buf = 0;
                    par.dir_dp = dp;
                }
                (*ptr).shared_dir = da[1];
            }
        }
    }
    let mut io = S1Io {
        a: [sh, pcxt, chunk, u64::from(n_units), if reinit { mcx } else { 0 }, 0],
        i: [26, 0, core::mem::size_of::<CHybridParHdr>() as i64, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut io)?;
    let hdr = io.out[0] as usize as *mut CHybridParHdr;
    let agg_hdr = io.out[1];
    let agg_off = io.out[2] as usize;
    // SAFETY: `hdr` is a valid aligned `CHybridParHdr *` in shared DSM.
    unsafe {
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

pub(crate) fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        260 => {
            let (sh, estate) = (r.a[0], r.a[1]);
            let (_, p) = hyb_shell_ptrs(sh)?;
            let cpriv = p[4];
            let ints = pg_op(2, cpriv, 0, 0)?;
            let host = s1_ast_6(2, [ints, 0, 0, 0, 0, 0], 1, 0)?[0] as u32;
            let store_oid = s1_ast_6(2, [ints, 0, 0, 0, 0, 0], 3, 0)?[0] as u32;
            let heap_oid = if host == SIFT_HYB_HOST_TABLE {
                u64::from(store_oid)
            } else {
                s1_exec_6(50, [sh, u64::from(store_oid), 0, 0, 0, 0], 2, 0)?[2]
            };
            let heap = s1_exec_6(50, [sh, heap_oid, 1, 1, 0, 0], 2, 0)?[0];
            let ptr = hybrid_open(sh, estate, heap)?;
            let spec_list = pg_op(2, cpriv, 0, 3)?;
            let ng_node = pg_op(2, cpriv, 0, 4)?;
            let sp = s1_exec_6(50, [sh, 0, spec_list, ng_node, 0, 0], 28, 0)?;
            let spec = sp[0];
            let group_desc = sp[1];
            let reads_score = (sp[2] & 1) != 0;
            let ngroup = (sp[2] >> 32) as i32;
            let par_workers = (sp[3] & 0xffff_ffff) as i32;
            let par_strategy = (sp[3] >> 32) as u32;
            for i in 0..ngroup {
                let _ = s1_exec_6(50, [sh, 15, group_desc, (i + 1) as u64, 0, 0], 28, 0)?;
            }
            let _ = s1_exec_6(50, [sh, 16, group_desc, 0, 0, 0], 28, 0)?;
            let par_aware = (p[23] >> 32) != 0;
            // SAFETY: short-lived update.
            unsafe {
                let st = &mut *ptr;
                st.spec = spec;
                st.group_desc = group_desc;
                st.ngroup = ngroup;
                st.reads_score = reads_score;
                st.heap_decide = false;
                if par_aware {
                    st.agg_par = Some(RustHybPar {
                        dir_dp: INVALID_DSA_POINTER,
                        strategy: par_strategy,
                        par_workers,
                        mcx: p[7],
                        ..RustHybPar::default()
                    });
                }
            }
        }
        261 => {
            let (sh, slot) = (r.a[0], r.a[1]);
            let (ptr, p) = hyb_shell_ptrs(sh)?;
            let natts = p[17] as i32;
            // SAFETY: short-lived check.
            let (par_attached, par_info, ran, ngroup, spec, group_desc, tuple_cx) = unsafe {
                let pi = (*ptr)
                    .agg_par
                    .as_ref()
                    .filter(|par| !par.hdr.is_null() && par.agg_hdr != 0)
                    .map(|par| (par.agg_hdr, par.run, par.mcx));
                (
                    pi.is_some(),
                    pi,
                    (*ptr).ran,
                    (*ptr).ngroup,
                    (*ptr).spec,
                    (*ptr).group_desc,
                    (*ptr).tuple_cx,
                )
            };
            if par_attached {
                let (agg_hdr, par_run, mcx) = par_info.unwrap();
                check_interrupts()?;
                let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
                let mut io = S1Io {
                    a: [sh, agg_hdr, slot, par_run, mcx, spec],
                    i: [27, 0, group_desc as i64, 0],
                    f: [0.0; 4],
                    out: [0; 4],
                };
                let _ = s1_exec(50, &mut io)?;
                // SAFETY: short-lived update.
                unsafe {
                    if let Some(par) = (*ptr).agg_par.as_mut() {
                        par.run = io.out[1];
                    }
                }
                if io.out[0] != 0 {
                    for i in ngroup..natts {
                        let _ = s1_exec_q(2, slot, i as u64, 0, 1, 9)?;
                    }
                    r.out[0] = s1_exec_q(2, slot, 0, 0, 0, 7)?[0];
                } else {
                    agg_par_publish(sh, ptr)?;
                    r.out[0] = 0;
                }
                return Ok(());
            }
            if !ran {
                // SAFETY: short-lived read.
                let (es_query_cxt, ops, heap, store_index, reads_score) = unsafe {
                    ((*ptr).es_query_cxt, (*ptr).ops, (*ptr).heap, (*ptr).store_index, (*ptr).reads_score)
                };
                let old = s1_exec_q(1, es_query_cxt, 0, 0, 0, 7)?[0];
                let gcx = s1_exec_6(1, [es_query_cxt, c"sift hybrid agg groups".as_ptr() as usize as u64, 0, 0, 0, 0], 4, 0)?[0];
                let batch_cx = s1_exec_6(1, [gcx, c"sift hybrid agg heap batch".as_ptr() as usize as u64, 0, 0, 0, 0], 4, 0)?[0];
                let _ = s1_exec_q(1, gcx, 0, 0, 0, 7)?;
                let group = s1_exec_6(50, [sh, 11, spec, gcx, group_desc, 0], 28, 0)?[0];
                let fio_out = agg_fold_begin(sh, ops, spec, group, heap, store_index)?;
                let fold = fio_out[0];
                let cols_p = fio_out[1];
                let ncols = fio_out[2] as usize;
                // SAFETY: `cols_p` holds `ncols` `CSiftAggFoldCol` entries.
                let fcols = unsafe { opt_slice(cols_p as usize as *const CSiftAggFoldCol, ncols) };
                let leaves: Vec<c_int> = fcols.iter().map(|c| c.leaf).collect();
                // SAFETY: short-lived update.
                unsafe {
                    (*ptr).gcx = gcx;
                    (*ptr).batch_cx = batch_cx;
                    (*ptr).ran = true;
                    (*ptr).group = group;
                    (*ptr).fold = fold;
                    (*ptr).scored = reads_score;
                    (*ptr).leaves = leaves;
                }
                if hybrid_bind(sh)? {
                    fold_rows(sh, ptr, cols_p, ncols)?;
                }
                hybrid_finish(sh)?;
                let _ = s1_exec_6(50, [sh, ops, 1, fold, 0, 0], 22, 0)?;
                let _ = s1_exec_6(50, [sh, 12, group, 0, 0, 0], 28, 0)?;
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            }
            check_interrupts()?;
            let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
            let _ = s1_exec_q(1, tuple_cx, 0, 0, 0, 7)?;
            // SAFETY: short-lived read.
            let group = unsafe { (*ptr).group };
            if s1_exec_6(50, [sh, 14, group, slot, 0, 0], 28, 0)?[0] != 0 {
                for i in ngroup..natts {
                    let _ = s1_exec_q(2, slot, i as u64, 0, 1, 9)?;
                }
                r.out[0] = s1_exec_q(2, slot, 0, 0, 0, 7)?[0];
            } else {
                r.out[0] = 0;
            }
        }
        262 => {
            let sh = r.a[0];
            let ptr = hyb_state_ptr(sh)?;
            agg_par_shutdown(sh, ptr, true)?;
            hybrid_finish(sh)?;
            // SAFETY: short-lived read & reset.
            let (group, gcx, cxt) = unsafe { ((*ptr).group, (*ptr).gcx, (*ptr).cxt) };
            if group != 0 {
                let _ = s1_exec_6(50, [sh, 13, group, 0, 0, 0], 28, 0)?;
            }
            if gcx != 0 {
                let _ = s1_exec_q(1, gcx, 0, 0, 0, 3)?;
            }
            let _ = s1_exec_q(1, cxt, 0, 0, 0, 2)?;
            let _ = s1_exec_6(50, [sh, 4, 1, 0, 0, 0], 28, 0)?;
            // SAFETY: short-lived reset.
            unsafe {
                let st = &mut *ptr;
                st.group = 0;
                st.gcx = 0;
                st.batch_cx = 0;
                st.granules_seen = 0;
                st.granules_skipped = 0;
                st.parts_skipped = 0;
                st.empty = false;
                st.point = false;
                st.par_b_only = false;
                if st.adaptive {
                    st.dir = SIFT_HYB_ADAPTIVE;
                    st.resolved = false;
                }
                st.run = 0;
                st.ran = false;
                st.par_bound = false;
                st.par_empty = false;
                st.point_rows = false;
                st.a_stats = CSiftHybridStats::default();
            }
            let _ = s1_exec_6(50, [sh, 18, 0, 0, 0, 0], 28, 0)?;
        }
        263 => {
            let sh = r.a[0];
            let ptr = hyb_state_ptr(sh)?;
            agg_par_publish(sh, ptr)?;
            agg_par_shutdown(sh, ptr, false)?;
            hybrid_finish(sh)?;
            // SAFETY: short-lived read.
            let (group, gcx, heap) = unsafe { ((*ptr).group, (*ptr).gcx, (*ptr).heap) };
            if group != 0 {
                let _ = s1_exec_6(50, [sh, 13, group, 0, 0, 0], 28, 0)?;
            }
            if gcx != 0 {
                let _ = s1_exec_q(1, gcx, 0, 0, 0, 3)?;
            }
            hybrid_close(sh)?;
            let _ = s1_exec_6(50, [sh, heap, 1, 2, 0, 0], 2, 0)?;
        }
        264 => {
            let (sh, ancestors, es) = (r.a[0], r.a[1], r.a[2]);
            hybrid_explain_strategy(sh, ancestors, es)?;
            let (ptr, p) = hyb_shell_ptrs(sh)?;
            let wm_kb = p[19] as i64;
            // SAFETY: short-lived read.
            let store_index = unsafe { (*ptr).store_index };
            if store_index != 0 {
                let name = s1_exec_6(50, [sh, 19, store_index, 0, 0, 0], 28, 0)?[0];
                hyb_explain_text(es, c"Index", name as usize as *const c_char)?;
            }
            let fl = s1_exec_6(50, [sh, 21, es, 0, 0, 0], 28, 0)?[0];
            if (fl & 1) == 0 {
                return Ok(());
            }
            let verbose = (fl & 2) != 0;
            let fs = s1_exec_6(50, [sh, 4, 0, 0, 0, 0], 28, 0)?;
            // SAFETY: short-lived read.
            let (mut chunks, mut bridge_tids, mut gs, mut gsk, mut ra, mut hvr, recheck_all, point_rows, group, par_snap) =
                unsafe {
                    let st = &*ptr;
                    let ps = st.agg_par.as_ref().map(|par| {
                        (par.have_total, par.escalated, par.strategy, par.par_workers, par.totals)
                    });
                    (
                        st.stats.chunks,
                        st.stats.bridge_tids + st.a_stats.bridge_tids,
                        st.granules_seen,
                        st.granules_skipped,
                        fs[0],
                        fs[1],
                        st.recheck_all,
                        st.point_rows,
                        st.group,
                        ps,
                    )
                };
            if let Some((have_total, escalated, strategy, par_workers, totals)) = par_snap {
                if have_total {
                    let sname = if escalated {
                        c"radix".as_ptr()
                    } else {
                        sift_agg_par_strategy_name(strategy as c_int)
                    };
                    hyb_explain_text(es, c"Parallel Strategy", sname)?;
                    chunks = totals.chunks;
                    bridge_tids = totals.bridge_tids;
                    gs = totals.grans_seen;
                    gsk = totals.grans_skipped;
                    ra = totals.rows_agg;
                    hvr = totals.heap_vet_rows;
                }
                let bb = (wm_kb.max(1) as u64) * 1024 / 2 / u64::from((par_workers + 1).max(1) as u32);
                hyb_explain_int(es, c"Bridge Budget", Some(c"bytes"), bb as i64)?;
            }
            hyb_explain_int(es, c"Candidate Row Batches", None, chunks as i64)?;
            hyb_explain_int(es, c"Candidate Tuple IDs", None, bridge_tids as i64)?;
            hyb_explain_int(es, c"Granules Skipped", None, gsk as i64)?;
            hyb_explain_int(es, c"Granules Considered", None, gs as i64)?;
            hyb_explain_int(es, c"Rows Aggregated", None, ra as i64)?;
            hyb_explain_int(es, c"Rows Checked Against Heap", None, hvr as i64)?;
            hyb_explain_bool(es, c"Heap Recheck All Candidates", recheck_all)?;
            hyb_explain_bool(es, c"Read Heap Rows Directly", point_rows)?;
            if verbose && group != 0 {
                // SAFETY: `group` is a valid `SiftAggGroup *`.
                let mode = unsafe { sift_agg_group_mode(group as usize as *const c_void) };
                hyb_explain_text(es, c"Grouping Method", mode)?;
            }
        }
        265 => {
            let (sh, pcxt, chunk) = (r.a[0], r.a[1], r.a[2]);
            let ptr = hyb_state_ptr(sh)?;
            // SAFETY: short-lived check.
            if unsafe { (*ptr).agg_par.is_none() } {
                return Ok(());
            }
            match r.i[0] {
                0 => {
                    // SAFETY: short-lived read.
                    let (spec, heap, text_index, mcx, mut dir_buf, mut dir_len) = unsafe {
                        let par = (*ptr).agg_par.as_ref().unwrap();
                        ((*ptr).spec, (*ptr).heap, (*ptr).text_index, par.mcx, par.dir_buf, par.dir_len)
                    };
                    let old = s1_exec_q(1, mcx, 0, 0, 0, 7)?[0];
                    let mut io = S1Io { a: [sh, pcxt, spec, mcx, heap, 0], i: [23, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
                    let _ = s1_exec(50, &mut io)?;
                    if dir_buf == 0 {
                        let ex = s1_exec_6(50, [sh, 1, text_index, 0, 0, 0], 28, 0)?;
                        dir_buf = ex[0];
                        dir_len = ex[1] as usize;
                    }
                    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                    let nblocks = (io.out[0] & 0xffff_ffff) as u32;
                    let nworkers = (io.out[0] >> 32) as c_int;
                    let (step, units) = hybrid_par_plan_units(nblocks, nworkers, SIFT_SB_PAGES);
                    let budget = hybrid_par_chunk_budget(
                        io.f[0],
                        (io.out[1] & 0xffff_ffff) as c_int,
                        io.f[1] as usize,
                        io.f[2] as usize,
                        nworkers + 1,
                        (io.out[1] >> 32) as u32,
                        io.f[3] as usize,
                        io.out[2] as usize,
                        SIFT_RADIX_DSM_POOL_MAX_BYTES,
                    );
                    // SAFETY: short-lived update.
                    unsafe {
                        if let Some(par) = (*ptr).agg_par.as_mut() {
                            par.dir_buf = dir_buf;
                            par.dir_len = dir_len;
                            par.nblocks = nblocks;
                            par.blk_step = step;
                            par.n_units = units;
                        }
                    }
                    let old2 = s1_exec_q(1, mcx, 0, 0, 0, 7)?[0];
                    let mut fio = S1Io {
                        a: [sh, pcxt, spec, io.out[3], dir_buf, dir_len as u64],
                        i: [24, 0, core::mem::size_of::<CHybridParHdr>() as i64, 0],
                        f: [budget, 0.0, 0.0, 0.0],
                        out: [0; 4],
                    };
                    let _ = s1_exec(50, &mut fio)?;
                    let _ = s1_exec_q(1, old2, 0, 0, 0, 7)?;
                    r.out[0] = fio.out[0];
                }
                1 => agg_par_init_or_reinit(sh, ptr, pcxt, chunk, false)?,
                2 => agg_par_init_or_reinit(sh, ptr, pcxt, chunk, true)?,
                3 => {
                    let aligned = s1_exec_6(50, [sh, 2, chunk, 0, 0, 0], 28, 0)?[0];
                    let hdr = aligned as usize as *mut CHybridParHdr;
                    // SAFETY: `hdr` is aligned in worker DSM.
                    let (magic, agg_off, dir_dp) = unsafe { ((*hdr).magic, (*hdr).agg_off, (*hdr).dir_dp) };
                    if magic != SIFT_HYB_PAR_MAGIC {
                        return Err(SiftError::InvalidParam {
                            msg: "sift: leader initialized hybrid parallel shared block".into(),
                        });
                    }
                    let wa = s1_exec_6(50, [sh, 2, chunk, agg_off as u64, 0, 0], 28, 0)?;
                    let sdir = if dir_dp != INVALID_DSA_POINTER {
                        s1_exec_6(50, [sh, 2, dir_dp, 0, 0, 0], 25, 0)?[0]
                    } else {
                        0
                    };
                    // SAFETY: short-lived update.
                    unsafe {
                        if let Some(par) = (*ptr).agg_par.as_mut() {
                            par.hdr = wa[0] as usize as *mut CHybridParHdr;
                            par.agg_hdr = wa[1];
                            par.published = false;
                        }
                        (*ptr).shared_dir = sdir;
                    }
                }
                _ => {
                    agg_par_publish(sh, ptr)?;
                    agg_par_shutdown(sh, ptr, false)?;
                }
            }
        }
        266 => match r.i[0] {
            0 => {
                let (sh, group, first, n) = (r.a[0], r.a[1], r.a[2] as u32, r.a[3] as u32);
                let (ptr, p) = hyb_shell_ptrs(sh)?;
                let wm_kb = p[19] as i64;
                // SAFETY: short-lived read.
                let (n_units, blk_step, es_query_cxt, mut gcx, par_bound, par_empty, spec, ops, heap, store_index, cxt) =
                    unsafe {
                        let par = (*ptr).agg_par.as_ref().unwrap();
                        (
                            (*par.hdr).n_units,
                            (*par.hdr).blk_step,
                            (*ptr).es_query_cxt,
                            (*ptr).gcx,
                            (*ptr).par_bound,
                            (*ptr).par_empty,
                            (*ptr).spec,
                            (*ptr).ops,
                            (*ptr).heap,
                            (*ptr).store_index,
                            (*ptr).cxt,
                        )
                    };
                let (blk_lo, blk_hi) = hybrid_par_morsel_blocks(first, n, n_units, blk_step);
                let old_cx = s1_exec_q(1, es_query_cxt, 0, 0, 0, 7)?[0];
                if gcx == 0 {
                    gcx = s1_exec_6(
                        1,
                        [es_query_cxt, c"sift hybrid agg par fold".as_ptr() as usize as u64, 0, 0, 0, 0],
                        4,
                        0,
                    )?[0];
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).gcx = gcx };
                }
                if !par_bound {
                    // SAFETY: short-lived update.
                    unsafe {
                        let st = &mut *ptr;
                        st.par_bound = true;
                        st.par_b_only = true;
                        st.dir = SIFT_HYB_BM25_TO_COL;
                        if st.adaptive {
                            st.resolved = true;
                        }
                        st.reads_score = false;
                        st.scored = false;
                    }
                    let _ = s1_exec_q(1, gcx, 0, 0, 0, 7)?;
                    let fio_out = agg_fold_begin(sh, ops, spec, group, heap, store_index)?;
                    let fold = fio_out[0];
                    // SAFETY: `fio_out[1]` holds `fio_out[2]` `CSiftAggFoldCol` entries.
                    let fcols = unsafe { opt_slice(fio_out[1] as usize as *const CSiftAggFoldCol, fio_out[2] as usize) };
                    let leaves: Vec<c_int> = fcols.iter().map(|c| c.leaf).collect();
                    // SAFETY: short-lived update.
                    unsafe {
                        (*ptr).fold = fold;
                        (*ptr).leaves = leaves;
                    }
                    let _ = s1_exec_q(1, es_query_cxt, 0, 0, 0, 7)?;
                    if !hybrid_bind(sh)? {
                        let _ = s1_exec_6(50, [sh, ops, 1, fold, 0, 0], 22, 0)?;
                        let _ = s1_exec_q(1, gcx, 0, 0, 0, 2)?;
                        let _ = s1_exec_q(1, old_cx, 0, 0, 0, 7)?;
                        // SAFETY: short-lived update.
                        unsafe {
                            (*ptr).par_empty = true;
                            (*ptr).fold = 0;
                        }
                        return Ok(());
                    }
                    hybrid_open_visibility(sh)?;
                    // SAFETY: short-lived read.
                    let (exact_quals, res_st, ex_st, hints_exact, host, is_table, par_workers) = unsafe {
                        (
                            (*ptr).exact_quals,
                            (*ptr).residual_state,
                            (*ptr).exists_state,
                            (*ptr).hints_exact,
                            (*ptr).host,
                            (*ptr).is_table,
                            (*ptr).agg_par.as_ref().map_or(1, |p| p.par_workers),
                        )
                    };
                    let recheck_all = !(exact_quals && res_st == 0 && (ex_st == 0 || hints_exact));
                    let _ = s1_exec_6(50, [sh, 7, u64::from(host), u64::from(is_table), u64::from(exact_quals), 0], 28, 0)?;
                    let budget = (wm_kb.max(1) as u64) * 1024 / 2 / u64::from((par_workers + 1).max(1) as u32);
                    let run = s1_exec_6(50, [sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 1, 0], 13, 0)?[0];
                    // SAFETY: short-lived update.
                    unsafe {
                        (*ptr).recheck_all = recheck_all;
                        (*ptr).run = run;
                    }
                } else if par_empty {
                    let _ = s1_exec_q(1, old_cx, 0, 0, 0, 7)?;
                    return Ok(());
                } else {
                    let _ = s1_exec_q(1, gcx, 0, 0, 0, 7)?;
                    let fold = agg_fold_begin(sh, ops, spec, group, heap, store_index)?[0];
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).fold = fold };
                }
                let _ = s1_exec_q(1, gcx, 0, 0, 0, 7)?;
                // SAFETY: short-lived read & update.
                let (plan, run, fold) = unsafe {
                    (*ptr).par_blk_lo = blk_lo;
                    (*ptr).par_blk_hi = blk_hi;
                    (*ptr).par_range_done = false;
                    (*ptr).agg_pm_word = SIFT_OFFMASK_WORDS as c_int;
                    ((*ptr).plan, (*ptr).run, (*ptr).fold)
                };
                let it = s1_exec_6(50, [sh, plan, 2, 0, 0, 0], 12, 0)?[0];
                // SAFETY: short-lived write.
                unsafe { (*ptr).agg_it = it };
                let _ = s1_exec_6(50, [sh, run, 3, 2, 0, 0], 15, 0)?;
                let _ = s1_exec_6(50, [sh, 15, it, 0, 0, 0], 29, 0)?;
                let _ = s1_exec_6(50, [sh, ops, 1, fold, 0, 0], 22, 0)?;
                // SAFETY: short-lived write.
                unsafe {
                    (*ptr).agg_it = 0;
                    (*ptr).fold = 0;
                }
                let _ = s1_exec_q(1, gcx, 0, 0, 0, 2)?;
                let _ = s1_exec_q(1, old_cx, 0, 0, 0, 7)?;
            }
            1 => {
                let ptr = hyb_state_ptr(r.a[0])?;
                // SAFETY: short-lived read & update.
                let res = unsafe {
                    if (*ptr).par_range_done {
                        None
                    } else {
                        (*ptr).par_range_done = true;
                        let lo = (*ptr).par_blk_lo / SIFT_SB_PAGES;
                        let hi = if (*ptr).par_blk_hi == INVALID_BLOCK_NUMBER {
                            u32::MAX
                        } else {
                            ((*ptr).par_blk_hi - 1) / SIFT_SB_PAGES + 1
                        };
                        Some((lo, hi))
                    }
                };
                if let Some((lo, hi)) = res {
                    // SAFETY: caller provides writable `lo`/`hi`.
                    unsafe {
                        *(r.a[1] as usize as *mut u32) = lo;
                        *(r.a[2] as usize as *mut u32) = hi;
                    }
                    r.out[0] = 1;
                }
            }
            2 => {
                let ptr = hyb_state_ptr(r.a[0])?;
                // SAFETY: caller provides writable outputs.
                let has = unsafe {
                    hyb_par_iter_hit_impl(
                        r.a[0],
                        ptr,
                        r.a[1] as usize as *mut u64,
                        r.a[2] as usize as *mut f32,
                    )?
                };
                r.out[0] = u64::from(has);
            }
            _ => {
                let ptr = hyb_state_ptr(r.a[0])?;
                // SAFETY: short-lived read.
                let (it, pm_u) = unsafe { ((*ptr).agg_it, (*ptr).pm_ptr) };
                if s1_exec_6(50, [0, 0, it, pm_u, 0, 0], 29, 0)?[0] != 0 {
                    // SAFETY: `sh->pm` is populated and outputs are writable.
                    unsafe {
                        let pm_ref = &*hyb_pm_ptr(ptr);
                        *(r.a[1] as usize as *mut u32) = pm_ref.blk;
                        ptr::copy_nonoverlapping(
                            pm_ref.offmask.as_ptr(),
                            r.a[2] as usize as *mut u64,
                            SIFT_OFFMASK_WORDS,
                        );
                    }
                    r.out[0] = 1;
                }
            }
        },
        267 => {
            let ptr = hyb_state_ptr(r.a[0])?;
            hyb_fold_sink_impl(r.a[0], ptr, r.a[1], r.i[0] != 0)?;
        }
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_hybrid_exec: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
