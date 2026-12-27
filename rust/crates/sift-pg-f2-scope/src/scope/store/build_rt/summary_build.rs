use super::*;
use crate::f2::scope::store::common::mcxt_create_switch;

pub(super) unsafe fn build_summary_parts(
    storage: &CScopeStorageFull,
    scan: &mut CScopeCursor,
    cfg: &mut CScopeCfgFull,
    par: *mut CF2ScopePar,
    keep_pairs: bool,
    flags: u32,
    summary: *mut SiftPartDesc,
    envelope: *mut CMemTracker,
) -> CSiftManifestScopeRef {
    let rel = storage.summaries;
    let store = scan.store.cast::<CF2Store>();
    let pm = scan.pm.cast::<SiftScopePairMapC>();
    let mut maps: CScopeMapMeasures = unsafe { core::mem::zeroed() };
    let mut lists: CSiftScopeListMeasures = unsafe { core::mem::zeroed() };
    let mut spec: CScopeBuildSpec = unsafe { core::mem::zeroed() };
    let mut dim_plan: CScopeDimPlan = unsafe { core::mem::zeroed() };
    let mut out = [0u64; 185];
    let started = sift_pg_w6a_maint_step_bytes();
    if !unsafe { sift_f2s_reserve_publication(core::ptr::from_ref(storage).cast(), started) } {
        unsafe { sift_f2s_cursor_close(core::ptr::from_mut(scan).cast()) };
        return unsafe { core::mem::zeroed() };
    }
    let frontier_in = unsafe { (*scan.input).frontier };
    if !frontier_in.is_null() {
        let mut fscan: CScopeCursor = unsafe { core::mem::zeroed() };
        fscan.input = frontier_in.cast_mut();
        fscan.rel = scan.rel;
        fscan.heap = scan.heap;
        fscan.store = scan.store;
        fscan.cfg = core::ptr::from_mut(cfg).cast();
        fscan.snap = scan.snap;
        fscan.pm = scan.pm;
        unsafe {
            let cur = sift_host_current_mcxt();
            pg_rs_call(rel.cast(), |eb| {
                sift_pg_mcxt_create(
                    cur,
                    c"sift scope frontier shape".as_ptr(),
                    false,
                    &mut fscan.cx,
                    eb,
                )
            });
            sift_f2s_maps_infer(
                (&raw mut fscan).cast(),
                core::ptr::from_mut(cfg).cast(),
                (&raw mut maps).cast(),
            );
            sift_f2s_cursor_close((&raw mut fscan).cast());
            pg_rs_call(rel.cast(), |eb| sift_host_pg_mcxt_delete(fscan.cx, eb));
        }
    } else if par.is_null()
        || !unsafe { sift_f2s_maps_possible(store.cast(), core::ptr::from_ref(cfg).cast()) }
        || !unsafe { sift_f2s_par_maps(par, store, cfg, &mut maps) }
    {
        unsafe {
            sift_f2s_maps_infer(
                core::ptr::from_mut(scan).cast(),
                core::ptr::from_mut(cfg).cast(),
                (&raw mut maps).cast(),
            )
        };
    }
    if sift_pg_w6a_maint_step_lock_waiter() {
        unsafe { sift_f2s_cursor_close(core::ptr::from_mut(scan).cast()) };
        return unsafe { core::mem::zeroed() };
    }
    unsafe {
        sift_f2s_lists_infer(scan as *mut CScopeCursor, cfg, &raw mut lists);
        sift_f2s_spec_init(
            sift_scope_am_owner(storage).cast(),
            store,
            cfg,
            scan.snap,
            0,
            &mut spec,
        );
    }
    spec.flags |= flags
        | if !cfg.mem.is_null() {
            SIFT_SMETA_CODED_MEM
        } else {
            0
        };
    spec.envelope = envelope.cast();
    unsafe { infer_shapes(scan, &spec) };
    #[cfg(feature = "testing")]
    if cfg.report_progress {
        super::super::pg_leaf::debug1_str(&format!(
            "scope summary shapes parts={} windows={} max={} peak={} dir={} zones={} dimensions={}",
            scan.opened,
            scan.windows,
            scan.max_window,
            scan.peak,
            scan.directory_bytes,
            scan.zone_bytes,
            scan.dim_zones
        ));
    }
    let shapes = CF2sShapes {
        arg: core::ptr::from_mut(scan).cast(),
        direct: Some(parts_direct),
        shape: Some(parts_shape),
    };
    let cl = if spec.row_filter {
        0
    } else {
        unsafe { f2s_clustering(scan, pm) }
    };
    let excl_leaf = unsafe { sift_f2s_decide(&shapes, cfg, store, cl, &mut spec) };
    unsafe {
        sift_f2s_dims_infer(
            scan as *mut CScopeCursor,
            cfg,
            &raw mut spec,
            (&raw mut dim_plan).cast(),
        )
    };
    if unsafe { use_l1_meas_only(rel.cast(), &spec.shape) } {
        spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
    }
    unsafe { sift_f2s_cursor_close(core::ptr::from_mut(scan).cast()) };
    spec.nrows = unsafe { (*scan.input).rows };
    spec.source = (&raw const scan.source).cast();
    #[cfg(feature = "testing")]
    if cfg.report_progress {
        use super::super::pg_leaf::{debug1_str, sift_pg_mcxt_allocated};
        use sift_pg_agg_abi::externs::GetMemoryChunkSpace;
        unsafe {
            let pid = sift_pg_base::pg::externs::MyProcPid;
            let input = GetMemoryChunkSpace(scan.input.cast());
            let leader = input + sift_pg_mcxt_allocated(sift_host_current_mcxt()) as usize;
            let retained = input
                + GetMemoryChunkSpace(scan.stats.cast())
                + sift_pg_mcxt_allocated(scan.cx) as usize;
            debug1_str(&format!("scope summary samples={}", scan.samples));
            debug1_str(&format!(
                "scope inference pid={pid} leader={leader} retained={retained}"
            ));
        }
    }
    unsafe {
        sift_pg_w6b_progress_build_phase(c"scan".as_ptr(), spec.nrows);
        if cfg.report_progress {
            sift_pg_w6b_scan_progress((*scan.input).pages, spec.nrows);
        }
    }
    if sift_pg_w6a_maint_step_lock_waiter() {
        return unsafe { core::mem::zeroed() };
    }
    let mut rbudget: CScopeRefreshBudget = unsafe { core::mem::zeroed() };
    let mut output: SiftScopeWriteC = unsafe { core::mem::zeroed() };
    output.append = sift_f2s_obj_append as *const c_void;
    output.arg = out.as_mut_ptr().cast();
    output.borrow = copy_handoff as *const c_void;
    unsafe {
        let cur = sift_host_current_mcxt();
        sift_f2s_refresh_budget_init(
            (&raw mut rbudget).cast(),
            cur,
            spec.mem_budget,
            (&raw mut spec).cast(),
        );
        sift_f2s_refresh_budget_attach((&raw mut rbudget).cast(), out.as_mut_ptr().cast());
    }
    spec.output = &mut output;
    let parallel = !par.is_null()
        && unsafe {
            sift_f2s_par_build(
                par,
                cfg,
                i32::from(excl_leaf),
                &spec,
                &dim_plan,
                ptr::null_mut(),
            )
        };
    if sift_pg_w6a_maint_step_lock_waiter() {
        unsafe { sift_f2s_obj_close(out.as_mut_ptr().cast()) };
        return unsafe { core::mem::zeroed() };
    }
    if parallel {
        unsafe { sift_pg_w6b_scope_note(c"parallel".as_ptr(), false) };
    } else {
        unsafe {
            build_serial(scan, i32::from(excl_leaf), &spec, &dim_plan);
            sift_pg_w6b_scope_note(c"build".as_ptr(), true);
        }
    }
    if sift_pg_w6a_maint_step_lock_waiter() {
        unsafe { sift_f2s_obj_close(out.as_mut_ptr().cast()) };
        return unsafe { core::mem::zeroed() };
    }
    with_refreshes(|r| r.reread_granules += i64::from(unsafe { (*scan.input).granules }));
    unsafe { sift_pg_w6b_progress_build_phase(c"write".as_ptr(), 1) };
    let built_ref = unsafe {
        sift_f2s_write_object(
            core::ptr::from_ref(storage).cast(),
            cfg.ord,
            out.as_mut_ptr().cast(),
            0,
            (*pm).nkeys,
            spec.flags,
            ptr::null_mut(),
            ptr::null(),
            keep_pairs,
            summary.cast(),
            started,
        )
    };
    unsafe {
        sift_pg_w6b_progress_build_count(1, 1);
        if parallel && cfg.report_progress {
            sift_pg_w6b_progress_incr_part_done(scan.heap);
        }
    }
    built_ref
}

