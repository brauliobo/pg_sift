//! Parallel coordinator node (`SiftAggParNode`) lifecycle, estimation, initialization,
//! row scanning, shutdown, and EXPLAIN stats (replaces Part 1 of `src/host_pg/agg_exec_par_node.c`).

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats};
use crate::agg::exec::par::dsm::sift_agg_par_dsm_block;
use crate::agg::exec::scan::stats::{
    CSiftAggParSummary, CSiftAggParWorkerStats, sift_agg_par_fold_stats,
    sift_rs_par_summary_to_explain,
};
use crate::agg::exec::topn::rows::{
    sift_agg_rows_bound, sift_agg_rows_set_shared_bound, sift_agg_rows_source,
    sift_agg_rows_sync_bound,
};
use crate::core_runtime::shm_morsel::{sift_morsel_claim, sift_morsel_drain};
use crate::r3_apv_ffi::par_coord::{sift_agg_par_strategy_name, sift_rs_par_add_u64s};

use crate::agg::exec::abi::par::{
    CSiftAggParDsmHdr, CSiftAggParNode, CSiftAggParOwner, CSiftMorsel, PG_DEBUG1, PG_LOG,
    SAGG_P_ROWS,
};
use crate::agg::exec::par::exec::{
    sift_agg_par_next, sift_agg_par_run_end, sift_agg_par_run_new, sift_agg_par_topk_end,
    sift_agg_par_topk_heap, sift_agg_par_topk_new, sift_agg_par_topk_next,
};
use crate::agg::exec::par::fold::{sift_agg_par_engine_end, sift_agg_par_engine_make};
use crate::agg::exec::par::radix::{sift_par_coord_parts_spilled, sift_par_worker_attach_custom};
use crate::agg::exec::par::units::{
    sift_agg_par_begin_unit, sift_agg_par_read_unit, sift_agg_par_reader,
    sift_agg_par_reader_close, sift_agg_par_unit_excluded,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::{
        exec::abi::pg_leaves::{
            c_try, check_interrupts, dsm_find_mapping, elog_str, fast, invariant_check,
            is_parallel_worker, mcxt_switch, my_proc_pid, p_u64, phase_visit, pwt_pg_entry,
            sift_agg_par_dsm_init, sift_agg_par_dsm_reinit, sift_par_budget_close,
            sift_par_budget_join, sift_par_budget_leave, test_phase_gate, u64_p,
        },
        plan::star::host::sift_agg_star_map,
    },
    agg_core::plan::star_run_exports::{sift_agg_star_close, sift_agg_star_reusable},
    pg::externs::{MemoryContextMemAllocated, parallel_leader_participation},
    sys::crt::host::runtime_ext::{sift_mem_allocset_exact_create, sift_mem_commit},
};

