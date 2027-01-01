use super::*;
use crate::hooks::pg_fields;
use crate::plan::common::StoredHandle;
use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::hybrid::exec;
use core::mem;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_planner::hybrid_scan::HybridParChunkBudgetArgs;
fn release_groups(sh: HybShell<'_>) -> Result<(), SiftError> {
    let (group, context) = sh.with_state_mut(|st| {
        st.batch_cx = None;
        (st.group.take(), st.gcx.take())
    })?;
    if let Some(group) = group {
        exec::group_free(u64_p(group.as_ptr()))?;
    }
    if let Some(context) = context {
        pg::delete_context(context.as_ptr().cast())?;
    }
    Ok(())
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: `S1Io` handles are provided by the C hybrid aggregate callbacks (`semi.c`).
    unsafe {
        let sh = HybShell::from_callback(r)?;
        match entry {
            260 => {
                let p = sh.shell_fields()?;
                let cpriv = crate::pg::u64_ptr::<sift_abi::PgList>(p[4]);
                let ints = pg_fields::nth(cpriv.cast_const(), 0);
                let host = ast::list_int(PgRef::from_raw(ints), 1)? as u32;
                let store_oid = ast::list_int(PgRef::from_raw(ints), 3)? as u32;
                let heap_oid = if host == SIFT_HYB_HOST_TABLE {
                    u64::from(store_oid)
                } else {
                    exec::store_open(&sh, u64::from(store_oid), 0)?.2
                };
                let heap = exec::table_open(heap_oid)?;
                let heap_ref = heap.node().ok_or_else(|| SiftError::invalid("sift: null aggregate heap"))?;
                hybrid_open(sh, PgRef::from_raw(crate::pg::node_ptr(r.input)), heap_ref)?;
                let spec_list = pg_fields::nth(cpriv.cast_const(), 3);
                let ng_node = pg_fields::nth(cpriv.cast_const(), 4);
                let sp = exec::integer_value(sh, PgRef::from_raw(spec_list.cast()), PgRef::from_raw(ng_node))?;
                let spec = sp.0;
                let group_desc = crate::pg::node_ptr(sp.1);
                let reads_score = (sp.2 & 1) != 0;
                let ngroup = (sp.2 >> 32) as i32;
                let par_workers = (sp.3 & 0xffff_ffff) as i32;
                let par_strategy = (sp.3 >> 32) as u32;
                for i in 0..ngroup {
                    let _ = exec::copy_tuple_attribute(sh, PgRef::from_raw(group_desc), (i + 1) as u64)?;
                }
                let _ = exec::tupdesc_finalize(PgRef::from_raw(group_desc))?;
                let par_aware = (p[23] >> 32) != 0;
                sh.with_state_mut(|st| {
                    st.spec = spec;
                    st.group_desc = group_desc as usize as u64;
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
                })?;
            }
            261 => {
                let slot = crate::pg::node_ptr(r.input);
                let p = sh.shell_fields()?;
                let natts = p[17] as i32;
                let (par_attached, par_info, ran, ngroup, spec, group_desc, tuple_cx) = sh.with_state(|st| {
                    let pi = st
                        .agg_par
                        .as_ref()
                        .filter(|par| par.hdr.is_some() && par.agg_hdr != 0)
                        .map(|par| (par.agg_hdr, par.run, par.mcx));
                    (
                        pi.is_some(),
                        pi,
                        st.ran,
                        st.ngroup,
                        st.spec,
                        st.group_desc,
                        st.tuple_cx.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                    )
                })?;
                if par_attached {
                    let (agg_hdr, par_run, mcx) =
                        par_info.ok_or_else(|| SiftError::invariant("parallel hybrid state missing"))?;
                    check_interrupts()?;
                    let _ = pg::clear_tuple(slot)?;
                    let io_out = exec::scan_range_quals(
                        sh,
                        agg_hdr,
                        PgRef::from_raw(slot),
                        par_run,
                        mcx,
                        spec,
                        group_desc as i64,
                    )?;
                    sh.with_state_mut(|st| {
                        if let Some(par) = st.agg_par.as_mut() {
                            par.run = io_out.1;
                        }
                    })?;
                    if io_out.0 != 0 {
                        for i in ngroup..natts {
                            let _ = executor::set_slot_value(PgRef::from_raw(slot), i as u64, 0, true)?;
                        }
                        r.out[0] = u64_p(pg::store_virtual(slot)?);
                    } else {
                        agg_par_publish(sh)?;
                        r.out[0] = 0;
                    }
                    return Ok(());
                }
                if !ran {
                    let (es_query_cxt, ops, heap, store_index, reads_score) = sh.with_state(|st| {
                        (
                            st.es_query_cxt.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                            st.ops,
                            st.heap,
                            st.store_index,
                            st.reads_score,
                        )
                    })?;
                    let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(es_query_cxt.cast());
                    let gcx = pg::create_context(es_query_cxt, c"sift hybrid agg groups".as_ptr().cast())?;
                    let batch_cx = pg::create_context(gcx, c"sift hybrid agg heap batch".as_ptr().cast())?;
                    let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                    let group = crate::plan::group::driver::lifecycle::group_new_run(
                        &*crate::pg::u64_const(spec),
                        &*gcx.cast(),
                        PgRef::from_raw(crate::pg::node_ptr(group_desc)),
                        0,
                        true,
                    )?
                    .as_ptr()
                    .cast::<sift_abi::PgNode>();
                    let fio_out = agg_fold_begin(sh, ops, spec, PgRef::from_raw(group), heap, store_index)?;
                    let fold = fio_out[0];
                    let cols_p = crate::pg::node_ptr(fio_out[1]);
                    let ncols = fio_out[2] as usize;
                    let fcols = {
                        let ptr: *const CSiftAggFoldCol = cols_p.cast();
                        opt_slice(ptr, ncols)
                    };
                    let leaves: Vec<c_int> = fcols.iter().map(|c| c.leaf).collect();
                    sh.with_state_mut(|st| {
                        st.gcx = core::ptr::NonNull::new(gcx.cast());
                        st.batch_cx = core::ptr::NonNull::new(batch_cx.cast());
                        st.ran = true;
                        st.group = core::ptr::NonNull::new(group.cast());
                        st.fold = fold;
                        st.scored = reads_score;
                        st.leaves = leaves;
                    })?;
                    if hybrid_bind(sh)? {
                        fold_rows(sh, fcols)?;
                    }
                    hybrid_finish(sh)?;
                    let _ = exec::fold_end(sh, ops, fold, &mut [0.0; 4])?;
                    crate::plan::group::driver::lifecycle::group_finish_run(&mut *group.cast())?;
                }
                check_interrupts()?;
                let _ = pg::clear_tuple(slot)?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tuple_cx.cast());
                let group = sh.with_state(|st| st.group.borrow().as_ptr().cast::<sift_abi::PgNode>())?;
                let cells = pg::slot_info(slot, 0)?;
                if crate::plan::group::driver::lifecycle::group_next_run(
                    &mut *group.cast(),
                    crate::guard::opt_slice_mut(cells.values.cast(), ngroup as usize),
                    crate::guard::opt_slice_mut(cells.nulls.cast(), ngroup as usize),
                )? {
                    for i in ngroup..natts {
                        let _ = executor::set_slot_value(PgRef::from_raw(slot), i as u64, 0, true)?;
                    }
                    r.out[0] = u64_p(pg::store_virtual(slot)?);
                } else {
                    r.out[0] = 0;
                }
            }
            262 => {
                agg_par_shutdown(sh, true)?;
                hybrid_finish(sh)?;
                let cxt = sh.with_state(|st| crate::pg::node_ptr(st.cxt))?;
                release_groups(sh)?;
                let _ = pg::reset_context(cxt)?;
                let _ = exec::add_scan_stats(sh, 1)?;
                sh.with_state_mut(|st| {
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
                })?;
                let _ = exec::custom_rescan(sh)?;
            }
            263 => {
                agg_par_publish(sh)?;
                agg_par_shutdown(sh, false)?;
                hybrid_finish(sh)?;
                let heap = sh.with_state(|st| crate::pg::node_ptr(st.heap))?;
                release_groups(sh)?;
                hybrid_close(sh)?;
                let _ = exec::table_close(PgRef::from_raw(heap))?;
            }
            264 => {
                let es = PgRef::from_raw(crate::pg::node_ptr(r.context))
                    .ok_or_else(|| SiftError::invalid("sift: null explain state"))?;
                hybrid_explain_strategy(sh, r.input, es)?;
                let wm_kb = sh.work_mem_kb()?;
                let store_index = sh.with_state(|st| crate::pg::node_ptr(st.store_index))?;
                if !store_index.is_null() {
                    let name = exec::scope_catalog(PgRef::from_raw(store_index))?;
                    if name.is_none() {
                        return Err(SiftError::invariant("missing hybrid index name"));
                    }
                    hyb_explain_cstr(es, c"Index", core::ffi::CStr::from_ptr(name.as_ptr().cast()))?;
                }
                let fl = exec::explainstate_analyze_fields(PgRef::from_raw(es.as_ptr()))?;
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
                ) = sh.with_state(|st| {
                    let ps = st
                        .agg_par
                        .as_ref()
                        .map(|par| (par.have_total, par.escalated, par.strategy, par.par_workers, par.totals));
                    (
                        st.stats.chunks,
                        st.stats.bridge_tids + st.a_stats.bridge_tids,
                        st.granules_seen,
                        st.granules_skipped,
                        fs.0,
                        fs.1,
                        st.recheck_all,
                        st.point_rows,
                        st.group.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                        ps,
                    )
                })?;
                if let Some((have_total, escalated, strategy, par_workers, totals)) = par_snap {
                    if have_total {
                        let sname = if escalated { c"radix" } else { sift_agg_par_strategy_name(strategy as c_int) };
                        hyb_explain_cstr(es, c"Parallel Strategy", sname)?;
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
                if verbose && !group.is_null() {
                    let mode = sift_agg_group_mode(&*group.cast());
                    hyb_explain_cstr(es, c"Grouping Method", core::ffi::CStr::from_ptr(mode))?;
                }
            }
            265 => {
                let (pcxt, chunk) = (crate::pg::node_ptr(r.input), crate::pg::node_ptr(r.context));
                if sh.with_state(|st| st.agg_par.is_none())? {
                    return Ok(());
                }
                match r.mode {
                    0 => {
                        let (spec, heap, text_index, mcx, mut dir_buf, mut dir_len) = sh.with_state(|st| {
                            let par =
                                st.agg_par.as_ref().ok_or_else(|| SiftError::invariant("hybrid agg_par missing"))?;
                            Ok::<_, SiftError>((
                                crate::pg::node_ptr(st.spec),
                                crate::pg::node_ptr(st.heap),
                                st.text_index,
                                crate::pg::node_ptr(par.mcx),
                                par.dir_buf,
                                par.dir_len,
                            ))
                        })??;
                        let mut io_f: [f64; 4] = [0.0; 4];
                        let (io_out, dir_buf, dir_len) = {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcx.cast());
                            let io_out = exec::parallel_shape(
                                sh,
                                PgRef::from_raw(pcxt),
                                PgRef::from_raw(spec),
                                PgRef::from_raw(mcx),
                                PgRef::from_raw(heap),
                                &mut io_f,
                            )?;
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
                        sh.with_state_mut(|st| {
                            if let Some(par) = st.agg_par.as_mut() {
                                par.dir_buf = dir_buf;
                                par.dir_len = dir_len;
                                par.nblocks = nblocks;
                                par.blk_step = step;
                                par.n_units = units;
                            }
                        })?;
                        let fio_out = {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcx.cast());
                            let mut fio_f: [f64; 4] = [budget, 0.0, 0.0, 0.0];
                            exec::parallel_initialize(
                                sh,
                                PgRef::from_raw(pcxt),
                                PgRef::from_raw(spec),
                                io_out.3,
                                PgRef::from_raw(crate::pg::node_ptr(dir_buf)),
                                dir_len as u64,
                                mem::size_of::<CHybridParHdr>() as i64,
                                &mut fio_f,
                            )?
                        };
                        r.out[0] = fio_out;
                    }
                    1 | 2 => {
                        let pcxt_r =
                            PgRef::from_raw(pcxt).ok_or_else(|| SiftError::invalid("sift: null parallel context"))?;
                        let chunk_r =
                            PgRef::from_raw(chunk).ok_or_else(|| SiftError::invalid("sift: null parallel chunk"))?;
                        agg_par_init_or_reinit(sh, pcxt_r, chunk_r, r.mode == 2)?;
                    }
                    3 => {
                        let aligned = exec::parallel_attach(sh, PgRef::from_raw(chunk), 0)?.0;
                        let hdr = aligned.as_ptr().cast::<CHybridParHdr>();
                        let (magic, agg_off, dir_dp) = ((*hdr).magic, (*hdr).agg_off, (*hdr).dir_dp);
                        if magic != SIFT_HYB_PAR_MAGIC {
                            return Err(SiftError::invalid("sift: leader initialized hybrid parallel shared block"));
                        }
                        let wa = exec::parallel_attach(sh, PgRef::from_raw(chunk), agg_off as u64)?;
                        let sdir = if dir_dp != INVALID_DSA_POINTER { exec::index_quals(&sh, dir_dp)? } else { None };
                        sh.with_state_mut(|st| {
                            if let Some(par) = st.agg_par.as_mut() {
                                par.hdr = core::ptr::NonNull::new(wa.0.as_ptr().cast());
                                par.agg_hdr = u64_p(wa.1.as_ptr());
                                par.published = false;
                            }
                            st.shared_dir = u64_p(sdir.as_ptr());
                        })?;
                    }
                    _ => {
                        agg_par_publish(sh)?;
                        agg_par_shutdown(sh, false)?;
                    }
                }
            }
            266 => match r.mode {
                0 => {
                    let (group, first, n) = (crate::pg::node_ptr(r.input), r.context as u32, r.target as u32);
                    let wm_kb = sh.work_mem_kb()?;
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
                    ) = sh.with_state(|st| {
                        let par = st.agg_par.as_ref().ok_or_else(|| SiftError::invariant("hybrid agg_par missing"))?;
                        let hdr = par.hdr.ok_or_else(|| SiftError::invariant("missing parallel aggregate header"))?;
                        Ok::<_, SiftError>((
                            (*hdr.as_ptr()).n_units,
                            (*hdr.as_ptr()).blk_step,
                            st.es_query_cxt.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                            st.gcx.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                            st.par_bound,
                            st.par_empty,
                            st.spec,
                            st.ops,
                            st.heap,
                            st.store_index,
                            st.cxt,
                        ))
                    })??;
                    let (blk_lo, blk_hi) = hybrid_par_morsel_blocks(first, n, n_units, blk_step);
                    let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(es_query_cxt.cast());
                    if gcx.is_null() {
                        gcx = pg::create_context(es_query_cxt, c"sift hybrid agg par fold".as_ptr().cast())?;
                        sh.with_state_mut(|st| st.gcx = core::ptr::NonNull::new(gcx.cast()))?;
                    }
                    if !par_bound {
                        sh.with_state_mut(|st| {
                            st.par_bound = true;
                            st.par_b_only = true;
                            st.dir = SIFT_HYB_BM25_TO_COL;
                            if st.adaptive {
                                st.resolved = true;
                            }
                            st.reads_score = false;
                            st.scored = false;
                        })?;
                        let fold = {
                            let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                            let fio_out = agg_fold_begin(sh, ops, spec, PgRef::from_raw(group), heap, store_index)?;
                            let fold = fio_out[0];
                            let fcols =
                                opt_slice(crate::pg::u64_const::<CSiftAggFoldCol>(fio_out[1]), fio_out[2] as usize);
                            let leaves: Vec<c_int> = fcols.iter().map(|c| c.leaf).collect();
                            sh.with_state_mut(|st| {
                                st.fold = fold;
                                st.leaves = leaves;
                            })?;
                            fold
                        };
                        if !hybrid_bind(sh)? {
                            let _ = exec::fold_end(sh, ops, fold, &mut [0.0; 4])?;
                            let _ = pg::reset_context(gcx)?;
                            sh.with_state_mut(|st| {
                                st.par_empty = true;
                                st.fold = 0;
                            })?;
                            return Ok(());
                        }
                        hybrid_open_visibility(sh)?;
                        let (exact_quals, res_st, ex_st, hints_exact, host, is_table, par_workers) =
                            sh.with_state(|st| {
                                (
                                    st.exact_quals,
                                    st.residual_state,
                                    st.exists_state,
                                    st.hints_exact,
                                    st.host,
                                    st.is_table,
                                    st.agg_par.as_ref().map_or(1, |p| p.par_workers),
                                )
                            })?;
                        let recheck_all = !(exact_quals && res_st == 0 && (ex_st == 0 || hints_exact));
                        sh.set_host_quals(host, is_table, exact_quals)?;
                        let budget = (wm_kb.max(1) as u64) * 1024 / 2 / u64::from((par_workers + 1).max(1) as u32);
                        let run = exec::begin_hybrid(sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 1, 0)?;
                        sh.with_state_mut(|st| {
                            st.recheck_all = recheck_all;
                            st.run = run;
                        })?;
                    } else if par_empty {
                        return Ok(());
                    } else {
                        let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                        let fold = agg_fold_begin(sh, ops, spec, PgRef::from_raw(group), heap, store_index)?[0];
                        sh.with_state_mut(|st| st.fold = fold)?;
                    }
                    {
                        let _mcxt_g = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                        let (run, fold) = sh.with_state_mut(|st| {
                            st.par_blk_lo = blk_lo;
                            st.par_blk_hi = blk_hi;
                            (st.run, st.fold)
                        })?;
                        sh.offer_range(blk_lo, blk_hi)?;
                        sh.begin_pages(2)?;
                        let _ = exec::emit_chunk(sh, run, 3, 2, 0)?;
                        sh.end_pages()?;
                        let _ = exec::fold_end(sh, ops, fold, &mut [0.0; 4])?;
                        sh.with_state_mut(|st| {
                            st.fold = 0;
                        })?;
                    }
                    let _ = pg::reset_context(gcx)?;
                }
                1 => {
                    if let Some((blk_lo, blk_hi)) = sh.claim_range()? {
                        let lo = blk_lo / SIFT_SB_PAGES;
                        let hi =
                            if blk_hi == INVALID_BLOCK_NUMBER { u32::MAX } else { (blk_hi - 1) / SIFT_SB_PAGES + 1 };
                        ptr::write_unaligned(crate::pg::u64_ptr::<u32>(r.input), lo);
                        ptr::write_unaligned(crate::pg::u64_ptr::<u32>(r.context), hi);
                        r.out[0] = 1;
                    }
                }
                2 => {
                    if let Some((k, sc)) = hyb_par_iter_hit_impl(sh)? {
                        ptr::write_unaligned(crate::pg::u64_ptr::<u64>(r.input), k);
                        ptr::write_unaligned(crate::pg::u64_ptr::<f32>(r.context), sc);
                        r.out[0] = 1;
                    } else {
                        ptr::write_unaligned(crate::pg::u64_ptr::<f32>(r.context), 0.0);
                        r.out[0] = 0;
                    }
                }
                _ => {
                    if let Some(page) = sh.next_page()? {
                        let (blk, offmask) = (page.blk, page.offmask);
                        ptr::write_unaligned(crate::pg::u64_ptr::<u32>(r.input), blk);
                        sift_pg_base::guard::copy_opt(
                            offmask.as_ptr(),
                            crate::pg::u64_ptr::<u64>(r.context),
                            SIFT_OFFMASK_WORDS,
                        );
                        r.out[0] = 1;
                    }
                }
            },
            267 => {
                let b = &*crate::pg::u64_const::<CSiftHybridBatch>(r.input);
                hyb_fold_sink_impl(sh, b, r.mode != 0)?;
            }
            _ => {
                return Err(SiftError::invalid(format!("s1_hybrid_exec: unknown entry {entry}")));
            }
        }
        Ok(())
    }
}
