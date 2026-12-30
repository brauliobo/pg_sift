use super::*;
use crate::hooks::pg_fields;
use crate::plan::host::pg;
use crate::plan::hybrid::state;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::hybrid::exec;
use core::mem;
use sift_planner::hybrid_scan::HybridParChunkBudgetArgs;
fn release_groups(group: u64, context: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if group != 0 {
        exec::group_free(group)?;
    }
    if !context.is_null() {
        pg::delete_context(context)?;
    }
    Ok(())
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        match entry {
            260 => {
                let (sh, estate) = (r.subject as usize as *mut sift_abi::PgNode, r.input);
                let (_, p) = hyb_shell_ptrs(sh)?;
                let cpriv = p[4] as usize as *mut sift_abi::PgList;
                let ints = pg_fields::nth(cpriv.cast_const(), 0);
                let host = ast::list_int(ints, 1)? as u32;
                let store_oid = ast::list_int(ints, 3)? as u32;
                let heap_oid = if host == SIFT_HYB_HOST_TABLE {
                    u64::from(store_oid)
                } else {
                    (exec::store_open(sh, u64::from(store_oid), 0)?.2) as usize as u64
                };
                let heap = exec::table_open(heap_oid)?;
                let ptr = hybrid_open(sh, estate, heap)?;
                let spec_list = pg_fields::nth(cpriv.cast_const(), 3);
                let ng_node = pg_fields::nth(cpriv.cast_const(), 4);
                let sp = exec::integer_value(sh, spec_list.cast(), ng_node)?;
                let spec = sp.0;
                let group_desc = sp.1 as usize as *mut sift_abi::PgNode;
                let reads_score = (sp.2 & 1) != 0;
                let ngroup = (sp.2 >> 32) as i32;
                let par_workers = (sp.3 & 0xffff_ffff) as i32;
                let par_strategy = (sp.3 >> 32) as u32;
                for i in 0..ngroup {
                    let _ = exec::copy_tuple_attribute(sh, group_desc, (i + 1) as u64)?;
                }
                let _ = exec::tupdesc_finalize(group_desc)?;
                let par_aware = (p[23] >> 32) != 0;
                {
                    let st = &mut *ptr;
                    st.spec = spec;
                    st.group_desc = (group_desc) as usize as u64;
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
                let (sh, slot) = (
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input as usize as *mut sift_abi::PgNode,
                );
                let (ptr, p) = hyb_shell_ptrs(sh)?;
                let natts = p[17] as i32;
                let (par_attached, par_info, ran, ngroup, spec, group_desc, tuple_cx) = {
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
                        (*ptr).tuple_cx as usize as *mut sift_abi::PgNode,
                    )
                };
                if par_attached {
                    let (agg_hdr, par_run, mcx) = par_info
                        .ok_or_else(|| SiftError::invariant("parallel hybrid state missing"))?;
                    check_interrupts()?;
                    let _ = pg::clear_tuple(slot)?;
                    let io_out = exec::scan_range_quals(
                        sh,
                        agg_hdr,
                        slot,
                        par_run,
                        mcx,
                        spec,
                        group_desc as i64,
                    )?;
                    if let Some(par) = (*ptr).agg_par.as_mut() {
                        par.run = io_out.1;
                    }
                    if io_out.0 != 0 {
                        for i in ngroup..natts {
                            let _ = executor::set_slot_value(slot, i as u64, 0, true)?;
                        }
                        r.out[0] = u64_p(pg::store_virtual(slot)?);
                    } else {
                        agg_par_publish(sh, ptr)?;
                        r.out[0] = 0;
                    }
                    return Ok(());
                }
                if !ran {
                    let st_snap = &*ptr;
                    let es_query_cxt = st_snap.es_query_cxt as usize as *mut sift_abi::PgNode;
                    let ops = st_snap.ops;
                    let heap = st_snap.heap;
                    let store_index = st_snap.store_index;
                    let reads_score = st_snap.reads_score;
                    let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(es_query_cxt.cast());
                    let gcx = pg::create_context(
                        es_query_cxt,
                        c"sift hybrid agg groups".as_ptr().cast_mut().cast(),
                    )?;
                    let batch_cx = pg::create_context(
                        gcx,
                        c"sift hybrid agg heap batch".as_ptr().cast_mut().cast(),
                    )?;
                    let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                    let group = exec::group_new(
                        spec as usize as *mut sift_abi::PgNode,
                        gcx,
                        group_desc as usize as *mut sift_abi::PgNode,
                    )?;
                    let fio_out = agg_fold_begin(sh, ops, spec, group, heap, store_index)?;
                    let fold = fio_out[0];
                    let cols_p = fio_out[1] as usize as *mut sift_abi::PgNode;
                    let ncols = fio_out[2] as usize;
                    let fcols = {
                        let ptr: *const CSiftAggFoldCol = cols_p.cast();
                        opt_slice(ptr, ncols)
                    };
                    let leaves: Vec<c_int> = fcols.iter().map(|c| c.leaf).collect();
                    (*ptr).gcx = u64_p(gcx);
                    (*ptr).batch_cx = u64_p(batch_cx);
                    (*ptr).ran = true;
                    (*ptr).group = u64_p(group);
                    (*ptr).fold = fold;
                    (*ptr).scored = reads_score;
                    (*ptr).leaves = leaves;
                    if hybrid_bind(sh)? {
                        fold_rows(sh, ptr, cols_p, ncols)?;
                    }
                    hybrid_finish(sh)?;
                    let _ = exec::fold_end(sh, ops, fold, &mut [0.0; 4])?;
                    let _ = exec::group_finish(group)?;
                }
                check_interrupts()?;
                let _ = pg::clear_tuple(slot)?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tuple_cx.cast());
                let group = (*ptr).group as usize as *mut sift_abi::PgNode;
                if exec::slot_info(group, slot)? != 0 {
                    for i in ngroup..natts {
                        let _ = executor::set_slot_value(slot, i as u64, 0, true)?;
                    }
                    r.out[0] = u64_p(pg::store_virtual(slot)?);
                } else {
                    r.out[0] = 0;
                }
            }
            262 => {
                let sh = r.subject as usize as *mut sift_abi::PgNode;
                let ptr = hyb_state_ptr(sh)?;
                agg_par_shutdown(sh, ptr, true)?;
                hybrid_finish(sh)?;
                let cxt = (*ptr).cxt as usize as *mut sift_abi::PgNode;
                release_groups((*ptr).group, (*ptr).gcx as usize as *mut sift_abi::PgNode)?;
                let _ = pg::reset_context(cxt)?;
                let _ = exec::add_scan_stats(sh, 1)?;
                {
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
                let _ = exec::custom_rescan(sh)?;
            }
            263 => {
                let sh = r.subject as usize as *mut sift_abi::PgNode;
                let ptr = hyb_state_ptr(sh)?;
                agg_par_publish(sh, ptr)?;
                agg_par_shutdown(sh, ptr, false)?;
                hybrid_finish(sh)?;
                let heap = (*ptr).heap as usize as *mut sift_abi::PgNode;
                release_groups((*ptr).group, (*ptr).gcx as usize as *mut sift_abi::PgNode)?;
                hybrid_close(sh)?;
                let _ = exec::table_close(heap)?;
            }
            264 => {
                let (sh, ancestors, es) = (
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input,
                    r.context as usize as *mut sift_abi::PgNode,
                );
                hybrid_explain_strategy(sh, ancestors, es)?;
                let (ptr, p) = hyb_shell_ptrs(sh)?;
                let wm_kb = p[19] as i64;
                let store_index = (*ptr).store_index as usize as *mut sift_abi::PgNode;
                if !store_index.is_null() {
                    let name = exec::scope_catalog(store_index)?;
                    hyb_explain_text(es, c"Index", name.cast())?;
                }
                let fl = exec::explainstate_analyze_fields(es)?;
                if (fl & 1) == 0 {
                    return Ok(());
                }
                let verbose = (fl & 2) != 0;
                let fs = exec::add_scan_stats(sh, 0)?;
                let (
                    mut chunks,
                    mut bridge_tids,
                    mut gs,
                    mut gsk,
                    mut ra,
                    mut hvr,
                    recheck_all,
                    point_rows,
                    group,
                    par_snap,
                ) = {
                    let st = &*ptr;
                    let ps = st.agg_par.as_ref().map(|par| {
                        (
                            par.have_total,
                            par.escalated,
                            par.strategy,
                            par.par_workers,
                            par.totals,
                        )
                    });
                    (
                        st.stats.chunks,
                        st.stats.bridge_tids + st.a_stats.bridge_tids,
                        st.granules_seen,
                        st.granules_skipped,
                        fs.0,
                        fs.1,
                        st.recheck_all,
                        st.point_rows,
                        st.group as usize as *mut sift_abi::PgNode,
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
                    let bb = (wm_kb.max(1) as u64) * 1024
                        / 2
                        / u64::from((par_workers + 1).max(1) as u32);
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
                if verbose && !group.is_null() {
                    let mode = sift_agg_group_mode(group.cast_const().cast());
                    hyb_explain_text(es, c"Grouping Method", mode)?;
                }
            }
            265 => {
                let (sh, pcxt, chunk) = (
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input as usize as *mut sift_abi::PgNode,
                    r.context as usize as *mut sift_abi::PgNode,
                );
                let ptr = hyb_state_ptr(sh)?;
                if (*ptr).agg_par.is_none() {
                    return Ok(());
                }
                match r.mode {
                    0 => {
                        let (spec, heap, text_index, mcx, mut dir_buf, mut dir_len) = {
                            let par = (*ptr)
                                .agg_par
                                .as_ref()
                                .ok_or_else(|| SiftError::invariant("hybrid agg_par missing"))?;
                            (
                                (*ptr).spec as usize as *mut sift_abi::PgNode,
                                (*ptr).heap as usize as *mut sift_abi::PgNode,
                                (*ptr).text_index,
                                par.mcx as usize as *mut sift_abi::PgNode,
                                par.dir_buf,
                                par.dir_len,
                            )
                        };
                        let mut io_f: [f64; 4] = [0.0; 4];
                        let (io_out, dir_buf, dir_len) = {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcx.cast());
                            let io_out =
                                exec::parallel_shape(sh, pcxt, spec, mcx, heap, &mut io_f)?;
                            if dir_buf == 0 {
                                let ex = exec::index_directory(sh, text_index)?;
                                dir_buf = ex.0;
                                dir_len = ex.1 as usize;
                            }
                            (io_out, dir_buf, dir_len)
                        };
                        let nblocks = (io_out.0 & 0xffff_ffff) as u32;
                        let nworkers = (io_out.0 >> 32) as i32;
                        let (step, units) = hybrid_par_plan_units(nblocks, nworkers, SIFT_SB_PAGES);
                        let budget = hybrid_par_chunk_budget(HybridParChunkBudgetArgs {
                            groups_est: io_f[0],
                            naggs: (io_out.1 & 0xffff_ffff) as i32,
                            rec_hdr_sz: io_f[1] as usize,
                            acc_sz: io_f[2] as usize,
                            nparticipants: nworkers + 1,
                            radix_nparts: (io_out.1 >> 32) as u32,
                            radix_chunk_sz: io_f[3] as usize,
                            hash_limit: io_out.2 as usize,
                            pool_max: SIFT_RADIX_DSM_POOL_MAX_BYTES,
                        });
                        if let Some(par) = (*ptr).agg_par.as_mut() {
                            par.dir_buf = dir_buf;
                            par.dir_len = dir_len;
                            par.nblocks = nblocks;
                            par.blk_step = step;
                            par.n_units = units;
                        }
                        let fio_out = {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcx.cast());
                            let mut fio_f: [f64; 4] = [budget, 0.0, 0.0, 0.0];
                            exec::parallel_initialize(
                                sh,
                                pcxt,
                                spec,
                                io_out.3,
                                dir_buf as usize as *mut sift_abi::PgNode,
                                dir_len as u64,
                                mem::size_of::<CHybridParHdr>() as i64,
                                &mut fio_f,
                            )?
                        };
                        r.out[0] = fio_out;
                    }
                    1 => agg_par_init_or_reinit(sh, ptr, pcxt, chunk, false)?,
                    2 => agg_par_init_or_reinit(sh, ptr, pcxt, chunk, true)?,
                    3 => {
                        let aligned = exec::parallel_attach(sh, chunk, 0)?.0;
                        let hdr = aligned.cast::<CHybridParHdr>();
                        let (magic, agg_off, dir_dp) =
                            ((*hdr).magic, (*hdr).agg_off, (*hdr).dir_dp);
                        if magic != SIFT_HYB_PAR_MAGIC {
                            return Err(SiftError::invalid(
                                "sift: leader initialized hybrid parallel shared block",
                            ));
                        }
                        let wa = exec::parallel_attach(sh, chunk, agg_off as u64)?;
                        let sdir = if dir_dp != INVALID_DSA_POINTER {
                            exec::index_quals(sh, dir_dp)?
                        } else {
                            core::ptr::null_mut()
                        };
                        if let Some(par) = (*ptr).agg_par.as_mut() {
                            par.hdr = wa.0.cast();
                            par.agg_hdr = u64_p(wa.1);
                            par.published = false;
                        }
                        (*ptr).shared_dir = u64_p(sdir);
                    }
                    _ => {
                        agg_par_publish(sh, ptr)?;
                        agg_par_shutdown(sh, ptr, false)?;
                    }
                }
            }
            266 => match r.mode {
                0 => {
                    let (sh, group, first, n) = (
                        r.subject as usize as *mut sift_abi::PgNode,
                        r.input as usize as *mut sift_abi::PgNode,
                        r.context as u32,
                        r.target as u32,
                    );
                    let (ptr, p) = hyb_shell_ptrs(sh)?;
                    let wm_kb = p[19] as i64;
                    let (
                        n_units,
                        blk_step,
                        es_query_cxt,
                        mut gcx,
                        par_bound,
                        par_empty,
                        spec,
                        ops,
                        heap,
                        store_index,
                        cxt,
                    ) = {
                        let par = (*ptr)
                            .agg_par
                            .as_ref()
                            .ok_or_else(|| SiftError::invariant("hybrid agg_par missing"))?;
                        (
                            (*par.hdr).n_units,
                            (*par.hdr).blk_step,
                            (*ptr).es_query_cxt as usize as *mut sift_abi::PgNode,
                            (*ptr).gcx as usize as *mut sift_abi::PgNode,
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
                    let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(es_query_cxt.cast());
                    if gcx.is_null() {
                        gcx = pg::create_context(
                            es_query_cxt,
                            c"sift hybrid agg par fold".as_ptr().cast_mut().cast(),
                        )?;
                        (*ptr).gcx = u64_p(gcx);
                    }
                    if !par_bound {
                        {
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
                        let fold = {
                            let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                            let fio_out = agg_fold_begin(sh, ops, spec, group, heap, store_index)?;
                            let fold = fio_out[0];
                            let fcols = opt_slice(
                                fio_out[1] as usize as *const CSiftAggFoldCol,
                                fio_out[2] as usize,
                            );
                            let leaves: Vec<c_int> = fcols.iter().map(|c| c.leaf).collect();
                            (*ptr).fold = fold;
                            (*ptr).leaves = leaves;
                            fold
                        };
                        if !hybrid_bind(sh)? {
                            let _ = exec::fold_end(sh, ops, fold, &mut [0.0; 4])?;
                            let _ = pg::reset_context(gcx)?;
                            (*ptr).par_empty = true;
                            (*ptr).fold = 0;
                            return Ok(());
                        }
                        hybrid_open_visibility(sh)?;
                        let (exact_quals, res_st, ex_st, hints_exact, host, is_table, par_workers) = (
                            (*ptr).exact_quals,
                            (*ptr).residual_state,
                            (*ptr).exists_state,
                            (*ptr).hints_exact,
                            (*ptr).host,
                            (*ptr).is_table,
                            (*ptr).agg_par.as_ref().map_or(1, |p| p.par_workers),
                        );
                        let recheck_all =
                            !(exact_quals && res_st == 0 && (ex_st == 0 || hints_exact));
                        state::hyb_set_host_quals(sh, host, is_table, exact_quals)?;
                        let budget = (wm_kb.max(1) as u64) * 1024
                            / 2
                            / u64::from((par_workers + 1).max(1) as u32);
                        let run = exec::begin_hybrid(
                            sh,
                            cxt,
                            u64::from(SIFT_HYB_BM25_TO_COL),
                            budget,
                            1,
                            0,
                        )?;
                        (*ptr).recheck_all = recheck_all;
                        (*ptr).run = run;
                    } else if par_empty {
                        return Ok(());
                    } else {
                        let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                        let fold = agg_fold_begin(sh, ops, spec, group, heap, store_index)?[0];
                        (*ptr).fold = fold;
                    }
                    {
                        let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                        let (plan, run, fold) = {
                            (*ptr).par_blk_lo = blk_lo;
                            (*ptr).par_blk_hi = blk_hi;
                            (*ptr).par_range_done = false;
                            (*ptr).agg_pm_word = SIFT_OFFMASK_WORDS as c_int;
                            ((*ptr).plan, (*ptr).run, (*ptr).fold)
                        };
                        let it = exec::iter_begin(sh, plan, 2)?;
                        (*ptr).agg_it = u64_p(it);
                        let _ = exec::emit_chunk(sh, run, 3, 2, 0)?;
                        let _ = exec::iter_end(it)?;
                        let _ = exec::fold_end(sh, ops, fold, &mut [0.0; 4])?;
                        (*ptr).agg_it = 0;
                        (*ptr).fold = 0;
                    }
                    let _ = pg::reset_context(gcx)?;
                }
                1 => {
                    let ptr = hyb_state_ptr(r.subject as usize as *mut sift_abi::PgNode)?;
                    let res = if (*ptr).par_range_done {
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
                    };
                    if let Some((lo, hi)) = res {
                        ptr::write_unaligned(r.input as usize as *mut u32, lo);
                        ptr::write_unaligned(r.context as usize as *mut u32, hi);
                        r.out[0] = 1;
                    }
                }
                2 => {
                    let ptr = hyb_state_ptr(r.subject as usize as *mut sift_abi::PgNode)?;
                    let has = hyb_par_iter_hit_impl(
                        r.subject as usize as *mut sift_abi::PgNode,
                        ptr,
                        r.input as usize as *mut u64,
                        r.context as usize as *mut f32,
                    )?;
                    r.out[0] = u64::from(has);
                }
                _ => {
                    let ptr = hyb_state_ptr(r.subject as usize as *mut sift_abi::PgNode)?;
                    let (it, pm_u) = ((*ptr).agg_it, (*ptr).pm_ptr);
                    if exec::iter_next(it, pm_u)? != 0 {
                        let pm_ref = &*hyb_pm_ptr(&*ptr);
                        ptr::write_unaligned(r.input as usize as *mut u32, pm_ref.blk);
                        sift_pg_base::guard::copy_opt(
                            pm_ref.offmask.as_ptr(),
                            r.context as usize as *mut u64,
                            SIFT_OFFMASK_WORDS,
                        );
                        r.out[0] = 1;
                    }
                }
            },
            267 => {
                let ptr = hyb_state_ptr(r.subject as usize as *mut sift_abi::PgNode)?;
                hyb_fold_sink_impl(r.subject, ptr, r.input, r.mode != 0)?;
            }
            _ => {
                return Err(SiftError::invalid(format!(
                    "s1_hybrid_exec: unknown entry {entry}"
                )));
            }
        }
        Ok(())
    }
}