pub(super) unsafe fn build_storage_summary(
    storage: &CScopeStorageFull,
    heap: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    cfg: &mut CScopeCfgFull,
    mr: *const CManifestRead,
    mut pairs: *mut SiftScopePairMapC,
    snap: *mut sift_abi::HostSnap,
    keep_pairs: bool,
    flags: u32,
    summary: *mut SiftPartDesc,
) -> CSiftManifestScopeRef {
    let owner = unsafe { sift_scope_am_owner(storage) };
    let mut scan: CScopeCursor = unsafe { core::mem::zeroed() };
    scan.rel = storage.base.cast();
    scan.heap = heap;
    scan.store = store.cast();
    scan.cfg = core::ptr::from_mut(cfg).cast();
    scan.snap = snap;
    let mut envelope: CMemTracker = unsafe { core::mem::zeroed() };
    let load_pairs = pairs.is_null();
    unsafe {
        let cur = sift_host_current_mcxt();
        pg_rs_call(storage.base.cast(), |eb| {
            sift_pg_mcxt_create(
                cur,
                c"sift scope scan part".as_ptr(),
                false,
                &mut scan.cx,
                eb,
            )
        });
        sift_pg_w6b_mem_init_sub(
            &mut envelope,
            c"scope_summary".as_ptr(),
            cur,
            sift_f2s_build_mem(cfg),
        );
    }
    if !cfg.explicit_rings {
        cfg.nrings = i32::from(cfg.time_leaf >= 0);
    }
    if load_pairs {
        unsafe {
            cfg.mem = sift_f2s_mem_open(
                heap,
                owner.cast(),
                store.cast(),
                core::ptr::from_ref(cfg).cast(),
                true,
            )
            .cast();
            let km = sift_f2s_key_map(heap, owner.cast(), cfg.spec.cast(), true);
            pairs = sift_f2s_build_pairs(
                heap,
                owner.cast(),
                core::ptr::from_ref(cfg).cast(),
                snap,
                km,
            )
            .cast();
            (*pairs).from_btree &= !keep_pairs && summary.is_null();
            cfg.mem = sift_f2s_mem_open(
                heap,
                owner.cast(),
                store.cast(),
                core::ptr::from_ref(cfg).cast(),
                false,
            )
            .cast();
        }
    }
    scan.pm = pairs.cast();
    if !storage.build.is_null() && !unsafe { (*storage.build).am_state }.is_null() {
        scan.input = unsafe { (*storage.build).am_state }.cast();
    } else {
        unsafe { sift_f2s_capture((&raw mut scan).cast(), mr.cast(), flags) };
    }
    unsafe { sift_f2s_cursor_source((&raw mut scan).cast()) };
    let sort_bytes =
        if unsafe { sift_f2s_maps_possible(store.cast(), core::ptr::from_ref(cfg).cast()) } {
            (unsafe { sift_f2s_build_mem(cfg) } / 8) as usize
        } else {
            0
        };
    let par =
        unsafe { sift_f2s_par_begin(storage, heap, cfg, pairs, scan.input, snap, sort_bytes) };
    let built_ref = unsafe {
        build_summary_parts(
            storage,
            &mut scan,
            cfg,
            par,
            keep_pairs,
            flags,
            summary,
            &mut envelope,
        )
    };
    unsafe {
        sift_f2s_par_end(par);
        if load_pairs {
            spm_free(pairs);
        }
        sift_f2s_cursor_close((&raw mut scan).cast());
        pg_rs_call(storage.base.cast(), |eb| {
            sift_host_pg_mcxt_delete(scan.cx, eb)
        });
        sift_pg_w6b_mem_end(&mut envelope);
    }
    built_ref
}

