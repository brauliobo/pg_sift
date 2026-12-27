//! Split implementation submodule for `hybrid_exec_rt`.

use super::*;

pub fn start_scan(sh: u64, ptr: *mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: short-lived read.
    let cxt = unsafe { (*ptr).cxt };
    let old = s1_exec_q(1, cxt, 0, 0, 0, 7)?[0];
    if !hybrid_bind(sh)? {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    let (_, p) = hyb_shell_ptrs(sh)?;
    let wm_kb = p[19] as i64;
    // SAFETY: short-lived read.
    let (dir, has_par_scan, covered, or_col_empty, heap, text_index, plan) = unsafe {
        (
            (*ptr).dir,
            (*ptr).has_par_scan,
            (*ptr).covered,
            (*ptr).or_col_empty,
            (*ptr).heap,
            (*ptr).text_index,
            (*ptr).plan,
        )
    };
    if dir == SIFT_HYB_OR {
        let dv = s1_exec_6(50, [sh, 13, plan, 0, 0, 0], 29, 0)?[0];
        let _ = s1_exec_6(50, [sh, 10, heap, text_index, dv, 0], 28, 0)?;
        let ts = s1_exec_6(50, [sh, 5, 0, 0, 0, 0], 28, 0)?;
        // SAFETY: short-lived update.
        unsafe {
            (*ptr).vis_open = true;
            (*ptr).or_rows = ts[0];
            (*ptr).or_slot = ts[1];
            (*ptr).or_taken_max = hyb_or_taken_max(wm_kb);
            (*ptr).or_taken.clear();
            (*ptr).scan_columns = covered;
        }
        hyb_start_or_tail(sh, ptr, or_col_empty, false)?;
    } else if has_par_scan {
        // SAFETY: short-lived update.
        let (exact_quals, host, is_table) = unsafe {
            (*ptr).dir = SIFT_HYB_BM25_TO_COL;
            (*ptr).resolved = true;
            (*ptr).point = false;
            (*ptr).fetch_heap = !(*ptr).covered || !(*ptr).exact_quals;
            ((*ptr).exact_quals, (*ptr).host, (*ptr).is_table)
        };
        crate::plan::hybrid::state::hyb_set_host_quals(sh, host, is_table, exact_quals)?;
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let run = s1_exec_6(
            50,
            [sh, cxt, u64::from(SIFT_HYB_BM25_TO_COL), budget, 0, 1],
            13,
            0,
        )?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).run = run };
        hybrid_open_visibility(sh)?;
        let it = s1_exec_6(50, [sh, plan, 1, 0, 0, 0], 12, 0)?[0];
        // SAFETY: short-lived write.
        unsafe {
            let mk = &mut *hyb_matches_ptr(ptr);
            mk.it = it as usize as *mut c_void;
            mk.word = SIFT_OFFMASK_WORDS as c_int;
        }
    } else if hybrid_runtime_route(sh, false)? {
        // SAFETY: short-lived read.
        let (dir2, ranked, scored, ties, k, exact_quals, host, is_table, plan2) = unsafe {
            (
                (*ptr).dir,
                (*ptr).ranked,
                (*ptr).scored,
                (*ptr).ties,
                (*ptr).k,
                (*ptr).exact_quals,
                (*ptr).host,
                (*ptr).is_table,
                (*ptr).plan,
            )
        };
        let a = dir2 == SIFT_HYB_COL_TO_BM25;
        let plan_docs = crate::plan::hybrid::state::hyb_plan_docs(sh, plan2)?;
        let point = !a && plan_docs <= SIFT_TIDB_POINT_MAX;
        // SAFETY: short-lived update.
        unsafe {
            (*ptr).point = point;
            (*ptr).fetch_heap = !(*ptr).covered || !exact_quals;
        }
        crate::plan::hybrid::state::hyb_set_host_quals(sh, host, is_table, exact_quals)?;
        if !a && !point && !ranked && !scored {
            hybrid_unscored_plan(sh)?;
        }
        let budget = (wm_kb.max(1) as u64) * 1024 / 2;
        let lim_and_bc = if a {
            0u64
        } else {
            1u64 | ((if ranked { k.max(0) as u64 } else { 0 }) << 1)
        };
        let run = s1_exec_6(50, [sh, cxt, u64::from(dir2), budget, 0, lim_and_bc], 13, 0)?[0];
        // SAFETY: short-lived write.
        unsafe { (*ptr).run = run };
        if a {
            let br = s1_exec_6(50, [sh, run, 0, 0, 0, 0], 14, 0)?;
            if (br[1] & 1) == 0 {
                hybrid_bind_candidates(sh, br[0], ranked || scored)?;
                hybrid_open_visibility(sh)?;
                if ranked || scored {
                    // SAFETY: short-lived read.
                    let p3 = unsafe { (*ptr).plan };
                    let rk = s1_exec_6(50, [sh, p3, k as u64, 0, u64::from(ties), 0], 11, 0)?[0];
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).rank = rk };
                }
            }
        } else {
            hybrid_open_visibility(sh)?;
            // SAFETY: short-lived read.
            let p3 = unsafe { (*ptr).plan };
            if point || ranked || scored || hyb_plan_recheck_needed(p3) {
                let vcb = if point { 2u64 } else { 1u64 };
                let rk = s1_exec_6(50, [sh, p3, k as u64, vcb, 0, 0], 11, 0)?[0];
                // SAFETY: short-lived write.
                unsafe { (*ptr).rank = rk };
            } else {
                let it = s1_exec_6(50, [sh, p3, 0, 0, 0, 0], 12, 0)?[0];
                // SAFETY: short-lived write.
                unsafe { (*hyb_matches_ptr(ptr)).it = it as usize as *mut c_void };
            }
        }
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

