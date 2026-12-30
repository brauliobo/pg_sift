use crate::abi::par::{
    CSiftAggParDsmHdr, CSiftAggParNode, CSiftAggParOwner, CSiftMorsel, PG_DEBUG1, PG_LOG,
    SAGG_P_ROWS,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    c_try, check_interrupts, dsm_find_mapping, elog_str, fast_workers, invariant_check,
    is_parallel_worker, my_proc_pid, phase_visit, pwt_pg_entry, sift_agg_par_dsm_init,
    sift_agg_par_dsm_reinit, sift_par_budget_close, sift_par_budget_join, sift_par_budget_leave,
    test_phase_gate, u64_p,
};
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats};
use crate::host::{
    sift_agg_par_strategy_name, sift_agg_star_close, sift_agg_star_map, sift_agg_star_reusable,
    sift_mem_allocset_exact_create, sift_mem_commit, sift_rs_par_add_u64s,
};
use crate::par::dsm::sift_agg_par_dsm_block;
use crate::par::exec::{
    sift_agg_par_next, sift_agg_par_run_end, sift_agg_par_run_new, sift_agg_par_topk_end,
    sift_agg_par_topk_heap, sift_agg_par_topk_new, sift_agg_par_topk_next,
};
use crate::par::fold::{sift_agg_par_engine_end, sift_agg_par_engine_make};
use crate::par::node::*;
use crate::par::radix::{sift_par_coord_parts_spilled, sift_par_worker_attach_custom};
use crate::par::units::{
    sift_agg_par_begin_unit, sift_agg_par_read_unit, sift_agg_par_reader,
    sift_agg_par_reader_close, sift_agg_par_unit_excluded,
};
use crate::pg::externs::{MemoryContextMemAllocated, parallel_leader_participation};
use crate::scan::stats::{
    CSiftAggParSummary, CSiftAggParWorkerStats, sift_agg_par_fold_stats,
    sift_rs_par_summary_to_explain,
};
use crate::topn::rows::{
    sift_agg_rows_bound, sift_agg_rows_set_shared_bound, sift_agg_rows_source,
    sift_agg_rows_sync_bound,
};
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::shm_morsel::{sift_morsel_claim, sift_morsel_drain};
pub unsafe fn sift_agg_par_node_initialize(
    pn: *mut CSiftAggParNode,
    pcxt: *mut sift_abi::handles::ParallelContext,
    chunk: *mut u8,
) {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let gr = granules_of(pn);
            let mut pinfo = [0u64; 4];
            fast_workers(opaque(pcxt), opaque(pinfo.as_mut_ptr()));
            let seg: *mut u8 = u64_p(pinfo[2]);
            let h_ptr = c_try(|| {
                sift_agg_par_dsm_init(chunk.cast(), seg.cast(), &raw const pn.shape, gr.as_ptr())
            })?;
            let _ = units_share(pn, &mut *h_ptr);
            rebal_morsels(pn, &mut *h_ptr)?;
            pn.hdr = h_ptr;
            pn.owner.launch = pcxt;
            if !pn.star.is_null() {
                let lkb = (*h_ptr).lookup_bytes;
                lookup_share(pn, pcxt, &mut *h_ptr, lkb)?;
            } else if pn.alone {
                set_alone(pn, pcxt, &mut *h_ptr, true)?;
            }
            pn.have_total = false;
            pn.total = FromZeros::new_zeroed();
            if test_phase_gate() != 0 {
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} coordinator seg={} participating={} meta={} query={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        (*h_ptr).seg_handle,
                        i32::from(parallel_leader_participation),
                        pn.shape.leader_bytes,
                        MemoryContextMemAllocated(pn.mcx, true)
                    ),
                )?;
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_par_node_reinitialize(
    pn: *mut CSiftAggParNode,
    pcxt: *mut sift_abi::handles::ParallelContext,
    chunk: *mut u8,
) {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            par_node_end_inner(pn)?;
            pn.have_total = false;
            pn.total = FromZeros::new_zeroed();
            pn.owner.launch = pcxt;
            let h_ptr = sift_agg_par_dsm_block(chunk.cast()).cast::<CSiftAggParDsmHdr>();
            pn.hdr = h_ptr;
            if pn.force_alone || (*h_ptr).nworkers_planned == 0 {
                return set_alone(pn, pcxt, &mut *h_ptr, true);
            }
            pn.alone = false;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pn.mcx);
            let res = (|| -> Result<(bool, usize), SiftError> {
                let reuse =
                    !pn.star.is_null() && pn.lookup_valid && sift_agg_star_reusable(pn.star);
                let lkb = if reuse {
                    let lk = h_ptr.cast::<c_char>().add((*h_ptr).lookup_off);
                    c_try(|| sift_agg_star_map(pn.star.cast(), lk))?;
                    lookup_keys(pn)?;
                    (*h_ptr).lookup_bytes
                } else {
                    pn.lookup_valid = false;
                    if !pn.star.is_null() {
                        lookup_read(pn)?
                    } else {
                        0
                    }
                };
                let _ = list_units(pn)?;
                Ok((reuse, lkb))
            })();
            drop(_old_mcxt);
            let (reuse, lkb) = res?;
            if !units_share(pn, &mut *h_ptr) {
                return set_alone(pn, pcxt, &mut *h_ptr, true);
            }
            let gr = granules_of(pn);
            c_try(|| sift_agg_par_dsm_reinit(h_ptr, gr.as_ptr()))?;
            rebal_morsels(pn, &mut *h_ptr)?;
            if !pn.star.is_null() && !reuse {
                lookup_share(pn, pcxt, &mut *h_ptr, lkb)
            } else {
                let alone = pn.alone;
                set_alone(pn, pcxt, &mut *h_ptr, alone)
            }
        });
    }
}
pub unsafe fn sift_agg_par_node_worker(pn: *mut CSiftAggParNode, chunk: *mut u8) {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let h_ptr = sift_agg_par_dsm_block(chunk.cast()).cast::<CSiftAggParDsmHdr>();
            invariant_check(
                (*h_ptr).magic == crate::abi::par::SIFT_AGG_PAR_DSM_MAGIC,
                "the leader initialized the shared block of the parallel aggregate",
            )?;
            if !(*h_ptr).alone && u32::from((*h_ptr).strategy) != SAGG_P_ROWS {
                let seg = c_try(|| dsm_find_mapping((*h_ptr).seg_handle))?;
                c_try(|| sift_par_worker_attach_custom((*h_ptr).coord(), seg.cast()))?;
            }
            pn.hdr = h_ptr;
            if !pn.star.is_null() && !(*h_ptr).alone {
                let lk = h_ptr.cast::<c_char>().add((*h_ptr).lookup_off);
                c_try(|| sift_agg_star_map(pn.star.cast(), lk))?;
                lookup_keys(pn)?;
            }
            Ok(())
        });
    }
}
unsafe fn par_launched_inner(
    o: &mut CSiftAggParOwner,
    cx: *mut HostMemCtx,
    b: &mut crate::abi::par::CSiftParMemBudget,
) -> Result<(), SiftError> {
    unsafe {
        if o.launch.is_null() {
            return Ok(());
        }
        let mut pinfo = [0u64; 4];
        fast_workers(opaque(o.launch), opaque(pinfo.as_mut_ptr()));
        let c = (pinfo[1] as u32) + 1;
        let fx = b.reserved_bytes.load(Ordering::Relaxed) as usize;
        let ok = c_try(|| sift_par_budget_close(ptr::from_mut(b).cast(), c))?;
        invariant_check(ok, "the launch covers every claimed slot")?;
        let grant = o.grant.as_mut_ptr().cast();
        let total = fx + (c as usize) * (b.slot_bytes as usize);
        c_try(|| sift_mem_commit(grant, cx, total))?;
        o.launch = ptr::null_mut();
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_par_launched(
    o: *mut CSiftAggParOwner,
    cx: *mut HostMemCtx,
    b: *mut crate::abi::par::CSiftParMemBudget,
) {
    unsafe { pwt_pg_entry(|| par_launched_inner(&mut *o, cx, &mut *b)) };
}
pub unsafe extern "C" fn sift_agg_par_node_next(
    pn: *mut CSiftAggParNode,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let h = &mut *pn.hdr;
            if h.alone {
                return Ok(false);
            }
            par_launched_inner(&mut pn.owner, pn.mcx, &mut h.mem_budget)?;
            if pn.run.is_null() {
                pn.run_cx = c_try(|| {
                    sift_mem_allocset_exact_create(pn.mcx, c"sift agg participant".as_ptr())
                })?
                .cast();
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pn.run_cx);
            let res = (|| -> Result<bool, SiftError> {
                if pn.run.is_null() {
                    let eng = &raw mut pn.eng;
                    c_try(|| {
                        sift_agg_par_engine_make(
                            eng,
                            pn.spec,
                            pn.run_cx,
                            pn.tuple_cx,
                            pn.desc,
                            pn.hdr,
                            pn.sources,
                            pn.star,
                            pn.snap,
                        )
                    })?;
                    if (*pn.spec).topk > 0 {
                        pn.topk =
                            c_try(|| sift_agg_par_topk_new(pn.run_cx, pn.spec, pn.desc))?.cast();
                    }
                    let heap = if !pn.topk.is_null() {
                        sift_agg_par_topk_heap(pn.topk.cast())
                    } else {
                        ptr::null_mut()
                    };
                    pn.run = c_try(|| sift_agg_par_run_new(pn.hdr, eng, heap))?;
                }
                if !pn.topk.is_null() {
                    c_try(|| sift_agg_par_topk_next(pn.topk.cast(), pn.run, v, nl))
                } else {
                    c_try(|| sift_agg_par_next(pn.run, v, nl))
                }
            })();
            drop(_old_mcxt);
            res
        })
    }
}
pub unsafe extern "C" fn sift_agg_par_node_rows(
    pn: *mut CSiftAggParNode,
    rows: *mut sift_abi::handles::SiftAggRows,
    st: *mut CSiftAggScanStats,
) {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let h = &mut *pn.hdr;
            if h.alone {
                return Ok(());
            }
            let b = &mut h.mem_budget;
            let gen_v = b.generation;
            par_launched_inner(&mut pn.owner, pn.mcx, b)?;
            let b_ptr = ptr::from_mut(b);
            let joined = c_try(|| sift_par_budget_join(b_ptr.cast(), gen_v))?;
            invariant_check(joined, "a parallel row scan takes an unclaimed slot")?;
            let body_res = (|| -> Result<(), SiftError> {
                phase_visit(5);
                let h_ptr = pn.hdr;
                let q_ptr = (*h_ptr).morsels();
                let pid = (*h_ptr).next_pid.fetch_add(1, Ordering::AcqRel);
                let rd = c_try(|| sift_agg_par_reader(h_ptr))?;
                let ns = pn.nsources as usize;
                let mut sc = vec![ptr::null_mut::<sift_abi::handles::SiftAggScan>(); ns];
                let wk = &mut *(*h_ptr).stats(pid as i32);
                let st_r = &mut *st;
                let mut m = CSiftMorsel::default();
                sift_agg_rows_set_shared_bound(rows.cast(), (&raw mut (*q_ptr).topn_theta).cast());
                while sift_morsel_claim(q_ptr.cast(), pid, (&raw mut m).cast()) {
                    let mut stop = false;
                    while m.n != 0 {
                        let mut u = CSiftMorsel::default();
                        let rf =
                            c_try(|| sift_agg_par_read_unit(h_ptr, rd, &raw mut m, &raw mut u))?;
                        let k = usize::from((*rf).child_idx);
                        let src = pn.sources.add(k);
                        let ops = sift_agg_src_par(src);
                        check_interrupts()?;
                        sift_agg_rows_sync_bound(rows.cast());
                        if sift_agg_par_unit_excluded(
                            h_ptr,
                            rd,
                            sift_agg_rows_bound(rows.cast()),
                            &raw mut stop,
                        ) {
                            st_r.grans_pruned_zone += u64::from(u.n);
                            if stop {
                                st_r.grans_pruned_zone += u64::from(m.n)
                                    + u64::from(sift_morsel_drain(q_ptr.cast()));
                                m.n = 0;
                                break;
                            }
                            continue;
                        }
                        if sc[k].is_null() {
                            let sck = par_src_begin(ops, src, pn.snap, st_r, pn.star, rows)?;
                            sc[k] = sck;
                            c_try(|| sift_agg_par_begin_unit(h_ptr, rd, ops, sck, k as u32))?;
                        }
                        sift_agg_rows_source(rows.cast(), k as u32);
                        let morsel_fn = sift_pg_base::guard::require_cb((*ops).morsel, "morsel")?;
                        let sck = sc[k];
                        c_try(|| morsel_fn(sck, ptr::null_mut(), rf, u.first, u.n))?;
                    }
                    if m.stolen {
                        wk.morsels_stolen += 1;
                    }
                    if stop {
                        break;
                    }
                }
                sift_agg_rows_set_shared_bound(rows.cast(), ptr::null_mut());
                for (k, &sck) in sc.iter().enumerate() {
                    if !sck.is_null() {
                        let end_fn = sift_pg_base::guard::require_cb(
                            (*sift_agg_src_par(pn.sources.add(k))).end,
                            "end",
                        )?;
                        c_try(|| end_fn(sck))?;
                    }
                }
                if is_parallel_worker() {
                    let z: CSiftAggScanStats = FromZeros::new_zeroed();
                    sift_agg_par_fold_stats(wk, st_r, &raw const z);
                    wk.workers = 1;
                }
                c_try(|| sift_agg_par_reader_close(rd))
            })();
            let rel = c_try(|| sift_par_budget_leave(b_ptr.cast(), gen_v))?;
            invariant_check(rel, "row scan releases the slot it acquired")?;
            body_res
        });
    }
}
unsafe fn par_node_end_inner(pn: &mut CSiftAggParNode) -> Result<(), SiftError> {
    unsafe {
        if !pn.star.is_null() {
            c_try(|| sift_agg_star_close(pn.star))?;
        }
        if pn.run.is_null() {
            return Ok(());
        }
        let run = pn.run;
        pn.run = ptr::null_mut();
        c_try(|| sift_agg_par_run_end(run))?;
        if !pn.topk.is_null() {
            let tk = pn.topk;
            pn.topk = ptr::null_mut();
            sift_agg_par_topk_end(tk.cast());
        }
        c_try(|| sift_agg_par_engine_end(&raw mut pn.eng))?;
        if !pn.run_cx.is_null() {
            let rcx = pn.run_cx;
            pn.run_cx = ptr::null_mut();
            c_try(|| MemoryContextDelete(rcx))?;
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_par_node_end(pn: *mut CSiftAggParNode) {
    unsafe { pwt_pg_entry(|| par_node_end_inner(&mut *pn)) };
}
pub unsafe fn sift_agg_par_node_shutdown(pn: *mut CSiftAggParNode) {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let h_ptr = pn.hdr;
            par_node_end_inner(pn)?;
            pn.hdr = ptr::null_mut();
            if h_ptr.is_null() || pn.have_total {
                return Ok(());
            }
            let h = &mut *h_ptr;
            if h.alone {
                return Ok(());
            }
            let n_pids = h.next_pid.load(Ordering::Acquire);
            let n_u64 = size_of::<CSiftAggParWorkerStats>() / size_of::<u64>();
            for pid in 0..n_pids {
                sift_rs_par_add_u64s(
                    (&raw mut pn.total).cast::<u64>(),
                    h.stats(pid as i32).cast::<u64>(),
                    n_u64,
                );
            }
            #[cfg(feature = "testing")]
            if !is_parallel_worker() {
                let ds = &mut *&raw mut crate::abi::pg_leaves::sift_exec_dict_stats;
                ds.code_u32_decodes += pn.total.dict_code_u32_decodes;
                ds.code_i64_temps += pn.total.dict_code_i64_temps;
                ds.str_view_allocs += pn.total.dict_str_view_allocs;
                ds.group_batches += pn.total.dict_group_batches;
                ds.dist_batches += pn.total.dict_dist_batches;
                ds.shared_batches += pn.total.dict_shared_batches;
            }
            pn.ring_recs = h.ring.total_recs.load(Ordering::Relaxed);
            pn.ring_bytes = h.ring.total_bytes.load(Ordering::Relaxed);
            pn.radix_parts = h.radix_nparts;
            if !is_parallel_worker() && u32::from(h.strategy) != SAGG_P_ROWS {
                let sname =
                    sift_pg_base::guard::opt_cstr(sift_agg_par_strategy_name(h.strategy as i32))
                        .unwrap_or("?");
                let sp = sift_par_coord_parts_spilled(h.coord());
                elog_str(
                    PG_DEBUG1,
                    &format!(
                        "sift agg {}: {} of {} radix partitions spilled",
                        sname, sp, h.radix_nparts
                    ),
                )?;
            }
            pn.escalated = h.escalated.load(Ordering::Acquire) != 0;
            pn.have_total = true;
            if test_phase_gate() != 0
                && !is_parallel_worker()
                && u32::from(h.strategy) != SAGG_P_ROWS
            {
                let sp = sift_par_coord_parts_spilled(h.coord());
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} shutdown seg={} active={} peak={} rows={} groups={} recs={} payload={} spills={} parts={} escalated={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        h.seg_handle,
                        h.mem_budget.active_workers.load(Ordering::Relaxed),
                        h.mem_budget.peak_reserved,
                        pn.total.rows_scanned,
                        pn.total.groups_emitted,
                        pn.ring_recs,
                        pn.ring_bytes,
                        sp,
                        pn.total.radix_parts_claimed,
                        i32::from(pn.escalated)
                    ),
                )?;
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_par_node_explain(
    par: *const CSiftAggParNode,
    ex: *mut CSiftAggExplainStats,
) {
    unsafe {
        let mut ps: CSiftAggParSummary = FromZeros::new_zeroed();
        sift_agg_par_node_summary(par, &raw mut ps);
        sift_rs_par_summary_to_explain(&raw const ps, ex);
    }
}