/// Replaces `sift_scope_storage_build` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_scope_storage_build(
    storage_ptr: *const CScopeStorageFull,
    fact: *mut c_void,
    store: *mut CF2Store,
    base: &CScopeCfgFull,
    parts: &CManifestRead,
    pairs: *mut SiftScopePairMapC,
    snap: *mut sift_abi::HostSnap,
    summary: *mut SiftPartDesc,
) -> CSiftManifestScopeRef {
    let storage = unsafe { &*storage_ptr };
    let (cx, old) =
        unsafe { mcxt_create_switch(storage.summaries.cast(), c"sift scope summary", false) };
    let mut mem: CMemTracker = unsafe { core::mem::zeroed() };
    let mut cfg: CScopeCfgFull = unsafe { ptr::read(base) };
    let prog = !sift_pg_w6b_progress_in_build();
    unsafe {
        sift_pg_w6b_mem_init_maint(&mut mem, c"scope_build".as_ptr(), cx.cast());
        if prog {
            sift_pg_w6b_progress_build(storage.summaries.cast(), c"scan".as_ptr());
        }
    }
    let built_ref = unsafe {
        build_storage_summary(
            storage,
            fact.cast(),
            store,
            &mut cfg,
            parts,
            pairs,
            snap,
            false,
            0,
            summary,
        )
    };
    unsafe {
        if prog {
            sift_pg_w6b_progress_build_end();
        }
        let _ = sift_pg_w6b_mem_used(&mut mem);
        sift_pg_w6b_mem_end(&mut mem);
        let _ = sift_pg_mcxt_switch(old);
        sift_pg_w6b_mem_delete_release(cx.cast());
    }
    built_ref
}

