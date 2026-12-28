use super::*;
use crate::plan::host::pg;
use crate::plan::hybrid::state;
use crate::plan::hybrid::store;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::handle;
use crate::plan::s1::hybrid::exec;
pub fn start_scan(sh: *mut sift_abi::PgNode, ptr: *mut RustHybState) -> Result<(), SiftError> {
    unsafe {
        let cxt = (*ptr).cxt;
        let old = pg::switch(cxt as usize as *mut sift_abi::PgNode);
        if !hybrid_bind(sh)? {
            let _ = pg::switch(old);
            return Ok(());
        }
        let (_, p) = hyb_shell_ptrs(sh)?;
        let wm_kb = p[19] as i64;
        let (dir, has_par_scan, covered, or_col_empty, heap, text_index, plan) = (
            (*ptr).dir,
            (*ptr).has_par_scan,
            (*ptr).covered,
            (*ptr).or_col_empty,
            (*ptr).heap,
            (*ptr).text_index,
            (*ptr).plan,
        );
        if dir == SIFT_HYB_OR {
            let dv = exec::plan_dir_version(plan)?;
            let _ = exec::hybrid_fields(sh, heap, text_index, dv)?;
            let ts = exec::begin_or_rows(sh)?;
            (*ptr).vis_open = true;
            (*ptr).or_rows = (ts.0) as usize as u64;
            (*ptr).or_slot = (ts.1) as usize as u64;
            (*ptr).or_taken_max = hyb_or_taken_max(wm_kb);
            (*ptr).or_taken.clear();
            (*ptr).scan_columns = covered;
            hyb_start_or_tail(sh, ptr, or_col_empty, false)?;
        } else if has_par_scan {
            let (exact_quals, host, is_table) = {
                (*ptr).dir = SIFT_HYB_BM25_TO_COL;
                (*ptr).resolved = true;
                (*ptr).point = false;
                (*ptr).fetch_heap = !(*ptr).covered || !(*ptr).exact_quals;
                ((*ptr).exact_quals, (*ptr).host, (*ptr).is_table)
            };
            state::hyb_set_host_quals(sh, host, is_table, exact_quals)?;
            let budget = (wm_kb.max(1) as u64) * 1024 / 2;
            let run = exec::begin_hybrid(sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 0, 1)?;
            (*ptr).run = run;
            hybrid_open_visibility(sh)?;
            let it = exec::iter_begin(sh, plan, 1)?;
            let mk = &mut *hyb_matches_ptr(&*ptr);
            mk.it = it.cast();
            mk.word = SIFT_OFFMASK_WORDS as c_int;
        } else if hybrid_runtime_route(sh, false)? {
            let (dir2, ranked, scored, ties, k, exact_quals, host, is_table, plan2) = (
                (*ptr).dir,
                (*ptr).ranked,
                (*ptr).scored,
                (*ptr).ties,
                (*ptr).k,
                (*ptr).exact_quals,
                (*ptr).host,
                (*ptr).is_table,
                (*ptr).plan as usize as *mut sift_abi::PgNode,
            );
            let a = dir2 == SIFT_HYB_COL_TO_BM25;
            let plan_docs = state::hyb_plan_docs(plan2)?;
            let point = !a && plan_docs <= SIFT_TIDB_POINT_MAX;
            (*ptr).point = point;
            (*ptr).fetch_heap = !(*ptr).covered || !exact_quals;
            state::hyb_set_host_quals(sh, host, is_table, exact_quals)?;
            if !a && !point && !ranked && !scored {
                hybrid_unscored_plan(sh)?;
            }
            let budget = (wm_kb.max(1) as u64) * 1024 / 2;
            let lim_and_bc = if a {
                0u64
            } else {
                1u64 | ((if ranked { k.max(0) as u64 } else { 0 }) << 1)
            };
            let run = exec::begin_hybrid(sh, cxt, u64::from(dir2), budget, 0, lim_and_bc)?;
            (*ptr).run = run;
            if a {
                let br = exec::hybrid_a_bridge(run as usize as *mut sift_abi::PgNode)?;
                if (br.1 & 1) == 0 {
                    hybrid_bind_candidates(
                        sh,
                        br.0 as usize as *mut sift_abi::PgNode,
                        ranked || scored,
                    )?;
                    hybrid_open_visibility(sh)?;
                    if ranked || scored {
                        let p3 = (*ptr).plan;
                        let rk = exec::rank_begin(sh, p3, k as u64, 0, u64::from(ties))?;
                        (*ptr).rank = rk;
                    }
                }
            } else {
                hybrid_open_visibility(sh)?;
                let p3 = (*ptr).plan;
                if point || ranked || scored || hyb_plan_recheck_needed(p3) {
                    let vcb = if point { 2u64 } else { 1u64 };
                    let rk = exec::rank_begin(sh, p3, k as u64, vcb, 0)?;
                    (*ptr).rank = rk;
                } else {
                    let it = exec::iter_begin(sh, p3, 0)?;
                    (*hyb_matches_ptr(&*ptr)).it = it.cast();
                }
            }
        }
        let _ = pg::switch(old);
        Ok(())
    }
}
pub fn store_row(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    slot: *mut sift_abi::PgNode,
    val_at: Option<usize>,
    key: u64,
    score: f32,
) -> Result<(), SiftError> {
    unsafe {
        let _ = exec::set_output_tid(sh, key)?;
        let (ncols, out_tid_ptr, heapslot) = (
            (*ptr).cols.len(),
            (*ptr).out_tid_ptr,
            (*ptr).heapslot as usize as *mut sift_abi::PgNode,
        );
        let mut score_datum = None;
        for c in 0..ncols {
            let col = (&(*ptr).cols)[c];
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
                let _ = executor::set_slot_value(slot, c as u64, sd, false)?;
            } else if col.kind == HC_CTID {
                let _ = executor::set_slot_value(slot, c as u64, out_tid_ptr, false)?;
            } else if let Some(va) = val_at {
                let (d, nl) = {
                    let cb = &(*ptr).chunk_buf;
                    (cb.vals[va + c], cb.nulls[va + c])
                };
                let _ = executor::set_slot_value(slot, c as u64, d as u64, u64::from(nl) != 0)?;
            } else {
                let got = executor::slot_value(heapslot, i64::from(col.attno))?;
                let _ = executor::set_slot_value(slot, c as u64, got.0, got.1 != 0)?;
            }
        }
        let _ = pg::store_virtual(slot)?;
        Ok(())
    }
}
pub fn next_a(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
    slot: *mut sift_abi::PgNode,
    has_rank: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if !has_rank {
        return Ok(core::ptr::null_mut());
    }
    let (mut key, mut sc) = (0u64, 0.0f32);
    if !hybrid_next_hit(sh, &mut key, &mut sc)? {
        return Ok(core::ptr::null_mut());
    }
    let got = exec::fetch_visible(sh, key)?;
    if got.0 == 0 {
        return Err(SiftError::invalid(
            "sift: a hit of the hybrid scan is no longer visible",
        ));
    }
    store_row(sh, ptr, slot, None, got.1, sc)?;
    Ok(slot)
}
pub fn hybrid_next(
    sh: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        if !(*ptr).started {
            start_scan(sh, ptr)?;
        }
        let _ = pg::clear_tuple(slot)?;
        check_interrupts()?;
        let (empty, dir, has_rank, has_it, point, ranked, or_matches, or_rows, or_slot) = (
            (*ptr).empty,
            (*ptr).dir,
            (*ptr).rank != 0,
            !(*hyb_matches_ptr(&*ptr)).it.is_null(),
            (*ptr).point,
            (*ptr).ranked,
            (*ptr).or_matches,
            (*ptr).or_rows as usize as *mut sift_abi::PgNode,
            (*ptr).or_slot as usize as *mut sift_abi::PgNode,
        );
        if empty {
            return Ok(core::ptr::null_mut());
        }
        if dir == SIFT_HYB_OR {
            if !or_matches {
                if exec::or_rows_next(sh, or_rows, or_slot)? != 0 {
                    return Ok(pg::copy_slot(slot, or_slot)?);
                }
                (*ptr).or_matches = true;
            }
            if has_rank {
                return next_a(sh, ptr, slot, true);
            }
            let mk_ptr = (*ptr).matches_ptr as usize as *mut CSiftMatchKeys;
            loop {
                let (mut key, mut sc) = (0u64, 0.0f32);
                if !match_keys_next_impl(mk_ptr, &mut key, &mut sc)? {
                    return Ok(core::ptr::null_mut());
                }
                let _ = pg::clear_tuple(slot)?;
                check_interrupts()?;
                let mut tid = sift_hybrid_tid_of_core(key);
                if hybrid_rest_row(sh, (&raw mut tid).cast())? {
                    let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                    let live_key = (u64::from(blk) << 16) | u64::from(tid.ip_posid);
                    store_row(sh, ptr, slot, None, live_key, 0.0)?;
                    return Ok(slot);
                }
            }
        }
        if dir == SIFT_HYB_COL_TO_BM25 && has_it {
            loop {
                let (mut key, mut sc) = (0u64, 0.0f32);
                if !hybrid_next_candidate(sh, &mut key, &mut sc)? {
                    return Ok(core::ptr::null_mut());
                }
                let mut tid = sift_hybrid_tid_of_core(key);
                let mut vio = S1Io::handles([handle(sh), handle((&raw mut tid))]);
                store::dispatch(238, &mut vio)?;
                if vio.out[0] != 0 {
                    let fetched = (*ptr).fetched;
                    let live_key = if fetched {
                        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                        (u64::from(blk) << 16) | u64::from(tid.ip_posid)
                    } else {
                        let got = exec::fetch_visible(sh, key)?;
                        if got.0 == 0 {
                            continue;
                        }
                        got.1
                    };
                    store_row(sh, ptr, slot, None, live_key, 0.0)?;
                    return Ok(slot);
                }
            }
        }
        if dir == SIFT_HYB_COL_TO_BM25 || point {
            return next_a(sh, ptr, slot, has_rank);
        }
        loop {
            let _ = pg::clear_tuple(slot)?;
            check_interrupts()?;
            let popped = match (*ptr).chunk_buf.pop() {
                Some(x) => x,
                None => {
                    fill_chunk(sh, ptr, ranked)?;
                    match (*ptr).chunk_buf.pop() {
                        Some(x) => x,
                        None => return Ok(core::ptr::null_mut()),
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
            store_row(sh, ptr, slot, val_at, live_key, row.score)?;
            return Ok(slot);
        }
    }
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        match entry {
            250 => {
                let (sh, estate) = (r.subject as usize as *mut sift_abi::PgNode, r.input);
                let (_, p) = hyb_shell_ptrs(sh)?;
                let ptr = hybrid_open(sh, estate, p[2] as usize as *mut sift_abi::PgNode)?;
                setup_columns(sh, ptr)?;
            }
            251 => {
                r.out[0] = u64_p(hybrid_next(
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input as usize as *mut sift_abi::PgNode,
                )?)
            }
            252 => {
                let sh = r.subject as usize as *mut sift_abi::PgNode;
                let ptr = hyb_state_ptr(sh)?;
                hybrid_finish(sh)?;
                let cxt = {
                    let st = &mut *ptr;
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
                    st.cxt as usize as *mut sift_abi::PgNode
                };
                let _ = pg::reset_context(cxt)?;
                let _ = exec::custom_rescan(sh)?;
            }
            253 => {
                let sh = r.subject as usize as *mut sift_abi::PgNode;
                hybrid_finish(sh)?;
                hybrid_close(sh)?;
            }
            254 => {
                let (sh, ancestors, es) = (
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input,
                    r.context as usize as *mut sift_abi::PgNode,
                );
                hybrid_explain_strategy(sh, ancestors, es)?;
                let fl = exec::explainstate_analyze_fields(es)?;
                if (fl & 1) == 0 {
                    return Ok(());
                }
                let ptr = hyb_state_ptr(sh)?;
                let (started, run, stats, parts_skipped, point, point_verifies, dir, empty) = (
                    (*ptr).started,
                    (*ptr).run,
                    (*ptr).stats,
                    (*ptr).parts_skipped,
                    (*ptr).point,
                    (*ptr).point_verifies,
                    (*ptr).dir,
                    (*ptr).empty,
                );
                let s = if started && run != 0 {
                    hyb_run_stats(run)?
                } else {
                    stats
                };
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
                    hyb_explain_int(
                        es,
                        c"Lossy Candidate Rechecks",
                        None,
                        s.lossy_rechecks as i64,
                    )?;
                }
            }
            255 => {
                let (sh, pcxt, chunk) = (r.subject, r.input, r.context);
                let ptr = hyb_state_ptr(sh as usize as *mut sift_abi::PgNode)?;
                let (heap, text_index) = ((*ptr).heap, (*ptr).text_index);
                match r.mode {
                    0 => {
                        let nw =
                            exec::worker_count(heap, pcxt as usize as *mut sift_abi::PgNode)?.1;
                        r.out[0] = exec::par_estimate(nw)?;
                    }
                    1 => {
                        let _ = exec::parallel_bind(sh, 1, pcxt, chunk, heap, text_index)?;
                        (*ptr).has_par_scan = true;
                    }
                    2 => {
                        let _ = exec::parallel_bind(sh, 2, pcxt, chunk, heap, text_index)?;
                        (*ptr).has_par_scan = true;
                    }
                    _ => {
                        let _ = exec::parallel_bind(sh, 3, 0, chunk, 0, 0)?;
                        (*ptr).has_par_scan = true;
                    }
                }
            }
            256 => {
                if r.mode == 0 {
                    row_sink(
                        r.subject as usize as *mut sift_abi::PgNode,
                        r.input as usize as *mut sift_abi::PgNode,
                    )?;
                } else {
                    or_sink_scan(
                        r.subject as usize as *mut sift_abi::PgNode,
                        r.input as usize as *mut sift_abi::PgNode,
                    )?;
                }
            }
            257 => {
                let ok = if r.mode == 0 {
                    match_keys_next_impl(
                        r.subject as usize as *mut CSiftMatchKeys,
                        r.input as usize as *mut u64,
                        r.context as usize as *mut f32,
                    )?
                } else {
                    match_pages_next_impl(
                        r.subject as usize as *mut CSiftMatchKeys,
                        r.input as usize as *mut u32,
                        r.context as usize as *mut u64,
                    )?
                };
                r.out[0] = u64::from(ok);
            }
            260..=267 => crate::plan::hybrid::agg::dispatch::dispatch(entry, r)?,
            _ => {
                return Err(SiftError::invalid(format!(
                    "s1_hybrid_exec: unknown entry {entry}"
                )));
            }
        }
        Ok(())
    }
}
