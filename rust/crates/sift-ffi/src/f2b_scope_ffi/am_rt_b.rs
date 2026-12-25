//! Split continuation of `am_rt.rs`.

#![allow(unused_imports)]
use super::*;

#[inline]
pub(super) unsafe fn note_scope_full_build(
    kind: *const c_char,
    rebuilt_parts: u64,
    count_full: bool,
) {
    unsafe { sift_pg_w6a_note_full_build(kind, rebuilt_parts) };
    if count_full {
        with_refreshes(|r| r.full += 1);
    }
}

pub(super) unsafe fn track_scope_record(
    index: *mut c_void,
    build: &mut CDerivedBuild,
    rec: &mut CDerivedRecord,
) {
    if rec.part.part_gen != rec.link.derived_gen {
        build.publication_admitted = true;
        rec.link.derived_gen = rec.part.part_gen;
        unsafe {
            pg_rs_call(index, |eb| {
                sift_pg_w6a_uncommitted_track(build.guard.as_mut_ptr().cast(), &rec.part, eb)
            });
            sift_f2s_unnamed_named(index);
        }
    }
}

pub(super) unsafe fn link_covered_rows(
    index: *mut c_void,
    base: *mut c_void,
    root: &CDerivedRecord,
    build: &mut CDerivedBuild,
) {
    if build.ledger.links_base_rows {
        return;
    }
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut plan: *const CPlanSnapshot = ptr::null();
    unsafe {
        super::super::scope_cow_api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        pg_rs_call(base, |eb| sift_pg_w4_plan_cache_get(base, &mut plan, eb));
        build.ledger.header.total_linked_rows = sift_f2s_named_rows(plan, &meta);
        build.ledger.links_base_rows = true;
        build.ledger.scope_absorbed = meta.absorbed.len > 0;
        sift_scope_meta_close(&mut meta);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_am_build(
    heap: *mut c_void,
    index: *mut c_void,
    base_ptr: *const CDerivedBase,
    previous: *const CDerivedLedger,
    plan: *const CPlanSnapshot,
    build_ptr: *mut CDerivedBuild,
    info: *const c_void,
    cap: u64,
) -> i32 {
    let base = unsafe { &*base_ptr };
    let build = unsafe { &mut *build_ptr };
    let storage = CScopeStorageFull {
        base: base.rel,
        summaries: index,
        _pad0: 0,
        build: build_ptr,
        publication_cost: build.publication_cost,
    };
    let mut parts: CManifestRead = unsafe { core::mem::zeroed() };
    parts.entries = if !plan.is_null() {
        unsafe { (*plan).partitions.cast() }
    } else {
        ptr::null_mut()
    };
    parts.n = if !plan.is_null() {
        unsafe { (*plan).npartitions }
    } else {
        0
    };
    parts.version = build.ledger.header.synced_base_manifest_version;
    let run = if !info.is_null() {
        let (mut workers, mut concurrent) = (0i32, false);
        unsafe { sift_pg_w6a_index_info_read(info, &mut workers, &mut concurrent) };
        CF2ScopeRun {
            workers,
            concurrent,
            sort_resident: false,
            maintenance: false,
            _pad: 0,
        }
    } else {
        let workers = unsafe { sift_f2s_par_bg_workers((&raw const storage).cast(), heap) };
        CF2ScopeRun {
            workers,
            concurrent: true,
            sort_resident: false,
            maintenance: true,
            _pad: 0,
        }
    };
    let old = if !previous.is_null() {
        unsafe { sift_pg_w6a_derived_record(previous, 1) }
    } else {
        ptr::null()
    };
    let prev_staging = if !previous.is_null() {
        unsafe { sift_pg_w6a_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN) }
    } else {
        ptr::null()
    };
    let keep_ready =
        !old.is_null() && unsafe { (*previous).header.derived_state == SIFT_DERIVED_READY };
    let mut record: CDerivedRecord = if !old.is_null() {
        unsafe { *old }
    } else {
        let mut r: CDerivedRecord = unsafe { core::mem::zeroed() };
        r.link = CDerivedLinkEntry {
            src_gen: 1,
            derived_gen: 0,
            src_dv_gen: 0,
            _tail: [0; 8],
        };
        r
    };
    let mut staging: CDerivedRecord = if !prev_staging.is_null() {
        unsafe { *prev_staging }
    } else {
        let mut r: CDerivedRecord = unsafe { core::mem::zeroed() };
        r.link = CDerivedLinkEntry {
            src_gen: SIFT_SCOPE_STAGING_SRC_GEN,
            derived_gen: 0,
            src_dv_gen: 0,
            _tail: [0; 8],
        };
        r
    };
    if build.trigger == SIFT_DTRIG_NONE && (old.is_null() || !prev_staging.is_null()) {
        build.trigger = SIFT_DTRIG_SCOPE_PAIRS;
    }
    let snap = unsafe { sift_f2s_fresh_snapshot() };
    if snap.is_null() {
        return SIFT_MSTEP_MORE;
    }
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe { sift_f2s_storage_cfg((&raw const storage).cast(), base.store.cast(), 0, &mut cfg) };
    if !unsafe {
        sift_f2s_input_buildable(
            heap,
            base.rel,
            base.store,
            &cfg,
            &parts,
            snap,
            build.am_state,
        )
    } {
        unsafe { pg_rs_call(index, |eb| sift_pg_w5b_unregister_snapshot(snap, eb)) };
        build.ledger.header.derived_state = SIFT_DERIVED_STALE;
        return SIFT_MSTEP_DONE;
    }
    let building =
        !previous.is_null() && unsafe { (*previous).header.derived_state == SIFT_DERIVED_BUILDING };
    let step_cap = if info.is_null() { cap } else { 0 };
    let entry_bytes = unsafe { sift_pg_w6a_maint_step_bytes() };
    let mut has_staging = false;
    let mut result = SIFT_SCOPE_REFRESH_REBUILD;

    if !prev_staging.is_null() {
        result = unsafe {
            sift_scope_storage_refresh(
                &storage,
                heap,
                base.store.cast(),
                &cfg,
                &parts,
                snap,
                &mut staging.part,
                step_cap,
                true,
                staging.link.src_dv_gen,
            )
        };
        if result == SIFT_SCOPE_REFRESH_MORE {
            has_staging = true;
        } else if result == SIFT_SCOPE_REFRESH_READY || result == SIFT_SCOPE_REFRESH_FRONTIER {
            record.part = staging.part;
            if staging.part.part_gen == unsafe { (*prev_staging).part.part_gen } {
                record.link.derived_gen = staging.part.part_gen;
            }
            unsafe { note_scope_full_build(c"fallback".as_ptr(), parts.n.max(0) as u64, true) };
        }
    } else if !old.is_null() && !(building && run.workers > 0) {
        let started = unsafe { sift_pg_w6a_maint_step_bytes() };
        result = unsafe {
            sift_scope_storage_refresh(
                &storage,
                heap,
                base.store.cast(),
                &cfg,
                &parts,
                snap,
                &mut record.part,
                step_cap,
                building,
                record.link.src_dv_gen,
            )
        };
        if result != SIFT_SCOPE_REFRESH_MORE {
            record.link.src_dv_gen = 0;
        }
        if result == SIFT_SCOPE_REFRESH_READY
            && record.part.part_gen == unsafe { (*old).part.part_gen }
            && !building
            && unsafe { sift_scope_cow_needs_repack(index, (&raw const record.part).cast()) }
            && !unsafe {
                sift_scope_cow_repack(
                    index,
                    build_ptr.cast(),
                    (&raw mut record.part).cast(),
                    storage.publication_cost,
                    started,
                )
            }
        {
            result = SIFT_SCOPE_REFRESH_DEFERRED;
        }
    }
    if result == SIFT_SCOPE_REFRESH_REBUILD {
        let saved_state = build.am_state;
        let mut slice_cx: *mut c_void = ptr::null_mut();
        let mut partial_build = false;
        let mut slice_nparts = 0u32;
        let mut total_parts = 0u32;
        let mut frontier = 0u64;
        if step_cap > 0 && ((old.is_null() && run.workers <= 0) || keep_ready) {
            let avail = if step_cap > storage.publication_cost {
                step_cap - storage.publication_cost
            } else {
                1
            };
            unsafe {
                let cur = sift_host_current_mcxt();
                pg_rs_call(index, |eb| {
                    sift_pg_mcxt_create(
                        cur.cast(),
                        c"sift scope quantum slice".as_ptr(),
                        false,
                        &mut slice_cx,
                        eb,
                    )
                });
                let prev_cx = sift_pg_mcxt_switch(slice_cx.cast());
                let sliced = sift_f2s_input_slice_budget(
                    base.rel,
                    saved_state,
                    (&raw const parts).cast(),
                    avail,
                    &mut partial_build,
                    &mut total_parts,
                )
                .cast::<CScopeInput>();
                let _ = sift_pg_mcxt_switch(prev_cx);
                if !sliced.is_null() {
                    slice_nparts = (*sliced).nparts;
                    frontier = (*(*sliced).frontier).max_gen;
                    build.am_state = sliced.cast();
                } else {
                    delete_mcxt(index, slice_cx);
                    slice_cx = ptr::null_mut();
                }
            }
        }
        let target = if partial_build && keep_ready {
            &mut staging
        } else {
            &mut record
        };
        target.link.src_dv_gen = frontier;
        cfg.run = if run.workers > 0 {
            (&raw const run).cast()
        } else {
            ptr::null()
        };
        cfg.report_progress = !info.is_null();
        let built_ref = unsafe {
            sift_scope_storage_build(
                &storage,
                heap,
                base.store.cast(),
                &cfg,
                &parts,
                ptr::null_mut(),
                snap,
                &mut target.part,
            )
        };
        build.am_state = saved_state;
        if !slice_cx.is_null() {
            unsafe { delete_mcxt(index, slice_cx) };
        }
        if (built_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
            let total_in = if total_parts > 0 {
                u64::from(total_parts)
            } else if !saved_state.is_null() {
                u64::from(unsafe { (*saved_state.cast::<CScopeInput>()).nparts })
            } else {
                unsafe { sift_f2s_parts_in_manifest(&parts) }.max(0) as u64
            };
            sift_pg_w6a_progress_build_inputs(
                if partial_build {
                    u64::from(slice_nparts)
                } else {
                    total_in
                },
                if partial_build && total_in > u64::from(slice_nparts) {
                    total_in - u64::from(slice_nparts)
                } else {
                    0
                },
            );
            result = if partial_build {
                SIFT_SCOPE_REFRESH_MORE
            } else {
                SIFT_SCOPE_REFRESH_READY
            };
            if partial_build {
                if !keep_ready {
                    build.ledger.header.derived_state = SIFT_DERIVED_BUILDING;
                }
                has_staging = keep_ready;
            } else {
                let kind = if old.is_null() {
                    c"initial".as_ptr()
                } else {
                    c"fallback".as_ptr()
                };
                unsafe { note_scope_full_build(kind, parts.n.max(0) as u64, !old.is_null()) };
            }
        } else {
            result = SIFT_SCOPE_REFRESH_DEFERRED;
        }
    }
    unsafe { pg_rs_call(index, |eb| sift_pg_w5b_unregister_snapshot(snap, eb)) };
    if result == SIFT_SCOPE_REFRESH_DEFERRED {
        if unsafe { sift_pg_w6a_maint_step_lock_waiter() } {
            return SIFT_MSTEP_BUSY;
        }
        if unsafe {
            sift_pg_w6a_maint_step_active()
                && entry_bytes == 0
                && sift_pg_w6a_maint_step_bytes() == 0
        } {
            let budget = unsafe { sift_pg_w6a_f2_step_budget() };
            unsafe {
                pg_rs_call(index, |eb| {
                    sift_pg_w6a_err_budget_small(budget, storage.publication_cost, eb)
                })
            };
        }
        return SIFT_MSTEP_MORE;
    }
    if has_staging {
        unsafe {
            track_scope_record(index, build, &mut staging);
            pg_rs_call(index, |eb| {
                sift_pg_w6a_derived_append(build_ptr, &record, eb)
            });
            sift_scope_cow_link(
                index,
                (&raw const record.part).cast(),
                (&raw const staging.part).cast(),
                build_ptr.cast(),
            );
            pg_rs_call(index, |eb| {
                sift_pg_w6a_derived_append(build_ptr, &staging, eb)
            });
            link_covered_rows(index, base.rel, &record, build);
        }
        return SIFT_MSTEP_MORE;
    }
    unsafe {
        track_scope_record(index, build, &mut record);
        pg_rs_call(index, |eb| {
            sift_pg_w6a_derived_append(build_ptr, &record, eb)
        });
        sift_scope_cow_link(
            index,
            (&raw const record.part).cast(),
            ptr::null(),
            build_ptr.cast(),
        );
        link_covered_rows(index, base.rel, &record, build);
    }
    if result == SIFT_SCOPE_REFRESH_MORE || result == SIFT_SCOPE_REFRESH_FRONTIER {
        SIFT_MSTEP_MORE
    } else {
        SIFT_MSTEP_DONE
    }
}

/// Replaces `sift_scope_am_replay_lineage` (`src/col/f2/scope/am.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_am_replay_lineage(
    heap: *mut c_void,
    index: *mut c_void,
    base_ptr: *const CDerivedBase,
    build_ptr: *mut CDerivedBuild,
    superseded: *mut SiftPartDesc,
) -> bool {
    let base = unsafe { &*base_ptr };
    let build = unsafe { &mut *build_ptr };
    if base.rel.is_null() || build.ledger.n == 0 || build.ledger.records.is_null() {
        return false;
    }
    let bmeta = unsafe { read_col_meta(base.rel) };
    if bmeta.manifest_version <= build.ledger.header.synced_base_manifest_version {
        return false;
    }
    let mut root = unsafe { *build.ledger.records };
    let before = root.part;
    let mut plan: *const CPlanSnapshot = ptr::null();
    unsafe {
        pg_rs_call(base.rel, |eb| {
            sift_pg_w4_plan_cache_get(base.rel, &mut plan, eb)
        });
        pg_rs_call(base.rel, |eb| {
            sift_pg_w6a_plan_ensure_hydrated(base.rel, &mut plan, eb)
        });
    }
    let mut parts: CManifestRead = unsafe { core::mem::zeroed() };
    parts.entries = unsafe { (*plan).partitions.cast() };
    parts.n = unsafe { (*plan).npartitions };
    parts.version = unsafe { (*plan).manifest_version };
    let storage = CScopeStorageFull {
        base: base.rel,
        summaries: index,
        _pad0: 0,
        build: build_ptr,
        publication_cost: build.publication_cost,
    };
    let snap = unsafe { sift_f2s_fresh_snapshot() };
    if snap.is_null() {
        return false;
    }
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe { sift_f2s_storage_cfg((&raw const storage).cast(), base.store.cast(), 0, &mut cfg) };
    let mut res = unsafe {
        sift_scope_storage_refresh(
            &storage,
            heap,
            base.store.cast(),
            &cfg,
            &parts,
            snap,
            &mut root.part,
            0,
            false,
            0,
        )
    };
    if res == SIFT_SCOPE_REFRESH_REBUILD {
        let run = CF2ScopeRun {
            workers: unsafe { sift_f2s_par_bg_workers((&raw const storage).cast(), heap) },
            concurrent: true,
            sort_resident: false,
            maintenance: true,
            _pad: 0,
        };
        let saved_state = build.am_state;
        cfg.run = if run.workers > 0 {
            (&raw const run).cast()
        } else {
            ptr::null()
        };
        build.am_state = ptr::null_mut();
        let built_ref = unsafe {
            sift_scope_storage_build(
                &storage,
                heap,
                base.store.cast(),
                &cfg,
                &parts,
                ptr::null_mut(),
                snap,
                &mut root.part,
            )
        };
        build.am_state = saved_state;
        if (built_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
            unsafe { note_scope_full_build(c"fallback".as_ptr(), parts.n.max(0) as u64, true) };
            res = SIFT_SCOPE_REFRESH_READY;
        } else {
            res = SIFT_SCOPE_REFRESH_DEFERRED;
        }
    }
    unsafe { pg_rs_call(index, |eb| sift_pg_w5b_unregister_snapshot(snap, eb)) };
    if res != SIFT_SCOPE_REFRESH_READY {
        return false;
    }
    build.ledger.header.synced_base_manifest_version = unsafe { (*plan).manifest_version };
    if root.part.part_gen == before.part_gen {
        return false;
    }
    unsafe {
        *superseded = before;
        root.link.derived_gen = root.part.part_gen;
        pg_rs_call(index, |eb| {
            sift_pg_w6a_uncommitted_track(build.guard.as_mut_ptr().cast(), &root.part, eb)
        });
        sift_f2s_unnamed_named(index);
        build.ledger.n = 0;
        build.ledger.header.total_derived_bytes = 0;
        build.ledger.total_slack_bytes = 0;
        pg_rs_call(index, |eb| sift_pg_w6a_derived_append(build_ptr, &root, eb));
        sift_scope_cow_link(
            index,
            (&raw const root.part).cast(),
            ptr::null(),
            build_ptr.cast(),
        );
        link_covered_rows(index, base.rel, &root, build);
    }
    true
}