/// Replaces `sift_f2s_build_one` (`src/col/f2/scope/build.c`).
pub(crate) unsafe extern "C" fn sift_f2s_build_one(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    // SAFETY: builds summary for `rel` in standard mode.
    unsafe { build_one_summary(heap, rel, store, base, mr, snap, false) }
}

unsafe fn build_one_summary(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
    prebuild: bool,
) -> CSiftManifestScopeRef {
    let storage = CScopeStorageFull {
        base: rel.cast(),
        summaries: rel.cast(),
        summary_gen: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    // SAFETY: caller guarantees `base` points to a valid `CScopeCfgFull`.
    let mut cfg: CScopeCfgFull = unsafe { ptr::read(base) };
    // SAFETY: builds storage summary for `storage`.
    unsafe {
        build_storage_summary(
            &storage,
            heap,
            store,
            &mut cfg,
            mr,
            ptr::null_mut(),
            snap,
            prebuild,
            SIFT_SMETA_L2_ONLY,
            ptr::null_mut(),
        )
    }
}

unsafe extern "C" fn prebuild_one(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    // SAFETY: builds summary for `rel` in prebuild mode.
    unsafe { build_one_summary(heap, rel, store, base, mr, snap, true) }
}

/// Replaces `sift_f2s_build_scratch` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_build_scratch(
    one: ScopeBuilderFn,
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: &CScopeCfgFull,
    mr: &CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    let (cx, old) = unsafe { mcxt_create_switch(rel, c"sift scope summary", false) };
    let built_ref = unsafe { one(heap, rel, store, base, mr, snap) };
    unsafe {
        let _ = sift_pg_mcxt_switch(old);
        pg_rs_call(rel, |eb| sift_host_pg_mcxt_delete(cx.cast(), eb));
        sift_pg_w6b_mem_trim_os();
    }
    built_ref
}

pub(super) unsafe fn load_live_ref(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    out: &mut CSiftManifestScopeRef,
) -> bool {
    let mut meta: SiftColMetaPageData = unsafe { core::mem::zeroed() };
    let mut tlen = 0usize;
    let mut refs = ptr::null_mut();
    let mut n = 0i32;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_col_meta_read_tail(
                rel,
                ptr::null_mut(),
                0,
                &mut tlen,
                (&raw mut meta).cast(),
                eb,
            )
        });
        pg_rs_call(rel, |eb| {
            sift_pg_w6b_manifest_read_scopes(rel, &meta, &mut refs, &mut n, eb)
        });
    }
    let mut found = false;
    for &r in unsafe { sift_pg_base::guard::opt_slice(refs, n.max(0) as usize) } {
        if i32::from(r.scope_ord) == ord && (r.flags & SIFT_SCOPEREF_LIVE) != 0 {
            *out = r;
            found = true;
            break;
        }
    }
    if !refs.is_null() {
        unsafe { sift_host_free(refs) };
    }
    found
}

/// Replaces `sift_f2_scope_pending` (`src/col/f2/scope/build.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_pending(rel: *mut sift_abi::HostRel, done: u32) -> bool {
    let mut store = ptr::null_mut();
    unsafe { pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut store, eb)) };
    let nscope = unsafe { sift_f2s_nscopes(store) };
    for s in 0..nscope {
        if (done & (1u32 << s)) == 0 && unsafe { sift_f2s_supported(rel.cast(), store, s) } {
            return true;
        }
    }
    false
}

