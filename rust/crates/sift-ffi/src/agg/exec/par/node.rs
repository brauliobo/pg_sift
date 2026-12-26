//! Parallel coordinator node (`SiftAggParNode`) lifecycle, estimation, initialization,
//! row scanning, shutdown, and EXPLAIN stats (replaces Part 1 of `src/host_pg/agg_exec_par_node.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::agg::exec::abi::agg::CAggAcc;
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::par::dsm::{
    sift_agg_par_admit_fits, sift_agg_par_chunks, sift_agg_par_dsm_size, sift_agg_par_radix_parts,
};
use crate::agg::exec::scan::stats::{CSiftAggParSummary, sift_rs_par_worker_to_summary};
use crate::core_runtime::shm_morsel::{
    sift_morsel_lane_plan_add, sift_morsel_lane_plan_finish, sift_morsel_lane_plan_init,
};
use crate::r3_ajsp_ffi::star_run_par::{sift_agg_star_flat_bytes, sift_agg_star_flat_write};
use crate::r3_apv_ffi::par_coord::{
    sift_agg_par_count_distinct, sift_agg_par_strategy_name, sift_rs_par_chunk_budget,
};
use crate::r3_apv_ffi::par_path_cost::sift_rs_par_participants;
use crate::r3_core_ffi::memtrack::{sift_mem_budget_bytes, sift_mem_raw_bytes};

