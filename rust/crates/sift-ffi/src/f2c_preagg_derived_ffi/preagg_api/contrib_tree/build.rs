//! Split submodule of `contrib_tree`.

use super::*;

unsafe fn tree_out_push(out: *mut CContribTreeOut, rec: *const SiftDerivedRecord, carried: bool) {
    // SAFETY: `out` and `rec` are valid.
    unsafe {
        if (*out).nnodes == (*out).cap {
            let max_nodes = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as c_int;
            let ncap = ((*out).cap * 2).max(16).min(max_nodes);
            (*out).cap = ncap;
            (*out).nodes = sift_host_preagg_repalloc(
                (*out).nodes.cast(),
                (ncap as usize) * size_of::<SiftDerivedRecord>(),
            )
            .cast();
            (*out).carried = sift_host_preagg_repalloc((*out).carried.cast(), ncap as usize).cast();
        }
        let idx = (*out).nnodes as usize;
        (*out).nodes.add(idx).write(*rec);
        (*out).carried.add(idx).write(carried);
        (*out).nnodes += 1;
    }
}

unsafe fn prev_node_matches_bucket(
    prev: *const SiftDerivedRecord,
    children: *const ContribNodeRef,
    n: c_int,
) -> bool {
    // SAFETY: `children[..n]` is valid.
    unsafe {
        if prev.is_null() || !is_contrib_node(&*prev) {
            return false;
        }
        let mut src_gens = [0u64; SIFT_CONTRIB_FANOUT];
        let mut derived_gens = [0u64; SIFT_CONTRIB_FANOUT];
        let nu = n as usize;
        for i in 0..nu {
            let ch = &*children.add(i);
            src_gens[i] = ch.rec.link.src_gen;
            derived_gens[i] = ch.rec.link.derived_gen;
        }
        let mut matched = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_contrib_prev_matches(
                contrib_node_nchildren(&*prev),
                (*prev).lookup_stamp[0].lineage,
                (*prev).lookup_stamp[1].lineage,
                (*prev).link.src_dv_gen,
                src_gens.as_ptr(),
                derived_gens.as_ptr(),
                n,
                (*children).src_gen_lo,
                (*children.add(nu - 1)).src_gen_hi,
                &mut matched,
                eb,
            )
        });
        matched
    }
}

#[repr(C)]
struct TreeTryCtx {
    index: *mut c_void,
    si: CContribSpecInfo,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    leaves: *const SiftDerivedRecord,
    nleaves: c_int,
    out: *mut CContribTreeOut,
    outer: *mut c_void,
    tree_guard: [u64; 175],
    ok: bool,
}