pub(super) unsafe fn build_all(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    one: ScopeBuilderFn,
    flags: u8,
    run: &CF2ScopeRun,
    done: u32,
) -> bool {
    let mut store = ptr::null_mut();
    let mut mr: CManifestRead = unsafe { core::mem::zeroed() };
    let mut snap = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut store, eb));
        pg_rs_call(rel, |eb| {
            sift_pg_w6b_settled_manifest(rel, store.cast(), &mut mr, eb)
        });
        pg_rs_call(rel, |eb| sift_pg_w6b_latest_snapshot(&mut snap, eb));
    }
    let nscope = unsafe { sift_f2s_nscopes(store) };
    let mut refs: Vec<CSiftManifestScopeRef> = Vec::with_capacity(nscope.max(1) as usize);
    let mut committed = false;
    for s in 0..nscope {
        if (done & (1u32 << s)) != 0 || !unsafe { sift_f2s_supported(rel.cast(), store, s) } {
            continue;
        }
        let mut sc: CScopeCfgFull = unsafe { core::mem::zeroed() };
        unsafe { sift_f2s_cfg(rel, store, s, (&raw mut sc).cast()) };
        sc.run = core::ptr::from_ref(run).cast();
        let mut r = unsafe { sift_f2s_build_scratch(one, heap, rel, store.cast(), &sc, &mr, snap) };
        r.flags = flags;
        refs.push(r);
    }
    let replaced = unsafe {
        sift_f2s_commit_scopes(rel, refs.as_mut_ptr(), refs.len() as i32, &mut committed)
    };
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_pg_w5b_unregister_snapshot(snap);
            Ok(())
        })
    };
    let _ = sift_f2s_release_made_quiet;
    let _ = sift_pg_w6b_fsm_note_orphans;
    replaced
}

/// Replaces `sift_f2_scope_build` (`src/col/f2/scope/build.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_build(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    done: u32,
) {
    let run = CF2ScopeRun {
        workers: unsafe { sift_pg_w6b_max_par_maint_workers() },
        ..Default::default()
    };
    let _ = unsafe {
        build_all(
            heap,
            rel,
            sift_f2s_build_one,
            SIFT_SCOPEREF_ACTIVE,
            &run,
            done,
        )
    };
}
/// Replaces `sift_f2_scope_prebuild` (`src/col/f2/scope/build.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_prebuild(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    done: u32,
) {
    let run = CF2ScopeRun {
        workers: unsafe { sift_pg_w6b_max_par_maint_workers() },
        concurrent: true,
        ..Default::default()
    };
    let _ = unsafe { build_all(heap, rel, prebuild_one, SIFT_SCOPEREF_PREBUILT, &run, done) };
}
unsafe extern "C" fn validate_one_adapter(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    unsafe { sift_f2s_validate_one(heap, rel, store.cast(), base.cast(), mr.cast(), snap) }
}
/// Replaces `sift_f2_scope_validate` (`src/col/f2/scope/build.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_validate(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
) -> bool {
    let run = CF2ScopeRun {
        workers: unsafe { sift_pg_w6b_max_par_maint_workers() },
        concurrent: true,
        sort_resident: true,
        maintenance: false,
        _pad: 0,
    };
    unsafe {
        build_all(
            heap,
            rel,
            validate_one_adapter,
            SIFT_SCOPEREF_ACTIVE,
            &run,
            0,
        )
    }
}

unsafe extern "C" fn copy_summary(arg: *mut c_void, off: u64, len: u64, out: *mut c_char) {
    let copy = unsafe { &mut *arg.cast::<CScopeCopy>() };
    let sec = unsafe { &*copy.sec };
    unsafe {
        pg_rs_call(copy.rel, |eb| {
            sift_pg_part_read_sec_bytes(copy.rel, copy.part, copy.sec, off, len, out.cast(), eb)
        });
        copy.crc = sift_pg_w6b_crc32c_step(copy.crc, out.cast(), len as usize, false, false);
        if off + len == sec.len {
            copy.crc = sift_pg_w6b_crc32c_step(copy.crc, ptr::null(), 0, false, true);
            if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 && copy.crc != sec.crc32c {
                pg_rs_call(copy.rel, |eb| {
                    sift_pg_w5a_corrupt(copy.rel, c"Scope section checksum mismatch.".as_ptr(), eb)
                });
            }
        }
    }
}

