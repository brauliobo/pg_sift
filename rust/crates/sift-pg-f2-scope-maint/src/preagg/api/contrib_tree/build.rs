use super::*;
use sift_f2_preagg::contrib_tree::{ContribLevelBuckets, PriorNode, prev_node_matches_bucket, record_mergeable};
use sift_pg_base::guard::opt_slice;
unsafe fn tree_out_push(out: *mut CContribTreeOut, rec: &SiftDerivedRecord, carried: bool) {
    unsafe {
        let out = &mut *out;
        if out.nnodes == out.cap {
            let max_nodes = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as i32;
            let ncap = (out.cap * 2).max(16).min(max_nodes);
            out.cap = ncap;
            out.nodes =
                sift_host_preagg_repalloc(out.nodes.cast(), (ncap as usize) * size_of::<SiftDerivedRecord>()).cast();
            out.carried = sift_host_preagg_repalloc(out.carried.cast(), ncap as usize).cast();
        }
        let idx = out.nnodes as usize;
        out.nodes.add(idx).write(*rec);
        out.carried.add(idx).write(carried);
        out.nnodes += 1;
    }
}
fn is_current(prev: &SiftDerivedRecord, nodes: &[ContribNodeRef]) -> bool {
    let [lo, hi] = [prev.lookup_stamp[0].lineage, prev.lookup_stamp[1].lineage];
    let children = &node_children(nodes)[..nodes.len()];
    is_contrib_node(prev)
        && prev_node_matches_bucket(contrib_node_nchildren(prev), lo, hi, prev.link.src_dv_gen, children)
}
#[allow(clippy::too_many_arguments)]
unsafe fn contrib_tree_try_body(
    index: *mut sift_abi::HostRel,
    si: &CContribSpecInfo,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    leaves: *const SiftDerivedRecord,
    nleaves: c_int,
    out: *mut CContribTreeOut,
    outer: *mut sift_abi::HostMemCtx,
    tree_guard: &mut [u64; 175],
    ok: &mut bool,
) {
    unsafe {
        let cx = sift_mem_allocset_create(outer, c"sift contrib tree".as_ptr());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut prev_lvl = [ptr::null_mut::<SiftDerivedRecord>(); CONTRIB_TREE_LEVELS + 1];
        let mut prev_cnt = [0; CONTRIB_TREE_LEVELS + 1];
        let mut prev_cap = [0; CONTRIB_TREE_LEVELS + 1];
        let mut prev_root = SiftDerivedRecord::default();
        let mut has_prev_root = false;
        if !previous.is_null() {
            let start = sift_derived_lower(previous, SIFT_DERIVED_CONTRIB_GEN_BASE);
            let mut item = SiftDerivedRecord::default();
            for i in start..(*previous).n {
                let r = sift_derived_get(previous, i, &mut item);
                let lvl = contrib_node_level(&*r) as usize;
                if !is_contrib_node(&*r) {
                    continue;
                }
                if (*r).link.src_gen == SIFT_DERIVED_GLOBAL_GEN {
                    prev_root = *r;
                    has_prev_root = true;
                    if lvl < 1 || lvl > CONTRIB_TREE_LEVELS || prev_cnt[lvl] != 0 {
                        continue;
                    }
                }
                if (1..=CONTRIB_TREE_LEVELS).contains(&lvl) {
                    if prev_cnt[lvl] == prev_cap[lvl] {
                        prev_cap[lvl] = (prev_cap[lvl] * 2).max(16);
                        prev_lvl[lvl] = sift_host_preagg_repalloc(
                            prev_lvl[lvl].cast(),
                            (prev_cap[lvl] as usize) * size_of::<SiftDerivedRecord>(),
                        )
                        .cast();
                    }
                    prev_lvl[lvl].add(prev_cnt[lvl] as usize).write(*r);
                    prev_cnt[lvl] += 1;
                }
            }
        }
        let mut cur = host_alloc_array::<ContribNodeRef>(nleaves as usize, false);
        for (i, &lv) in opt_slice(leaves, nleaves.max(0) as usize).iter().enumerate() {
            let stream_caps = si.summary_flags | SIFT_PSTREAM_ADDITIVE;
            let src_gens = (lv.link.src_gen, lv.link.src_gen);
            cur.add(i).write(ContribNodeRef::new(lv, src_gens, stream_caps, Default::default()));
        }
        let mut ncur = nleaves;
        'levels: for lvl in 1..=CONTRIB_TREE_LEVELS {
            let nodes = opt_slice(cur, ncur as usize);
            let bounds = host_alloc_array::<(u64, u64)>(nodes.len(), false);
            for (i, node) in nodes.iter().enumerate() {
                bounds.add(i).write((node.child.src_gen_lo, node.child.src_gen_hi));
            }
            let prior = opt_slice(prev_lvl[lvl].cast_const(), prev_cnt[lvl] as usize);
            let prior_hi = host_alloc_array::<u64>(prior.len(), false);
            for (i, rec) in prior.iter().enumerate() {
                prior_hi.add(i).write(rec.lookup_stamp[1].lineage);
            }
            let buckets = ContribLevelBuckets::new(
                opt_slice(bounds, nodes.len()),
                opt_slice(prior_hi, prior.len()),
                has_prev_root && contrib_node_level(&prev_root) == lvl as u32,
            );
            let nbuckets = buckets.clone().count();
            let is_root = nbuckets == 1;
            let next = host_alloc_array::<ContribNodeRef>(nbuckets, false);
            for (b, bucket) in buckets.enumerate() {
                let children = &nodes[bucket.start..bucket.start + bucket.len];
                let pm = match bucket.prior {
                    PriorNode::None => None,
                    PriorNode::Root => Some(&prev_root),
                    PriorNode::At(i) => Some(&prior[i]),
                };
                sift_host_preagg_check_interrupts();
                let kept = pm.filter(|prev| is_current(prev, children));
                let node = if let Some(kept) = kept {
                    let mut rec = *kept;
                    rec.link.src_gen =
                        if is_root { SIFT_DERIVED_GLOBAL_GEN } else { contrib_node_gen(lvl as u32, b as u32) };
                    ContribNodeRef::new(rec, source_range(children), rec.granule, Default::default())
                } else {
                    let (guard, prev) = (tree_guard.as_mut_ptr().cast(), pm.map_or(ptr::null(), ptr::from_ref));
                    let (level, ordinal) = (lvl as u32, b as u32);
                    let built =
                        build_contrib_node(index, si, previous, build, guard, level, ordinal, is_root, children, prev);
                    let Some(node) = built else { break 'levels };
                    node
                };
                next.add(b).write(node);
                let _outer = sift_pg_base::pg::PgMcxtGuard::switch(outer.cast());
                tree_out_push(out, &node.rec, kept.is_some());
            }
            if is_root {
                *ok = true;
                break 'levels;
            }
            cur = next;
            ncur = nbuckets as c_int;
        }
        drop(_mcxt);
        MemoryContextDelete(cx.cast());
        if *ok {
            let bguard = super::super::abi::derived_build_guard_ptr(build);
            sift_uncommitted_guard_transfer(bguard, tree_guard.as_mut_ptr().cast());
        }
    }
}
pub(crate) unsafe fn sift_preagg_contrib_tree_build(
    index: *mut sift_abi::HostRel,
    spec: *const super::super::abi::CPreaggIndexSpec,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    leaves: *const SiftDerivedRecord,
    nleaves: c_int,
    out: &mut CContribTreeOut,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_GLOBAL_MERGE);
    unsafe {
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        if nleaves <= 1 {
            return false;
        }
        let cspec = &*spec;
        let si = CContribSpecInfo {
            ncols: cspec.plan.ncols,
            ncubes: cspec.plan.ncubes,
            cube0_nmeasures: c_int::from(cspec.plan.cube[0].nmeasures),
            _pad0: 0,
            summary_flags: cspec.stream_caps.summary_flags,
            _pad1: 0,
            meas_flags: &raw const cspec.stream_caps.meas_flags,
            dict_leaves: cspec.dict_leaves.cast(),
            image_leaves: cspec.image_leaves.cast(),
        };
        let outer = sift_f2c_current_mem_ctx();
        let out_ptr: *mut CContribTreeOut = out;
        let mut state = ([0u64; 175], false);
        sift_uncommitted_guard_init(state.0.as_mut_ptr().cast(), index);
        run_with_try_with(
            &mut state,
            |(tree_guard, ok)| {
                contrib_tree_try_body(index, &si, previous, build, leaves, nleaves, out_ptr, outer, tree_guard, ok);
            },
            |(tree_guard, _)| {
                sift_uncommitted_guard_rethrow(tree_guard.as_mut_ptr().cast(), false);
            },
        );
        // Keep state.0 in place: CSiftUncommittedGuard holds self-pointers to its inline buffers.
        if !state.1 {
            sift_uncommitted_guard_finish(state.0.as_mut_ptr().cast(), false);
            sift_pg_base::guard::free_opt((*out).nodes);
            sift_pg_base::guard::free_opt((*out).carried);
            *out = sift_pg_base::zero::FromZeros::new_zeroed();
        }
        state.1
    }
}
pub(crate) unsafe fn sift_preagg_record_mergeable(r: *const SiftDerivedRecord) -> bool {
    if r.is_null() {
        return false;
    }
    let link = unsafe { &(*r).link };
    record_mergeable(link.derived_gen, link.flags)
}
pub(crate) unsafe fn sift_preagg_mark_global_members(
    build: *mut SiftDerivedBuildPrefix,
    mark_members: bool,
    skip_synthetic: bool,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_MARK_GLOBAL_MEMBERS);
    unsafe {
        let build = &mut *build;
        let current = &raw mut build.ledger;
        let out = (*current).output.cast::<CDerivedOutput>();
        let updated = if !out.is_null() { sift_spool_budget((build.budget / 16) as usize) } else { ptr::null_mut() };
        let mut item = SiftDerivedRecord::default();
        for i in 0..(*current).n {
            let r = sift_derived_get(current, i, &mut item);
            (*r).link.flags &= !SIFT_DERIVED_GLOBAL_MEMBER;
            if mark_members
                && (!skip_synthetic || !is_synthetic_gen((*r).link.src_gen))
                && sift_preagg_record_mergeable(r)
            {
                (*r).link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
            }
            if !updated.is_null() {
                sift_spool_write(updated, r.cast(), size_of::<SiftDerivedRecord>());
            } else {
                (*current).records.add(i as usize).write(*r);
            }
        }
        if !updated.is_null() {
            let out = &mut *out;
            sift_spool_close(out.records.cast());
            out.records = updated.cast();
        }
    }
}
pub(crate) unsafe fn sift_preagg_contrib_tree_finish(
    index: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CONTRIB_TREE_FINISH);
    unsafe {
        let current = &raw mut (*build).ledger;
        let leaves = host_alloc_bytes(((*current).n.max(1) as usize) * size_of::<SiftDerivedRecord>(), false)
            .cast::<SiftDerivedRecord>();
        let mut item = SiftDerivedRecord::default();
        let mut nleaves: c_int = 0;
        let mut done = false;
        for i in 0..(*current).n {
            let r = sift_derived_get(current, i, &mut item);
            if !is_synthetic_gen((*r).link.src_gen) && sift_preagg_record_mergeable(r) {
                leaves.add(nleaves as usize).write(*r);
                nleaves += 1;
            }
        }
        if nleaves > 1 {
            let mut tree = CContribTreeOut::default();
            if sift_preagg_contrib_tree_build(index, spec.cast(), previous, build, leaves, nleaves, &mut tree) {
                sift_preagg_mark_global_members(build, true, true);
                let carried_s = sift_pg_base::guard::opt_slice(tree.carried, tree.nnodes as usize);
                for i in 0..(tree.nnodes as usize) {
                    if carried_s[i] {
                        sift_derived_append_carried(build.cast(), tree.nodes.add(i));
                    } else {
                        sift_derived_append(build.cast(), tree.nodes.add(i));
                    }
                }
                let out = (*current).output.cast::<CDerivedOutput>();
                if !out.is_null() {
                    sift_spool_rewind((*out).records.cast());
                }
                done = true;
            } else {
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.contrib_tree_fallbacks += 1;
                }
            }
        }
        sift_host_free(leaves);
        done
    }
}