unsafe extern "C" fn contrib_tree_try_body(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls inside `PG_TRY`.
    unsafe {
        let c = &mut *arg.cast::<TreeTryCtx>();
        let cx = sift_mem_allocset_create(c.outer, c"sift contrib tree".as_ptr());
        MemoryContextSwitchTo(cx);
        let mut prev_lvl = [ptr::null_mut::<SiftDerivedRecord>(); SIFT_CONTRIB_MAX_LEVELS + 1];
        let mut prev_cnt = [0 as c_int; SIFT_CONTRIB_MAX_LEVELS + 1];
        let mut prev_cap = [0 as c_int; SIFT_CONTRIB_MAX_LEVELS + 1];
        let mut prev_root = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        let mut has_prev_root = false;

        if !c.previous.is_null() {
            let start = sift_derived_lower(c.previous, SIFT_DERIVED_CONTRIB_GEN_BASE);
            let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
            for i in start..(*c.previous).n {
                let r = sift_derived_get(c.previous, i, &mut item);
                let lvl = contrib_node_level(&*r) as usize;
                if !is_contrib_node(&*r) {
                    continue;
                }
                if (*r).link.src_gen == SIFT_DERIVED_GLOBAL_GEN {
                    prev_root = *r;
                    has_prev_root = true;
                    if lvl < 1 || lvl > SIFT_CONTRIB_MAX_LEVELS || prev_cnt[lvl] != 0 {
                        continue;
                    }
                }
                if (1..=SIFT_CONTRIB_MAX_LEVELS).contains(&lvl) {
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

        let mut cur = host_alloc_bytes((c.nleaves as usize) * size_of::<ContribNodeRef>(), true)
            .cast::<ContribNodeRef>();
        for i in 0..(c.nleaves as usize) {
            let lv = *c.leaves.add(i);
            (*cur.add(i)).rec = lv;
            (*cur.add(i)).src_gen_lo = lv.link.src_gen;
            (*cur.add(i)).src_gen_hi = lv.link.src_gen;
            (*cur.add(i)).stream_caps = c.si.summary_flags | SIFT_PSTREAM_ADDITIVE;
        }
        let mut ncur = c.nleaves;

        'levels: for lvl in 1..=SIFT_CONTRIB_MAX_LEVELS {
            let max_buckets = (ncur + (SIFT_CONTRIB_FANOUT as c_int) - 1)
                / (SIFT_CONTRIB_FANOUT as c_int)
                + prev_cnt[lvl]
                + 1;
            let cur_lo = host_alloc_bytes((ncur as usize) * size_of::<u64>(), false).cast::<u64>();
            let cur_hi = host_alloc_bytes((ncur as usize) * size_of::<u64>(), false).cast::<u64>();
            let prev_hi = if prev_cnt[lvl] > 0 {
                host_alloc_bytes((prev_cnt[lvl] as usize) * size_of::<u64>(), false).cast::<u64>()
            } else {
                ptr::null_mut()
            };
            let buckets = host_alloc_bytes(
                (max_buckets as usize) * size_of::<SiftContribBucketC>(),
                false,
            )
            .cast::<SiftContribBucketC>();
            for i in 0..(ncur as usize) {
                cur_lo.add(i).write((*cur.add(i)).src_gen_lo);
                cur_hi.add(i).write((*cur.add(i)).src_gen_hi);
            }
            for i in 0..(prev_cnt[lvl] as usize) {
                prev_hi
                    .add(i)
                    .write((*prev_lvl[lvl].add(i)).lookup_stamp[1].lineage);
            }
            let mut nbuckets: c_int = 0;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_contrib_plan_buckets(
                    cur_lo,
                    cur_hi,
                    ncur,
                    prev_hi,
                    prev_cnt[lvl],
                    has_prev_root && contrib_node_level(&prev_root) == lvl as u32,
                    buckets,
                    max_buckets,
                    &mut nbuckets,
                    eb,
                )
            });
            let next = host_alloc_bytes(
                (nbuckets.max(1) as usize) * size_of::<ContribNodeRef>(),
                true,
            )
            .cast::<ContribNodeRef>();
            for b in 0..nbuckets {
                let bk = &*buckets.add(b as usize);
                let is_root = nbuckets == 1;
                let children = cur.add(bk.start as usize);
                let nch = bk.len;
                let pm = if bk.prev_idx == -2 {
                    &raw const prev_root
                } else if bk.prev_idx >= 0 {
                    prev_lvl[lvl].add(bk.prev_idx as usize).cast_const()
                } else {
                    ptr::null()
                };
                sift_host_preagg_check_interrupts();
                if prev_node_matches_bucket(pm, children, nch) {
                    let mut kept = *pm;
                    kept.link.src_gen = if is_root {
                        SIFT_DERIVED_GLOBAL_GEN
                    } else {
                        contrib_node_gen(lvl as u32, b as u32)
                    };
                    let nb = &mut *next.add(b as usize);
                    nb.rec = kept;
                    nb.src_gen_lo = (*children).src_gen_lo;
                    nb.src_gen_hi = (*children.add((nch - 1) as usize)).src_gen_hi;
                    nb.stream_caps = kept.granule;
                    MemoryContextSwitchTo(c.outer);
                    tree_out_push(c.out, &kept, true);
                    MemoryContextSwitchTo(cx);
                } else {
                    if !build_contrib_node(
                        c.index,
                        &c.si,
                        c.previous,
                        c.build,
                        c.tree_guard.as_mut_ptr().cast(),
                        lvl as u32,
                        b as u32,
                        is_root,
                        children,
                        nch,
                        pm,
                        next.add(b as usize),
                    ) {
                        break 'levels;
                    }
                    MemoryContextSwitchTo(c.outer);
                    tree_out_push(c.out, &(*next.add(b as usize)).rec, false);
                    MemoryContextSwitchTo(cx);
                }
            }
            if nbuckets == 1 {
                c.ok = true;
                break 'levels;
            }
            cur = next;
            ncur = nbuckets;
        }
        MemoryContextSwitchTo(c.outer);
        MemoryContextDelete(cx);
        if c.ok {
            let bguard = super::super::abi::derived_build_guard_ptr(c.build);
            sift_uncommitted_guard_transfer(bguard.cast(), c.tree_guard.as_mut_ptr().cast());
        }
    }
}

unsafe extern "C" fn contrib_tree_try_catch(arg: *mut c_void) {
    // SAFETY: `sift_uncommitted_guard_rethrow` cleans up uncommitted parts before rethrow.
    unsafe {
        let c = &mut *arg.cast::<TreeTryCtx>();
        sift_uncommitted_guard_rethrow(c.tree_guard.as_mut_ptr().cast(), false);
    }
}