pub fn store_row(
    sh: u64,
    ptr: *mut RustHybState,
    slot: u64,
    val_at: Option<usize>,
    key: u64,
    score: f32,
) -> Result<(), SiftError> {
    let _ = s1_exec_6(50, [sh, 17, key, 0, 0, 0], 28, 0)?;
    // SAFETY: short-lived read.
    let (ncols, out_tid_ptr, heapslot) =
        unsafe { ((*ptr).cols.len(), (*ptr).out_tid_ptr, (*ptr).heapslot) };
    let mut score_datum = None;
    for c in 0..ncols {
        // SAFETY: `cols` is immutable.
        let col = unsafe { (&(*ptr).cols)[c] };
        if col.kind == HC_SCORE {
            let sd = match score_datum {
                Some(d) => d,
                None => {
                    let mut io = S1Io {
                        a: [sh, 22, 0, 0, 0, 0],
                        i: [29, 0, 0, 0],
                        f: [f64::from(score), 0.0, 0.0, 0.0],
                        out: [0; 4],
                    };
                    let _ = s1_exec(50, &mut io)?;
                    score_datum = Some(io.out[0]);
                    io.out[0]
                }
            };
            let _ = s1_exec_q(2, slot, c as u64, sd, 0, 9)?;
        } else if col.kind == HC_CTID {
            let _ = s1_exec_q(2, slot, c as u64, out_tid_ptr, 0, 9)?;
        } else if let Some(va) = val_at {
            // SAFETY: `va + c` is in bounds of `chunk_buf.vals`/`nulls`.
            let (d, nl) = unsafe {
                let cb = &(*ptr).chunk_buf;
                (cb.vals[va + c], cb.nulls[va + c])
            };
            let _ = s1_exec_q(2, slot, c as u64, d as u64, u64::from(nl), 9)?;
        } else {
            let got = s1_exec_q(2, heapslot, col.attno as u64, 0, 0, 8)?;
            let _ = s1_exec_q(2, slot, c as u64, got[0], got[1], 9)?;
        }
    }
    let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
    Ok(())
}

