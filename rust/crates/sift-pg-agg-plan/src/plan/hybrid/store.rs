//! Full Rust implementation of shared Sift Hybrid store binding, adaptive routing,
//! heap/visibility verification, and EXPLAIN strategy, driven directly against
//! `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_cost::hybrid_cost::{HybridDir, HybridEst, HybridHost, hybrid_pick};
use sift_host::SiftError;
use sift_planner::hybrid_scan::{hybrid_key_set_scale, hybrid_runtime_route_decide};

use crate::hooks::pg_op;
use crate::plan::s1::host::{S1Io, s1_exec, s1_exec_6, s1_exec_q};

use crate::plan::hybrid::bitmask::{
    CItemPointerData, CSiftMatchKeys, hybrid_visible_batch_impl, match_keys_next_impl,
    sift_hybrid_tid_of_core,
};
pub use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::quals::{eval_quals, map_var_step};
use crate::plan::hybrid::state::{
    CSiftHybridBatch, CSiftHybridScan, CSiftHybridStats, RustHybState, SIFT_HYB_COL_TO_BM25,
    SIFT_HYB_HOST_TABLE, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_text, hyb_matches_ptr,
    hyb_plan_recheck_needed, hyb_run_stats, hyb_shell_ptrs, hyb_state_detach, hyb_state_ptr,
};

use crate::plan::consts::TAG_VAR;
use crate::plan::consts::{SIFT_HYB_ARRAY_GUESS, SIFT_TIDB_POINT_MAX};
const SIFT_HYB_TABLE_ROW: f64 = 0.2;
#[allow(unused_imports)]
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

pub fn hybrid_close(sh: u64) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: reading handle fields before closing.
    let (heapslot, text_index, store_index) =
        unsafe { ((*ptr).heapslot, (*ptr).text_index, (*ptr).store_index) };
    let _ = s1_exec_q(2, heapslot, 0, 0, 0, 5)?;
    let _ = s1_exec_6(50, [sh, text_index, 0, 2, 0, 0], 2, 0)?;
    if store_index != 0 {
        let _ = s1_exec_6(50, [sh, store_index, 0, 2, 0, 0], 2, 0)?;
    }
    hyb_state_detach(sh)
}

pub fn has_store_quals(sh: u64, ptr: *mut RustHybState) -> Result<bool, SiftError> {
    // SAFETY: short-lived read.
    let (is_table, ops, tq, nscan, nextp) = unsafe {
        (
            (*ptr).is_table,
            (*ptr).ops,
            (*ptr).table_quals,
            (*ptr).nscan,
            (*ptr).ext_preds.len(),
        )
    };
    if is_table {
        Ok(s1_exec_6(50, [sh, ops, tq, 2, 0, 0], 16, 0)?[0] != 0)
    } else {
        Ok(nscan > 0 || nextp > 0)
    }
}