/// Builds persistent CoW contribution tree (`sift_preagg_contrib_tree_build`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_contrib_tree_build(
    index: *mut c_void,
    spec: *const c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    leaves: *const SiftDerivedRecord,
    nleaves: c_int,
    out: *mut CContribTreeOut,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_GLOBAL_MERGE,
    );
    // SAFETY: zero live `Drop` locals across PG_TRY/PG calls.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        if nleaves <= 1 {
            return false;
        }
        let cspec = spec.cast::<super::super::abi::CPreaggIndexSpec>();
        let si = CContribSpecInfo {
            ncols: (*cspec).plan.ncols,
            ncubes: (*cspec).plan.ncubes,
            cube0_nmeasures: c_int::from((*cspec).plan.cube[0].nmeasures),
            _pad0: 0,
            summary_flags: (*cspec).stream_caps.summary_flags,
            _pad1: 0,
            meas_flags: (*cspec).stream_caps.meas_flags.as_ptr(),
            dict_leaves: (*cspec).dict_leaves,
            image_leaves: (*cspec).image_leaves,
        };
        let mut ctx = TreeTryCtx {
            index,
            si,
            previous,
            build,
            leaves,
            nleaves,
            out,
            outer: sift_f2c_current_mem_ctx().cast::<c_void>(),
            tree_guard: [0u64; 175],
            ok: false,
        };
        sift_uncommitted_guard_init(ctx.tree_guard.as_mut_ptr().cast(), index);
        sift_host_derived_run_with_try(
            contrib_tree_try_body,
            contrib_tree_try_catch,
            (&raw mut ctx).cast(),
        );
        if !ctx.ok {
            sift_uncommitted_guard_finish(ctx.tree_guard.as_mut_ptr().cast(), false);
            if !(*out).nodes.is_null() {
                sift_host_free((*out).nodes.cast());
            }
            if !(*out).carried.is_null() {
                sift_host_free((*out).carried.cast());
            }
            ptr::write_bytes(out, 0, 1);
        }
        ctx.ok
    }
}

/// Checks whether `r` can be merged into a global rollup (`sift_preagg_record_mergeable`).
///
/// # Safety
/// `r` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_record_mergeable(r: *const SiftDerivedRecord) -> bool {
    if r.is_null() {
        return false;
    }
    let mut ok = false;
    // SAFETY: `r` is non-null.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_record_mergeable((*r).link.derived_gen, (*r).link.flags, &mut ok, eb)
        });
    }
    ok
}

/// Marks or clears `SIFT_DERIVED_GLOBAL_MEMBER` across `build` (`sift_preagg_mark_global_members`).
///
/// # Safety
/// `build` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_mark_global_members(
    build: *mut SiftDerivedBuildPrefix,
    mark_members: bool,
    skip_synthetic: bool,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_MARK_GLOBAL_MEMBERS,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let current = &raw mut (*build).ledger;
        let out = (*current).output.cast::<CDerivedOutput>();
        let updated = if !out.is_null() {
            sift_spool_budget(((*build).budget / 16) as usize)
        } else {
            ptr::null_mut()
        };
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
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
            sift_spool_close((*out).records);
            (*out).records = updated;
        }
    }
}

/// Builds and appends contribution tree nodes for global preagg (`sift_preagg_contrib_tree_finish`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_contrib_tree_finish(
    index: *mut c_void,
    spec: *const c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CONTRIB_TREE_FINISH,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let current = &raw mut (*build).ledger;
        let leaves = host_alloc_bytes(
            ((*current).n.max(1) as usize) * size_of::<SiftDerivedRecord>(),
            false,
        )
        .cast::<SiftDerivedRecord>();
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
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
            let mut tree = MaybeUninit::<CContribTreeOut>::zeroed().assume_init();
            if sift_preagg_contrib_tree_build(
                index, spec, previous, build, leaves, nleaves, &mut tree,
            ) {
                sift_preagg_mark_global_members(build, true, true);
                for i in 0..(tree.nnodes as usize) {
                    if *tree.carried.add(i) {
                        sift_derived_append_carried(build.cast(), tree.nodes.add(i));
                    } else {
                        sift_derived_append(build.cast(), tree.nodes.add(i));
                    }
                }
                let out = (*current).output.cast::<CDerivedOutput>();
                if !out.is_null() {
                    sift_spool_rewind((*out).records);
                }
                done = true;
            } else {
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.contrib_tree_fallbacks += 1;
                }
            }
        }
        sift_host_free(leaves.cast());
        done
    }
}