/// Replaces `sift_f2_scope_move` (`src/col/f2/scope/build.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_move(rel: *mut sift_abi::HostRel, ord: i32) {
    let mut expect = CSiftManifestScopeRef::default();
    let mut moved_ref = CSiftManifestScopeRef::default();
    let mut moved = false;
    unsafe { pg_rs_call(rel, |eb| sift_pg_w4_horizon_begin(rel, eb)) };
    if unsafe { load_live_ref(rel, ord, &mut expect) } {
        let mut part = ptr::null_mut();
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w5b_part_open(rel, expect.header_blk, expect.meta_gen, &mut part, eb)
            })
        };
        let mut sec = unsafe { sift_pg_w5a_part_section(part, SEC_SCOPE_HDR) };
        if sec.is_null() {
            sec = unsafe { sift_pg_w5a_part_section(part, SEC_SCOPE_ROOT) };
        }
        if sec.is_null() {
            unsafe {
                sift_pg_w4_horizon_end(rel);
                pg_rs_call(rel, |eb| {
                    sift_pg_w5a_corrupt(rel, c"Missing scope section.".as_ptr(), eb)
                });
            }
        }
        let s = unsafe { &*sec };
        let mut copy = CScopeCopy {
            rel,
            part,
            sec,
            crc: 0,
        };
        let mut input = CScopeSecInput {
            tag: s.tag,
            flags: SIFT_SEC_FLAG_REQUIRED,
            _pad: 0,
            data: ptr::null(),
            len: 0,
            fill: None,
            fill_arg: ptr::null_mut(),
        };
        if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            let mut data = ptr::null_mut();
            unsafe {
                pg_rs_call(rel, |eb| {
                    sift_pg_w6b_part_read_sec_alloc(rel, part, s.tag, &mut input.len, &mut data, eb)
                })
            };
            input.data = data.cast();
        } else {
            copy.crc = unsafe { sift_pg_w6b_crc32c_step(0, ptr::null(), 0, true, false) };
            input.len = s.len;
            input.fill = Some(copy_summary);
            input.fill_arg = (&raw mut copy).cast();
        }
        let mut new_gen = 0u64;
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w6b_manifest_new_gen(rel, 1, &mut new_gen, eb)
            })
        };
        let nrows = unsafe { *(part.byte_add(32).cast::<u64>()) } as u32;
        moved_ref = unsafe {
            sift_f2s_write_summary(
                rel,
                ord,
                (&raw const input).cast(),
                new_gen,
                nrows,
                ptr::null_mut(),
            )
        };
        moved = true;
    }
    unsafe { sift_pg_w4_horizon_end(rel) };
    if moved {
        let _ = unsafe { sift_f2s_commit_scopes_cas(rel, &mut moved_ref, &expect, 1) };
    }
}

/// Replaces `sift_f2_scope_move_tail` (`src/col/f2/scope/build.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_move_tail(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    gen_val: u64,
    header: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
) -> bool {
    let mut cur = CSiftManifestScopeRef::default();
    let mut mv: CPartMove = unsafe { core::mem::zeroed() };
    let mut moved = false;
    unsafe { pg_rs_call(rel, |eb| sift_pg_w4_horizon_begin(rel, eb)) };
    if unsafe { load_live_ref(rel, ord, &mut cur) }
        && cur.meta_gen == gen_val
        && cur.header_blk == header
    {
        let mut part = ptr::null_mut();
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w5b_part_open(rel, cur.header_blk, cur.meta_gen, &mut part, eb)
            })
        };
        if !unsafe { sift_pg_w6b_part_is_packed_or_remote(part) } {
            unsafe {
                sift_f2s_unnamed_written(rel);
                pg_rs_call(rel, |eb| {
                    sift_pg_w6b_part_move_tail(rel, part, cut, to, nto, &mut mv, eb)
                });
            }
            moved = true;
        }
    }
    unsafe { sift_pg_w4_horizon_end(rel) };
    if !moved {
        if nto > 0 {
            unsafe { pg_rs_call(rel, |eb| sift_pg_w6a_fsm_release(rel, to, nto, eb)) };
        }
        return false;
    }
    let mut upd = cur;
    upd.header_blk = mv.header_blk;
    let mut applied = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w6b_commit_scope_move(
                rel,
                &upd,
                &cur,
                mv.freed.cast(),
                mv.nfreed,
                &mut applied,
                eb,
            )
        });
        if !applied {
            pg_rs_call(rel, |eb| {
                sift_pg_w6a_fsm_release(rel, mv.made.cast(), mv.nmade, eb)
            });
        } else if (cur.flags & SIFT_SCOPEREF_LINEAGE) != 0 {
            pg_rs_call(rel, |eb| sift_pg_w6b_transform_repoint(rel, &cur, &upd, eb));
        }
        sift_f2s_unnamed_named(rel);
    }
    applied
}