pub fn hybrid_bind(sh: u64) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ptr, p) = hyb_shell_ptrs(sh)?;
        let work_mem_kb = p[19] as i64;
        let (cxt, heap, dir) = {
            (*ptr).started = true;
            ((*ptr).cxt, (*ptr).heap, (*ptr).dir)
        };
        let old_cx = s1_exec_q(1, cxt, 0, 0, 0, 7)?[0];
        let _ = s1_exec_6(50, [sh, 23, heap, 0, 0, 0], 28, 0)?;

        let or_col_empty = !eval_quals(sh, ptr, work_mem_kb)?;
        let empty = or_col_empty && dir != SIFT_HYB_OR;
        let (rt_ec, text_index, has_par_scan, shared_dir, adaptive, par_b_only, q_states) = {
            (*ptr).or_col_empty = or_col_empty;
            (*ptr).empty = empty;
            (
                (*ptr).rt_econtext,
                (*ptr).text_index,
                (*ptr).has_par_scan,
                (*ptr).shared_dir,
                (*ptr).adaptive,
                (*ptr).par_b_only,
                (*ptr).queries.clone(),
            )
        };

        let mut qtexts = Vec::with_capacity(q_states.len());
        for qs in q_states {
            let ev = s1_exec_6(3, [qs, rt_ec, 0, 0, 0, 0], 6, 0)?;
            if empty || ev[1] != 0 {
                (*ptr).empty = true;
                let _ = s1_exec_q(1, old_cx, 0, 0, 0, 7)?;
                return Ok(false);
            }
            qtexts.push(ev[0]);
        }
        let chunk_cxt = s1_exec_6(
            1,
            [
                cxt,
                c"sift hybrid chunk".as_ptr() as usize as u64,
                0,
                0,
                0,
                0,
            ],
            4,
            0,
        )?[0];
        let mode = if has_par_scan {
            1u64
        } else if shared_dir != 0 {
            2u64
        } else {
            0u64
        };
        let ist = s1_exec_6(50, [sh, text_index, cxt, mode, shared_dir, 0], 10, 0)?[0];
        let mut bq = Vec::with_capacity(qtexts.len());
        for qt in qtexts {
            let txt = s1_exec_6(3, [qt, 0, 0, 0, 0, 0], 12, 0)?;
            bq.push(s1_exec_6(50, [sh, 8, ist, txt[0], txt[1], 0], 28, 0)?[0]);
        }
        let nq = bq.len() as u64;
        let plan = if has_par_scan {
            let mut io = S1Io {
                a: [sh, 9, ist, bq.as_ptr() as usize as u64, nq, 0],
                i: [28, 0, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            let _ = s1_exec(50, &mut io)?;
            io.out[0]
        } else if adaptive || dir != SIFT_HYB_COL_TO_BM25 || par_b_only {
            let mut io = S1Io {
                a: [sh, 9, ist, bq.as_ptr() as usize as u64, nq, 0],
                i: [28, 0, SIFT_BIND_SCORE, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            let _ = s1_exec(50, &mut io)?;
            io.out[0]
        } else {
            0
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
            (*ptr).chunk_cxt = chunk_cxt;
            (*ptr).ist = ist;
            (*ptr).bound_queries = bq;
            (*ptr).plan = plan;
            (
                (*ptr).nhint,
                (*ptr).nhrt,
                (*ptr).hint_keys,
                (*ptr).hint_rtkeys,
                (*ptr).nexists,
                (*ptr).est[0],
                (*ptr).key_scale,
                (*ptr).scan_keys,
                (*ptr).nscan,
            )
        };
        let plan_docs = crate::plan::hybrid::state::hyb_plan_docs(sh, plan)?;
        if !or_col_empty && nhint > 0 {
            let pays =
                (!adaptive && dir == SIFT_HYB_COL_TO_BM25) || plan_docs > SIFT_TIDB_POINT_MAX;
            if pays && nhrt > 0 {
                let _ = s1_exec_6(
                    50,
                    [sh, 24, rt_ec, hint_rtkeys, nhrt as u32 as u64, 0],
                    28,
                    0,
                )?;
            }
            let mut hints_taken = 0i32;
            for k in 0..nhint {
                let cap = (&(*ptr).hint_caps)[k as usize];
                let n = if pays {
                    let sk = s1_exec_6(50, [sh, hint_keys, k as u64, 0, 0, 0], 7, 0)?;
                    if (sk[0] & SK_ISNULL) == 0 {
                        sk[1] as i32
                    } else {
                        i32::MAX
                    }
                } else {
                    i32::MAX
                };
                key_scale *= hybrid_key_set_scale(est_rows, n, cap, SIFT_HYB_ARRAY_GUESS);
                if n <= cap {
                    let _ = s1_exec_6(
                        50,
                        [sh, 25, scan_keys, nscan as u64, hint_keys, k as u64],
                        28,
                        0,
                    )?;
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
        if plan == 0 && !has_store_quals(sh, ptr)? {
            let (bq_p, bq_n) = (
                (*ptr).bound_queries.as_ptr() as usize as u64,
                (*ptr).bound_queries.len() as u64,
            );
            let mut io = S1Io {
                a: [sh, 9, ist, bq_p, bq_n, 0],
                i: [28, 0, SIFT_BIND_SCORE, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            let _ = s1_exec(50, &mut io)?;
            (*ptr).plan = io.out[0];
        }
        let _ = s1_exec_q(1, old_cx, 0, 0, 0, 7)?;
        Ok(true)
    }
}

pub fn hybrid_bind_candidates(sh: u64, bridge: u64, scored: bool) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (mut plan, ist, bq_p, bq_n) = (
            (*ptr).plan,
            (*ptr).ist,
            (*ptr).bound_queries.as_ptr() as usize as u64,
            (*ptr).bound_queries.len() as u64,
        );
        if plan == 0 {
            let mut io = S1Io {
                a: [sh, 9, ist, bq_p, bq_n, bridge],
                i: [28, 0, if scored { SIFT_BIND_SCORE } else { 0 }, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            let _ = s1_exec(50, &mut io)?;
            plan = io.out[0];
            (*ptr).plan = plan;
        } else {
            crate::hooks::sift_plan_set_tidbridge(
                plan as usize as *mut _,
                bridge as usize as *const _,
            );
        }
        if !scored {
            let it = s1_exec_6(50, [sh, plan, 0, 0, 0, 0], 12, 0)?[0];
            (*hyb_matches_ptr(ptr)).it = it as usize as *mut c_void;
        }
        Ok(())
    }
}

pub fn hybrid_open_visibility(sh: u64) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived read.
    let (heap, text_index, plan) = unsafe { ((*ptr).heap, (*ptr).text_index, (*ptr).plan) };
    let dv = s1_exec_6(50, [sh, 13, plan, 0, 0, 0], 29, 0)?[0];
    let _ = s1_exec_6(50, [sh, 10, heap, text_index, dv, 0], 28, 0)?;
    // SAFETY: short-lived write.
    unsafe { (*ptr).vis_open = true };
    Ok(())
}

pub fn hybrid_finish(sh: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (started, rank, vis_open, ist, or_rows, or_slot, run, gsk) = (
            (*ptr).started,
            (*ptr).rank,
            (*ptr).vis_open,
            (*ptr).ist,
            (*ptr).or_rows,
            (*ptr).or_slot,
            (*ptr).run,
            (*ptr).granules_skipped,
        );
        if !started {
            return Ok(());
        }
        if rank != 0 {
            let _ = s1_exec_6(50, [sh, 14, rank, 0, 0, 0], 29, 0)?;
        }
        if vis_open {
            let _ = s1_exec_6(50, [sh, 10, 0, 0, 0, 0], 29, 0)?;
        }
        if ist != 0 {
            let _ = s1_exec_6(50, [sh, 16, ist, 0, 0, 0], 29, 0)?;
        }
        let mit = (*hyb_matches_ptr(ptr)).it as usize as u64;
        if mit != 0 {
            let _ = s1_exec_6(50, [sh, 15, mit, 0, 0, 0], 29, 0)?;
        }
        *hyb_matches_ptr(ptr) = core::mem::zeroed();
        if or_rows != 0 {
            let _ = s1_exec_6(50, [sh, 8, or_rows, 0, 0, 0], 29, 0)?;
            let _ = s1_exec_q(2, or_slot, 0, 0, 0, 5)?;
        }
        if run != 0 {
            let mut rs = hyb_run_stats(sh, run)?;
            rs.granules_skipped = gsk;
            (*ptr).stats = rs;
            let _ = s1_exec_6(50, [sh, 11, run, 0, 0, 0], 29, 0)?;
        }
        let _ = s1_exec_6(50, [sh, 9, 0, 0, 0, 0], 29, 0)?;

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

pub fn hybrid_unscored_plan(sh: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let (scored_plan, ist, bq_p, bq_n) = (
            (*ptr).plan,
            (*ptr).ist,
            (*ptr).bound_queries.as_ptr() as usize as u64,
            (*ptr).bound_queries.len() as u64,
        );
        let mut io = S1Io {
            a: [sh, 9, ist, bq_p, bq_n, 0],
            i: [28, 0, 0, 0],
            f: [0.0; 4],
            out: [0; 4],
        };
        let _ = s1_exec(50, &mut io)?;
        let new_plan = if hyb_plan_recheck_needed(io.out[0]) {
            scored_plan
        } else {
            io.out[0]
        };
        (*ptr).plan = new_plan;
        Ok(())
    }
}

fn scan_struct_of(
    ptr: *mut RustHybState,
    br: u64,
    gs: &mut u64,
    gsk: &mut u64,
    ps: &mut u64,
) -> CSiftHybridScan {
    // SAFETY: short-lived read of `RustHybState` fields.
    unsafe {
        let st = &*ptr;
        let with_leaves = br != 0 || st.scan_columns;
        CSiftHybridScan {
            heap: st.heap as usize as *mut sift_abi::HostRel,
            index: st.store_index as usize as *mut sift_abi::HostRel,
            snap: st.snap as usize as *mut sift_abi::HostSnap,
            keys: st.scan_keys as usize as *mut c_void,
            nkeys: st.nscan,
            ext_preds: if st.ext_preds.is_empty() {
                ptr::null()
            } else {
                st.ext_preds.as_ptr()
            },
            n_ext_preds: st.ext_preds.len() as c_int,
            leaves: if with_leaves && !st.leaves.is_empty() {
                st.leaves.as_ptr()
            } else {
                ptr::null()
            },
            nleaves: if with_leaves {
                st.leaves.len() as c_int
            } else {
                0
            },
            bridge: br as usize as *const c_void,
            granules_seen: gs as *mut u64,
            granules_skipped: gsk as *mut u64,
            parts_skipped: ps as *mut u64,
            heap_decide: br != 0 && st.heap_decide,
            quals: st.table_quals as usize as *const c_void,
        }
    }
}

fn survey_granules(sh: u64, ptr: *mut RustHybState) -> Result<f64, SiftError> {
    // SAFETY: short-lived read.
    let (is_table, est2, ops, mut gs, mut gsk, mut ps) = unsafe {
        (
            (*ptr).is_table,
            (*ptr).est[2],
            (*ptr).ops,
            (*ptr).granules_seen,
            (*ptr).granules_skipped,
            (*ptr).parts_skipped,
        )
    };
    if is_table {
        return Ok(est2);
    }
    let scan = scan_struct_of(ptr, 0, &mut gs, &mut gsk, &mut ps);
    let mut sio = S1Io {
        a: [sh, ops, (&raw const scan) as usize as u64, 1, 0, 0],
        i: [16, 0, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut sio)?;
    Ok(sio.f[0])
}

pub fn hybrid_runtime_route(sh: u64, agg: bool) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ptr, p) = hyb_shell_ptrs(sh)?;
        let work_mem_kb = p[19] as i64;
        let has_sq = has_store_quals(sh, ptr)?;
        let (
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
        ) = (
            (*ptr).plan,
            (*ptr).is_table,
            (*ptr).adaptive,
            (*ptr).covered,
            (*ptr).residual,
            (*ptr).scored,
            (*ptr).priced_quals,
            (*ptr).plan_ranked,
            (*ptr).dir,
            (*ptr).host,
            (*ptr).est,
            (*ptr).key_scale,
            (*ptr).heap,
        );
        let has_plan = plan != 0;
        let (docs, est_postings) = if has_plan {
            let mut io = S1Io {
                a: [sh, 17, plan, 0, 0, 0],
                i: [29, 0, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            let _ = s1_exec(50, &mut io)?;
            (io.f[0], io.f[1])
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
            let raw_sel = if priced_quals != 0 {
                let mut bio = S1Io {
                    a: [sh, heap, priced_quals, 0, 0, 0],
                    i: [20, 0, 0, 0],
                    f: [0.0; 4],
                    out: [0; 4],
                };
                let _ = s1_exec(50, &mut bio)?;
                bio.f[0]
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
        let r = hybrid_runtime_route_decide(
            has_plan, docs, is_table, has_sq, surv, adaptive, cur_dir, picked,
        );

        (*ptr).empty = r.empty;
        (*ptr).dir = r.new_dir;
        if r.resolved {
            (*ptr).resolved = true;
        }

        Ok(r.proceed)
    }
}

pub fn hybrid_heap_check(sh: u64, key: u64, quals: bool) -> Result<bool, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    let f = s1_exec_6(50, [sh, key, 0, 0, 0, 0], 17, 0)?;
    if f[0] == 0 {
        return Ok(false);
    }
    // SAFETY: short-lived update and read.
    let (qual_ec, heapslot, heap_quals, res_st, ex_st, hints_exact, scan_slot, scan_tlist) = unsafe {
        (*ptr).fetched = true;
        (*ptr).fetched_tid = f[1];
        (
            (*ptr).qual_econtext,
            (*ptr).heapslot,
            (*ptr).heap_quals,
            (*ptr).residual_state,
            (*ptr).exists_state,
            (*ptr).hints_exact,
            (*ptr).scan_slot,
            (*ptr).scan_tlist,
        )
    };
    if !quals {
        return Ok(true);
    }
    let _ = s1_exec_q(3, qual_ec, 0, 0, 0, 1)?;
    let _ = s1_exec_6(3, [qual_ec, heapslot, 2, 0, 0, 0], 11, 0)?;
    if heap_quals != 0 && s1_exec_q(3, heap_quals, qual_ec, 0, 0, 7)?[0] == 0 {
        return Ok(false);
    }
    if res_st == 0 && (ex_st == 0 || hints_exact) {
        return Ok(true);
    }
    let _ = s1_exec_q(2, scan_slot, 0, 0, 0, 6)?;
    let ntl = pg_op(1, scan_tlist, 0, 0)? as i64;
    for i in 0..ntl {
        let te = pg_op(2, scan_tlist, 0, i)?;
        let ex = pg_op(18, te, 0, 0)?;
        if pg_op(9, ex, 0, 0)? == TAG_VAR {
            let vatt = ((pg_op(10, ex, 0, 0)? >> 16) & 0xffff) as i16 as i64;
            let got = s1_exec_q(2, heapslot, vatt as u64, 0, 0, 8)?;
            let _ = s1_exec_q(2, scan_slot, i as u64, got[0], got[1], 9)?;
        } else {
            let _ = s1_exec_q(2, scan_slot, i as u64, 0, 1, 9)?;
        }
    }
    let _ = s1_exec_q(2, scan_slot, 0, 0, 0, 7)?;
    let _ = s1_exec_6(3, [qual_ec, scan_slot, 1, 0, 0, 0], 11, 0)?;
    if res_st != 0 && s1_exec_q(3, res_st, qual_ec, 0, 0, 7)?[0] == 0 {
        return Ok(false);
    }
    Ok(hints_exact || ex_st == 0 || s1_exec_q(3, ex_st, qual_ec, 0, 0, 7)?[0] != 0)
}

pub fn hybrid_or_remember(sh: u64, key: u64) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived mutation of `or_taken`.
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

pub fn hybrid_rest_row(sh: u64, tid_ptr: u64) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let key0 = tid_to_key(*(tid_ptr as usize as *const CItemPointerData));
        if (*ptr).or_taken.contains(&key0) {
            return Ok(false);
        }
        let f = s1_exec_6(50, [sh, key0, 0, 0, 0, 0], 17, 0)?;
        if f[0] == 0 {
            return Ok(false);
        }
        let fetched_key = f[1];
        *(tid_ptr as usize as *mut CItemPointerData) = sift_hybrid_tid_of_core(fetched_key);
        let (taken, overflow, qual_ec, heapslot, heap_quals) = (
            (*ptr).or_taken.contains(&fetched_key),
            (*ptr).or_overflow,
            (*ptr).qual_econtext,
            (*ptr).heapslot,
            (*ptr).heap_quals,
        );
        if taken {
            return Ok(false);
        }
        if !overflow {
            return Ok(true);
        }
        let _ = s1_exec_q(3, qual_ec, 0, 0, 0, 1)?;
        let _ = s1_exec_6(3, [qual_ec, heapslot, 2, 0, 0, 0], 11, 0)?;
        Ok(heap_quals == 0 || s1_exec_q(3, heap_quals, qual_ec, 0, 0, 7)?[0] == 0)
    }
}

pub fn hybrid_recheck_tid(sh: u64, tid_ptr: u64) -> Result<bool, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived read.
    let (chunk_cxt, plan) = unsafe { ((*ptr).chunk_cxt, (*ptr).plan) };
    Ok(s1_exec_6(50, [sh, tid_ptr, chunk_cxt, plan, 1, 0], 18, 0)?[0] != 0)
}

pub fn hybrid_next_candidate(
    sh: u64,
    key_out: *mut u64,
    score_out: *mut f32,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ptr = hyb_state_ptr(sh)?;
        let mk_ptr = (*ptr).matches_ptr as usize as *mut CSiftMatchKeys;
        loop {
            let mut k = 0u64;
            let mut sc = 0.0f32;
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
            if hybrid_recheck_tid(sh, (&raw mut tid) as usize as u64)? {
                *key_out = k;
                *score_out = sc;

                return Ok(true);
            }
        }
    }
}

pub fn hybrid_next_hit(sh: u64, key_out: *mut u64, score_out: *mut f32) -> Result<bool, SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived read.
    let rank = unsafe { (*ptr).rank };
    let mut io = S1Io {
        a: [sh, rank, 0, 0, 0, 0],
        i: [19, 0, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(50, &mut io)?;
    if io.out[0] == 0 {
        return Ok(false);
    }
    // SAFETY: caller provides writable outputs.
    unsafe {
        *key_out = io.out[1];
        *score_out = io.f[0] as f32;
    }
    Ok(true)
}

pub fn hybrid_explain_strategy(sh: u64, ancestors: u64, es: u64) -> Result<(), SiftError> {
    let ptr = hyb_state_ptr(sh)?;
    // SAFETY: short-lived read.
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
    let strategy = crate::plan::hybrid::chooser::sift_hybrid_dir_name(dir as c_int);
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
        let dep = s1_exec_6(50, [es, 30, 3, cs, pushed_quals, ancestors], 28, 0)?[0];
        hyb_explain_text(es, c"Pushed Filter", dep as usize as *const c_char)?;
    }
    Ok(())
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match entry {
            237 => r.out[0] = u64::from(hybrid_heap_check(r.a[0], r.a[1], r.i[0] != 0)?),
            238 => {
                let (sh, tid, doc, want_doc) = (r.a[0], r.a[1], r.a[2], r.i[1] != 0);
                let ok = match r.i[0] {
                    0 => {
                        let ptr = hyb_state_ptr(sh)?;
                        let run = {
                            (*ptr).fetched = false;
                            (*ptr).run
                        };
                        let k = tid_to_key(*(tid as usize as *const CItemPointerData));
                        if s1_exec_6(50, [sh, 12, run, k, 0, 0], 29, 0)?[0] == 0 {
                            false
                        } else {
                            let (fetched, ftid) = ((*ptr).fetched, (*ptr).fetched_tid);
                            if fetched {
                                *(tid as usize as *mut CItemPointerData) =
                                    sift_hybrid_tid_of_core(ftid);
                            }
                            s1_exec_6(50, [sh, tid, doc, u64::from(want_doc), 0, 0], 18, 0)?[0] != 0
                        }
                    }
                    1 => s1_exec_6(50, [sh, tid, doc, u64::from(want_doc), 0, 0], 18, 0)?[0] != 0,
                    2 => {
                        let ptr = hyb_state_ptr(sh)?;
                        (*ptr).point_verifies += 1;
                        let key = tid_to_key(*(tid as usize as *const CItemPointerData));
                        hybrid_heap_check(sh, key, true)?
                            && s1_exec_6(50, [sh, tid, doc, u64::from(want_doc), 0, 0], 18, 0)?[0]
                                != 0
                    }
                    3 => {
                        hybrid_rest_row(sh, tid)?
                            && s1_exec_6(50, [sh, tid, doc, u64::from(want_doc), 0, 0], 18, 0)?[0]
                                != 0
                    }
                    _ => hybrid_recheck_tid(sh, tid)?,
                };
                r.out[0] = u64::from(ok);
            }
            239 => {
                let sh = r.a[0];
                let ptr = hyb_state_ptr(sh)?;
                let (ops, mut gs, mut gsk, mut ps) = (
                    (*ptr).ops,
                    (*ptr).granules_seen,
                    (*ptr).granules_skipped,
                    (*ptr).parts_skipped,
                );
                let (br, sink, sink_arg, stats_p) = if r.i[0] == 0 {
                    (0u64, r.a[1], r.a[2], 0u64)
                } else {
                    (r.a[1], r.a[2], r.a[3], r.a[4])
                };
                let scan = scan_struct_of(ptr, br, &mut gs, &mut gsk, &mut ps);
                let _ = s1_exec_6(
                    50,
                    [
                        sh,
                        ops,
                        (&raw const scan) as usize as u64,
                        0,
                        sink,
                        sink_arg,
                    ],
                    16,
                    0,
                )?;

                (*ptr).granules_seen = gs;
                (*ptr).granules_skipped = gsk;
                (*ptr).parts_skipped = ps;
                if stats_p != 0 {
                    let sp = &mut *(stats_p as usize as *mut CSiftHybridStats);
                    sp.granules_seen = gs;
                    sp.granules_skipped = gsk;
                }
            }
            240 => {
                let key_p = r.a[1] as usize as *mut u64;
                let sc_p = r.a[2] as usize as *mut f32;
                let ok = if r.i[0] == 0 {
                    hybrid_next_candidate(r.a[0], key_p, sc_p)?
                } else {
                    hybrid_next_hit(r.a[0], key_p, sc_p)?
                };
                r.out[0] = u64::from(ok);
            }
            241 => {
                let ptr = hyb_state_ptr(r.a[0])?;
                let (vis, b) = (
                    (*ptr).vis_ptr,
                    &*(r.a[1] as usize as *const CSiftHybridBatch),
                );

                hybrid_visible_batch_impl(
                    vis,
                    b.tid,
                    b.n,
                    b.vm_trusted.map_or(0, |trusted| trusted as usize as u64),
                    b.vm_arg as usize as u64,
                    r.a[2] as usize as *mut u64,
                )?;
            }
            242 => r.out[0] = map_var_step(r.a[0], r.a[1])?,
            _ => {
                return Err(SiftError::InvalidParam {
                    msg: format!("s1_hybrid_store: unknown entry {entry}"),
                });
            }
        }
        Ok(())
    }
}