use crate::agg::exec::par::node::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_initialize(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
    chunk: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let gr = granules_of(pn);
            let mut pinfo = [0u64; 4];
            fast(22, p_u64(pcxt), p_u64(pinfo.as_mut_ptr()), 0);
            let seg: *mut c_void = u64_p(pinfo[2]);
            let sh = &raw const (*pn).shape;
            let h = c_try(|| sift_agg_par_dsm_init(chunk, seg, sh, gr.as_ptr()))?;
            let _ = units_share(pn, h);
            rebal_morsels(pn, h)?;
            (*pn).hdr = h;
            (*pn).owner.launch = pcxt;
            if !(*pn).star.is_null() {
                lookup_share(pn, pcxt, h, (*h).lookup_bytes)?;
            } else if (*pn).alone {
                set_alone(pn, pcxt, h, true)?;
            }
            (*pn).have_total = false;
            (*pn).total = core::mem::zeroed();
            if test_phase_gate() != 0 {
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} coordinator seg={} participating={} meta={} query={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        (*h).seg_handle,
                        i32::from(parallel_leader_participation),
                        (*pn).shape.leader_bytes,
                        MemoryContextMemAllocated(((*pn).mcx).cast(), true)
                    ),
                )?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_reinitialize(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
    chunk: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            par_node_end_inner(pn)?;
            (*pn).have_total = false;
            (*pn).total = core::mem::zeroed();
            (*pn).owner.launch = pcxt;
            let h = sift_agg_par_dsm_block(chunk).cast::<CSiftAggParDsmHdr>();
            (*pn).hdr = h;
            if (*pn).force_alone || (*h).nworkers_planned == 0 {
                return set_alone(pn, pcxt, h, true);
            }
            (*pn).alone = false;
            let old = mcxt_switch((*pn).mcx);
            let res = (|| -> Result<(bool, usize), SiftError> {
                let reuse = !(*pn).star.is_null()
                    && (*pn).lookup_valid
                    && sift_agg_star_reusable(((*pn).star).cast());
                let lkb = if reuse {
                    let st = (*pn).star;
                    let lk = h.cast::<c_char>().add((*h).lookup_off);
                    c_try(|| sift_agg_star_map(st, lk))?;
                    lookup_keys(pn)?;
                    (*h).lookup_bytes
                } else {
                    (*pn).lookup_valid = false;
                    if !(*pn).star.is_null() {
                        lookup_read(pn)?
                    } else {
                        0
                    }
                };
                let _ = list_units(pn)?;
                Ok((reuse, lkb))
            })();
            mcxt_switch(old);
            let (reuse, lkb) = res?;
            if !units_share(pn, h) {
                return set_alone(pn, pcxt, h, true);
            }
            let gr = granules_of(pn);
            c_try(|| sift_agg_par_dsm_reinit(h, gr.as_ptr()))?;
            rebal_morsels(pn, h)?;
            if !(*pn).star.is_null() && !reuse {
                lookup_share(pn, pcxt, h, lkb)
            } else {
                set_alone(pn, pcxt, h, (*pn).alone)
            }
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_worker(pn: *mut CSiftAggParNode, chunk: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let h = sift_agg_par_dsm_block(chunk).cast::<CSiftAggParDsmHdr>();
            invariant_check(
                (*h).magic == crate::agg::exec::abi::par::SIFT_AGG_PAR_DSM_MAGIC,
                "the leader initialized the shared block of the parallel aggregate",
            )?;
            if !(*h).alone && u32::from((*h).strategy) != SAGG_P_ROWS {
                let seg = c_try(|| dsm_find_mapping((*h).seg_handle))?;
                let coord = (*h).coord();
                c_try(|| sift_par_worker_attach_custom(coord, seg))?;
            }
            (*pn).hdr = h;
            if !(*pn).star.is_null() && !(*h).alone {
                let st = (*pn).star;
                let lk = h.cast::<c_char>().add((*h).lookup_off);
                c_try(|| sift_agg_star_map(st, lk))?;
                lookup_keys(pn)?;
            }
            Ok(())
        });
    }
}

