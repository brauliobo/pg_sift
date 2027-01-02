use crate::abi::handles::sift_agg_par_admit;
use crate::abi::par::{
    CSiftAggDistRec, CSiftAggParNode, CSiftAggParShape, CSiftAggRecHdr, CSiftParPartHdr, CSiftParPlan, SAGG_P_ROWS,
    SIFT_BUDGET_HASH_MEM, SIFT_BUDGET_WORK_MEM, SSO_SCAN,
};
use crate::abi::pg_leaves::{
    ReinitializeParallelWorkers, c_try, fast_workers, is_parallel_worker, mcxt_alloc, mcxt_alloc0, palloc, palloc0,
    phase_visit, pwt_pg_entry, sift_f2_granule_rows, sift_mem_fits,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps, CSiftStoreParOps};
use crate::host::{
    sift_agg_par_count_distinct, sift_agg_par_strategy_name, sift_agg_scope_route_bind_star,
    sift_agg_scope_route_clear_star, sift_agg_star_flat_bytes, sift_agg_star_flat_write, sift_agg_star_immutable,
    sift_agg_star_map, sift_agg_star_one_pass, sift_agg_star_open, sift_agg_star_scan_keys, sift_mem_budget_bytes,
    sift_mem_commit, sift_mem_raw_bytes, sift_rs_par_chunk_budget, sift_rs_par_participants, sift_struct_epoch_hold,
};
use crate::par::dist::sift_agg_par_dist_lean;
use crate::par::dsm::{sift_agg_par_admit_fits, sift_agg_par_chunks, sift_agg_par_dsm_size, sift_agg_par_radix_parts};
use crate::par::path::is_distinct_kind;
use crate::par::shared::ParHdr;
use crate::par::units::{delete_units, par_stream_rebalance, sift_agg_par_stream_units};
use crate::pg::externs::pfree;
use crate::scan::stats::{CSiftAggParSummary, sift_rs_par_worker_to_summary};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::acc::Acc;
use sift_abi::handles::SiftAggStarRun;
use sift_abi::{HostMemCtx, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::ParallelContext;
use sift_pg_sys::pg::{GetMemoryChunkSpace, get_hash_memory_limit, parallel_leader_participation};
use sift_shm::morsel::MorselLanePlan;
#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}
#[inline]
fn plan_ref(plan: &CSiftParPlan, i: u32) -> &CSiftParPartHdr {
    unsafe {
        let bytes = opt_slice(plan.refs.cast::<u8>(), (plan.nrefs as usize) * plan.ref_bytes);
        &*bytes[(i as usize) * plan.ref_bytes..].as_ptr().cast()
    }
}
pub fn sift_agg_par_ops<'a>(sp: &CSiftAggSpec, ops: &'a CSiftStoreOps) -> Option<&'a CSiftStoreParOps> {
    unsafe { if !sp.ext.is_null() && (*sp.ext).unnest { (*ops.jsonb).unnest_par.as_ref() } else { ops.par.as_ref() } }
}
pub fn sift_agg_src_par(src: &CSiftAggScanSrc) -> Result<&CSiftStoreParOps, SiftError> {
    unsafe {
        sift_agg_par_ops(&*src.spec, &*src.ops)
            .ok_or_else(|| SiftError::invariant("parallel scan source has no parallel operations"))
    }
}
pub fn sift_agg_par_participants(nw: c_int) -> f64 {
    let lp = unsafe { parallel_leader_participation };
    sift_rs_par_participants(nw, lp)
}
pub unsafe extern "C" fn sift_agg_par_node_begin(
    sp: *const CSiftAggSpec,
    desc: *mut sift_abi::PgTupleDesc,
    srcs: *const CSiftAggScanSrc,
    ns: c_int,
    star: *mut SiftAggStarRun,
    snap: *mut HostSnap,
    mcx: *mut HostMemCtx,
    tcx: *mut HostMemCtx,
) -> *mut CSiftAggParNode {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(4);
            let pn = &mut *mcxt_alloc0(&*mcx.cast(), size_of::<CSiftAggParNode>())?.cast::<CSiftAggParNode>();
            let srcs_copy =
                mcxt_alloc(&*mcx.cast(), (ns as usize) * size_of::<CSiftAggScanSrc>())?.cast::<CSiftAggScanSrc>();
            sift_pg_base::guard::copy_opt(srcs, srcs_copy, ns.max(0) as usize);
            pn.spec = sp;
            pn.desc = desc.cast();
            pn.base = srcs;
            pn.sources = srcs_copy;
            pn.nsources = ns;
            pn.star = star.cast();
            pn.snap = snap;
            pn.mcx = mcx;
            pn.tuple_cx = tcx;
            for s in opt_slice(srcs, ns.max(0) as usize) {
                let ops = sift_agg_src_par(s)?;
                if ops.plan_stream.is_some() {
                    let rel = if !s.index.is_null() { s.index } else { s.heap };
                    if !is_parallel_worker() && !rel.is_null() {
                        let _ = c_try(|| sift_struct_epoch_hold(rel, mcx))?;
                    }
                    if let Some(pw) = ops.plan_window {
                        let w = c_try(|| pw())?;
                        pn.plan_window = pn.plan_window.max(w);
                    }
                }
            }
            Ok(ptr::from_mut(pn))
        })
    }
}
pub fn sift_agg_par_node_attached(pn: &CSiftAggParNode) -> bool {
    unsafe { !pn.hdr.is_null() && (is_parallel_worker() || !ParHdr::from_raw(pn.hdr).alone.load(Ordering::Relaxed)) }
}
pub fn sift_agg_par_node_set_alone(pn: &mut CSiftAggParNode, a: bool) {
    pn.force_alone = a;
    pn.alone = a;
}
pub unsafe extern "C" fn sift_agg_par_node_lookup_rows(pn: *const CSiftAggParNode) -> u64 {
    unsafe {
        let pn = &*pn;
        if pn.alone { 0 } else { pn.lookup_rows }
    }
}
fn keys_reset(pn: &mut CSiftAggParNode, k: usize) -> Result<(), SiftError> {
    unsafe {
        let ns = pn.nsources.max(0) as usize;
        let s = &mut opt_slice_mut(pn.sources, ns)[k];
        let b = &opt_slice(pn.base, ns)[k];
        if s.keys != b.keys {
            c_try(|| pfree(s.keys.cast()))?;
        }
        s.keys = b.keys;
        s.nkeys = b.nkeys;
    }
    Ok(())
}
pub fn lookup_keys(pn: &mut CSiftAggParNode) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pn.mcx);
        let ns = pn.nsources.max(0) as usize;
        for k in 0..ns {
            let b = &opt_slice(pn.base, ns)[k];
            if !b.index.is_null() {
                keys_reset(pn, k)?;
                let s = &mut opt_slice_mut(pn.sources, ns)[k];
                let max_in = (*(*b.ops).zone).in_keys_max;
                s.keys = c_try(|| {
                    sift_agg_star_scan_keys(
                        pn.star.cast(),
                        b.index.cast(),
                        b.keys.cast(),
                        b.nkeys,
                        max_in,
                        (&raw mut s.nkeys).cast(),
                    )
                })?
                .cast();
            }
        }
        Ok(())
    }
}
pub fn lookup_read(pn: &mut CSiftAggParNode) -> Result<usize, SiftError> {
    unsafe {
        let star = sift_pg_base::pg::planner::live(pn.star)?;
        let rc = c_try(|| sift_agg_star_open(star, 0, pn.nsources as u32))?;
        pn.alone = rc != SSO_SCAN as u32 || !sift_agg_star_one_pass(star);
        if pn.alone {
            let n = pn.nsources;
            c_try(|| sift_agg_scope_route_clear_star(pn.spec.cast::<c_void>().cast_mut(), pn.sources, n))?;
            for k in 0..(n as usize) {
                keys_reset(pn, k)?;
            }
            return Ok(0);
        }
        c_try(|| {
            sift_agg_scope_route_bind_star(
                pn.spec.cast::<c_void>().cast_mut(),
                pn.sources,
                pn.nsources,
                pn.star.cast(),
                pn.snap,
                pn.mcx.cast(),
            )
        })?;
        lookup_keys(pn)?;
        Ok(sift_agg_star_flat_bytes(star) as usize)
    }
}
pub fn set_alone(
    pn: &mut CSiftAggParNode,
    pcxt: &mut sift_pg_sys::pg::ParallelContext,
    h: ParHdr<'_>,
    a: bool,
) -> Result<(), SiftError> {
    let pcxt: *mut sift_pg_sys::pg::ParallelContext = pcxt;
    unsafe {
        if a != h.alone.load(Ordering::Relaxed) {
            let info = fast_workers(&*pcxt.cast());
            let nw = if a { 0 } else { info[0] as i32 };
            c_try(|| ReinitializeParallelWorkers(pcxt.cast(), nw))?;
        }
        h.alone.store(a, Ordering::Relaxed);
        pn.alone = a;
    }
    Ok(())
}
pub fn lookup_share(
    pn: &mut CSiftAggParNode,
    pcxt: &mut sift_pg_sys::pg::ParallelContext,
    h: ParHdr<'_>,
    bytes: usize,
) -> Result<(), SiftError> {
    unsafe {
        set_alone(pn, pcxt, h, pn.alone || bytes > h.lookup_bytes)?;
        if !h.alone.load(Ordering::Relaxed) {
            let lk = opt_slice_mut(h.lookup().cast(), bytes);
            let star = sift_pg_base::pg::planner::live(pn.star)?;
            pn.lookup_rows = sift_agg_star_flat_write(star, lk);
            c_try(|| sift_agg_star_map(star, lk))?;
            pn.lookup_valid = sift_agg_star_immutable(star);
        } else {
            pn.lookup_valid = false;
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_par_node_summary(pn: *const CSiftAggParNode, o: *mut CSiftAggParSummary) {
    unsafe {
        let pn = &*pn;
        let summary = sift_rs_par_worker_to_summary(
            sift_agg_par_strategy_name((*pn.spec).par_strategy),
            pn.have_total,
            pn.escalated,
            u64::from(pn.radix_parts),
            pn.ring_recs,
            pn.ring_bytes,
            &pn.total,
        );
        sift_pg_base::guard::write_opt(o, summary);
    }
}
/// The shape of a parallel aggregate before its parts, children and lookup tables are known.
pub fn par_shape(spec: &CSiftAggSpec, strategy: u32, nworkers: c_int, expected_bytes: f64) -> CSiftAggParShape {
    let naggs = spec.calls.len();
    CSiftAggParShape {
        strategy,
        nworkers,
        n_aggs: naggs as u32,
        n_dist: spec.calls.iter().filter(|call| is_distinct_kind(call.kind)).count() as u32,
        max_chunks: sift_agg_par_chunks(strategy, expected_bytes),
        radix_nparts: sift_agg_par_radix_parts(strategy, nworkers),
        plain_slot_bytes: (size_of::<CSiftAggRecHdr>() + naggs.max(1) * size_of::<Acc>()) as u32,
        mem_budget: sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM) as u64,
        ..Default::default()
    }
}
pub unsafe fn sift_agg_par_shape_fill(
    sh: *mut CSiftAggParShape,
    sp: &CSiftAggSpec,
    st: u32,
    nw: c_int,
    n_parts: u32,
    part_ref_bytes: usize,
    n_children: u32,
    n_staged_dead: u32,
    bgt: f64,
    lookup_bytes: usize,
) {
    unsafe {
        *sh = CSiftAggParShape {
            n_parts,
            part_ref_bytes,
            n_children,
            n_staged_dead,
            lookup_bytes,
            ..par_shape(sp, st, nw, bgt)
        };
    }
}
pub fn sift_agg_par_leader_bytes(pn: &CSiftAggParNode) -> usize {
    unsafe {
        let mut b = GetMemoryChunkSpace(ptr::from_ref(pn).cast_mut().cast()) + GetMemoryChunkSpace(pn.sources.cast());
        if !pn.plan.refs.is_null() {
            b += GetMemoryChunkSpace(pn.plan.refs);
        }
        if !pn.plan.staged_dead.is_null() {
            b += GetMemoryChunkSpace(pn.plan.staged_dead.cast());
        }
        if !pn.staged_start.is_null() {
            b += GetMemoryChunkSpace(pn.staged_start.cast());
        }
        b
    }
}
pub fn par_src_begin(
    ops: &CSiftStoreParOps,
    src: &CSiftAggScanSrc,
    snap: &mut HostSnap,
    st: &mut CSiftAggScanStats,
    star: Option<&mut SiftAggStarRun>,
    rows: Option<&mut sift_abi::handles::SiftAggRows>,
) -> Result<*mut sift_abi::handles::SiftAggScan, SiftError> {
    let snap = ptr::from_mut(snap);
    let st = ptr::from_mut(st);
    let star = star.map_or(ptr::null_mut(), ptr::from_mut);
    let rows = rows.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let begin_fn = sift_pg_base::guard::require_cb(ops.begin, "begin")?;
        c_try(|| {
            begin_fn(
                src.spec,
                src.heap,
                src.index,
                src.keys,
                src.nkeys,
                src.quals,
                snap,
                st,
                star.cast(),
                rows.cast(),
                None,
                ptr::null_mut(),
            )
        })
    }
}
pub fn list_units(pn: &mut CSiftAggParNode) -> Result<u64, SiftError> {
    unsafe {
        let cls = if (*pn.spec).rows { SIFT_BUDGET_WORK_MEM } else { SIFT_BUDGET_HASH_MEM };
        let raw = sift_mem_budget_bytes(cls, 1, 1);
        let ldr = sift_agg_par_leader_bytes(pn);
        let bgt = raw.max(ldr.saturating_add(pn.plan_window));
        let grant: *mut u8 = pn.owner.grant.as_mut_ptr().cast();
        c_try(|| sift_mem_commit(grant.cast(), pn.mcx, bgt))?;
        if !pn.staged_start.is_null() {
            if pn.streams {
                c_try(|| delete_units(ptr::from_mut(pn).cast()))?;
            }
            let (r, sd, ss) = (pn.plan.refs, pn.plan.staged_dead, pn.staged_start);
            c_try(|| {
                pfree(r.cast());
                if !sd.is_null() {
                    pfree(sd.cast());
                }
                pfree(ss.cast());
            })?;
            pn.plan.refs = ptr::null_mut();
            pn.plan.staged_dead = ptr::null_mut();
            pn.staged_start = ptr::null_mut();
        }
        if pn.plan_window != 0 {
            return c_try(|| sift_agg_par_stream_units(pn, bgt));
        }
        let ns = pn.nsources as usize;
        let mut st: CSiftAggScanStats = FromZeros::new_zeroed();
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
        let mut sc = vec![ptr::null_mut::<sift_abi::handles::SiftAggScan>(); ns];
        let mut rb = 0usize;
        let mut nr = 0u32;
        let mut nsd = 0u32;
        let sources = opt_slice(pn.sources, ns);
        for k in 0..ns {
            let src = &sources[k];
            let ops = sift_agg_src_par(src)?;
            let plan_fn = sift_pg_base::guard::require_cb(ops.plan, "plan")?;
            sc[k] = par_src_begin(ops, src, &mut *pn.snap, &mut st, pn.star.cast::<SiftAggStarRun>().as_mut(), None)?;
            let sck = sc[k];
            let ep = &raw mut each[k];
            c_try(|| plan_fn(sck, src.router, ep))?;
            rb = rb.max(each[k].ref_bytes);
            nr += each[k].nrefs;
            nsd += each[k].nstaged;
        }
        rb = maxalign(rb);
        pn.plan = CSiftParPlan {
            refs: palloc0((nr.max(1) as usize) * rb)?.cast(),
            ref_bytes: rb,
            nrefs: 0,
            _pad0: 0,
            staged_dead: palloc((nsd.max(1) as usize) * 8)?.cast(),
            nstaged: 0,
            _pad1: 0,
            cdview: ptr::null_mut(),
            cdview_bytes: 0,
        };
        pn.staged_start = palloc((ns + 1) * 8)?.cast();
        let staged = opt_slice_mut(pn.staged_start, ns + 1);
        let mut gr = 0u64;
        for k in 0..ns {
            staged[k] = u64::from(pn.plan.nstaged);
            for i in 0..each[k].nrefs {
                let off = (pn.plan.nrefs as usize) * rb;
                let dst_b = &mut opt_slice_mut(pn.plan.refs.cast::<u8>(), off + rb)[off..off + rb];
                pn.plan.nrefs += 1;
                dst_b[..each[k].ref_bytes]
                    .copy_from_slice(opt_slice(ptr::from_ref(plan_ref(&each[k], i)).cast::<u8>(), each[k].ref_bytes));
                let dst = &mut *dst_b.as_mut_ptr().cast::<CSiftParPartHdr>();
                dst.child_idx = k as u16;
                gr += u64::from(dst.ngranules);
            }
            if each[k].nstaged != 0 {
                let off = pn.plan.nstaged as usize;
                let cnt = each[k].nstaged as usize;
                opt_slice_mut(pn.plan.staged_dead, off + cnt)[off..off + cnt]
                    .copy_from_slice(opt_slice(each[k].staged_dead, cnt));
            }
            pn.plan.nstaged += each[k].nstaged;
            if !each[k].staged_dead.is_null() {
                c_try(|| pfree(each[k].staged_dead.cast()))?;
            }
            c_try(|| pfree(each[k].refs.cast()))?;
            let end_fn = sift_pg_base::guard::require_cb(sift_agg_src_par(&sources[k])?.end, "end")?;
            let sck = sc[k];
            c_try(|| end_fn(sck))?;
        }
        staged[ns] = u64::from(pn.plan.nstaged);
        Ok(gr)
    }
}
pub fn sift_agg_par_node_list_units(pn: &mut CSiftAggParNode) -> u64 {
    unsafe {
        pwt_pg_entry(|| {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pn.mcx);
            list_units(pn)
        })
    }
}
fn estimate_shape(
    pn: &mut CSiftAggParNode,
    pcxt: &mut sift_pg_base::sys::pg::ParallelContext,
    lkb: usize,
) -> Result<usize, SiftError> {
    let pcxt: *mut sift_pg_base::sys::pg::ParallelContext = pcxt;
    unsafe {
        let sp = &*pn.spec;
        let ldr = sift_agg_par_leader_bytes(pn);
        let pinfo = fast_workers(&*pcxt.cast());
        let nw = pinfo[0] as i32;
        if sp.rows || pn.alone {
            pn.shape = CSiftAggParShape {
                strategy: SAGG_P_ROWS,
                nworkers: if pn.alone { 0 } else { nw },
                n_parts: pn.plan.nrefs,
                _pad0: 0,
                part_ref_bytes: pn.plan.ref_bytes,
                n_children: pn.nsources as u32,
                n_staged_dead: pn.plan.nstaged,
                lookup_bytes: lkb,
                leader_bytes: ldr,
                mem_budget: sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM) as u64,
                ..Default::default()
            };
            if !pn.alone && sift_agg_par_admit_fits(&pn.shape, pn.plan_window) {
                return c_try(|| sift_agg_par_admit((&raw mut pn.shape).cast(), pn.plan_window));
            }
            pn.alone = true;
            pn.shape.nworkers = 0;
            pn.shape.consumers = 0;
            pn.shape.max_chunks = 0;
            return Ok(sift_agg_par_dsm_size((&raw const pn.shape).cast()));
        }
        let st = sp.par_strategy as u32;
        let rn = sift_agg_par_radix_parts(st, nw);
        let np = (nw + i32::from(parallel_leader_participation)).max(1);
        let mut rows = 0.0f64;
        let gr_rows = f64::from(sift_f2_granule_rows());
        for i in 0..pn.plan.nrefs {
            rows += f64::from(plan_ref(&pn.plan, i).ngranules) * gr_rows;
        }
        let bgt = sift_rs_par_chunk_budget(
            rows,
            f64::from(sp.groups_est),
            np,
            rn,
            sp.calls.count(),
            sp.keys.count(),
            sift_agg_par_count_distinct(pn.spec.cast()),
            sift_agg_par_dist_lean(&*pn.spec),
            size_of::<CSiftAggRecHdr>(),
            size_of::<CSiftAggDistRec>(),
            size_of::<Acc>(),
            get_hash_memory_limit() as u64,
        );
        pn.shape = CSiftAggParShape {
            n_parts: pn.plan.nrefs,
            part_ref_bytes: pn.plan.ref_bytes,
            n_children: pn.nsources as u32,
            n_staged_dead: pn.plan.nstaged,
            lookup_bytes: lkb,
            ..par_shape(&*pn.spec, st, nw, bgt)
        };
        pn.shape.leader_bytes = ldr;
        if !sift_agg_par_admit_fits(&pn.shape, pn.plan_window) {
            pn.alone = true;
            pn.shape = CSiftAggParShape {
                strategy: SAGG_P_ROWS,
                n_parts: pn.plan.nrefs,
                part_ref_bytes: pn.plan.ref_bytes,
                n_children: pn.nsources as u32,
                n_staged_dead: pn.plan.nstaged,
                lookup_bytes: lkb,
                leader_bytes: ldr,
                mem_budget: sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM) as u64,
                ..Default::default()
            };
            return Ok(sift_agg_par_dsm_size((&raw const pn.shape).cast()));
        }
        c_try(|| sift_agg_par_admit((&raw mut pn.shape).cast(), pn.plan_window))
    }
}
pub fn sift_agg_par_node_estimate_planned(
    pn: &mut CSiftAggParNode,
    pcxt: &mut sift_pg_base::sys::pg::ParallelContext,
) -> usize {
    pwt_pg_entry(|| estimate_shape(pn, pcxt, 0))
}
pub unsafe extern "C" fn sift_agg_par_node_estimate(pn: *mut CSiftAggParNode, pcxt: *mut ParallelContext) -> usize {
    unsafe {
        pwt_pg_entry(|| {
            let pn = &mut *pn;
            let lkb = {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pn.mcx);
                let lkb = if !pn.star.is_null() && !pn.force_alone { lookup_read(pn)? } else { 0 };
                let cls = if (*pn.spec).rows { SIFT_BUDGET_WORK_MEM } else { SIFT_BUDGET_HASH_MEM };
                let raw = sift_mem_raw_bytes(cls);
                if !pn.alone
                    && pn.plan_window != 0
                    && !sift_mem_fits(raw, sift_agg_par_leader_bytes(pn), pn.plan_window)
                {
                    pn.alone = true;
                }
                if !pn.alone {
                    let _ = list_units(pn)?;
                }
                lkb
            };
            estimate_shape(pn, &mut *pcxt.cast(), lkb)
        })
    }
}
pub fn granules_of(pn: &CSiftAggParNode) -> Vec<u32> {
    let n = pn.plan.nrefs as usize;
    let mut g = Vec::with_capacity(n.max(1));
    for i in 0..n {
        g.push(plan_ref(&pn.plan, i as u32).ngranules);
    }
    if g.is_empty() {
        g.push(0);
    }
    g
}
pub fn units_share(pn: &CSiftAggParNode, h: ParHdr<'_>) -> bool {
    unsafe {
        if pn.alone {
            return true;
        }
        if pn.plan.nrefs > pn.shape.n_parts
            || pn.plan.ref_bytes > h.part_ref_bytes
            || pn.plan.nstaged > pn.shape.n_staged_dead
        {
            return false;
        }
        for i in 0..pn.plan.nrefs {
            let dst = h.part_ref(i);
            let src = ptr::from_ref(plan_ref(&pn.plan, i)).cast::<u8>();
            sift_pg_base::guard::copy_opt(src, dst, pn.plan.ref_bytes);
        }
        let ns = pn.nsources as usize;
        let ndead = pn.plan.nstaged as usize;
        let ss = opt_slice_mut(h.staged_starts(), ns + 1 + ndead);
        ss[..ns + 1].copy_from_slice(opt_slice(pn.staged_start, ns + 1));
        if ndead != 0 {
            ss[ns + 1..][..ndead].copy_from_slice(opt_slice(pn.plan.staged_dead, ndead));
        }
        h.streamed.store(pn.streams, Ordering::Relaxed);
        h.n_parts.store(pn.plan.nrefs, Ordering::Relaxed);
        h.n_staged_dead.store(pn.plan.nstaged, Ordering::Relaxed);
        true
    }
}
pub fn rebal_morsels(pn: &CSiftAggParNode, h: ParHdr<'_>) -> Result<(), SiftError> {
    let q = h.morsels();
    if pn.alone || q.n_lanes() <= 1 || q.total() == 0 {
        return Ok(());
    }
    if h.streamed.load(Ordering::Relaxed) {
        return par_stream_rebalance(h, q);
    }
    let mut tw = 0u64;
    for i in 0..pn.plan.nrefs {
        let r = plan_ref(&pn.plan, i);
        if r.ngranules != 0 {
            tw += if r.est_work != 0 { r.est_work } else { u64::from(r.ngranules) };
        }
    }
    if tw == 0 {
        return Ok(());
    }
    let mut pl = MorselLanePlan::new(q.n_lanes() as usize, q.total(), tw);
    for i in 0..pn.plan.nrefs {
        let r = plan_ref(&pn.plan, i);
        pl.add(r.ngranules, r.est_work);
    }
    q.set_lanes(pl.finish());
    Ok(())
}
pub use crate::par::node_exec::*;