pub fn next_a(
    sh: u64,
    ptr: *mut RustHybState,
    slot: u64,
    has_rank: bool,
) -> Result<u64, SiftError> {
    if !has_rank {
        return Ok(0);
    }
    let mut key = 0u64;
    let mut sc = 0.0f32;
    if !hybrid_next_hit(sh, &mut key, &mut sc)? {
        return Ok(0);
    }
    let got = s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?;
    if got[0] == 0 {
        return Err(SiftError::InvalidParam {
            msg: "sift: a hit of the hybrid scan is no longer visible".into(),
        });
    }
    store_row(sh, ptr, slot, None, got[1], sc)?;
    Ok(slot)
}

pub fn hybrid_next(sh: u64, slot: u64) -> Result<u64, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived check.
    if unsafe { !(*ptr).started } {
        start_scan(sh, ptr)?;
    }
    let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
    check_interrupts()?;
    // SAFETY: short-lived read.
    let (empty, dir, has_rank, has_it, point, ranked, or_matches, or_rows, or_slot) = unsafe {
        (
            (*ptr).empty,
            (*ptr).dir,
            (*ptr).rank != 0,
            !(*hyb_matches_ptr(ptr)).it.is_null(),
            (*ptr).point,
            (*ptr).ranked,
            (*ptr).or_matches,
            (*ptr).or_rows,
            (*ptr).or_slot,
        )
    };
    if empty {
        return Ok(0);
    }
    if dir == SIFT_HYB_OR {
        if !or_matches {
            if s1_exec_6(50, [sh, 7, or_rows, or_slot, 0, 0], 29, 0)?[0] != 0 {
                return Ok(s1_exec_q(2, slot, or_slot, 0, 0, 11)?[0]);
            }
            // SAFETY: short-lived write.
            unsafe { (*ptr).or_matches = true };
        }
        if has_rank {
            return next_a(sh, ptr, slot, true);
        }
        // SAFETY: `matches_ptr` points to `sh->matches`.
        let mk_ptr = unsafe { (*ptr).matches_ptr as usize as *mut CSiftMatchKeys };
        loop {
            let mut key = 0u64;
            let mut sc = 0.0f32;
            // SAFETY: `mk_ptr` is valid `&mut sh->matches`.
            if !unsafe { match_keys_next_impl(mk_ptr, &mut key, &mut sc)? } {
                return Ok(0);
            }
            let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
            check_interrupts()?;
            let mut tid = sift_hybrid_tid_of_core(key);
            if hybrid_rest_row(sh, (&raw mut tid) as usize as u64)? {
                let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                let live_key = (u64::from(blk) << 16) | u64::from(tid.ip_posid);
                store_row(sh, ptr, slot, None, live_key, 0.0)?;
                return Ok(slot);
            }
        }
    }
    if dir == SIFT_HYB_COL_TO_BM25 && has_it {
        loop {
            let mut key = 0u64;
            let mut sc = 0.0f32;
            if !hybrid_next_candidate(sh, &mut key, &mut sc)? {
                return Ok(0);
            }
            let mut tid = sift_hybrid_tid_of_core(key);
            let mut vio = S1Io {
                a: [sh, (&raw mut tid) as usize as u64, 0, 0, 0, 0],
                i: [0, 0, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            crate::plan::hybrid::store::dispatch(238, &mut vio)?;
            if vio.out[0] != 0 {
                // SAFETY: short-lived read.
                let fetched = unsafe { (*ptr).fetched };
                let live_key = if fetched {
                    let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                    (u64::from(blk) << 16) | u64::from(tid.ip_posid)
                } else {
                    let got = s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?;
                    if got[0] == 0 {
                        continue;
                    }
                    got[1]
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
        let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
        check_interrupts()?;
        // SAFETY: short-lived pop.
        let popped = match unsafe { (*ptr).chunk_buf.pop() } {
            Some(x) => x,
            None => {
                fill_chunk(sh, ptr, ranked)?;
                // SAFETY: short-lived pop.
                match unsafe { (*ptr).chunk_buf.pop() } {
                    Some(x) => x,
                    None => return Ok(0),
                }
            }
        };
        let (row, val_at) = popped;
        let live_key = if !row.need_heap {
            row.key
        } else {
            let got = s1_exec_6(50, [sh, row.key, 0, 0, 0, 0], 17, 0)?;
            if got[0] == 0 {
                continue;
            }
            got[1]
        };
        store_row(sh, ptr, slot, val_at, live_key, row.score)?;
        return Ok(slot);
    }
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        250 => {
            let (sh, estate) = (r.a[0], r.a[1]);
            let (_, p) = hyb_shell_ptrs(sh)?;
            let ptr = hybrid_open(sh, estate, p[2])?;
            setup_columns(sh, ptr)?;
        }
        251 => r.out[0] = hybrid_next(r.a[0], r.a[1])?,
        252 => {
            let sh = r.a[0];
            let ptr = hyb_state_ptr(sh)?;
            hybrid_finish(sh)?;
            // SAFETY: short-lived reset.
            let cxt = unsafe {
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
                st.cxt
            };
            let _ = s1_exec_q(1, cxt, 0, 0, 0, 2)?;
            let _ = s1_exec_6(50, [sh, 18, 0, 0, 0, 0], 28, 0)?;
        }
        253 => {
            let sh = r.a[0];
            hybrid_finish(sh)?;
            hybrid_close(sh)?;
        }
        254 => {
            let (sh, ancestors, es) = (r.a[0], r.a[1], r.a[2]);
            hybrid_explain_strategy(sh, ancestors, es)?;
            let fl = s1_exec_6(50, [sh, 21, es, 0, 0, 0], 28, 0)?[0];
            if (fl & 1) == 0 {
                return Ok(());
            }
            let ptr = hyb_state_ptr(sh)?;
            // SAFETY: short-lived read.
            let (started, run, stats, parts_skipped, point, point_verifies, dir, empty) = unsafe {
                (
                    (*ptr).started,
                    (*ptr).run,
                    (*ptr).stats,
                    (*ptr).parts_skipped,
                    (*ptr).point,
                    (*ptr).point_verifies,
                    (*ptr).dir,
                    (*ptr).empty,
                )
            };
            let s = if started && run != 0 {
                hyb_run_stats(sh, run)?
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
            let (sh, pcxt, chunk) = (r.a[0], r.a[1], r.a[2]);
            let ptr = hyb_state_ptr(sh)?;
            // SAFETY: short-lived read.
            let (heap, text_index) = unsafe { ((*ptr).heap, (*ptr).text_index) };
            match r.i[0] {
                0 => {
                    let nw = s1_exec_6(50, [sh, 6, heap, pcxt, 0, 0], 28, 0)?[1];
                    r.out[0] = s1_exec_6(50, [sh, 18, nw, 0, 0, 0], 29, 0)?[0];
                }
                1 => {
                    let _ = s1_exec_6(50, [sh, 1, pcxt, chunk, heap, text_index], 21, 0)?;
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).has_par_scan = true };
                }
                2 => {
                    let _ = s1_exec_6(50, [sh, 2, pcxt, chunk, heap, text_index], 21, 0)?;
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).has_par_scan = true };
                }
                _ => {
                    let _ = s1_exec_6(50, [sh, 3, 0, chunk, 0, 0], 21, 0)?;
                    // SAFETY: short-lived write.
                    unsafe { (*ptr).has_par_scan = true };
                }
            }
        }
        256 => {
            if r.i[0] == 0 {
                row_sink(r.a[0], r.a[1])?;
            } else {
                or_sink_scan(r.a[0], r.a[1])?;
            }
        }
        257 => {
            let ok = if r.i[0] == 0 {
                // SAFETY: caller provides valid pointers.
                unsafe {
                    match_keys_next_impl(
                        r.a[0] as usize as *mut CSiftMatchKeys,
                        r.a[1] as usize as *mut u64,
                        r.a[2] as usize as *mut f32,
                    )?
                }
            } else {
                // SAFETY: caller provides valid pointers.
                unsafe {
                    match_pages_next_impl(
                        r.a[0] as usize as *mut CSiftMatchKeys,
                        r.a[1] as usize as *mut u32,
                        r.a[2] as usize as *mut u64,
                    )?
                }
            };
            r.out[0] = u64::from(ok);
        }
        260..=267 => crate::plan::hybrid::agg::dispatch::dispatch(entry, r)?,
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_hybrid_exec: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
