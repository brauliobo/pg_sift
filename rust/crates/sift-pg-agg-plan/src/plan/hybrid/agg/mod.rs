#[cfg(feature = "host-pg")]
pub mod dispatch;
use crate::guard::opt_slice;
use crate::hooks::sift_agg_group_mode;
use crate::pg::NodeOpt;
use crate::plan::consts::{PAGES_PER_SUPERBLOCK as SIFT_SB_PAGES, SIFT_RADIX_DSM_POOL_MAX_BYTES, SIFT_TIDB_POINT_MAX};
use crate::plan::hybrid::bitmask::{
    CHybridParHdr, hybrid_par_hdr_init_core, hybrid_par_hdr_publish_core, hybrid_par_hdr_totals_core,
};
use crate::plan::hybrid::exec::{
    check_interrupts, hyb_fold_sink_impl, hyb_par_iter_hit_impl, hyb_point_fold_loop_impl, setup_point_cols,
};
use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::state::{
    CSiftAggFoldCol, CSiftHybridBatch, CSiftHybridStats, HybShell, INVALID_DSA_POINTER, RustHybPar, SIFT_HYB_ADAPTIVE,
    SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_HYB_HOST_TABLE, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_cstr,
    hyb_explain_int, hyb_or_taken_max, hyb_plan_docs, hyb_plan_recheck_needed, hyb_run_stats, hyb_start_or_tail,
};
use crate::plan::hybrid::store::{
    hybrid_bind, hybrid_bind_candidates, hybrid_close, hybrid_explain_strategy, hybrid_finish, hybrid_open_visibility,
    hybrid_runtime_route,
};
use crate::plan::par::coord::sift_agg_par_strategy_name;
use crate::plan::s1::host::S1Io;
use core::ffi::c_int;
use core::{mem, ptr};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_planner::hybrid_scan::{
    INVALID_BLOCK_NUMBER, SIFT_OFFMASK_WORDS, hybrid_par_chunk_budget, hybrid_par_morsel_blocks, hybrid_par_plan_units,
};
const SIFT_HYB_PAR_MAGIC: u32 = 0x5348_5041;
/* ---- Hybrid Aggregate ---- */
fn agg_fold_begin(
    sh: HybShell,
    ops: u64,
    spec: u64,
    group: NodeOpt<'_>,
    heap: u64,
    store_index: u64,
) -> Result<[u64; 4], SiftError> {
    crate::plan::s1::hybrid::exec::fold_begin(
        sh.as_ptr(),
        ops,
        spec,
        group.map_or(ptr::null_mut(), PgRef::as_ptr),
        heap,
        store_index as i64,
        &mut [0.0; 4],
    )
}
fn hyb_run_point_fold(sh: HybShell) -> Result<(), SiftError> {
    let (has_rank, has_mit, p3) = sh.with_state(|st| (st.rank != 0, st.has_matches(), st.plan))?;
    if !has_rank && !has_mit {
        let rk = crate::plan::s1::hybrid::exec::rank_begin(sh.as_ptr(), p3, 0, 2, 0)?;
        sh.with_state_mut(|st| st.rank = rk)?;
    }
    hyb_point_fold_loop_impl(sh, false)?;
    sh.with_state_mut(|st| st.point_rows = true)
}
fn fold_rows(sh: HybShell, cols: &[CSiftAggFoldCol]) -> Result<(), SiftError> {
    let sh_ptr = sh.as_ptr();
    let wm_kb = sh.work_mem_kb()?;
    let (
        dir,
        reads_score,
        exact_quals,
        res_st,
        ex_st,
        hints_exact,
        host,
        is_table,
        or_col_empty,
        heap,
        text_index,
        plan,
        cxt,
    ) = sh.with_state(|st| {
        (
            st.dir,
            st.reads_score,
            st.exact_quals,
            st.residual_state,
            st.exists_state,
            st.hints_exact,
            st.host,
            st.is_table,
            st.or_col_empty,
            st.heap,
            st.text_index,
            st.plan,
            st.cxt,
        )
    })?;
    let recheck_all = !(exact_quals && res_st == 0 && (ex_st == 0 || hints_exact));
    if dir == SIFT_HYB_OR {
        if !sh.with_state_mut(|st| setup_point_cols(sh, st, cols))?? {
            return Err(SiftError::invalid(
                "sift: an OR folded into groups reads columns of the types the heap rows are folded from",
            ));
        }
        sh.set_host_quals(host, is_table, exact_quals)?;
        let dv = crate::plan::s1::hybrid::exec::plan_dir_version(plan)?;
        let _ = crate::plan::s1::hybrid::exec::hybrid_fields(sh_ptr, heap, text_index, dv)?;
        sh.with_state_mut(|st| {
            st.recheck_all = recheck_all;
            st.scan_columns = true;
            st.or_taken_max = hyb_or_taken_max(wm_kb);
            st.or_taken.clear();
            st.vis_open = true;
        })?;
        hyb_start_or_tail(sh, or_col_empty, true)?;
        hyb_point_fold_loop_impl(sh, true)?;
        sh.with_state_mut(|st| st.point_rows = true)?;
        sh.end_pages()?;
        return Ok(());
    }
    if !hybrid_runtime_route(sh, true)? {
        return Ok(());
    }
    let budget = (wm_kb.max(1) as u64) * 1024 / 2;
    sh.set_host_quals(host, is_table, exact_quals)?;
    let run = crate::plan::s1::hybrid::exec::begin_hybrid(sh_ptr, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 1, 0)?;
    let (cur_dir, plan2) = sh.with_state_mut(|st| {
        st.recheck_all = recheck_all;
        st.run = run;
        (st.dir, st.plan)
    })?;
    // SAFETY: `plan2` is the live BM25 plan handle owned by `sh` (or null).
    let plan_docs = hyb_plan_docs(unsafe { PgRef::from_raw(crate::pg::node_ptr(plan2)) })?;
    let pc_ok = sh.with_state_mut(|st| setup_point_cols(sh, st, cols))??;
    if cur_dir == SIFT_HYB_COL_TO_BM25 {
        let a_run =
            crate::plan::s1::hybrid::exec::begin_hybrid(sh_ptr, cxt, u64::from(SIFT_HYB_COL_TO_BM25), budget, 0, 0)?;
        // SAFETY: begin_hybrid returned this live run, which owns its nonempty bridge.
        let (cand, flags) = unsafe {
            let (raw, flags) =
                crate::plan::s1::hybrid::exec::hybrid_a_bridge(PgRef::from_raw(crate::pg::node_ptr(a_run)))?;
            ((flags & 1 == 0).then(|| PgRef::from_raw(crate::pg::node_ptr(raw))), flags)
        };
        if let Some(cand) = cand {
            hybrid_bind_candidates(sh, cand, reads_score)?;
            hybrid_open_visibility(sh)?;
            if pc_ok && flags & 2 != 0 {
                hyb_run_point_fold(sh)?;
            } else if reads_score {
                let p3 = sh.with_state(|st| st.plan)?;
                let rk = crate::plan::s1::hybrid::exec::rank_begin(sh_ptr, p3, 0, 1, 0)?;
                sh.with_state_mut(|st| st.rank = rk)?;
                let _ = crate::plan::s1::hybrid::exec::emit_chunk(sh_ptr, run, 3, 0, 1)?;
            } else {
                let _ = crate::plan::s1::hybrid::exec::emit_chunk(sh_ptr, run, 3, 1, 0)?;
            }
        }
        hybrid_finish(sh)?;
        let ast = hyb_run_stats(a_run)?;
        sh.with_state_mut(|st| st.a_stats = ast)?;
        unsafe { crate::hooks::hybrid_end(crate::pg::node_ptr(a_run).cast())? };
        return Ok(());
    }
    hybrid_open_visibility(sh)?;
    if pc_ok && plan_docs <= SIFT_TIDB_POINT_MAX {
        hyb_run_point_fold(sh)?;
    } else if reads_score || hyb_plan_recheck_needed(plan2) {
        let rk = crate::plan::s1::hybrid::exec::rank_begin(sh_ptr, plan2, 0, 1, 0)?;
        sh.with_state_mut(|st| st.rank = rk)?;
        let _ = crate::plan::s1::hybrid::exec::emit_chunk(sh_ptr, run, 3, 0, u64::from(reads_score))?;
    } else {
        sh.begin_pages(0)?;
        let _ = crate::plan::s1::hybrid::exec::emit_chunk(sh_ptr, run, 4, 0, 0)?;
        sh.end_pages()?;
    }
    Ok(())
}
fn agg_par_publish(sh: HybShell) -> Result<(), SiftError> {
    let Some((hdr, run, stats, gs, gsk)) = sh.with_state_mut(|st| {
        let par = st.agg_par.as_mut()?;
        if par.hdr.is_none() || par.published {
            return None;
        }
        par.published = true;
        Some((par.hdr?.as_ptr(), st.run, st.stats, st.granules_seen, st.granules_skipped))
    })?
    else {
        return Ok(());
    };
    let rs = if run != 0 { hyb_run_stats(run)? } else { stats };
    let fs = crate::plan::s1::hybrid::exec::add_scan_stats(unsafe { PgRef::from_raw(sh.as_ptr()) }, 0)?;
    let is_worker = crate::plan::s1::hybrid::exec::parallel_end(sh.as_ptr(), 0, core::ptr::null_mut())?.1 != 0;
    // SAFETY: `hdr` points to the live shared-memory `CHybridParHdr`.
    unsafe {
        hybrid_par_hdr_publish_core(&*hdr, rs.chunks, rs.bridge_tids, gs, gsk, fs.0, fs.1, is_worker);
    }
    Ok(())
}
fn agg_par_shutdown(sh: HybShell, is_rescan: bool) -> Result<(), SiftError> {
    let sh_ptr = sh.as_ptr();
    let Some((run, agg_hdr, hdr, have_total, dir_dp, dir_buf)) = sh.with_state(|st| {
        let par = st.agg_par.as_ref()?;
        Some((
            par.run,
            crate::pg::node_ptr(par.agg_hdr),
            par.hdr.map_or(ptr::null_mut(), |h| h.as_ptr()),
            par.have_total,
            par.dir_dp,
            crate::pg::node_ptr(par.dir_buf),
        ))
    })?
    else {
        return Ok(());
    };
    let end_res = crate::plan::s1::hybrid::exec::parallel_end(sh_ptr, run, agg_hdr)?;
    let escalated = end_res.0 != 0;
    let is_worker = end_res.1 != 0;
    let done_rescan = sh.with_state_mut(|st| {
        if let Some(par) = st.agg_par.as_mut() {
            par.run = 0;
            if is_rescan {
                par.published = false;
                par.have_total = false;
                return true;
            }
            if !hdr.is_null() && !have_total {
                // SAFETY: `hdr` points to the live shared-memory `CHybridParHdr` before DSM detach.
                unsafe { hybrid_par_hdr_totals_core(&*hdr, &mut par.totals) };
                if !agg_hdr.is_null() {
                    par.escalated = escalated;
                }
                par.have_total = true;
                par.hdr = None;
                par.agg_hdr = 0;
            }
        }
        false
    })?;
    if done_rescan {
        return Ok(());
    }
    if !is_worker {
        if dir_dp != INVALID_DSA_POINTER {
            let _ = crate::plan::s1::hybrid::exec::table_quals(sh_ptr, dir_dp)?;
        }
        if !dir_buf.is_null() {
            let _ = crate::plan::host::pg::free(dir_buf)?;
        }
        sh.with_state_mut(|st| {
            if let Some(par) = st.agg_par.as_mut() {
                par.dir_dp = INVALID_DSA_POINTER;
                par.dir_buf = 0;
                par.dir_len = 0;
            }
            st.shared_dir = 0;
        })?;
    }
    Ok(())
}
fn agg_par_init_or_reinit(
    sh: HybShell,
    pcxt: PgRef<'_, sift_abi::PgNode>,
    chunk: PgRef<'_, sift_abi::PgNode>,
    reinit: bool,
) -> Result<(), SiftError> {
    let sh_ptr = sh.as_ptr();
    let (heap, text_index, mcx, prev_run, prev_dp, prev_buf) = sh.with_state(|st| {
        let par = st.agg_par.as_ref().ok_or_else(|| SiftError::invalid("sift: missing parallel agg state"))?;
        Ok::<_, SiftError>((
            st.heap,
            st.text_index,
            crate::pg::node_ptr(par.mcx),
            par.run,
            par.dir_dp,
            crate::pg::node_ptr(par.dir_buf),
        ))
    })??;
    if reinit {
        if prev_run != 0 {
            let _ = crate::plan::s1::hybrid::exec::parallel_end(sh_ptr, prev_run, core::ptr::null_mut())?;
        }
        if prev_dp != INVALID_DSA_POINTER {
            let _ = crate::plan::s1::hybrid::exec::table_quals(sh_ptr, prev_dp)?;
        }
        if !prev_buf.is_null() {
            let _ = crate::plan::host::pg::free(prev_buf)?;
        }
        let nb = crate::plan::s1::hybrid::exec::worker_count(heap, pcxt.as_ptr())?;
        let nblocks = nb.0 as u32;
        let (step, units) = hybrid_par_plan_units(nblocks, nb.1 as i32, SIFT_SB_PAGES);
        sh.with_state_mut(|st| {
            if let Some(par) = st.agg_par.as_mut() {
                par.run = 0;
                par.dir_dp = INVALID_DSA_POINTER;
                par.dir_buf = 0;
                par.dir_len = 0;
                par.nblocks = nblocks;
                par.blk_step = step;
                par.n_units = units;
            }
            st.shared_dir = 0;
        })?;
    }
    let (mut dir_buf, mut dir_len, n_units, blk_step, nblocks) = sh.with_state(|st| {
        let par = st.agg_par.as_ref().ok_or_else(|| SiftError::invariant("hybrid agg_par missing"))?;
        Ok::<_, SiftError>((par.dir_buf, par.dir_len, par.n_units, par.blk_step, par.nblocks))
    })??;
    if dir_buf == 0 {
        let ex = crate::plan::s1::hybrid::exec::index_directory(sh_ptr, text_index)?;
        dir_buf = ex.0;
        dir_len = ex.1 as usize;
        sh.with_state_mut(|st| {
            if let Some(par) = st.agg_par.as_mut() {
                par.dir_buf = dir_buf;
                par.dir_len = dir_len;
            }
        })?;
    }
    let mut dp = INVALID_DSA_POINTER;
    if dir_buf != 0 && dir_len > 0 {
        let da = crate::plan::s1::hybrid::exec::scan_quals(sh_ptr, crate::pg::node_ptr(dir_buf), dir_len as u64)?;
        if da.0 != INVALID_DSA_POINTER {
            dp = da.0;
            let _ = crate::plan::host::pg::free(crate::pg::node_ptr(dir_buf))?;
            sh.with_state_mut(|st| {
                if let Some(par) = st.agg_par.as_mut() {
                    par.dir_buf = 0;
                    par.dir_dp = dp;
                }
                st.shared_dir = da.1;
            })?;
        }
    }
    let io_out = crate::plan::s1::hybrid::exec::parallel_launch(
        sh_ptr,
        Some(pcxt),
        Some(chunk),
        u64::from(n_units),
        if reinit { mcx } else { core::ptr::null_mut() },
        mem::size_of::<CHybridParHdr>() as i64,
    )?;
    let hdr_p = crate::pg::u64_ptr::<CHybridParHdr>(io_out.0);
    let agg_hdr = io_out.1;
    let agg_off = io_out.2 as usize;
    // SAFETY: `parallel_launch` returned a freshly allocated/attached `CHybridParHdr` in DSM.
    let hdr = unsafe { &mut *hdr_p };
    if !reinit {
        hdr.magic = SIFT_HYB_PAR_MAGIC;
        hdr.agg_off = agg_off;
    }
    hdr.n_units = n_units;
    hdr.blk_step = blk_step;
    hdr.nblocks = nblocks;
    hdr.dir_dp = dp;
    hybrid_par_hdr_init_core(hdr);
    sh.with_state_mut(|st| {
        if let Some(par) = st.agg_par.as_mut() {
            par.hdr = core::ptr::NonNull::new(hdr_p);
            par.agg_hdr = agg_hdr;
            par.published = false;
            par.have_total = false;
        }
    })
}
pub use crate::plan::hybrid::agg::dispatch::dispatch;