/// Replaces `sift_scope_am_release_superseded` (`src/col/f2/scope/am.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_am_release_superseded(
    index: *mut c_void,
    old_root_ptr: *const SiftPartDesc,
    new_root_ptr: *const SiftPartDesc,
) {
    let old_root = unsafe { &*old_root_ptr };
    let new_root = unsafe { &*new_root_ptr };
    let mut cx: *mut c_void = ptr::null_mut();
    let old_cx = unsafe {
        let cur = sift_host_current_mcxt();
        pg_rs_call(index, |eb| {
            sift_pg_mcxt_create(
                cur.cast(),
                c"sift scope release superseded".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        });
        sift_pg_mcxt_switch(cx.cast())
    };
    let mut old_p: *mut c_void = ptr::null_mut();
    let mut new_p: *mut c_void = ptr::null_mut();
    let mut old_dj = CScopeDeltaJournalHdr::default();
    let mut new_dj = CScopeDeltaJournalHdr::default();
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w5b_part_open(
                index,
                old_root.header_blk,
                old_root.part_gen,
                &mut old_p,
                eb,
            )
        });
        pg_rs_call(index, |eb| {
            sift_pg_w5b_part_open(
                index,
                new_root.header_blk,
                new_root.part_gen,
                &mut new_p,
                eb,
            )
        });
    }
    let old_is_dj = unsafe { sift_scope_dj_read_hdr(index, old_p, (&raw mut old_dj).cast()) };
    let new_is_dj = unsafe { sift_scope_dj_read_hdr(index, new_p, (&raw mut new_dj).cast()) };
    if new_is_dj && !old_is_dj && new_dj.base_header_blk == old_root.header_blk {
        unsafe {
            let _ = sift_pg_mcxt_switch(old_cx);
            delete_mcxt(index, cx);
        }
        return;
    }
    let mut vec = CExtVec {
        ext: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_part_blocks_init(index, old_p, &mut vec, eb)
        })
    };
    if old_is_dj {
        if new_is_dj && new_dj.base_header_blk == old_dj.base_header_blk {
            if vec.n > 0 {
                unsafe {
                    pg_rs_call(index, |eb| {
                        sift_pg_w6a_fsm_release(index, vec.ext, vec.n, eb)
                    })
                };
            }
            unsafe {
                let _ = sift_pg_mcxt_switch(old_cx);
                delete_mcxt(index, cx);
            }
            return;
        }
        unsafe {
            pg_rs_call(index, |eb| {
                sift_pg_w6a_part_blocks_add(
                    index,
                    old_dj.base_header_blk,
                    old_dj.base_part_gen,
                    &mut vec,
                    eb,
                )
            });
            pg_rs_call(index, |eb| {
                sift_pg_w5b_part_open(
                    index,
                    old_dj.base_header_blk,
                    old_dj.base_part_gen,
                    &mut old_p,
                    eb,
                )
            });
        }
    }
    if new_is_dj {
        unsafe {
            pg_rs_call(index, |eb| {
                sift_pg_w5b_part_open(
                    index,
                    new_dj.base_header_blk,
                    new_dj.base_part_gen,
                    &mut new_p,
                    eb,
                )
            })
        };
    }
    let old_sec = unsafe { sift_pg_w5a_part_section(old_p, SEC_SCOPE_COW_DIR) };
    let new_sec = unsafe { sift_pg_w5a_part_section(new_p, SEC_SCOPE_COW_DIR) };
    if !old_sec.is_null() {
        let old_dir = unsafe {
            &*sift_scope_cow_open(
                index,
                old_p,
                sift_pg_w5a_part_section(old_p, SEC_SCOPE_HDR).cast(),
            )
            .cast::<CScopeCowDir>()
        };
        let new_dir = if !new_sec.is_null() {
            unsafe {
                Some(
                    &*sift_scope_cow_open(
                        index,
                        new_p,
                        sift_pg_w5a_part_section(new_p, SEC_SCOPE_HDR).cast(),
                    )
                    .cast::<CScopeCowDir>(),
                )
            }
        } else {
            None
        };
        let old_n = old_dir.n;
        let new_n = new_dir.map_or(0, |d| d.n);
        let mut old_refs: *mut CCowBlockRef = ptr::null_mut();
        let mut new_blks: *mut u32 = ptr::null_mut();
        if old_n > 0 {
            let mut eb = SiftErrBuf::zeroed();
            old_refs = unsafe {
                sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    old_n as usize * size_of::<CCowBlockRef>(),
                    8,
                    false,
                    &mut eb,
                )
            }
            .cast();
            let spans = unsafe {
                (old_dir as *const CScopeCowDir)
                    .add(1)
                    .cast::<CScopeCowSpan>()
            };
            for i in 0..old_n as usize {
                let sp = unsafe { &*spans.add(i) };
                unsafe {
                    *old_refs.add(i) = CCowBlockRef {
                        header_blk: sp.header_blk,
                        pad: 0,
                        part_gen: sp.part_gen,
                    }
                };
            }
        }
        if let Some(nd) = new_dir
            && new_n > 0
        {
            let mut eb = SiftErrBuf::zeroed();
            new_blks = unsafe {
                sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    new_n as usize * size_of::<u32>(),
                    4,
                    false,
                    &mut eb,
                )
            }
            .cast();
            let spans = unsafe { (nd as *const CScopeCowDir).add(1).cast::<CScopeCowSpan>() };
            for i in 0..new_n as usize {
                unsafe { *new_blks.add(i) = (*spans.add(i)).header_blk };
            }
        }
        let mut drop_refs: *mut CCowBlockRef = ptr::null_mut();
        let mut ndrop = 0u32;
        unsafe {
            pg_rs_call(index, |eb| {
                sift_rs_f2b_diff_cow_superseded(
                    old_refs,
                    old_n,
                    new_blks,
                    new_n,
                    INVALID_BLOCK_NUMBER,
                    &mut drop_refs,
                    &mut ndrop,
                    eb,
                )
            });
            for i in 0..ndrop as usize {
                let dr = *drop_refs.add(i);
                pg_rs_call(index, |eb| {
                    sift_pg_w6a_part_blocks_add(index, dr.header_blk, dr.part_gen, &mut vec, eb)
                });
            }
            if !drop_refs.is_null() {
                sift_host_free(drop_refs.cast());
            }
            if !old_refs.is_null() {
                sift_host_free(old_refs.cast());
            }
            if !new_blks.is_null() {
                sift_host_free(new_blks.cast());
            }
        }
    }
    if vec.n > 0 {
        unsafe {
            pg_rs_call(index, |eb| {
                sift_pg_w6a_fsm_release(index, vec.ext, vec.n, eb)
            })
        };
    }
    unsafe {
        let _ = sift_pg_mcxt_switch(old_cx);
        delete_mcxt(index, cx);
    }
}
