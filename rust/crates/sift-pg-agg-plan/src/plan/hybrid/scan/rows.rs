use super::*;
use crate::plan::common::StoredHandle;
use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::exec::executor;
use crate::plan::s1::hybrid::exec;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn start_scan(sh: HybShell<'_>) -> Result<(), SiftError> {
    let cxt = sh.with_state(|st| st.cxt)?;
    // SAFETY: `cxt` is the live scan memory context owned by `sh`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(crate::pg::node_ptr(cxt).cast()) };
    if !hybrid_bind(sh)? {
        return Ok(());
    }
    let wm_kb = sh.work_mem_kb()?;
    let (dir, has_par_scan, covered, or_col_empty, heap, text_index, plan) =
        sh.with_state(|st| (st.dir, st.has_par_scan, st.covered, st.or_col_empty, st.heap, st.text_index, st.plan))?;
    if dir == SIFT_HYB_OR {
        let dv = exec::plan_dir_version(plan)?;
        let _ = exec::hybrid_fields(sh, heap, text_index, dv)?;
        let ts = exec::begin_or_rows(&sh)?;
        sh.with_state_mut(|st| {
            st.vis_open = true;
            st.or_rows = core::ptr::NonNull::new(ts.0.as_ptr().cast());
            st.or_slot = core::ptr::NonNull::new(ts.1.as_ptr().cast());
            st.or_taken_max = hyb_or_taken_max(wm_kb);
            st.or_taken.clear();
            st.scan_columns = covered;
        })?;
        hyb_start_or_tail(sh, or_col_empty, false)?;
    } else if has_par_scan {
        let (exact_quals, host, is_table) = sh.with_state_mut(|st| {
            st.dir = SIFT_HYB_BM25_TO_COL;
            st.resolved = true;
            st.point = false;
            st.fetch_heap = !st.covered || !st.exact_quals;
            (st.exact_quals, st.host, st.is_table)
        })?;
        sh.set_host_quals(host, is_table, exact_quals)?;
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let run = exec::begin_hybrid(sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 0, 1)?;
        sh.with_state_mut(|st| st.run = run)?;
        hybrid_open_visibility(sh)?;
        let it = exec::iter_begin(&sh, plan, 1)?;
        sh.with_state_mut(|st| {
            st.matches_mut().map(|mk| {
                mk.it = core::ptr::NonNull::new(it.as_ptr().cast());
                mk.word = SIFT_OFFMASK_WORDS as c_int;
            })
        })??;
    } else if hybrid_runtime_route(sh, false)? {
        let (dir2, ranked, scored, ties, k, exact_quals, host, is_table, plan2) = sh.with_state(|st| {
            (
                st.dir,
                st.ranked,
                st.scored,
                st.ties,
                st.k,
                st.exact_quals,
                st.host,
                st.is_table,
                crate::pg::node_ptr(st.plan),
            )
        })?;
        let a = dir2 == SIFT_HYB_COL_TO_BM25;
        // SAFETY: `plan2` is the live BM25 plan handle owned by `sh` (or null).
        let plan_docs = hyb_plan_docs(unsafe { PgRef::from_raw(plan2) })?;
        let point = !a && plan_docs <= SIFT_TIDB_POINT_MAX;
        sh.with_state_mut(|st| {
            st.point = point;
            st.fetch_heap = !st.covered || !exact_quals;
        })?;
        sh.set_host_quals(host, is_table, exact_quals)?;
        if !a && !point && !ranked && !scored {
            hybrid_unscored_plan(sh)?;
        }
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let lim_and_bc = if a { 0u64 } else { 1u64 | ((if ranked { k.max(0) as u64 } else { 0 }) << 1) };
        let run = exec::begin_hybrid(sh, cxt, u64::from(dir2), budget, 0, lim_and_bc)?;
        sh.with_state_mut(|st| st.run = run)?;
        if a {
            // SAFETY: begin_hybrid returned this live run, which owns its nonempty bridge.
            let bridge = unsafe {
                let (raw, flags) = exec::hybrid_a_bridge(PgRef::from_raw(crate::pg::node_ptr(run)))?;
                (flags & 1 == 0).then(|| PgRef::from_raw(crate::pg::node_ptr(raw)))
            };
            if let Some(bridge) = bridge {
                hybrid_bind_candidates(sh, bridge, ranked || scored)?;
                hybrid_open_visibility(sh)?;
                if ranked || scored {
                    let p3 = sh.with_state(|st| st.plan)?;
                    let rk = exec::rank_begin(sh, p3, k as u64, 0, u64::from(ties))?;
                    sh.with_state_mut(|st| st.rank = rk)?;
                }
            }
        } else {
            hybrid_open_visibility(sh)?;
            let p3 = sh.with_state(|st| st.plan)?;
            if point || ranked || scored || hyb_plan_recheck_needed(p3) {
                let vcb = if point { 2u64 } else { 1u64 };
                let rk = exec::rank_begin(sh, p3, k as u64, vcb, 0)?;
                sh.with_state_mut(|st| st.rank = rk)?;
            } else {
                let it = exec::iter_begin(&sh, p3, 0)?;
                sh.with_state_mut(|st| {
                    st.matches_mut().map(|mk| mk.it = core::ptr::NonNull::new(it.as_ptr().cast()))
                })??;
            }
        }
    }
    Ok(())
}
pub fn store_row(
    sh: HybShell<'_>,
    st: &RustHybState,
    slot: PgRef<'_, PgNode>,
    val_at: Option<usize>,
    key: u64,
    score: f32,
) -> Result<(), SiftError> {
    let slot_p = slot.as_ptr();
    let _ = exec::set_output_tid(sh, key)?;
    let mut score_datum = None;
    for (c, &col) in st.cols.iter().enumerate() {
        if col.kind == HC_SCORE {
            let sd = match score_datum {
                Some(d) => d,
                None => {
                    let mut io_f: [f64; 4] = [f64::from(score), 0.0, 0.0, 0.0];
                    let io_out = exec::float4_datum(&mut io_f)?;
                    score_datum = Some(io_out);
                    io_out
                }
            };
            let _ = executor::set_slot_value(unsafe { PgRef::from_raw(slot_p) }, c as u64, sd, false)?;
        } else if col.kind == HC_CTID {
            let _ = executor::set_slot_value(unsafe { PgRef::from_raw(slot_p) }, c as u64, st.out_tid_ptr, false)?;
        } else if let Some(va) = val_at {
            let (d, nl) = (st.chunk_buf.vals[va + c], st.chunk_buf.nulls[va + c]);
            let _ = executor::set_slot_value(Some(slot), c as u64, d as u64, nl)?;
        } else {
            let got = executor::slot_value(unsafe { crate::pg::opt_abi(st.heapslot.borrow()) }, i64::from(col.attno))?;
            let _ = executor::set_slot_value(Some(slot), c as u64, got.0, got.1 != 0)?;
        }
    }
    let _ = pg::store_virtual(slot_p)?;
    Ok(())
}
pub fn next_a<'pg>(
    sh: HybShell<'_>,
    slot: PgRef<'pg, PgNode>,
    has_rank: bool,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    if !has_rank {
        return Ok(None);
    }
    let Some((key, sc)) = hybrid_next_hit(sh)? else {
        return Ok(None);
    };
    let got = exec::fetch_visible(sh, key)?;
    if got.0 == 0 {
        return Err(SiftError::invalid("sift: a hit of the hybrid scan is no longer visible"));
    }
    sh.with_state(|st| store_row(sh, st, slot, None, got.1, sc))??;
    Ok(Some(slot))
}
pub fn hybrid_next<'pg>(sh: HybShell<'_>, slot: PgRef<'pg, PgNode>) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let slot_p = slot.as_ptr();
    if !sh.with_state(|st| st.started)? {
        start_scan(sh)?;
    }
    let _ = pg::clear_tuple(slot_p)?;
    check_interrupts()?;
    let (empty, dir, has_rank, has_it, point, ranked, or_matches, or_rows, or_slot) = sh.with_state(|st| {
        let has_it = st.has_matches();
        (
            st.empty,
            st.dir,
            st.rank != 0,
            has_it,
            st.point,
            st.ranked,
            st.or_matches,
            crate::plan::hybrid::state::nn_ptr!(st.or_rows),
            crate::plan::hybrid::state::nn_ptr!(st.or_slot),
        )
    })?;
    if empty {
        return Ok(None);
    }
    if dir == SIFT_HYB_OR {
        if !or_matches {
            // SAFETY: `or_rows` and `or_slot` belong to the live scan state.
            let (or_rows_ref, or_slot_ref) = unsafe { (PgRef::from_raw(or_rows), PgRef::from_raw(or_slot)) };
            if exec::or_rows_next(sh, or_rows_ref, or_slot_ref)? != 0 {
                return Ok(unsafe { crate::pg::borrow_node(pg::copy_slot(slot_p, or_slot)?) });
            }
            sh.with_state_mut(|st| st.or_matches = true)?;
        }
        if has_rank {
            return next_a(sh, slot, true);
        }
        loop {
            let Some((key, _)) = sh.with_state_mut(|st| match_keys_next_impl(st.matches_mut()?))?? else {
                return Ok(None);
            };
            let _ = pg::clear_tuple(slot_p)?;
            check_interrupts()?;
            let mut tid = sift_hybrid_tid_of_core(key);
            if hybrid_rest_row(sh, &mut tid)? {
                let live_key = sift_hybrid_key_of_tid(tid);
                sh.with_state(|st| store_row(sh, st, slot, None, live_key, 0.0))??;
                return Ok(Some(slot));
            }
        }
    }
    if dir == SIFT_HYB_COL_TO_BM25 && has_it {
        loop {
            let Some((key, _)) = hybrid_next_candidate(sh)? else {
                return Ok(None);
            };
            let mut tid = sift_hybrid_tid_of_core(key);
            if hybrid_verify_a(sh, &mut tid, 0, false)? {
                let fetched = sh.with_state(|st| st.fetched)?;
                let live_key = if fetched {
                    sift_hybrid_key_of_tid(tid)
                } else {
                    let got = exec::fetch_visible(sh, key)?;
                    if got.0 == 0 {
                        continue;
                    }
                    got.1
                };
                sh.with_state(|st| store_row(sh, st, slot, None, live_key, 0.0))??;
                return Ok(Some(slot));
            }
        }
    }
    if dir == SIFT_HYB_COL_TO_BM25 || point {
        return next_a(sh, slot, has_rank);
    }
    loop {
        let _ = pg::clear_tuple(slot_p)?;
        check_interrupts()?;
        let popped = match sh.with_state_mut(|st| st.chunk_buf.pop())? {
            Some(x) => x,
            None => {
                fill_chunk(sh, ranked)?;
                match sh.with_state_mut(|st| st.chunk_buf.pop())? {
                    Some(x) => x,
                    None => return Ok(None),
                }
            }
        };
        let (row, val_at) = popped;
        let live_key = if !row.need_heap {
            row.key
        } else {
            let got = exec::fetch_visible(sh, row.key)?;
            if got.0 == 0 {
                continue;
            }
            got.1
        };
        sh.with_state(|st| store_row(sh, st, slot, val_at, live_key, row.score))??;
        return Ok(Some(slot));
    }
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    if (260..=267).contains(&entry) {
        return crate::plan::hybrid::agg::dispatch::dispatch(entry, r);
    }
    // SAFETY: `S1Io` handles are provided by the C hybrid executor callbacks (`semi.c`).
    unsafe {
        if entry == 257 {
            let mk = &mut *crate::pg::u64_ptr::<CSiftMatchKeys>(r.subject);
            let ok = if r.mode == 0 {
                if let Some((k, sc)) = match_keys_next_impl(mk)? {
                    *crate::pg::u64_ptr::<u64>(r.input) = k;
                    *crate::pg::u64_ptr::<f32>(r.context) = sc;
                    true
                } else {
                    *crate::pg::u64_ptr::<f32>(r.context) = 0.0;
                    false
                }
            } else if let Some((blk, offmask)) = match_pages_next_impl(mk)? {
                *crate::pg::u64_ptr::<u32>(r.input) = blk;
                sift_pg_base::guard::copy_opt(
                    offmask.as_ptr(),
                    crate::pg::u64_ptr::<u64>(r.context),
                    SIFT_OFFMASK_WORDS,
                );
                true
            } else {
                false
            };
            r.out[0] = u64::from(ok);
            return Ok(());
        }
        let sh = HybShell::from_callback(r)?;
        match entry {
            250 => {
                let p = sh.shell_fields()?;
                let heap = PgRef::from_raw(crate::pg::node_ptr(p[2]))
                    .ok_or_else(|| SiftError::invalid("sift: null scan heap"))?;
                hybrid_open(sh, PgRef::from_raw(crate::pg::node_ptr(r.input)), heap)?;
                sh.with_state_mut(|st| setup_columns(sh, st))??;
            }
            251 => {
                let slot = PgRef::from_raw(crate::pg::node_ptr(r.input))
                    .ok_or_else(|| SiftError::invalid("sift: null hybrid scan slot"))?;
                r.out[0] = u64_p(hybrid_next(sh, slot)?.as_ptr());
            }
            252 => {
                hybrid_finish(sh)?;
                let cxt = sh.with_state_mut(|st| {
                    st.chunk_buf.reset(0, true);
                    st.or_matches = false;
                    st.or_overflow = false;
                    st.empty = false;
                    st.point = false;
                    st.granules_seen = 0;
                    st.granules_skipped = 0;
                    st.parts_skipped = 0;
                    st.point_verifies = 0;
                    if st.adaptive {
                        st.dir = SIFT_HYB_ADAPTIVE;
                        st.resolved = false;
                    }
                    crate::pg::node_ptr(st.cxt)
                })?;
                let _ = pg::reset_context(cxt)?;
                let _ = exec::custom_rescan(sh)?;
            }
            253 => {
                hybrid_finish(sh)?;
                hybrid_close(sh)?;
            }
            254 => {
                let es = PgRef::from_raw(crate::pg::node_ptr(r.context))
                    .ok_or_else(|| SiftError::invalid("sift: null explain state"))?;
                hybrid_explain_strategy(sh, r.input, es)?;
                let fl = exec::explainstate_analyze_fields(Some(es))?;
                if (fl & 1) == 0 {
                    return Ok(());
                }
                let (started, run, stats, parts_skipped, point, point_verifies, dir, empty) = sh.with_state(|st| {
                    (st.started, st.run, st.stats, st.parts_skipped, st.point, st.point_verifies, st.dir, st.empty)
                })?;
                let s = if started && run != 0 { hyb_run_stats(run)? } else { stats };
                hyb_explain_int(es, c"Candidate Row Batches", None, s.chunks as i64)?;
                hyb_explain_int(es, c"Candidate Tuple IDs", None, s.bridge_tids as i64)?;
                hyb_explain_int(es, c"Exact Candidate Pages", None, s.pages_exact as i64)?;
                hyb_explain_int(es, c"Lossy Candidate Pages", None, s.pages_lossy as i64)?;
                hyb_explain_int(es, c"Granules Skipped", None, s.granules_skipped as i64)?;
                hyb_explain_int(es, c"Granules Considered", None, s.granules_seen as i64)?;
                if parts_skipped > 0 {
                    hyb_explain_int(es, c"Storage Parts Skipped", None, parts_skipped as i64)?;
                }
                hyb_explain_int(es, c"Rows Probed", None, s.rows_probed as i64)?;
                let returned = if point {
                    point_verifies
                } else if dir == SIFT_HYB_BM25_TO_COL {
                    s.rows_emitted
                } else {
                    s.zero_heap_rows + s.heap_verifies
                };
                hyb_explain_int(es, c"Rows Returned", None, returned as i64)?;
                if dir == SIFT_HYB_COL_TO_BM25 {
                    hyb_explain_bool(es, c"Candidate Point Lookup", s.point)?;
                    hyb_explain_bool(es, c"Empty Candidate Set", s.empty || empty)?;
                    hyb_explain_int(es, c"Heap Rechecks", None, s.heap_verifies as i64)?;
                    hyb_explain_int(es, c"Lossy Candidate Rechecks", None, s.lossy_rechecks as i64)?;
                }
            }
            255 => {
                let (sh_u, pcxt, chunk) = (r.subject, r.input, r.context);
                let (heap, text_index) = sh.with_state(|st| (st.heap, st.text_index))?;
                match r.mode {
                    0 => {
                        let nw = exec::worker_count(heap, PgRef::from_raw(crate::pg::node_ptr(pcxt)))?.1;
                        r.out[0] = exec::par_estimate(nw)?;
                    }
                    1 => {
                        let _ = exec::parallel_bind(sh_u, 1, pcxt, chunk, heap, text_index)?;
                        sh.with_state_mut(|st| st.has_par_scan = true)?;
                    }
                    2 => {
                        let _ = exec::parallel_bind(sh_u, 2, pcxt, chunk, heap, text_index)?;
                        sh.with_state_mut(|st| st.has_par_scan = true)?;
                    }
                    _ => {
                        let _ = exec::parallel_bind(sh_u, 3, 0, chunk, 0, 0)?;
                        sh.with_state_mut(|st| st.has_par_scan = true)?;
                    }
                }
            }
            256 => {
                let b = &*crate::pg::u64_const::<CSiftHybridBatch>(r.input);
                if r.mode == 0 {
                    row_sink(sh, b)?;
                } else {
                    or_sink_scan(sh, b)?;
                }
            }
            _ => {
                return Err(SiftError::invalid(format!("s1_hybrid_exec: unknown entry {entry}")));
            }
        }
        Ok(())
    }
}