unsafe fn par_launched_inner(
    o: *mut CSiftAggParOwner,
    cx: *mut HostMemCtx,
    b: *mut crate::agg::exec::abi::par::CSiftParMemBudget,
) -> Result<(), SiftError> {
    // SAFETY: closes budget admission after workers launch.
    unsafe {
        if (*o).launch.is_null() {
            return Ok(());
        }
        let mut pinfo = [0u64; 4];
        fast(22, p_u64((*o).launch), p_u64(pinfo.as_mut_ptr()), 0);
        let c = (pinfo[1] as u32) + 1;
        let fx = (*b).reserved_bytes.load(Ordering::Relaxed) as usize;
        let ok = c_try(|| sift_par_budget_close(b.cast(), c))?;
        invariant_check(ok, "the launch covers every claimed slot")?;
        let grant = (*o).grant.as_mut_ptr().cast::<c_void>();
        let total = fx + (c as usize) * ((*b).slot_bytes as usize);
        c_try(|| sift_mem_commit(grant.cast(), cx.cast(), total))?;
        (*o).launch = ptr::null_mut();
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_launched(
    o: *mut CSiftAggParOwner,
    cx: *mut HostMemCtx,
    b: *mut crate::agg::exec::abi::par::CSiftParMemBudget,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| par_launched_inner(o, cx, b));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_next(
    pn: *mut CSiftAggParNode,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if (*(*pn).hdr).alone {
                return Ok(false);
            }
            par_launched_inner(
                &raw mut (*pn).owner,
                (*pn).mcx,
                &raw mut (*(*pn).hdr).mem_budget,
            )?;
            if (*pn).run.is_null() {
                let mcx = (*pn).mcx;
                (*pn).run_cx = c_try(|| {
                    sift_mem_allocset_exact_create(mcx.cast(), c"sift agg participant".as_ptr())
                })?
                .cast();
            }
            let old = mcxt_switch((*pn).run_cx);
            let res = (|| -> Result<bool, SiftError> {
                if (*pn).run.is_null() {
                    let eng = &raw mut (*pn).eng;
                    let sp = (*pn).spec;
                    let rcx = (*pn).run_cx;
                    let tcx = (*pn).tuple_cx;
                    let desc = (*pn).desc;
                    let hdr = (*pn).hdr;
                    let srcs = (*pn).sources;
                    let star = (*pn).star;
                    let snap = (*pn).snap;
                    c_try(|| {
                        sift_agg_par_engine_make(eng, sp, rcx, tcx, desc, hdr, srcs, star, snap)
                    })?;
                    if (*sp).topk > 0 {
                        (*pn).topk = c_try(|| sift_agg_par_topk_new(rcx, sp, desc))?.cast();
                    }
                    let heap = if !(*pn).topk.is_null() {
                        sift_agg_par_topk_heap((*pn).topk.cast())
                    } else {
                        ptr::null_mut()
                    };
                    (*pn).run = c_try(|| sift_agg_par_run_new(hdr, eng, heap))?;
                }
                let run = (*pn).run;
                if !(*pn).topk.is_null() {
                    let tk = (*pn).topk;
                    c_try(|| sift_agg_par_topk_next(tk.cast(), run, v, nl))
                } else {
                    c_try(|| sift_agg_par_next(run, v, nl))
                }
            })();
            mcxt_switch(old);
            res
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_rows(
    pn: *mut CSiftAggParNode,
    rows: *mut c_void,
    st: *mut CSiftAggScanStats,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let b = &raw mut (*(*pn).hdr).mem_budget;
            let gen_v = (*b).generation;
            if (*(*pn).hdr).alone {
                return Ok(());
            }
            par_launched_inner(&raw mut (*pn).owner, (*pn).mcx, b)?;
            let joined = c_try(|| sift_par_budget_join(b.cast(), gen_v))?;
            invariant_check(joined, "a parallel row scan takes an unclaimed slot")?;
            let body_res = (|| -> Result<(), SiftError> {
                phase_visit(5);
                let h = (*pn).hdr;
                let q = (*h).morsels();
                let pid = (*h).next_pid.fetch_add(1, Ordering::AcqRel);
                let rd = c_try(|| sift_agg_par_reader(h))?;
                let ns = (*pn).nsources as usize;
                let mut sc = vec![ptr::null_mut::<c_void>(); ns];
                let wk = (*h).stats(pid as i32);
                let mut m = CSiftMorsel::default();
                sift_agg_rows_set_shared_bound(rows.cast(), (&raw mut (*q).topn_theta).cast());
                while sift_morsel_claim(q.cast(), pid, (&raw mut m).cast()) {
                    let mut stop = false;
                    while m.n != 0 {
                        let mut u = CSiftMorsel::default();
                        let rf = c_try(|| sift_agg_par_read_unit(h, rd, &raw mut m, &raw mut u))?;
                        let k = usize::from((*rf).child_idx);
                        let src = (*pn).sources.add(k);
                        let ops = sift_agg_src_par(src);
                        check_interrupts()?;
                        sift_agg_rows_sync_bound(rows.cast());
                        if sift_agg_par_unit_excluded(
                            h,
                            rd,
                            sift_agg_rows_bound(rows.cast()).cast(),
                            &raw mut stop,
                        ) {
                            (*st).grans_pruned_zone += u64::from(u.n);
                            if stop {
                                (*st).grans_pruned_zone +=
                                    u64::from(m.n) + u64::from(sift_morsel_drain(q.cast()));
                                m.n = 0;
                                break;
                            }
                            continue;
                        }
                        if sc[k].is_null() {
                            let sck = par_src_begin(ops, src, (*pn).snap, st, (*pn).star, rows)?;
                            sc[k] = sck;
                            c_try(|| sift_agg_par_begin_unit(h, rd, ops, sck, k as u32))?;
                        }
                        sift_agg_rows_source(rows.cast(), k as u32);
                        let morsel_fn = (*ops).morsel.unwrap_or_else(|| unreachable!());
                        let sck = sc[k];
                        c_try(|| morsel_fn(sck, ptr::null_mut(), rf, u.first, u.n))?;
                    }
                    if m.stolen {
                        (*wk).morsels_stolen += 1;
                    }
                    if stop {
                        break;
                    }
                }
                sift_agg_rows_set_shared_bound(rows.cast(), ptr::null_mut());
                for (k, &sck) in sc.iter().enumerate() {
                    if !sck.is_null() {
                        let end_fn = (*sift_agg_src_par((*pn).sources.add(k)))
                            .end
                            .unwrap_or_else(|| unreachable!());
                        c_try(|| end_fn(sck))?;
                    }
                }
                if is_parallel_worker() {
                    let z: CSiftAggScanStats = core::mem::zeroed();
                    sift_agg_par_fold_stats(wk, st, &raw const z);
                    (*wk).workers = 1;
                }
                c_try(|| sift_agg_par_reader_close(rd))
            })();
            let rel = c_try(|| sift_par_budget_leave(b.cast(), gen_v))?;
            invariant_check(rel, "row scan releases the slot it acquired")?;
            body_res
        });
    }
}

