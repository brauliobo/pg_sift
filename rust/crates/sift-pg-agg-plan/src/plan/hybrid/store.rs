use crate::hooks::pg_fields;
use crate::plan::consts::TAG_VAR;
use crate::plan::consts::{SIFT_HYB_ARRAY_GUESS, SIFT_TIDB_POINT_MAX};
use crate::plan::host::pg;
use crate::plan::hybrid::bitmask::{
    CItemPointerData, CSiftMatchKeys, hybrid_visible_batch_impl, match_keys_next_impl,
    sift_hybrid_tid_of_core,
};
use crate::plan::hybrid::chooser;
pub use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::quals::{eval_quals, map_var_step};
use crate::plan::hybrid::state::{
    CSiftHybridBatch, CSiftHybridScan, CSiftHybridStats, RustHybState, SIFT_HYB_COL_TO_BM25,
    SIFT_HYB_HOST_TABLE, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_text, hyb_matches_ptr,
    hyb_plan_recheck_needed, hyb_run_stats, hyb_shell_ptrs, hyb_state_detach, hyb_state_ptr,
};
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::S1Io;
use crate::plan::s1::hybrid::exec;
use core::ffi::c_void;
use core::ptr;
use sift_cost::hybrid_cost::{HybridDir, HybridEst, HybridHost, hybrid_pick};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
pub fn hybrid_close(sh: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    let (heapslot, text_index, store_index) = unsafe {
        (
            (*ptr).heapslot as usize as *mut sift_abi::PgNode,
            (*ptr).text_index,
            (*ptr).store_index,
        )
    };
    let _ = pg::drop_slot(heapslot)?;
    let _ = exec::index_close(text_index)?;
    if store_index != 0 {
        let _ = exec::index_close(store_index)?;
    }
    hyb_state_detach(sh)
}
pub fn has_store_quals(
    sh: *mut sift_abi::PgNode,
    ptr: *mut RustHybState,
) -> Result<bool, SiftError> {
    let (is_table, ops, tq, nscan, nextp) = unsafe {
        (
            (*ptr).is_table,
            (*ptr).ops as usize as *mut sift_abi::PgNode,
            (*ptr).table_quals as usize as *mut sift_abi::PgNode,
            (*ptr).nscan,
            (*ptr).ext_preds.len(),
        )
    };
    if is_table {
        Ok(exec::table_has_predicates(sh, ops, tq)? != 0)
    } else {
        Ok(nscan > 0 || nextp > 0)
    }
}
pub fn hybrid_bind(sh: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        let (ptr, p) = hyb_shell_ptrs(sh)?;
        let work_mem_kb = p[19] as i64;
        let (cxt, heap, dir) = {
            (*ptr).started = true;
            (
                (*ptr).cxt as usize as *mut sift_abi::PgNode,
                (*ptr).heap as usize as *mut sift_abi::PgNode,
                (*ptr).dir,
            )
        };
        let old_cx = pg::switch(cxt);
        let _ = exec::lock_relation_predicate(sh, heap)?;
        let or_col_empty = !eval_quals(sh, ptr, work_mem_kb)?;
        let empty = or_col_empty && dir != SIFT_HYB_OR;
        let (rt_ec, text_index, has_par_scan, shared_dir, adaptive, par_b_only, q_states) = {
            (*ptr).or_col_empty = or_col_empty;
            (*ptr).empty = empty;
            (
                (*ptr).rt_econtext as usize as *mut sift_abi::PgNode,
                (*ptr).text_index as usize as *mut sift_abi::PgNode,
                (*ptr).has_par_scan,
                (*ptr).shared_dir as usize as *mut sift_abi::PgNode,
                (*ptr).adaptive,
                (*ptr).par_b_only,
                (*ptr).queries.clone(),
            )
        };
        let mut qtexts = Vec::with_capacity(q_states.len());
        for qs in q_states {
            let ev = executor::evaluate(qs as usize as *mut sift_abi::PgNode, rt_ec)?;
            if empty || ev.1 != 0 {
                (*ptr).empty = true;
                let _ = pg::switch(old_cx);
                return Ok(false);
            }
            qtexts.push(ev.0);
        }
        let chunk_cxt = pg::create_context(cxt, c"sift hybrid chunk".as_ptr().cast_mut().cast())?;
        let mode = if has_par_scan {
            1u64
        } else if !shared_dir.is_null() {
            2u64
        } else {
            0u64
        };
        let ist = exec::index_state_open(sh, text_index, cxt, mode, shared_dir)?;
        let mut bq = Vec::with_capacity(qtexts.len());
        for qt in qtexts {
            let txt = executor::packed_bytes(qt)?;
            bq.push(
                (exec::state_query(ist, txt.0 as usize as *mut sift_abi::PgNode, txt.1)?) as usize
                    as u64,
            );
        }
        let nq = bq.len() as u64;
        let plan = if has_par_scan {
            let io_out = exec::plan_bind(ist, bq.as_ptr().cast_mut().cast(), nq, 0)?;
            io_out
        } else if adaptive || dir != SIFT_HYB_COL_TO_BM25 || par_b_only {
            let io_out = exec::plan_bind(ist, bq.as_ptr().cast_mut().cast(), nq, SIFT_BIND_SCORE)?;
            io_out
        } else {
            core::ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let (
            nhint,
            nhrt,
            hint_keys,
            hint_rtkeys,
            nexists,
            est_rows,
            mut key_scale,
            scan_keys,
            mut nscan,
        ) = {
            (*ptr).chunk_cxt = (chunk_cxt) as usize as u64;
            (*ptr).ist = (ist) as usize as u64;
            (*ptr).bound_queries = bq;
            (*ptr).plan = (plan) as usize as u64;
            (
                (*ptr).nhint,
                (*ptr).nhrt,
                (*ptr).hint_keys,
                (*ptr).hint_rtkeys,
                (*ptr).nexists,
                (*ptr).est[0],
                (*ptr).key_scale,
                (*ptr).scan_keys as usize as *mut sift_abi::PgNode,
                (*ptr).nscan,
            )
        };
        let plan_docs = crate::plan::hybrid::state::hyb_plan_docs(plan)?;
        if !or_col_empty && nhint > 0 {
            let pays =
                (!adaptive && dir == SIFT_HYB_COL_TO_BM25) || plan_docs > SIFT_TIDB_POINT_MAX;
            if pays && nhrt > 0 {
                let _ = exec::runtime_keys(rt_ec, hint_rtkeys, nhrt as u32 as u64)?;
            }
            let mut hints_taken = 0i32;
            for k in 0..nhint {
                let cap = (&(*ptr).hint_caps)[k as usize];
                let n = if pays {
                    let sk =
                        exec::scan_key_info(sh, hint_keys, k as u64, core::ptr::null_mut(), 0)?;
                    if (sk.0 & SK_ISNULL) == 0 {
                        sk.1 as i32
                    } else {
                        i32::MAX
                    }
                } else {
                    i32::MAX
                };
                key_scale *= hybrid_key_set_scale(est_rows, n, cap, SIFT_HYB_ARRAY_GUESS);
                if n <= cap {
                    let _ = exec::copy_scan_key(sh, scan_keys, nscan as u64, hint_keys, k as u64)?;
                    nscan += 1;
                    hints_taken += 1;
                }
            }
            let hints_exact = nexists > 0 && hints_taken == nhint && nhint == nexists;
            (*ptr).nscan = nscan;
            (*ptr).hints_taken = hints_taken;
            (*ptr).hints_exact = hints_exact;
            (*ptr).key_scale = key_scale;
        }
        if plan.is_null() && !has_store_quals(sh, ptr)? {
            let (bq_p, bq_n) = (
                (*ptr).bound_queries.as_ptr().cast_mut().cast::<c_void>(),
                (*ptr).bound_queries.len() as u64,
            );
            let io_out = exec::plan_bind(ist, bq_p.cast(), bq_n, SIFT_BIND_SCORE)?;
            (*ptr).plan = (io_out) as usize as u64;
        }
        let _ = pg::switch(old_cx);
        Ok(true)
    }
}
pub fn hybrid_bind_candidates(
    sh: *mut sift_abi::PgNode,
    bridge: *mut sift_abi::PgNode,
    scored: bool,
) -> Result<(), SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (mut plan, ist, bq_p, bq_n) = (
            (*ptr).plan,
            (*ptr).ist as usize as *mut sift_abi::PgNode,
            (*ptr).bound_queries.as_ptr().cast_mut().cast::<c_void>(),
            (*ptr).bound_queries.len() as u64,
        );
        if plan == 0 {
            let io_out = exec::plan_bind_bridge(
                ist,
                bq_p.cast(),
                bq_n,
                bridge,
                if scored { SIFT_BIND_SCORE } else { 0 },
            )?;
            plan = (io_out) as usize as u64;
            (*ptr).plan = plan;
        } else {
            crate::hooks::sift_plan_set_tidbridge(plan as usize as *mut _, bridge.cast_const());
        }
        if !scored {
            let it = exec::iter_begin(sh, plan, 0)?;
            (*hyb_matches_ptr(&*ptr)).it = it.cast();
        }
        Ok(())
    }
}
pub fn hybrid_open_visibility(sh: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (heap, text_index, plan) = ((*ptr).heap, (*ptr).text_index, (*ptr).plan);
        let dv = exec::plan_dir_version(plan)?;
        let _ = exec::hybrid_fields(sh, heap, text_index, dv)?;
        (*ptr).vis_open = true;
        Ok(())
    }
}
pub fn hybrid_finish(sh: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (started, rank, vis_open, ist, or_rows, or_slot, run, gsk) = (
            (*ptr).started,
            (*ptr).rank as usize as *mut sift_abi::PgNode,
            (*ptr).vis_open,
            (*ptr).ist as usize as *mut sift_abi::PgNode,
            (*ptr).or_rows as usize as *mut sift_abi::PgNode,
            (*ptr).or_slot as usize as *mut sift_abi::PgNode,
            (*ptr).run,
            (*ptr).granules_skipped,
        );
        if !started {
            return Ok(());
        }
        if !rank.is_null() {
            let _ = exec::rank_end(rank)?;
        }
        if vis_open {
            let _ = exec::end_visibility(sh)?;
        }
        if !ist.is_null() {
            let _ = exec::state_close(ist)?;
        }
        let mit = (*hyb_matches_ptr(&*ptr)).it;
        if !mit.is_null() {
            let _ = exec::iter_end(mit.cast())?;
        }
        *hyb_matches_ptr(&*ptr) = FromZeros::new_zeroed();
        if !or_rows.is_null() {
            let _ = exec::or_rows_end(sh, or_rows)?;
            let _ = pg::drop_slot(or_slot)?;
        }
        if run != 0 {
            let mut rs = hyb_run_stats(run)?;
            rs.granules_skipped = gsk;
            (*ptr).stats = rs;
            let _ = exec::hybrid_end(run)?;
        }
        let _ = exec::release_visibility_buffer(sh)?;
        (*ptr).or_rows = 0;
        (*ptr).or_slot = 0;
        (*ptr).or_taken.clear();
        (*ptr).or_overflow = false;
        (*ptr).rank = 0;
        (*ptr).plan = 0;
        (*ptr).run = 0;
        (*ptr).ist = 0;
        (*ptr).vis_open = false;
        (*ptr).started = false;
        Ok(())
    }
}
pub fn hybrid_unscored_plan(sh: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (scored_plan, ist, bq_p, bq_n) = (
            (*ptr).plan,
            (*ptr).ist as usize as *mut sift_abi::PgNode,
            (*ptr).bound_queries.as_ptr().cast_mut().cast::<c_void>(),
            (*ptr).bound_queries.len() as u64,
        );
        let io_out = (exec::plan_bind(ist, bq_p.cast(), bq_n, 0)?) as usize as u64;
        let new_plan = if hyb_plan_recheck_needed(io_out) {
            scored_plan
        } else {
            io_out
        };
        (*ptr).plan = new_plan;
        Ok(())
    }
}
fn scan_struct_of(
    ptr: *mut RustHybState,
    br: *mut sift_abi::PgNode,
    gs: &mut u64,
    gsk: &mut u64,
    ps: &mut u64,
) -> CSiftHybridScan {
    unsafe {
        let st = &*ptr;
        let with_leaves = !br.is_null() || st.scan_columns;
        CSiftHybridScan {
            heap: st.heap as usize as *mut sift_abi::HostRel,
            index: st.store_index as usize as *mut sift_abi::HostRel,
            snap: st.snap as usize as *mut sift_abi::HostSnap,
            keys: (st.scan_keys as usize as *mut sift_abi::PgNode).cast(),
            nkeys: st.nscan,
            ext_preds: if st.ext_preds.is_empty() {
                ptr::null()
            } else {
                st.ext_preds.as_ptr()
            },
            n_ext_preds: st.ext_preds.len() as i32,
            leaves: if with_leaves && !st.leaves.is_empty() {
                st.leaves.as_ptr()
            } else {
                ptr::null()
            },
            nleaves: if with_leaves {
                st.leaves.len() as i32
            } else {
                0
            },
            bridge: br.cast_const().cast(),
            granules_seen: gs as *mut u64,
            granules_skipped: gsk as *mut u64,
            parts_skipped: ps as *mut u64,
            heap_decide: !br.is_null() && st.heap_decide,
            quals: (st.table_quals as usize as *const sift_abi::PgNode).cast(),
        }
    }
}
fn survey_granules(sh: *mut sift_abi::PgNode, ptr: *mut RustHybState) -> Result<f64, SiftError> {
    let (is_table, est2, ops, mut gs, mut gsk, mut ps) = unsafe {
        (
            (*ptr).is_table,
            (*ptr).est[2],
            (*ptr).ops as usize as *mut sift_abi::PgNode,
            (*ptr).granules_seen,
            (*ptr).granules_skipped,
            (*ptr).parts_skipped,
        )
    };
    if is_table {
        return Ok(est2);
    }
    let scan = scan_struct_of(ptr, core::ptr::null_mut(), &mut gs, &mut gsk, &mut ps);
    let mut sio_f: [f64; 4] = [0.0; 4];
    exec::survey_rows(sh, ops, (&raw const scan).cast_mut().cast(), &mut sio_f)?;
    Ok(sio_f[0])
}
pub fn hybrid_runtime_route(sh: *mut sift_abi::PgNode, agg: bool) -> Result<bool, SiftError> {
    unsafe {
        let (ptr, p) = hyb_shell_ptrs(sh)?;
        let work_mem_kb = p[19] as i64;
        let has_sq = has_store_quals(sh, ptr)?;
        let state = &*ptr;
        let (plan, is_table, adaptive, covered) = (
            state.plan as usize as *mut sift_abi::PgNode,
            state.is_table,
            state.adaptive,
            state.covered,
        );
        let (residual, scored, priced_quals, ranked) = (
            state.residual,
            state.scored,
            state.priced_quals as usize as *mut sift_abi::PgNode,
            state.plan_ranked,
        );
        let (cur_dir, host, est, key_scale) = (state.dir, state.host, state.est, state.key_scale);
        let heap = state.heap as usize as *mut sift_abi::PgNode;
        let has_plan = !plan.is_null();
        let (docs, est_postings) = if has_plan {
            let mut io_f: [f64; 4] = [0.0; 4];
            exec::plan_docs(plan, &mut io_f)?;
            (io_f[0], io_f[1])
        } else {
            (1.0, 0.0)
        };
        let surv = if !is_table && has_sq && !(has_plan && docs == 0.0) {
            survey_granules(sh, ptr)?
        } else {
            1.0
        };
        let mut picked = cur_dir;
        if adaptive && !(has_plan && docs == 0.0) && !(!is_table && has_sq && surv == 0.0) {
            let granules = est[1].max(1.0);
            let col_granules = if is_table {
                granules.min(est[2])
            } else {
                granules.min(surv)
            };
            let raw_sel = if !priced_quals.is_null() {
                let mut bio_f: [f64; 4] = [0.0; 4];
                exec::bound_selectivity(sh, heap, priced_quals, &mut bio_f)?;
                bio_f[0]
            } else {
                est[4]
            };
            let gran_sel = if has_sq { col_granules / granules } else { 1.0 };
            let sel_col = 1.0f64.min((raw_sel * key_scale).min(gran_sel));
            let he = HybridEst {
                host: if host == SIFT_HYB_HOST_TABLE {
                    HybridHost::Table
                } else {
                    HybridHost::Col
                },
                rows: est[0],
                granules,
                col_granules,
                heap_fetch: est[3],
                row_fetch: if host == SIFT_HYB_HOST_TABLE {
                    SIFT_HYB_TABLE_ROW
                } else {
                    est[3]
                },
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
        let r =
            hybrid_runtime_route_decide(sift_planner::hybrid_scan::HybridRuntimeRouteDecideArgs {
                has_plan,
                plan_docs: docs,
                is_table,
                has_store_quals: has_sq,
                surv_granules: surv,
                adaptive,
                cur_dir,
                picked_dir: picked,
            });
        (*ptr).empty = r.empty;
        (*ptr).dir = r.new_dir;
        if r.resolved {
            (*ptr).resolved = true;
        }
        Ok(r.proceed)
    }
}
pub fn hybrid_heap_check(
    sh: *mut sift_abi::PgNode,
    key: u64,
    quals: bool,
) -> Result<bool, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    let f = exec::fetch_visible(sh, key)?;
    if f.0 == 0 {
        return Ok(false);
    }
    let (qual_ec, heapslot, heap_quals, res_st, ex_st, hints_exact, scan_slot, scan_tlist) = unsafe {
        (*ptr).fetched = true;
        (*ptr).fetched_tid = f.1;
        (
            (*ptr).qual_econtext as usize as *mut sift_abi::PgNode,
            (*ptr).heapslot as usize as *mut sift_abi::PgNode,
            (*ptr).heap_quals as usize as *mut sift_abi::PgNode,
            (*ptr).residual_state as usize as *mut sift_abi::PgNode,
            (*ptr).exists_state as usize as *mut sift_abi::PgNode,
            (*ptr).hints_exact,
            (*ptr).scan_slot as usize as *mut sift_abi::PgNode,
            (*ptr).scan_tlist as usize as *mut sift_abi::PgList,
        )
    };
    if !quals {
        return Ok(true);
    }
    let _ = executor::reset_expression_context(qual_ec)?;
    let _ = executor::set_outer_tuple(qual_ec, heapslot);
    if !heap_quals.is_null() && pg::exec_qual(heap_quals, qual_ec, core::ptr::null_mut())? == 0 {
        return Ok(false);
    }
    if res_st.is_null() && (ex_st.is_null() || hints_exact) {
        return Ok(true);
    }
    let _ = pg::clear_tuple(scan_slot)?;
    let ntl = pg_fields::length(scan_tlist.cast_const()) as i64;
    for i in 0..ntl {
        let te = pg_fields::nth(scan_tlist.cast_const(), i).cast::<sift_abi::PgNode>();
        let ex = pg_fields::target_expr(te.cast_const());
        if pg_fields::tag(ex.cast_const()) == TAG_VAR {
            let vatt = ((pg_fields::var_info(ex.cast_const()) >> 16) & 0xffff) as i16 as i64;
            let got = executor::slot_value(heapslot, vatt)?;
            let _ = executor::set_slot_value(scan_slot, i as u64, got.0, got.1 != 0)?;
        } else {
            let _ = executor::set_slot_value(scan_slot, i as u64, 0, true)?;
        }
    }
    let _ = pg::store_virtual(scan_slot)?;
    let _ = executor::set_scan_tuple(qual_ec, scan_slot);
    if !res_st.is_null() && pg::exec_qual(res_st, qual_ec, core::ptr::null_mut())? == 0 {
        return Ok(false);
    }
    Ok(
        hints_exact
            || ex_st.is_null()
            || pg::exec_qual(ex_st, qual_ec, core::ptr::null_mut())? != 0,
    )
}
pub fn hybrid_or_remember(sh: *mut sift_abi::PgNode, key: u64) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    unsafe {
        let st = &mut *ptr;
        if st.or_taken.len() < st.or_taken_max {
            st.or_taken.insert(key);
        } else {
            st.or_overflow = true;
        }
    }
    Ok(())
}
#[inline]
fn tid_to_key(tid: CItemPointerData) -> u64 {
    let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
    (blk << 16) | u64::from(tid.ip_posid)
}
pub fn hybrid_rest_row(
    sh: *mut sift_abi::PgNode,
    tid_ptr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let key0 = tid_to_key(*tid_ptr.cast::<CItemPointerData>());
        if (*ptr).or_taken.contains(&key0) {
            return Ok(false);
        }
        let f = exec::fetch_visible(sh, key0)?;
        if f.0 == 0 {
            return Ok(false);
        }
        let fetched_key = f.1;
        *tid_ptr.cast::<CItemPointerData>() = sift_hybrid_tid_of_core(fetched_key);
        let (taken, overflow, qual_ec, heapslot, heap_quals) = (
            (*ptr).or_taken.contains(&fetched_key),
            (*ptr).or_overflow,
            (*ptr).qual_econtext as usize as *mut sift_abi::PgNode,
            (*ptr).heapslot as usize as *mut sift_abi::PgNode,
            (*ptr).heap_quals as usize as *mut sift_abi::PgNode,
        );
        if taken {
            return Ok(false);
        }
        if !overflow {
            return Ok(true);
        }
        let _ = executor::reset_expression_context(qual_ec)?;
        let _ = executor::set_outer_tuple(qual_ec, heapslot);
        Ok(heap_quals.is_null() || pg::exec_qual(heap_quals, qual_ec, core::ptr::null_mut())? == 0)
    }
}
pub fn hybrid_recheck_tid(
    sh: *mut sift_abi::PgNode,
    tid_ptr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    let (chunk_cxt, plan) = unsafe { ((*ptr).chunk_cxt, (*ptr).plan) };
    Ok(exec::recheck_row(sh, tid_ptr, chunk_cxt, plan, 1)? != 0)
}
pub fn hybrid_next_candidate(
    sh: *mut sift_abi::PgNode,
    key_out: *mut u64,
    score_out: *mut f32,
) -> Result<bool, SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let mk_ptr = (*ptr).matches_ptr as usize as *mut CSiftMatchKeys;
        loop {
            let (mut k, mut sc) = (0u64, 0.0f32);
            if !match_keys_next_impl(mk_ptr, &mut k, &mut sc)? {
                return Ok(false);
            }
            let off = (k & 0xffff) as usize;
            let sure = {
                let pm = &(*mk_ptr).pm;
                !pm.recheck || (off > 0 && ((pm.sure[(off - 1) >> 6] >> ((off - 1) & 63)) & 1) != 0)
            };
            if sure {
                *key_out = k;
                *score_out = sc;
                return Ok(true);
            }
            let mut tid = sift_hybrid_tid_of_core(k);
            if hybrid_recheck_tid(sh, (&raw mut tid).cast())? {
                *key_out = k;
                *score_out = sc;
                return Ok(true);
            }
        }
    }
}
pub fn hybrid_next_hit(
    sh: *mut sift_abi::PgNode,
    key_out: *mut u64,
    score_out: *mut f32,
) -> Result<bool, SiftError> {
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let rank = (*ptr).rank as usize as *mut sift_abi::PgNode;
        let mut io_f: [f64; 4] = [0.0; 4];
        let io_out = exec::rank_next(sh, rank, &mut io_f)?;
        if io_out.0 == 0 {
            return Ok(false);
        }
        *key_out = io_out.1;
        *score_out = io_f[0] as f32;
        Ok(true)
    }
}
pub fn hybrid_explain_strategy(
    sh: *mut sift_abi::PgNode,
    ancestors: u64,
    es: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    let (dir, adaptive, resolved, point, is_table, pushed_quals, cs) = unsafe {
        (
            (*ptr).dir,
            (*ptr).adaptive,
            (*ptr).resolved,
            (*ptr).point,
            (*ptr).is_table,
            (*ptr).pushed_quals,
            (*ptr).cs,
        )
    };
    let strategy = chooser::sift_hybrid_dir_name(dir as i32);
    if !strategy.is_null() && (!adaptive || resolved) {
        hyb_explain_text(es, c"Search Strategy", strategy)?;
    }
    if adaptive {
        hyb_explain_bool(es, c"Adaptive Strategy", true)?;
    }
    if point {
        hyb_explain_text(es, c"Columnar Access", c"Point lookup".as_ptr())?;
    }
    hyb_explain_text(
        es,
        c"Columnar Source",
        if is_table { c"sift_table" } else { c"sift_col" }.as_ptr(),
    )?;
    if pushed_quals != 0 {
        let dep = exec::deparse_pushed_quals(es, cs, pushed_quals, ancestors)?;
        hyb_explain_text(es, c"Pushed Filter", dep.cast())?;
    }
    Ok(())
}
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        match entry {
            237 => {
                r.out[0] = u64::from(hybrid_heap_check(
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input,
                    r.mode != 0,
                )?)
            }
            238 => {
                let (sh, tid, doc, want_doc) = (
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input as usize as *mut sift_abi::PgNode,
                    r.context,
                    r.detail != 0,
                );
                let ok = match r.mode {
                    0 => {
                        let ptr = hyb_state_ptr(sh)?;
                        let run = {
                            (*ptr).fetched = false;
                            (*ptr).run as usize as *mut sift_abi::PgNode
                        };
                        let k = tid_to_key(*tid.cast::<CItemPointerData>());
                        if exec::hybrid_a_accept(run, k)? == 0 {
                            false
                        } else {
                            let (fetched, ftid) = ((*ptr).fetched, (*ptr).fetched_tid);
                            if fetched {
                                *tid.cast::<CItemPointerData>() = sift_hybrid_tid_of_core(ftid);
                            }
                            exec::recheck_row(sh, tid, doc, u64::from(want_doc), 0)? != 0
                        }
                    }
                    1 => exec::recheck_row(sh, tid, doc, u64::from(want_doc), 0)? != 0,
                    2 => {
                        let ptr = hyb_state_ptr(sh)?;
                        (*ptr).point_verifies += 1;
                        let key = tid_to_key(*tid.cast::<CItemPointerData>());
                        hybrid_heap_check(sh, key, true)?
                            && exec::recheck_row(sh, tid, doc, u64::from(want_doc), 0)? != 0
                    }
                    3 => {
                        hybrid_rest_row(sh, tid)?
                            && exec::recheck_row(sh, tid, doc, u64::from(want_doc), 0)? != 0
                    }
                    _ => hybrid_recheck_tid(sh, tid)?,
                };
                r.out[0] = u64::from(ok);
            }
            239 => {
                let sh = r.subject as usize as *mut sift_abi::PgNode;
                let ptr = hyb_state_ptr(sh)?;
                let (ops, mut gs, mut gsk, mut ps) = (
                    (*ptr).ops as usize as *mut sift_abi::PgNode,
                    (*ptr).granules_seen,
                    (*ptr).granules_skipped,
                    (*ptr).parts_skipped,
                );
                let (br, sink, sink_arg, stats_p) = if r.mode == 0 {
                    (
                        core::ptr::null_mut(),
                        r.input,
                        r.context,
                        core::ptr::null_mut(),
                    )
                } else {
                    (
                        r.input as usize as *mut sift_abi::PgNode,
                        r.context,
                        r.target,
                        r.data as usize as *mut sift_abi::PgNode,
                    )
                };
                let scan = scan_struct_of(ptr, br, &mut gs, &mut gsk, &mut ps);
                let _ = exec::scan_store(
                    sh,
                    ops,
                    (&raw const scan).cast_mut().cast(),
                    sink,
                    sink_arg as usize as *mut sift_abi::PgNode,
                )?;
                (*ptr).granules_seen = gs;
                (*ptr).granules_skipped = gsk;
                (*ptr).parts_skipped = ps;
                if !stats_p.is_null() {
                    let sp = &mut *stats_p.cast::<CSiftHybridStats>();
                    sp.granules_seen = gs;
                    sp.granules_skipped = gsk;
                }
            }
            240 => {
                let key_p = r.input as usize as *mut u64;
                let sc_p = r.context as usize as *mut f32;
                let ok = if r.mode == 0 {
                    hybrid_next_candidate(r.subject as usize as *mut sift_abi::PgNode, key_p, sc_p)?
                } else {
                    hybrid_next_hit(r.subject as usize as *mut sift_abi::PgNode, key_p, sc_p)?
                };
                r.out[0] = u64::from(ok);
            }
            241 => {
                let ptr = hyb_state_ptr(r.subject as usize as *mut sift_abi::PgNode)?;
                let (vis, b) = (
                    (*ptr).vis_ptr as usize as *mut sift_abi::PgNode,
                    &*(r.input as usize as *const CSiftHybridBatch),
                );
                hybrid_visible_batch_impl(
                    vis,
                    opt_slice(b.tid, b.n.max(0) as usize),
                    b.n,
                    b.vm_trusted.map_or(0, |trusted| trusted as usize as u64),
                    b.vm_arg.cast(),
                    r.context as usize as *mut u64,
                )?;
            }
            242 => r.out[0] = map_var_step(r.subject, r.input as usize as *mut sift_abi::PgNode)?,
            _ => {
                return Err(SiftError::invalid(format!(
                    "s1_hybrid_store: unknown entry {entry}"
                )));
            }
        }
        Ok(())
    }
}
