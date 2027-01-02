use crate::abi::par::{
    CSiftAggParDsmHdr, CSiftAggParNode, CSiftAggParOwner, CSiftParMemBudget, PG_DEBUG1, PG_LOG, SAGG_P_ROWS,
};
use crate::abi::pg_leaves::{
    c_try, check_interrupts, dsm_find_mapping, elog_str, fast_workers, invariant_check, is_parallel_worker,
    my_proc_pid, phase_visit, pwt_pg_entry, sift_agg_par_dsm_init, sift_agg_par_dsm_reinit, sift_par_budget_close,
    sift_par_budget_join, sift_par_budget_leave, test_phase_gate, u64_p,
};
use crate::abi::pg_sys::shm_toc_lookup;
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats};
use crate::host::{
    sift_agg_par_strategy_name, sift_agg_star_close, sift_agg_star_map, sift_agg_star_reusable,
    sift_mem_allocset_exact_create, sift_mem_commit, sift_rs_par_add_u64s,
};
use crate::par::dsm::sift_agg_par_dsm_block;
use crate::par::exec::{
    sift_agg_par_next, sift_agg_par_run_end, sift_agg_par_run_new, sift_agg_par_topk_end, sift_agg_par_topk_heap,
    sift_agg_par_topk_new, sift_agg_par_topk_next,
};
use crate::par::fold::{sift_agg_par_engine_end, sift_agg_par_engine_make};
use crate::par::node::*;
use crate::par::radix::attach_worker;
use crate::par::shared::ParHdr;
use crate::par::units::{par_begin_unit, par_read_unit, par_reader, par_reader_close, par_unit_excluded};
use crate::pg::externs::MemoryContextMemAllocated;
use crate::scan::stats::{
    CSiftAggParSummary, CSiftAggParWorkerStats, sift_agg_par_fold_stats, sift_rs_par_summary_to_explain,
};
use crate::topn::rows::{CSiftAggRows, sift_agg_rows_bound};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::shm_par::CAtomicBound;
use sift_pg_sys::pg::parallel_leader_participation;
pub unsafe fn sift_agg_par_node_initialize(
    pn: &mut CSiftAggParNode,
    pcxt: *mut sift_pg_base::sys::pg::ParallelContext,
    chunk: *mut u8,
) {
    unsafe {
        pwt_pg_entry(|| {
            let gr = granules_of(pn);
            let pinfo = fast_workers(&*pcxt.cast());
            let seg: *mut u8 = u64_p(pinfo[2]);
            let h_ptr = c_try(|| sift_agg_par_dsm_init(chunk.cast(), seg.cast(), &raw const pn.shape, gr.as_ptr()))?;
            let h = ParHdr::from_raw(h_ptr);
            let _ = units_share(pn, h);
            rebal_morsels(pn, h)?;
            pn.hdr = h_ptr;
            pn.owner.launch = pcxt;
            if !pn.star.is_null() {
                lookup_share(pn, &mut *pcxt, h, h.lookup_bytes)?;
            } else if pn.alone {
                set_alone(pn, &mut *pcxt, h, true)?;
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
                        h.seg_handle,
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
/// `PARALLEL_KEY_EXECUTOR_FIXED` of execParallel.c: the state there starts with the tuple bound, negative for none.
const EXECUTOR_FIXED_KEY: u64 = 0xE000_0000_0000_0001;

/// Whether the workers of this context run under a tuple bound. PostgreSQL gives the workers of a rerun the bound of
/// the first run, not the new one.
///
/// # Safety
/// `pcxt` is a live parallel context.
pub unsafe fn workers_keep_a_tuple_bound(pcxt: *mut sift_pg_base::sys::pg::ParallelContext) -> bool {
    unsafe {
        let bound = shm_toc_lookup((*pcxt).toc.cast(), EXECUTOR_FIXED_KEY, true).cast::<i64>();
        !bound.is_null() && *bound >= 0
    }
}

pub unsafe fn sift_agg_par_node_reinitialize(
    pn: &mut CSiftAggParNode,
    pcxt: *mut sift_pg_base::sys::pg::ParallelContext,
    chunk: *mut u8,
) {
    unsafe {
        pwt_pg_entry(|| {
            par_node_end_inner(pn)?;
            pn.have_total = false;
            pn.total = FromZeros::new_zeroed();
            pn.owner.launch = pcxt;
            let h_ptr = sift_agg_par_dsm_block(chunk.cast()).cast::<CSiftAggParDsmHdr>();
            let h = ParHdr::from_raw(h_ptr);
            pn.hdr = h_ptr;
            // PostgreSQL keeps the workers of a rerun at the tuple bound of the first run, and a worker that stops
            // there takes the groups of its partitions with it.
            let groups = u32::from(h.strategy) != SAGG_P_ROWS && workers_keep_a_tuple_bound(pcxt);
            if pn.force_alone || h.nworkers_planned == 0 || groups {
                return set_alone(pn, &mut *pcxt, h, true);
            }
            pn.alone = false;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pn.mcx);
            let res = (|| -> Result<(bool, usize), SiftError> {
                let reuse = sift_pg_base::pg::borrow::PgRef::from_raw(pn.star.cast())
                    .filter(|&star| pn.lookup_valid && sift_agg_star_reusable(star));
                let lkb = if let Some(star) = reuse {
                    c_try(|| sift_agg_star_map(star, crate::guard::opt_slice(h.lookup().cast(), h.lookup_bytes)))?;
                    lookup_keys(pn)?;
                    h.lookup_bytes
                } else {
                    pn.lookup_valid = false;
                    if !pn.star.is_null() { lookup_read(pn)? } else { 0 }
                };
                let _ = list_units(pn)?;
                Ok((reuse.is_some(), lkb))
            })();
            drop(_old_mcxt);
            let (reuse, lkb) = res?;
            if !units_share(pn, h) {
                return set_alone(pn, &mut *pcxt, h, true);
            }
            let gr = granules_of(pn);
            c_try(|| sift_agg_par_dsm_reinit(h_ptr, gr.as_ptr()))?;
            rebal_morsels(pn, h)?;
            if !pn.star.is_null() && !reuse {
                lookup_share(pn, &mut *pcxt, h, lkb)
            } else {
                let alone = pn.alone;
                set_alone(pn, &mut *pcxt, h, alone)
            }
        });
    }
}
pub unsafe fn sift_agg_par_node_worker(pn: &mut CSiftAggParNode, chunk: *mut u8) {
    unsafe {
        pwt_pg_entry(|| {
            let h_ptr = sift_agg_par_dsm_block(chunk.cast()).cast::<CSiftAggParDsmHdr>();
            let h = ParHdr::from_raw(h_ptr);
            invariant_check(
                h.magic == crate::abi::par::SIFT_AGG_PAR_DSM_MAGIC,
                "the leader initialized the shared block of the parallel aggregate",
            )?;
            let alone = h.alone.load(Ordering::Relaxed);
            if let Some(coord) = h.coord().filter(|_| !alone) {
                let seg = c_try(|| dsm_find_mapping(h.seg_handle))?;
                attach_worker(coord, seg.cast())?;
            }
            pn.hdr = h_ptr;
            if !alone && let Some(star) = sift_pg_base::pg::borrow::PgRef::from_raw(pn.star.cast()) {
                c_try(|| sift_agg_star_map(star, crate::guard::opt_slice(h.lookup().cast(), h.lookup_bytes)))?;
                lookup_keys(pn)?;
            }
            Ok(())
        });
    }
}
fn par_launched_inner(o: &mut CSiftAggParOwner, cx: &mut HostMemCtx, b: &CSiftParMemBudget) -> Result<(), SiftError> {
    let cx: *mut HostMemCtx = cx;
    unsafe {
        if o.launch.is_null() {
            return Ok(());
        }
        let pinfo = fast_workers(&*o.launch.cast());
        let c = (pinfo[1] as u32) + 1;
        let fx = b.reserved_bytes.load(Ordering::Relaxed) as usize;
        let ok = c_try(|| sift_par_budget_close(b, c))?;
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
    b: *mut CSiftParMemBudget,
) {
    unsafe { pwt_pg_entry(|| par_launched_inner(&mut *o, &mut *cx, &*b)) };
}
pub unsafe extern "C" fn sift_agg_par_node_next(pn: *mut CSiftAggParNode, v: *mut u64, nl: *mut bool) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let h = ParHdr::from_raw(pn.hdr);
            if h.alone.load(Ordering::Relaxed) {
                return Ok(false);
            }
            par_launched_inner(&mut pn.owner, &mut *pn.mcx, &h.mem_budget)?;
            if pn.run.is_null() {
                pn.run_cx = c_try(|| sift_mem_allocset_exact_create(pn.mcx, c"sift agg participant".as_ptr()))?.cast();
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
                        pn.topk = c_try(|| sift_agg_par_topk_new(&*pn.run_cx, &*pn.spec, &*pn.desc))?.cast();
                    }
                    let heap = if let Some(tk) = pn.topk.cast::<crate::par::exec::CSiftAggParTopK>().as_ref() {
                        sift_agg_par_topk_heap(tk)
                    } else {
                        ptr::null_mut()
                    };
                    pn.run = c_try(|| sift_agg_par_run_new(pn.hdr, eng, heap))?;
                }
                if let Some(tk) = pn.topk.cast::<crate::par::exec::CSiftAggParTopK>().as_mut() {
                    c_try(|| sift_agg_par_topk_next(tk, &mut *pn.run, v, nl))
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
            let h = ParHdr::from_raw(pn.hdr);
            if h.alone.load(Ordering::Relaxed) {
                return Ok(());
            }
            let gen_v = h.mem_budget.generation.load(Ordering::Relaxed);
            par_launched_inner(&mut pn.owner, &mut *pn.mcx, &h.mem_budget)?;
            let joined = c_try(|| sift_par_budget_join(&h.mem_budget, gen_v))?;
            invariant_check(joined, "a parallel row scan takes an unclaimed slot")?;
            let body_res = (|| -> Result<(), SiftError> {
                phase_visit(5);
                let q = h.morsels();
                let pid = h.next_pid.fetch_add(1, Ordering::AcqRel);
                let mut rd = par_reader(h)?;
                let ns = pn.nsources as usize;
                let sources = crate::guard::opt_slice(pn.sources, ns);
                let mut sc = vec![ptr::null_mut::<sift_abi::handles::SiftAggScan>(); ns];
                let wk = &mut *h.stats(pid);
                let st_r = &mut *st;
                let kept = rows.cast::<CSiftAggRows>();
                (*kept).share_bound(q.topn_theta().as_ptr().cast::<CAtomicBound>().as_ref());
                while let Some(mut m) = q.claim(pid) {
                    let mut stop = false;
                    while m.n != 0 {
                        let (u, rf) = par_read_unit(h, rd.as_mut(), &mut m)?;
                        let k = usize::from((*rf).child_idx);
                        let src = &sources[k];
                        let ops = sift_agg_src_par(src)?;
                        check_interrupts()?;
                        (*kept).sync_bound();
                        let bound = sift_agg_rows_bound(sift_pg_base::pg::borrow::PgRef::from_raw(kept));
                        if par_unit_excluded(h, rd.as_ref(), bound.map(|b| &*b.as_ptr()), &mut stop) {
                            st_r.grans_pruned_zone += u64::from(u.n);
                            if stop {
                                st_r.grans_pruned_zone += u64::from(m.n) + u64::from(q.drain());
                                m.n = 0;
                                break;
                            }
                            continue;
                        }
                        if sc[k].is_null() {
                            let sck = par_src_begin(
                                ops,
                                src,
                                &mut *pn.snap,
                                &mut *st_r,
                                pn.star.cast::<sift_abi::handles::SiftAggStarRun>().as_mut(),
                                rows.as_mut(),
                            )?;
                            sc[k] = sck;
                            par_begin_unit(h, rd.as_ref(), ops, &mut *sck, k)?;
                        }
                        (*kept).set_source(k as u32);
                        let morsel_fn = sift_pg_base::guard::require_cb(ops.morsel, "morsel")?;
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
                (*kept).share_bound(None);
                for (k, &sck) in sc.iter().enumerate() {
                    if !sck.is_null() {
                        let end_fn = sift_pg_base::guard::require_cb(sift_agg_src_par(&sources[k])?.end, "end")?;
                        c_try(|| end_fn(sck))?;
                    }
                }
                if is_parallel_worker() {
                    let z: CSiftAggScanStats = FromZeros::new_zeroed();
                    sift_agg_par_fold_stats(wk, st_r, &z);
                    wk.workers = 1;
                }
                par_reader_close(rd)
            })();
            let rel = c_try(|| sift_par_budget_leave(&h.mem_budget, gen_v))?;
            invariant_check(rel, "row scan releases the slot it acquired")?;
            body_res
        });
    }
}
fn par_node_end_inner(pn: &mut CSiftAggParNode) -> Result<(), SiftError> {
    unsafe {
        if let Some(star) = sift_pg_base::pg::borrow::PgRef::from_raw(pn.star.cast()) {
            c_try(|| sift_agg_star_close(star))?;
        }
        if pn.run.is_null() {
            return Ok(());
        }
        let run = pn.run;
        pn.run = ptr::null_mut();
        c_try(|| sift_agg_par_run_end(run))?;
        if let Some(tk) = pn.topk.cast::<crate::par::exec::CSiftAggParTopK>().as_mut() {
            pn.topk = ptr::null_mut();
            sift_agg_par_topk_end(tk);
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
pub fn sift_agg_par_node_shutdown(pn: &mut CSiftAggParNode) {
    unsafe {
        pwt_pg_entry(|| {
            let h_ptr = pn.hdr;
            par_node_end_inner(pn)?;
            pn.hdr = ptr::null_mut();
            if h_ptr.is_null() || pn.have_total {
                return Ok(());
            }
            let h = ParHdr::from_raw(h_ptr);
            if h.alone.load(Ordering::Relaxed) {
                return Ok(());
            }
            let n_pids = h.next_pid.load(Ordering::Acquire);
            type Counters = [u64; size_of::<CSiftAggParWorkerStats>() / size_of::<u64>()];
            for pid in 0..n_pids {
                sift_rs_par_add_u64s(&mut *(&raw mut pn.total).cast::<Counters>(), &*h.stats(pid).cast::<Counters>());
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
            let exchange = h.coord().filter(|_| !is_parallel_worker());
            if let Some(c) = exchange {
                let sname = sift_agg_par_strategy_name(h.strategy as i32).to_str().unwrap_or("?");
                let sp = c.parts_spilled();
                elog_str(
                    PG_DEBUG1,
                    &format!("sift agg {}: {} of {} radix partitions spilled", sname, sp, h.radix_nparts),
                )?;
            }
            pn.escalated = h.escalated.load(Ordering::Acquire) != 0;
            pn.have_total = true;
            if let Some(c) = exchange.filter(|_| test_phase_gate() != 0) {
                let sp = c.parts_spilled();
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} shutdown seg={} active={} peak={} rows={} groups={} recs={} payload={} spills={} parts={} escalated={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        h.seg_handle,
                        h.mem_budget.active_workers.load(Ordering::Relaxed),
                        h.mem_budget.peak_reserved.load(Ordering::Relaxed),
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
pub unsafe fn sift_agg_par_node_explain(par: &CSiftAggParNode, ex: *mut CSiftAggExplainStats) {
    unsafe {
        let mut ps: CSiftAggParSummary = FromZeros::new_zeroed();
        sift_agg_par_node_summary(par, &raw mut ps);
        if let Some(ex) = ex.as_mut() {
            sift_rs_par_summary_to_explain(&ps, ex);
        }
    }
}