unsafe fn par_node_end_inner(pn: *mut CSiftAggParNode) -> Result<(), SiftError> {
    // SAFETY: releases star, run, topk, engine, and `run_cx`.
    unsafe {
        if !(*pn).star.is_null() {
            let st = (*pn).star;
            c_try(|| sift_agg_star_close(st.cast()))?;
        }
        if (*pn).run.is_null() {
            return Ok(());
        }
        let run = (*pn).run;
        (*pn).run = ptr::null_mut();
        c_try(|| sift_agg_par_run_end(run))?;
        if !(*pn).topk.is_null() {
            let tk = (*pn).topk;
            (*pn).topk = ptr::null_mut();
            sift_agg_par_topk_end(tk.cast());
        }
        c_try(|| sift_agg_par_engine_end(&raw mut (*pn).eng))?;
        if !(*pn).run_cx.is_null() {
            let rcx = (*pn).run_cx;
            (*pn).run_cx = ptr::null_mut();
            c_try(|| MemoryContextDelete(rcx.cast()))?;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_end(pn: *mut CSiftAggParNode) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| par_node_end_inner(pn));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_shutdown(pn: *mut CSiftAggParNode) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let h = (*pn).hdr;
            par_node_end_inner(pn)?;
            (*pn).hdr = ptr::null_mut();
            if h.is_null() || (*pn).have_total || (*h).alone {
                return Ok(());
            }
            let n_pids = (*h).next_pid.load(Ordering::Acquire);
            let n_u64 = size_of::<CSiftAggParWorkerStats>() / size_of::<u64>();
            for pid in 0..n_pids {
                sift_rs_par_add_u64s(
                    (&raw mut (*pn).total).cast::<u64>(),
                    (*h).stats(pid as i32).cast::<u64>(),
                    n_u64,
                );
            }
            #[cfg(feature = "testing")]
            if !is_parallel_worker() {
                crate::agg::exec::abi::pg_leaves::sift_exec_dict_stats.code_u32_decodes +=
                    (*pn).total.dict_code_u32_decodes;
                crate::agg::exec::abi::pg_leaves::sift_exec_dict_stats.code_i64_temps +=
                    (*pn).total.dict_code_i64_temps;
                crate::agg::exec::abi::pg_leaves::sift_exec_dict_stats.str_view_allocs +=
                    (*pn).total.dict_str_view_allocs;
                crate::agg::exec::abi::pg_leaves::sift_exec_dict_stats.group_batches +=
                    (*pn).total.dict_group_batches;
                crate::agg::exec::abi::pg_leaves::sift_exec_dict_stats.dist_batches +=
                    (*pn).total.dict_dist_batches;
                crate::agg::exec::abi::pg_leaves::sift_exec_dict_stats.shared_batches +=
                    (*pn).total.dict_shared_batches;
            }
            (*pn).ring_recs = (*h).ring.total_recs.load(Ordering::Relaxed);
            (*pn).ring_bytes = (*h).ring.total_bytes.load(Ordering::Relaxed);
            (*pn).radix_parts = (*h).radix_nparts;
            if !is_parallel_worker() && u32::from((*h).strategy) != SAGG_P_ROWS {
                let sname = CStr::from_ptr(sift_agg_par_strategy_name((*h).strategy as i32))
                    .to_str()
                    .unwrap_or("?");
                let sp = sift_par_coord_parts_spilled((*h).coord());
                elog_str(
                    PG_DEBUG1,
                    &format!(
                        "sift agg {}: {} of {} radix partitions spilled",
                        sname,
                        sp,
                        (*h).radix_nparts
                    ),
                )?;
            }
            (*pn).escalated = (*h).escalated.load(Ordering::Acquire) != 0;
            (*pn).have_total = true;
            if test_phase_gate() != 0
                && !is_parallel_worker()
                && u32::from((*h).strategy) != SAGG_P_ROWS
            {
                let sp = sift_par_coord_parts_spilled((*h).coord());
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} shutdown seg={} active={} peak={} rows={} groups={} recs={} payload={} spills={} parts={} escalated={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        (*h).seg_handle,
                        (*h).mem_budget.active_workers.load(Ordering::Relaxed),
                        (*h).mem_budget.peak_reserved,
                        (*pn).total.rows_scanned,
                        (*pn).total.groups_emitted,
                        (*pn).ring_recs,
                        (*pn).ring_bytes,
                        sp,
                        (*pn).total.radix_parts_claimed,
                        i32::from((*pn).escalated)
                    ),
                )?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_explain(
    par: *const CSiftAggParNode,
    ex: *mut CSiftAggExplainStats,
) {
    // SAFETY: `par` and `ex` are valid.
    unsafe {
        let mut ps: CSiftAggParSummary = core::mem::zeroed();
        sift_agg_par_node_summary(par, &raw mut ps);
        sift_rs_par_summary_to_explain(&raw const ps, ex);
    }
}