use crate::agg::exec::abi::{
    par::{
        CSiftAggDistRec, CSiftAggParDsmHdr, CSiftAggParNode, CSiftAggParShape, CSiftAggRecHdr,
        CSiftMorselLanePlan, CSiftParPartHdr, CSiftParPlan, SAGG_P_ROWS, SIFT_BUDGET_HASH_MEM,
        SIFT_BUDGET_WORK_MEM, SSO_SCAN,
    },
    win_topn::{CSiftAggScanSrc, CSiftStoreOps, CSiftStoreParOps},
};
use crate::agg::exec::par::dist::sift_agg_par_dist_lean;
use crate::agg::exec::par::units::{sift_agg_par_stream_rebalance, sift_agg_par_stream_units};
use crate::{
    agg::{
        exec::abi::{
            handles::sift_agg_par_admit,
            pg_leaves::{
                GetMemoryChunkSpace, ReinitializeParallelWorkers, c_try, fast, is_parallel_worker,
                mcxt_alloc, mcxt_alloc0, mcxt_switch, p_u64, palloc, palloc0, phase_visit,
                pwt_pg_entry, sift_f2_granule_rows, sift_mem_fits,
            },
        },
        plan::{pb::exports::part2::sift_agg_star_scan_keys, star::host::sift_agg_star_map},
    },
    agg_core::plan::star_run_exports::{
        sift_agg_star_immutable, sift_agg_star_one_pass, sift_agg_star_open,
    },
    agg_plan_ffi::scope_route_host_rt::{
        sift_agg_scope_route_bind_star, sift_agg_scope_route_clear_star,
    },
    pg::externs::{get_hash_memory_limit, parallel_leader_participation, pfree},
    sys::crt::host::{runtime_ext::sift_mem_commit, shm_host::sift_struct_epoch_hold},
};

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(crate) unsafe fn par_ref(
    refs: *const c_void,
    ref_bytes: usize,
    i: u32,
) -> *const CSiftParPartHdr {
    // SAFETY: `refs` holds `nrefs` elements of stride `ref_bytes`.
    unsafe { refs.cast::<u8>().add((i as usize) * ref_bytes).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_ops(
    sp: *const CSiftAggSpec,
    ops: *const CSiftStoreOps,
) -> *const CSiftStoreParOps {
    // SAFETY: `sp` and `ops` are valid.
    unsafe {
        if !(*sp).ext.is_null() && (*(*sp).ext).unnest {
            (*(*ops).jsonb).unnest_par
        } else {
            (*ops).par
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_src_par(src: *const CSiftAggScanSrc) -> *const CSiftStoreParOps {
    // SAFETY: delegates to `sift_agg_par_ops`.
    unsafe { sift_agg_par_ops((*src).spec, (*src).ops) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_par_participants(nw: c_int) -> f64 {
    // SAFETY: reads PG GUC `parallel_leader_participation`.
    let lp = unsafe { parallel_leader_participation };
    sift_rs_par_participants(nw, lp)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_begin(
    sp: *const CSiftAggSpec,
    desc: *mut c_void,
    srcs: *const CSiftAggScanSrc,
    ns: c_int,
    star: *mut c_void,
    snap: *mut c_void,
    mcx: *mut HostMemCtx,
    tcx: *mut HostMemCtx,
) -> *mut CSiftAggParNode {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(4);
            let pn = mcxt_alloc0(mcx, size_of::<CSiftAggParNode>())?.cast::<CSiftAggParNode>();
            let srcs_copy = mcxt_alloc(mcx, (ns as usize) * size_of::<CSiftAggScanSrc>())?
                .cast::<CSiftAggScanSrc>();
            ptr::copy_nonoverlapping(srcs, srcs_copy, ns as usize);
            (*pn).spec = sp;
            (*pn).desc = desc;
            (*pn).base = srcs;
            (*pn).sources = srcs_copy;
            (*pn).nsources = ns;
            (*pn).star = star;
            (*pn).snap = snap;
            (*pn).mcx = mcx;
            (*pn).tuple_cx = tcx;
            for k in 0..(ns as usize) {
                let s = srcs.add(k);
                let ops = sift_agg_src_par(s);
                if (*ops).plan_stream.is_some() {
                    let rel = if !(*s).index.is_null() {
                        (*s).index
                    } else {
                        (*s).heap
                    };
                    if !is_parallel_worker() && !rel.is_null() {
                        let _ = c_try(|| sift_struct_epoch_hold(rel, mcx.cast()))?;
                    }
                    if let Some(pw) = (*ops).plan_window {
                        let w = c_try(|| pw())?;
                        (*pn).plan_window = (*pn).plan_window.max(w);
                    }
                }
            }
            Ok(pn)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_attached(pn: *const CSiftAggParNode) -> bool {
    // SAFETY: `pn` is valid.
    unsafe { !(*pn).hdr.is_null() && !((*(*pn).hdr).alone && !is_parallel_worker()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_set_alone(pn: *mut CSiftAggParNode, a: bool) {
    // SAFETY: `pn` is valid.
    unsafe {
        (*pn).force_alone = a;
        (*pn).alone = a;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_lookup_rows(pn: *const CSiftAggParNode) -> u64 {
    // SAFETY: `pn` is valid.
    unsafe { if (*pn).alone { 0 } else { (*pn).lookup_rows } }
}

unsafe fn keys_reset(pn: *mut CSiftAggParNode, k: usize) -> Result<(), SiftError> {
    // SAFETY: resets source `k` keys to base keys.
    unsafe {
        let s = (*pn).sources.add(k);
        let b = (*pn).base.add(k);
        if (*s).keys != (*b).keys {
            let old_k = (*s).keys;
            c_try(|| pfree(old_k))?;
        }
        (*s).keys = (*b).keys;
        (*s).nkeys = (*b).nkeys;
    }
    Ok(())
}

pub(crate) unsafe fn lookup_keys(pn: *mut CSiftAggParNode) -> Result<(), SiftError> {
    // SAFETY: refreshes star scan keys for indexed sources inside `pn->mcx`.
    unsafe {
        let old = mcxt_switch((*pn).mcx);
        let res = (|| -> Result<(), SiftError> {
            for k in 0..((*pn).nsources as usize) {
                let b = (*pn).base.add(k);
                if !(*b).index.is_null() {
                    keys_reset(pn, k)?;
                    let s = (*pn).sources.add(k);
                    let st = (*pn).star;
                    let max_in = (*(*(*b).ops).zone).in_keys_max;
                    (*s).keys = c_try(|| {
                        sift_agg_star_scan_keys(
                            st,
                            (*b).index,
                            (*b).keys,
                            (*b).nkeys,
                            max_in,
                            (&raw mut (*s).nkeys).cast(),
                        )
                    })?;
                }
            }
            Ok(())
        })();
        mcxt_switch(old);
        res
    }
}

pub(crate) unsafe fn lookup_read(pn: *mut CSiftAggParNode) -> Result<usize, SiftError> {
    // SAFETY: opens star lookup tables and binds them if one-pass.
    unsafe {
        let st = (*pn).star;
        let ns = (*pn).nsources as u32;
        let rc = c_try(|| sift_agg_star_open(st.cast(), 0, ns))?;
        (*pn).alone = rc != SSO_SCAN as u32 || !sift_agg_star_one_pass(st.cast());
        if (*pn).alone {
            let sp = (*pn).spec as *mut CSiftAggSpec;
            let srcs = (*pn).sources;
            let n = (*pn).nsources;
            c_try(|| sift_agg_scope_route_clear_star(sp.cast(), srcs.cast(), n))?;
            for k in 0..(n as usize) {
                keys_reset(pn, k)?;
            }
            return Ok(0);
        }
        let sp = (*pn).spec as *mut CSiftAggSpec;
        let srcs = (*pn).sources;
        let n = (*pn).nsources;
        let snap = (*pn).snap;
        let mcx = (*pn).mcx;
        c_try(|| sift_agg_scope_route_bind_star(sp.cast(), srcs.cast(), n, st, snap, mcx.cast()))?;
        lookup_keys(pn)?;
        Ok(sift_agg_star_flat_bytes(st) as usize)
    }
}

pub(crate) unsafe fn set_alone(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
    h: *mut CSiftAggParDsmHdr,
    a: bool,
) -> Result<(), SiftError> {
    // SAFETY: reinitializes PG parallel workers count if `alone` toggled.
    unsafe {
        if a != (*h).alone {
            let mut info = [0u64; 4];
            fast(22, p_u64(pcxt), p_u64(info.as_mut_ptr()), 0);
            let nw = if a { 0 } else { info[0] as i32 };
            c_try(|| ReinitializeParallelWorkers(pcxt, nw))?;
        }
        (*h).alone = a;
        (*pn).alone = a;
    }
    Ok(())
}

pub(crate) unsafe fn lookup_share(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
    h: *mut CSiftAggParDsmHdr,
    bytes: usize,
) -> Result<(), SiftError> {
    // SAFETY: serializes star lookup tables into DSM block.
    unsafe {
        set_alone(pn, pcxt, h, (*pn).alone || bytes > (*h).lookup_bytes)?;
        if !(*h).alone {
            let lk = h.cast::<c_char>().add((*h).lookup_off);
            let st = (*pn).star;
            (*pn).lookup_rows = sift_agg_star_flat_write(st, lk);
            c_try(|| sift_agg_star_map(st, lk))?;
            (*pn).lookup_valid = sift_agg_star_immutable(st.cast());
        } else {
            (*pn).lookup_valid = false;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_summary(
    pn: *const CSiftAggParNode,
    o: *mut CSiftAggParSummary,
) {
    // SAFETY: `pn` and `o` are valid.
    unsafe {
        let name = sift_agg_par_strategy_name((*(*pn).spec).par_strategy);
        sift_rs_par_worker_to_summary(
            name,
            (*pn).have_total,
            (*pn).escalated,
            u64::from((*pn).radix_parts),
            (*pn).ring_recs,
            (*pn).ring_bytes,
            &raw const (*pn).total,
            o,
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_shape_fill(
    sh: *mut CSiftAggParShape,
    sp: *const CSiftAggSpec,
    st: u32,
    nw: c_int,
    np: u32,
    prb: usize,
    nc: u32,
    nsd: u32,
    bgt: f64,
    lkb: usize,
) {
    // SAFETY: `sh` and `sp` are valid.
    unsafe {
        let naggs = (*sp).naggs;
        *sh = CSiftAggParShape {
            strategy: st,
            nworkers: nw,
            n_parts: np,
            _pad0: 0,
            part_ref_bytes: prb,
            n_children: nc,
            n_staged_dead: nsd,
            n_aggs: naggs as u32,
            n_dist: sift_agg_par_count_distinct(sp.cast()),
            granules_total: 0,
            max_chunks: sift_agg_par_chunks(st, bgt),
            radix_nparts: sift_agg_par_radix_parts(st, nw),
            plain_slot_bytes: (size_of::<CSiftAggRecHdr>()
                + (naggs.max(1) as usize) * size_of::<CAggAcc>())
                as u32,
            lookup_bytes: lkb,
            mem_budget: sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM as i32) as u64,
            prefix_bytes: 0,
            leader_bytes: 0,
            shared_bytes: 0,
            consumers: 0,
            _pad1: 0,
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_leader_bytes(pn: *mut CSiftAggParNode) -> usize {
    // SAFETY: sums chunk spaces of leader-owned allocations.
    unsafe {
        let mut b = GetMemoryChunkSpace(pn.cast()) + GetMemoryChunkSpace((*pn).sources.cast());
        if !(*pn).plan.refs.is_null() {
            b += GetMemoryChunkSpace((*pn).plan.refs);
        }
        if !(*pn).plan.staged_dead.is_null() {
            b += GetMemoryChunkSpace((*pn).plan.staged_dead.cast());
        }
        if !(*pn).staged_start.is_null() {
            b += GetMemoryChunkSpace((*pn).staged_start.cast());
        }
        b
    }
}

pub(crate) unsafe fn par_src_begin(
    ops: *const CSiftStoreParOps,
    src: *const CSiftAggScanSrc,
    snap: *mut c_void,
    st: *mut CSiftAggScanStats,
    star: *mut c_void,
    rows: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: calls `ops->begin` under `c_try`.
    unsafe {
        let begin_fn = (*ops).begin.unwrap_or_else(|| unreachable!());
        c_try(|| {
            begin_fn(
                (*src).spec,
                (*src).heap,
                (*src).index,
                (*src).keys,
                (*src).nkeys,
                (*src).quals,
                snap,
                st,
                star,
                rows,
                None,
                ptr::null_mut(),
            )
        })
    }
}

pub(crate) unsafe fn list_units(pn: *mut CSiftAggParNode) -> Result<u64, SiftError> {
    // SAFETY: collects scan units across all `nsources` into `pn->plan`.
    unsafe {
        let cls = if (*(*pn).spec).rows {
            SIFT_BUDGET_WORK_MEM
        } else {
            SIFT_BUDGET_HASH_MEM
        };
        let raw = sift_mem_budget_bytes(cls as i32, 1, 1);
        let ldr = sift_agg_par_leader_bytes(pn);
        let bgt = raw.max(ldr.saturating_add((*pn).plan_window));
        let grant = (*pn).owner.grant.as_mut_ptr().cast::<c_void>();
        let mcx = (*pn).mcx;
        c_try(|| sift_mem_commit(grant.cast(), mcx.cast(), bgt))?;
        if !(*pn).staged_start.is_null() {
            if let Some(clean_fn) = (*pn).cleanup.func {
                c_try(|| clean_fn(pn.cast()))?;
            }
            let r = (*pn).plan.refs;
            let sd = (*pn).plan.staged_dead;
            let ss = (*pn).staged_start;
            c_try(|| {
                pfree(r);
                if !sd.is_null() {
                    pfree(sd.cast());
                }
                pfree(ss.cast());
            })?;
            (*pn).plan.refs = ptr::null_mut();
            (*pn).plan.staged_dead = ptr::null_mut();
            (*pn).staged_start = ptr::null_mut();
        }
        if (*pn).plan_window != 0 {
            return c_try(|| sift_agg_par_stream_units(pn, bgt));
        }
        let ns = (*pn).nsources as usize;
        let mut st: CSiftAggScanStats = core::mem::zeroed();
        let mut each = vec![
            CSiftParPlan {
                refs: ptr::null_mut(),
                ref_bytes: 0,
                nrefs: 0,
                _pad0: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                _pad1: 0,
                cdview: ptr::null_mut(),
                cdview_bytes: 0,
            };
            ns
        ];
        let mut sc = vec![ptr::null_mut::<c_void>(); ns];
        let mut rb = 0usize;
        let mut nr = 0u32;
        let mut nsd = 0u32;
        for k in 0..ns {
            let src = (*pn).sources.add(k);
            let ops = sift_agg_src_par(src);
            let plan_fn = (*ops).plan.unwrap_or_else(|| unreachable!());
            sc[k] = par_src_begin(
                ops,
                src,
                (*pn).snap,
                &raw mut st,
                (*pn).star,
                ptr::null_mut(),
            )?;
            let sck = sc[k];
            let rtr = (*src).router;
            let ep = &raw mut each[k];
            c_try(|| plan_fn(sck, rtr, ep))?;
            rb = rb.max(each[k].ref_bytes);
            nr += each[k].nrefs;
            nsd += each[k].nstaged;
        }
        rb = maxalign(rb);
        (*pn).plan = CSiftParPlan {
            refs: palloc0((nr.max(1) as usize) * rb)?,
            ref_bytes: rb,
            nrefs: 0,
            _pad0: 0,
            staged_dead: palloc((nsd.max(1) as usize) * 8)?.cast(),
            nstaged: 0,
            _pad1: 0,
            cdview: ptr::null_mut(),
            cdview_bytes: 0,
        };
        (*pn).staged_start = palloc((ns + 1) * 8)?.cast();
        let mut gr = 0u64;
        for k in 0..ns {
            *(*pn).staged_start.add(k) = u64::from((*pn).plan.nstaged);
            for i in 0..each[k].nrefs {
                let dst = (*pn)
                    .plan
                    .refs
                    .cast::<u8>()
                    .add(((*pn).plan.nrefs as usize) * rb)
                    .cast::<CSiftParPartHdr>();
                (*pn).plan.nrefs += 1;
                ptr::copy_nonoverlapping(
                    par_ref(each[k].refs, each[k].ref_bytes, i).cast::<u8>(),
                    dst.cast::<u8>(),
                    each[k].ref_bytes,
                );
                (*dst).child_idx = k as u16;
                gr += u64::from((*dst).ngranules);
            }
            if each[k].nstaged != 0 {
                ptr::copy_nonoverlapping(
                    each[k].staged_dead,
                    (*pn).plan.staged_dead.add((*pn).plan.nstaged as usize),
                    each[k].nstaged as usize,
                );
            }
            (*pn).plan.nstaged += each[k].nstaged;
            if !each[k].staged_dead.is_null() {
                let sd = each[k].staged_dead.cast::<c_void>();
                c_try(|| pfree(sd))?;
            }
            let rf = each[k].refs;
            c_try(|| pfree(rf))?;
            let end_fn = (*sift_agg_src_par((*pn).sources.add(k)))
                .end
                .unwrap_or_else(|| unreachable!());
            let sck = sc[k];
            c_try(|| end_fn(sck))?;
        }
        *(*pn).staged_start.add(ns) = u64::from((*pn).plan.nstaged);
        Ok(gr)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_list_units(pn: *mut CSiftAggParNode) -> u64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let old = mcxt_switch((*pn).mcx);
            let res = list_units(pn);
            mcxt_switch(old);
            res
        })
    }
}

unsafe fn estimate_shape(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
    lkb: usize,
) -> Result<usize, SiftError> {
    // SAFETY: populates `pn->shape` and runs admission check.
    unsafe {
        let sp = (*pn).spec;
        let ldr = sift_agg_par_leader_bytes(pn);
        let mut pinfo = [0u64; 4];
        fast(22, p_u64(pcxt), p_u64(pinfo.as_mut_ptr()), 0);
        let nw = pinfo[0] as i32;
        if (*sp).rows || (*pn).alone {
            (*pn).shape = CSiftAggParShape {
                strategy: SAGG_P_ROWS,
                nworkers: if (*pn).alone { 0 } else { nw },
                n_parts: (*pn).plan.nrefs,
                _pad0: 0,
                part_ref_bytes: (*pn).plan.ref_bytes,
                n_children: (*pn).nsources as u32,
                n_staged_dead: (*pn).plan.nstaged,
                lookup_bytes: lkb,
                leader_bytes: ldr,
                mem_budget: sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM as i32) as u64,
                ..Default::default()
            };
            if !(*pn).alone
                && sift_agg_par_admit_fits((&raw const (*pn).shape).cast(), (*pn).plan_window)
            {
                return c_try(|| {
                    sift_agg_par_admit((&raw mut (*pn).shape).cast(), (*pn).plan_window)
                });
            }
            (*pn).alone = true;
            (*pn).shape.nworkers = 0;
            (*pn).shape.consumers = 0;
            (*pn).shape.max_chunks = 0;
            return Ok(sift_agg_par_dsm_size((&raw const (*pn).shape).cast()));
        }
        let st = (*sp).par_strategy as u32;
        let rn = sift_agg_par_radix_parts(st, nw);
        let np = (nw + i32::from(parallel_leader_participation)).max(1);
        let mut rows = 0.0f64;
        let gr_rows = f64::from(sift_f2_granule_rows());
        for i in 0..(*pn).plan.nrefs {
            rows +=
                f64::from((*par_ref((*pn).plan.refs, (*pn).plan.ref_bytes, i)).ngranules) * gr_rows;
        }
        let bgt = sift_rs_par_chunk_budget(
            rows,
            f64::from((*sp).groups_est),
            np,
            rn,
            (*sp).naggs,
            (*sp).nkeys,
            sift_agg_par_count_distinct(sp.cast()),
            sift_agg_par_dist_lean(sp),
            size_of::<CSiftAggRecHdr>(),
            size_of::<CSiftAggDistRec>(),
            size_of::<CAggAcc>(),
            get_hash_memory_limit() as u64,
        );
        sift_agg_par_shape_fill(
            &raw mut (*pn).shape,
            sp,
            st,
            nw,
            (*pn).plan.nrefs,
            (*pn).plan.ref_bytes,
            (*pn).nsources as u32,
            (*pn).plan.nstaged,
            bgt,
            lkb,
        );
        (*pn).shape.leader_bytes = ldr;
        if !sift_agg_par_admit_fits((&raw const (*pn).shape).cast(), (*pn).plan_window) {
            (*pn).alone = true;
            (*pn).shape = CSiftAggParShape {
                strategy: SAGG_P_ROWS,
                n_parts: (*pn).plan.nrefs,
                part_ref_bytes: (*pn).plan.ref_bytes,
                n_children: (*pn).nsources as u32,
                n_staged_dead: (*pn).plan.nstaged,
                lookup_bytes: lkb,
                leader_bytes: ldr,
                mem_budget: sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM as i32) as u64,
                ..Default::default()
            };
            return Ok(sift_agg_par_dsm_size((&raw const (*pn).shape).cast()));
        }
        c_try(|| sift_agg_par_admit((&raw mut (*pn).shape).cast(), (*pn).plan_window))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_estimate_planned(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
) -> usize {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| estimate_shape(pn, pcxt, 0)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_node_estimate(
    pn: *mut CSiftAggParNode,
    pcxt: *mut c_void,
) -> usize {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let old = mcxt_switch((*pn).mcx);
            let res = (|| -> Result<usize, SiftError> {
                let lkb = if !(*pn).star.is_null() && !(*pn).force_alone {
                    lookup_read(pn)?
                } else {
                    0
                };
                let cls = if (*(*pn).spec).rows {
                    SIFT_BUDGET_WORK_MEM
                } else {
                    SIFT_BUDGET_HASH_MEM
                };
                let raw = sift_mem_raw_bytes(cls as i32);
                if !(*pn).alone
                    && (*pn).plan_window != 0
                    && !sift_mem_fits(raw, sift_agg_par_leader_bytes(pn), (*pn).plan_window)
                {
                    (*pn).alone = true;
                }
                if !(*pn).alone {
                    let _ = list_units(pn)?;
                }
                Ok(lkb)
            })();
            mcxt_switch(old);
            let lkb = res?;
            estimate_shape(pn, pcxt, lkb)
        })
    }
}

pub(crate) unsafe fn granules_of(pn: *const CSiftAggParNode) -> Vec<u32> {
    // SAFETY: reads `ngranules` of each planned unit.
    unsafe {
        let n = (*pn).plan.nrefs as usize;
        let mut g = Vec::with_capacity(n.max(1));
        for i in 0..n {
            g.push((*par_ref((*pn).plan.refs, (*pn).plan.ref_bytes, i as u32)).ngranules);
        }
        if g.is_empty() {
            g.push(0);
        }
        g
    }
}

pub(crate) unsafe fn units_share(pn: *mut CSiftAggParNode, h: *mut CSiftAggParDsmHdr) -> bool {
    // SAFETY: copies planned units & staged deletes into DSM chunk `h`.
    unsafe {
        if (*pn).alone {
            return true;
        }
        if (*pn).plan.nrefs > (*pn).shape.n_parts
            || (*pn).plan.ref_bytes > (*h).part_ref_bytes
            || (*pn).plan.nstaged > (*pn).shape.n_staged_dead
        {
            return false;
        }
        for i in 0..(*pn).plan.nrefs {
            let dst = h
                .cast::<u8>()
                .add((*h).parts_off + (i as usize) * (*h).part_ref_bytes);
            let src = par_ref((*pn).plan.refs, (*pn).plan.ref_bytes, i).cast::<u8>();
            ptr::copy_nonoverlapping(src, dst, (*pn).plan.ref_bytes);
        }
        let ss = (*h).staged_starts();
        let ns = (*pn).nsources as usize;
        ptr::copy_nonoverlapping((*pn).staged_start, ss, ns + 1);
        if (*pn).plan.nstaged != 0 {
            ptr::copy_nonoverlapping(
                (*pn).plan.staged_dead,
                ss.add(ns + 1),
                (*pn).plan.nstaged as usize,
            );
        }
        (*h).streamed = (*pn).cleanup.func.is_some();
        (*h).n_parts = (*pn).plan.nrefs;
        (*h).n_staged_dead = (*pn).plan.nstaged;
        true
    }
}

pub(crate) unsafe fn rebal_morsels(
    pn: *const CSiftAggParNode,
    h: *mut CSiftAggParDsmHdr,
) -> Result<(), SiftError> {
    // SAFETY: rebalances morsel lanes by estimated unit work.
    unsafe {
        let q = (*h).morsels();
        if (*pn).alone || (*q).n_lanes <= 1 || (*q).total == 0 {
            return Ok(());
        }
        if (*h).streamed {
            return c_try(|| sift_agg_par_stream_rebalance(h, q));
        }
        let mut tw = 0u64;
        for i in 0..(*pn).plan.nrefs {
            let r = &*par_ref((*pn).plan.refs, (*pn).plan.ref_bytes, i);
            if r.ngranules != 0 {
                tw += if r.est_work != 0 {
                    r.est_work
                } else {
                    u64::from(r.ngranules)
                };
            }
        }
        if tw == 0 {
            return Ok(());
        }
        let mut pl: CSiftMorselLanePlan = core::mem::zeroed();
        sift_morsel_lane_plan_init((&raw mut pl).cast(), (*q).n_lanes, (*q).total, tw);
        for i in 0..(*pn).plan.nrefs {
            let r = &*par_ref((*pn).plan.refs, (*pn).plan.ref_bytes, i);
            sift_morsel_lane_plan_add((&raw mut pl).cast(), r.ngranules, r.est_work);
        }
        sift_morsel_lane_plan_finish((&raw mut pl).cast(), q.cast());
    }
    Ok(())
}

pub(crate) use crate::agg::exec::par::node_exec::*;
