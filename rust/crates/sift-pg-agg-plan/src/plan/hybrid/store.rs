use crate::hooks::pg_fields;
use crate::pg::NodeOpt;
use crate::pg::{node_ptr, opt_abi, planner_node, u64_ptr};
use crate::plan::common::StoredHandle;
use crate::plan::consts::{SIFT_HYB_ARRAY_GUESS, SIFT_TIDB_POINT_MAX, TAG_VAR};
use crate::plan::host::pg;
use crate::plan::hybrid::bitmask::{
    CItemPointerData, hybrid_visible_batch_impl, match_keys_next_impl, sift_hybrid_key_of_tid, sift_hybrid_tid_of_core,
};
use crate::plan::hybrid::chooser;
use crate::plan::hybrid::quals::eval_quals;
pub use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::state::{
    CSiftHybridBatch, CSiftHybridScan, CSiftHybridStats, HybShell, RustHybState, SIFT_HYB_COL_TO_BM25,
    SIFT_HYB_HOST_TABLE, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_cstr, hyb_plan_docs, hyb_plan_recheck_needed,
    hyb_run_stats, nn_ptr, ref_node, slice_node,
};
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::S1Io;
use crate::plan::s1::hybrid::exec;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_cost::hybrid_cost::{HybridDir, HybridEst, HybridHost, hybrid_pick};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::zero::FromZeros;
use sift_planner::hybrid_scan::{hybrid_key_set_scale, hybrid_runtime_route_decide};
const SIFT_HYB_TABLE_ROW: f64 = 0.2;
use crate::abi::consts::SK_ISNULL;
use crate::plan::consts::SIFT_BIND_SCORE_LONG as SIFT_BIND_SCORE;
#[inline]
const fn dir_to_u32(d: HybridDir) -> u32 {
    match d {
        HybridDir::None => 0,
        HybridDir::ColToBm25 => 1,
        HybridDir::Bm25ToCol => 2,
        HybridDir::Adaptive => 3,
        HybridDir::Or => 4,
    }
}
pub fn hybrid_close(sh: HybShell<'_>) -> Result<(), SiftError> {
    let (heapslot, text_index, store_index) =
        sh.with_state(|st| (nn_ptr!(st.heapslot), st.text_index, st.store_index))?;
    let _ = pg::drop_slot(heapslot)?;
    let _ = exec::index_close(text_index)?;
    if store_index != 0 {
        let _ = exec::index_close(store_index)?;
    }
    sh.detach_state()
}
pub fn has_store_quals(sh: HybShell<'_>, st: &RustHybState) -> Result<bool, SiftError> {
    if st.is_table {
        // SAFETY: `ops` and `table_quals` belong to the live hybrid scan state.
        let (ops, tq) = unsafe { (PgRef::from_raw(node_ptr(st.ops)), opt_abi(st.table_quals.borrow())) };
        Ok(exec::table_has_predicates(sh, ops, tq)? != 0)
    } else {
        Ok(st.nscan > 0 || !st.ext_preds.is_empty())
    }
}
pub fn hybrid_bind(sh: HybShell<'_>) -> Result<bool, SiftError> {
    unsafe {
        let work_mem_kb = sh.work_mem_kb()?;
        let (cxt, heap, dir) = sh.with_state_mut(|st| {
            st.started = true;
            (node_ptr(st.cxt), node_ptr(st.heap), st.dir)
        })?;
        let (_mcxt, heap_ref) = (sift_pg_base::pg::PgMcxtGuard::switch(cxt.cast()), PgRef::from_raw(heap));
        let _ = exec::lock_relation_predicate(sh, heap_ref)?;
        let or_col_empty = !sh.with_state_mut(|st| eval_quals(sh, st, work_mem_kb))??;
        let empty = or_col_empty && dir != SIFT_HYB_OR;
        let (rt_ec, text_index, has_par_scan, shared_dir, adaptive, par_b_only, q_states) =
            sh.with_state_mut(|st| {
                st.or_col_empty = or_col_empty;
                st.empty = empty;
                (
                    nn_ptr!(st.rt_econtext),
                    node_ptr(st.text_index),
                    st.has_par_scan,
                    node_ptr(st.shared_dir),
                    st.adaptive,
                    st.par_b_only,
                    st.queries.clone(),
                )
            })?;
        // SAFETY: `rt_ec`, `text_index`, `cxt`, and `shared_dir` are live scan handles owned by `sh`.
        let (rt_ec, ti_ref, cxt_ref, sd_ref) =
            (PgRef::from_raw(rt_ec), PgRef::from_raw(text_index), PgRef::from_raw(cxt), PgRef::from_raw(shared_dir));
        let mut qtexts = Vec::with_capacity(q_states.len());
        for qs in q_states {
            let ev = executor::evaluate(opt_abi(qs.borrow()), rt_ec)?;
            if empty || ev.1 != 0 {
                sh.with_state_mut(|st| st.empty = true)?;
                return Ok(false);
            }
            qtexts.push(ev.0);
        }
        let chunk_cxt = pg::create_context(cxt, c"sift hybrid chunk".as_ptr().cast())?;
        let mode = if has_par_scan {
            1u64
        } else if !shared_dir.is_null() {
            2u64
        } else {
            0u64
        };
        let ist = exec::index_state_open(sh, ti_ref, cxt_ref, mode, sd_ref)?;
        let mut bq = Vec::with_capacity(qtexts.len());
        for qt in qtexts {
            let txt = executor::packed_bytes(qt)?;
            bq.push(core::ptr::NonNull::new(
                exec::state_query(ist, PgRef::from_raw(txt.data), txt.len)?
                    .as_ptr()
                    .cast::<sift_abi::handles::SiftQuery>(),
            ));
        }
        let nq = bq.len() as u64;
        let bound = slice_node(&bq);
        let plan = if has_par_scan {
            exec::plan_bind(ist, bound, nq, 0)?
        } else if adaptive || dir != SIFT_HYB_COL_TO_BM25 || par_b_only {
            exec::plan_bind(ist, bound, nq, SIFT_BIND_SCORE)?
        } else {
            None
        };
        let (nhint, nhrt, hint_keys, hint_rtkeys, nexists, est_rows, mut key_scale, scan_keys, mut nscan) = sh
            .with_state_mut(|st| {
                st.chunk_cxt = core::ptr::NonNull::new(chunk_cxt.cast());
                st.ist = core::ptr::NonNull::new(ist.as_ptr().cast());
                st.bound_queries = bq;
                st.plan = plan.as_ptr() as usize as u64;
                (
                    st.nhint,
                    st.nhrt,
                    st.hint_keys,
                    st.hint_rtkeys,
                    st.nexists,
                    st.est[0],
                    st.key_scale,
                    nn_ptr!(st.scan_keys),
                    st.nscan,
                )
            })?;
        // SAFETY: `plan` was just returned by `plan_bind` (or null).
        let plan_docs = hyb_plan_docs(opt_abi(plan))?;
        if !or_col_empty && nhint > 0 {
            let pays = (!adaptive && dir == SIFT_HYB_COL_TO_BM25) || plan_docs > SIFT_TIDB_POINT_MAX;
            if pays && nhrt > 0 {
                let _ = exec::runtime_keys(rt_ec, hint_rtkeys, nhrt as u32 as u64)?;
            }
            let scan_keys_ref = PgRef::from_raw(scan_keys);
            let mut hints_taken = 0i32;
            for k in 0..nhint {
                let cap = sh.with_state(|st| st.hint_caps[k as usize])?;
                let n = if pays {
                    let sk = exec::scan_key_info(sh, hint_keys, k as u64, None, 0)?;
                    if (sk.0 & SK_ISNULL) == 0 { sk.1 as i32 } else { i32::MAX }
                } else {
                    i32::MAX
                };
                key_scale *= hybrid_key_set_scale(est_rows, n, cap, SIFT_HYB_ARRAY_GUESS);
                if n <= cap {
                    let _ = exec::copy_scan_key(sh, scan_keys_ref, nscan as u64, hint_keys, k as u64)?;
                    nscan += 1;
                    hints_taken += 1;
                }
            }
            let hints_exact = nexists > 0 && hints_taken == nhint && nhint == nexists;
            sh.with_state_mut(|st| {
                st.nscan = nscan;
                st.hints_taken = hints_taken;
                st.hints_exact = hints_exact;
                st.key_scale = key_scale;
            })?;
        }
        if plan.is_none() && !sh.with_state(|st| has_store_quals(sh, st))?? {
            let (bq_p, bq_n) = sh
                .with_state_mut(|st| (st.bound_queries.as_mut_ptr().cast::<c_void>(), st.bound_queries.len() as u64))?;
            let io_out = exec::plan_bind(ist, PgRef::from_raw(bq_p.cast()), bq_n, SIFT_BIND_SCORE)?;
            sh.with_state_mut(|st| st.plan = io_out.as_ptr() as usize as u64)?;
        }
        Ok(true)
    }
}
pub fn hybrid_bind_candidates(sh: HybShell<'_>, bridge: NodeOpt<'_>, scored: bool) -> Result<(), SiftError> {
    let (mut plan, ist, bq_p, bq_n) = sh.with_state_mut(|st| {
        (st.plan, nn_ptr!(st.ist), st.bound_queries.as_mut_ptr().cast::<c_void>(), st.bound_queries.len() as u64)
    })?;
    if plan == 0 {
        // SAFETY: `ist` and `bound_queries` live in the scan state owned by `sh`.
        let (ist_ref, bq_ref) = unsafe { (PgRef::from_raw(ist), PgRef::from_raw(bq_p.cast())) };
        let io_out = exec::plan_bind_bridge(ist_ref, bq_ref, bq_n, bridge, if scored { SIFT_BIND_SCORE } else { 0 })?;
        plan = io_out.as_ptr() as usize as u64;
        sh.with_state_mut(|st| st.plan = plan)?;
    } else {
        // SAFETY: the plan and bridge belong to this hybrid run.
        unsafe { crate::hooks::sift_plan_set_tidbridge(PgRef::from_raw(u64_ptr(plan)), bridge) };
    }
    if !scored {
        let it = exec::iter_begin(&sh, plan, 0)?;
        sh.with_state_mut(|st| st.matches_mut().map(|mk| mk.it = core::ptr::NonNull::new(it.as_ptr().cast())))??;
    }
    Ok(())
}
pub fn hybrid_open_visibility(sh: HybShell<'_>) -> Result<(), SiftError> {
    let (heap, text_index, plan) = sh.with_state(|st| (st.heap, st.text_index, st.plan))?;
    let dv = exec::plan_dir_version(plan)?;
    let _ = exec::hybrid_fields(sh, heap, text_index, dv)?;
    sh.with_state_mut(|st| st.vis_open = true)
}
pub fn hybrid_finish(sh: HybShell<'_>) -> Result<(), SiftError> {
    unsafe {
        let (started, rank, vis_open, ist, or_rows, or_slot, run, gsk, mit) = sh.with_state(|st| {
            let mit = st.match_iter();
            (
                st.started,
                node_ptr(st.rank),
                st.vis_open,
                nn_ptr!(st.ist, PgNode),
                nn_ptr!(st.or_rows, PgNode),
                nn_ptr!(st.or_slot, PgNode),
                st.run,
                st.granules_skipped,
                mit,
            )
        })?;
        if !started {
            return Ok(());
        }
        // SAFETY: all handles belong to this live hybrid scan until closed below.
        let (rank_ref, ist_ref, mit_ref, or_rows_ref) = (
            PgRef::from_raw(rank),
            PgRef::from_raw(ist),
            mit.and_then(|m| PgRef::from_raw(m.as_ptr().cast())),
            PgRef::from_raw(or_rows),
        );
        if rank_ref.is_some() {
            let _ = exec::rank_end(rank_ref)?;
        }
        if vis_open {
            let _ = exec::end_visibility(sh)?;
        }
        if ist_ref.is_some() {
            let _ = exec::state_close(ist_ref)?;
        }
        if mit_ref.is_some() {
            exec::iter_end(mit_ref)?;
        }
        sh.with_state_mut(|st| st.matches_mut().map(|mk| *mk = FromZeros::new_zeroed()))??;
        if or_rows_ref.is_some() {
            let _ = exec::or_rows_end(sh, or_rows_ref)?;
            let _ = pg::drop_slot(or_slot)?;
        }
        if run != 0 {
            let mut rs = hyb_run_stats(run)?;
            rs.granules_skipped = gsk;
            sh.with_state_mut(|st| st.stats = rs)?;
            crate::hooks::hybrid_end(node_ptr(run).cast())?;
        }
        let _ = exec::release_visibility_buffer(sh)?;
        sh.with_state_mut(|st| {
            st.or_rows = None;
            st.or_slot = None;
            st.or_taken.clear();
            st.or_overflow = false;
            st.rank = 0;
            st.plan = 0;
            st.run = 0;
            st.ist = None;
            st.vis_open = false;
            st.started = false;
        })
    }
}
pub fn hybrid_unscored_plan(sh: HybShell<'_>) -> Result<(), SiftError> {
    let (scored_plan, ist, bq_p, bq_n) = sh.with_state_mut(|st| {
        (st.plan, nn_ptr!(st.ist), st.bound_queries.as_mut_ptr().cast::<c_void>(), st.bound_queries.len() as u64)
    })?;
    // SAFETY: `ist` and `bound_queries` live in the scan state owned by `sh`.
    let (ist_ref, bq_ref) = unsafe { (PgRef::from_raw(ist), PgRef::from_raw(bq_p.cast())) };
    let io_out = exec::plan_bind(ist_ref, bq_ref, bq_n, 0)?.as_ptr() as usize as u64;
    let new_plan = if hyb_plan_recheck_needed(io_out) { scored_plan } else { io_out };
    sh.with_state_mut(|st| st.plan = new_plan)
}
fn scan_struct_of(st: &RustHybState, br: NodeOpt<'_>, gs: &mut u64, gsk: &mut u64, ps: &mut u64) -> CSiftHybridScan {
    let with_leaves = br.is_some() || st.scan_columns;
    CSiftHybridScan {
        heap: u64_ptr::<sift_abi::HostRel>(st.heap),
        index: u64_ptr::<sift_abi::HostRel>(st.store_index),
        snap: nn_ptr!(st.snap),
        keys: nn_ptr!(st.scan_keys),
        nkeys: st.nscan,
        ext_preds: if st.ext_preds.is_empty() { ptr::null() } else { st.ext_preds.as_ptr() },
        n_ext_preds: st.ext_preds.len() as i32,
        leaves: if with_leaves && !st.leaves.is_empty() { st.leaves.as_ptr() } else { ptr::null() },
        nleaves: if with_leaves { st.leaves.len() as i32 } else { 0 },
        bridge: br.map_or(ptr::null(), |b| b.as_ptr().cast_const().cast()),
        granules_seen: gs as *mut u64,
        granules_skipped: gsk as *mut u64,
        parts_skipped: ps as *mut u64,
        heap_decide: br.is_some() && st.heap_decide,
        quals: nn_ptr!(st.table_quals),
    }
}
fn survey_granules(sh: HybShell<'_>, st: &RustHybState) -> Result<f64, SiftError> {
    if st.is_table {
        return Ok(st.est[2]);
    }
    let (mut gs, mut gsk, mut ps) = (st.granules_seen, st.granules_skipped, st.parts_skipped);
    let scan = scan_struct_of(st, None, &mut gs, &mut gsk, &mut ps);
    let mut sio_f: [f64; 4] = [0.0; 4];
    exec::survey_rows(sh, unsafe { PgRef::from_raw(node_ptr(st.ops)) }, ref_node(&scan), &mut sio_f)?;
    Ok(sio_f[0])
}
pub fn hybrid_runtime_route(sh: HybShell<'_>, agg: bool) -> Result<bool, SiftError> {
    let work_mem_kb = sh.work_mem_kb()?;
    let (
        has_sq,
        plan,
        is_table,
        adaptive,
        covered,
        residual,
        scored,
        priced_quals,
        ranked,
        cur_dir,
        host,
        est,
        key_scale,
        heap,
    ) = sh.with_state(|state| {
        Ok::<_, SiftError>((
            has_store_quals(sh, state)?,
            node_ptr(state.plan),
            state.is_table,
            state.adaptive,
            state.covered,
            state.residual,
            state.scored,
            nn_ptr!(state.priced_quals, PgNode),
            state.plan_ranked,
            state.dir,
            state.host,
            state.est,
            state.key_scale,
            node_ptr(state.heap),
        ))
    })??;
    let has_plan = !plan.is_null();
    let (docs, est_postings) = if has_plan {
        let mut io_f: [f64; 4] = [0.0; 4];
        exec::plan_docs(unsafe { PgRef::from_raw(plan) }, &mut io_f)?;
        (io_f[0], io_f[1])
    } else {
        (1.0, 0.0)
    };
    let surv = if !is_table && has_sq && !(has_plan && docs == 0.0) {
        sh.with_state(|st| survey_granules(sh, st))??
    } else {
        1.0
    };
    let mut picked = cur_dir;
    if adaptive && !(has_plan && docs == 0.0) && !(!is_table && has_sq && surv == 0.0) {
        let granules = est[1].max(1.0);
        let col_granules = if is_table { granules.min(est[2]) } else { granules.min(surv) };
        let raw_sel = if !priced_quals.is_null() {
            let mut bio_f: [f64; 4] = [0.0; 4];
            // SAFETY: `heap` and `priced_quals` belong to the live scan state.
            let (heap_ref, pq_ref) = unsafe { (PgRef::from_raw(heap), PgRef::from_raw(priced_quals)) };
            exec::bound_selectivity(sh, heap_ref, pq_ref, &mut bio_f)?;
            bio_f[0]
        } else {
            est[4]
        };
        let gran_sel = if has_sq { col_granules / granules } else { 1.0 };
        let sel_col = 1.0f64.min((raw_sel * key_scale).min(gran_sel));
        let he = HybridEst {
            host: if host == SIFT_HYB_HOST_TABLE { HybridHost::Table } else { HybridHost::Col },
            rows: est[0],
            granules,
            col_granules,
            heap_fetch: est[3],
            row_fetch: if host == SIFT_HYB_HOST_TABLE { SIFT_HYB_TABLE_ROW } else { est[3] },
            sel_col,
            sel_bm25: 1.0f64.min(docs / est[0].max(1.0)),
            postings: est_postings.max(docs),
            limit: est[5],
            hit_budget: (work_mem_kb as f64) * 1024.0,
            ranked,
            has_col_quals: has_sq,
            covered,
            sel_acl: 1.0,
            has_residual: residual,
            agg_mode: agg,
            reads_score: scored,
            probeable: false,
            probe_rows: 0.0,
            bm25_dict_cost: 0.0,
            allvisfrac: est[6],
            heap_blocks: est[7],
            wide_scan: false,
        };
        picked = dir_to_u32(hybrid_pick(&he));
    }
    let r = hybrid_runtime_route_decide(sift_planner::hybrid_scan::HybridRuntimeRouteDecideArgs {
        has_plan,
        plan_docs: docs,
        is_table,
        has_store_quals: has_sq,
        surv_granules: surv,
        adaptive,
        cur_dir,
        picked_dir: picked,
    });
    sh.with_state_mut(|st| {
        st.empty = r.empty;
        st.dir = r.new_dir;
        if r.resolved {
            st.resolved = true;
        }
    })?;
    Ok(r.proceed)
}
pub fn hybrid_heap_check(sh: HybShell<'_>, key: u64, quals: bool) -> Result<bool, SiftError> {
    let f = exec::fetch_visible(sh, key)?;
    if f.0 == 0 {
        return Ok(false);
    }
    let (qual_ec, heapslot, heap_quals, res_st, ex_st, hints_exact, scan_slot, scan_tlist) =
        sh.with_state_mut(|st| {
            st.fetched = true;
            st.fetched_tid = f.1;
            (
                nn_ptr!(st.qual_econtext, PgNode),
                nn_ptr!(st.heapslot, PgNode),
                nn_ptr!(st.heap_quals, PgNode),
                node_ptr(st.residual_state),
                node_ptr(st.exists_state),
                st.hints_exact,
                nn_ptr!(st.scan_slot, PgNode),
                nn_ptr!(st.scan_tlist, sift_abi::PgList),
            )
        })?;
    if !quals {
        return Ok(true);
    }
    // SAFETY: `qual_ec`, `heapslot`, and `scan_slot` are live handles owned by `sh`.
    let (qual_ec, heapslot, scan_slot) =
        unsafe { (PgRef::from_raw(qual_ec), PgRef::from_raw(heapslot), PgRef::from_raw(scan_slot)) };
    let _ = executor::reset_expression_context(qual_ec.as_ptr())?;
    let _ = executor::set_outer_tuple(qual_ec, heapslot);
    if !heap_quals.is_null() && pg::exec_qual(heap_quals, qual_ec.as_ptr(), core::ptr::null_mut())? == 0 {
        return Ok(false);
    }
    if res_st.is_null() && (ex_st.is_null() || hints_exact) {
        return Ok(true);
    }
    let _ = pg::clear_tuple(scan_slot.as_ptr())?;
    let ntl = crate::pg::planner_list(&scan_tlist.cast()).len() as i64;
    for i in 0..ntl {
        let te = opt_abi(crate::pg::planner_list(&scan_tlist.cast()).get((i) as usize)).as_ptr().cast::<PgNode>();
        let ex = pg_fields::target_expr(planner_node(&te.cast())).as_ptr();
        if pg_fields::tag(planner_node(&ex.cast())) == TAG_VAR {
            let vatt = ((pg_fields::var_info(planner_node(&ex.cast())) >> 16) & 0xffff) as i16 as i64;
            let got = executor::slot_value(heapslot, vatt)?;
            let _ = executor::set_slot_value(scan_slot, i as u64, got.0, got.1 != 0)?;
        } else {
            let _ = executor::set_slot_value(scan_slot, i as u64, 0, true)?;
        }
    }
    let _ = pg::store_virtual(scan_slot.as_ptr())?;
    let _ = executor::set_scan_tuple(qual_ec, scan_slot);
    if !res_st.is_null() && pg::exec_qual(res_st, qual_ec.as_ptr(), core::ptr::null_mut())? == 0 {
        return Ok(false);
    }
    Ok(hints_exact || ex_st.is_null() || pg::exec_qual(ex_st, qual_ec.as_ptr(), core::ptr::null_mut())? != 0)
}
pub fn hybrid_rest_row(sh: HybShell<'_>, tid: &mut CItemPointerData) -> Result<bool, SiftError> {
    let key0 = sift_hybrid_key_of_tid(*tid);
    if sh.with_state(|st| st.or_taken.contains(&key0))? {
        return Ok(false);
    }
    let f = exec::fetch_visible(sh, key0)?;
    if f.0 == 0 {
        return Ok(false);
    }
    let fetched_key = f.1;
    *tid = sift_hybrid_tid_of_core(fetched_key);
    let (taken, overflow, qual_ec, heapslot, heap_quals) = sh.with_state(|st| {
        (
            st.or_taken.contains(&fetched_key),
            st.or_overflow,
            nn_ptr!(st.qual_econtext, PgNode),
            nn_ptr!(st.heapslot, PgNode),
            nn_ptr!(st.heap_quals, PgNode),
        )
    })?;
    if taken {
        return Ok(false);
    }
    if !overflow {
        return Ok(true);
    }
    let _ = executor::reset_expression_context(qual_ec)?;
    // SAFETY: `qual_ec` and `heapslot` are live handles owned by `sh`.
    let (qual_ec_ref, heapslot_ref) = unsafe { (PgRef::from_raw(qual_ec), PgRef::from_raw(heapslot)) };
    let _ = executor::set_outer_tuple(qual_ec_ref, heapslot_ref);
    Ok(heap_quals.is_null() || pg::exec_qual(heap_quals, qual_ec, core::ptr::null_mut())? == 0)
}
pub fn hybrid_recheck_tid(sh: HybShell<'_>, tid: &mut CItemPointerData) -> Result<bool, SiftError> {
    let (chunk_cxt, plan) = sh.with_state(|st| (nn_ptr!(st.chunk_cxt, PgNode), st.plan))?;
    Ok(exec::recheck_row(sh, ref_node(tid), chunk_cxt as usize as u64, plan, 1)? != 0)
}
pub fn hybrid_verify_a(
    sh: HybShell<'_>,
    tid: &mut CItemPointerData,
    doc: u64,
    want_doc: bool,
) -> Result<bool, SiftError> {
    let run = sh.with_state_mut(|st| {
        st.fetched = false;
        node_ptr(st.run)
    })?;
    let k = sift_hybrid_key_of_tid(*tid);
    // SAFETY: the shell owns the live run and no state borrow crosses the callback.
    if !unsafe { crate::hooks::hybrid_a_accept(run.cast(), k)? } {
        return Ok(false);
    }
    let (fetched, ftid) = sh.with_state(|st| (st.fetched, st.fetched_tid))?;
    if fetched {
        *tid = sift_hybrid_tid_of_core(ftid);
    }
    Ok(exec::recheck_row(sh, ref_node(tid), doc, u64::from(want_doc), 0)? != 0)
}
pub fn hybrid_next_candidate(sh: HybShell<'_>) -> Result<Option<(u64, f32)>, SiftError> {
    loop {
        let Some((k, sc, sure)) = sh.with_state_mut(|st| {
            let mk = st.matches_mut()?;
            Ok::<_, SiftError>(match_keys_next_impl(mk)?.map(|(k, sc)| {
                let off = (k & 0xffff) as usize;
                let sure = !mk.pm.recheck || (off > 0 && mk.pm.sure[(off - 1) >> 6] & (1 << ((off - 1) & 63)) != 0);
                (k, sc, sure)
            }))
        })??
        else {
            return Ok(None);
        };
        if sure {
            return Ok(Some((k, sc)));
        }
        let mut tid = sift_hybrid_tid_of_core(k);
        if hybrid_recheck_tid(sh, &mut tid)? {
            return Ok(Some((k, sc)));
        }
    }
}
pub fn hybrid_next_hit(sh: HybShell<'_>) -> Result<Option<(u64, f32)>, SiftError> {
    let rank = sh.with_state(|st| node_ptr(st.rank))?;
    let mut io_f: [f64; 4] = [0.0; 4];
    let io_out = exec::rank_next(sh, unsafe { PgRef::from_raw(rank) }, &mut io_f)?;
    if io_out.0 == 0 {
        return Ok(None);
    }
    Ok(Some((io_out.1, io_f[0] as f32)))
}
pub fn hybrid_explain_strategy(sh: HybShell<'_>, ancestors: u64, es: PgRef<'_, PgNode>) -> Result<(), SiftError> {
    let (dir, adaptive, resolved, point, is_table, pushed_quals, cs) =
        sh.with_state(|st| (st.dir, st.adaptive, st.resolved, st.point, st.is_table, st.pushed_quals, st.cs))?;
    if let Some(strategy) = chooser::sift_hybrid_dir_name(dir as i32)
        && (!adaptive || resolved)
    {
        hyb_explain_cstr(es, c"Search Strategy", strategy)?;
    }
    if adaptive {
        hyb_explain_bool(es, c"Adaptive Strategy", true)?;
    }
    if point {
        hyb_explain_cstr(es, c"Columnar Access", c"Point lookup")?;
    }
    hyb_explain_cstr(es, c"Columnar Source", if is_table { c"sift_table" } else { c"sift_col" })?;
    if pushed_quals != 0 {
        let dep = exec::deparse_pushed_quals(Some(es), cs, pushed_quals, ancestors)?;
        if dep.is_none() {
            return Err(SiftError::invariant("missing deparsed filter"));
        }
        // SAFETY: the deparser returns a terminated PostgreSQL string for this explain call.
        hyb_explain_cstr(es, c"Pushed Filter", unsafe { core::ffi::CStr::from_ptr(dep.as_ptr().cast()) })?;
    }
    Ok(())
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: `S1Io` handles are provided by the C hybrid executor callbacks (`semi.c`).
    unsafe {
        let sh = HybShell::from_callback(r)?;
        match entry {
            237 => r.out[0] = u64::from(hybrid_heap_check(sh, r.input, r.mode != 0)?),
            238 => {
                let (tid_p, doc, want_doc) = (u64_ptr::<CItemPointerData>(r.input), r.context, r.detail != 0);
                let ok = match r.mode {
                    0 => hybrid_verify_a(sh, &mut *tid_p, doc, want_doc)?,
                    1 => exec::recheck_row(sh, PgRef::from_raw(tid_p.cast()), doc, u64::from(want_doc), 0)? != 0,
                    2 => {
                        sh.with_state_mut(|st| st.point_verifies += 1)?;
                        let key = sift_hybrid_key_of_tid(*tid_p);
                        hybrid_heap_check(sh, key, true)?
                            && exec::recheck_row(sh, PgRef::from_raw(tid_p.cast()), doc, u64::from(want_doc), 0)? != 0
                    }
                    3 => {
                        hybrid_rest_row(sh, &mut *tid_p)?
                            && exec::recheck_row(sh, PgRef::from_raw(tid_p.cast()), doc, u64::from(want_doc), 0)? != 0
                    }
                    _ => hybrid_recheck_tid(sh, &mut *tid_p)?,
                };
                r.out[0] = u64::from(ok);
            }
            239 => {
                let (ops, mut gs, mut gsk, mut ps) =
                    sh.with_state(|st| (node_ptr(st.ops), st.granules_seen, st.granules_skipped, st.parts_skipped))?;
                let (br, sink, sink_arg, stats_p) = if r.mode == 0 {
                    (core::ptr::null_mut(), r.input, r.context, core::ptr::null_mut())
                } else {
                    (node_ptr(r.input), r.context, r.target, node_ptr(r.data))
                };
                let scan = sh.with_state(|st| scan_struct_of(st, PgRef::from_raw(br), &mut gs, &mut gsk, &mut ps))?;
                let _ = exec::scan_store(
                    sh,
                    PgRef::from_raw(ops),
                    PgRef::from_raw((&raw const scan) as *mut PgNode),
                    sink,
                    PgRef::from_raw(node_ptr(sink_arg)),
                )?;
                sh.with_state_mut(|st| {
                    st.granules_seen = gs;
                    st.granules_skipped = gsk;
                    st.parts_skipped = ps;
                })?;
                if !stats_p.is_null() {
                    let sp = &mut *stats_p.cast::<CSiftHybridStats>();
                    sp.granules_seen = gs;
                    sp.granules_skipped = gsk;
                }
            }
            240 => {
                let got = if r.mode == 0 { hybrid_next_candidate(sh)? } else { hybrid_next_hit(sh)? };
                if let Some((k, sc)) = got {
                    *u64_ptr::<u64>(r.input) = k;
                    *u64_ptr::<f32>(r.context) = sc;
                    r.out[0] = 1;
                } else {
                    *u64_ptr::<f32>(r.context) = 0.0;
                    r.out[0] = 0;
                }
            }
            241 => {
                let vis = sh.with_state(|st| st.vis_ptr)?;
                let b = &*crate::pg::u64_const::<CSiftHybridBatch>(r.input);
                let n_u = b.n.max(0) as usize;
                let tids = opt_slice(b.tid, n_u);
                let live_p = u64_ptr::<u64>(r.context);
                let live = opt_slice_mut(live_p, n_u.div_ceil(64));
                hybrid_visible_batch_impl(vis, tids, b, live)?;
            }
            _ => {
                return Err(SiftError::invalid(format!("s1_hybrid_store: unknown entry {entry}")));
            }
        }
        Ok(())
    }
}
