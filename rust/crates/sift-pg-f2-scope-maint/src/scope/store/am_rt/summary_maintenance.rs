use super::*;
use core::cell::Cell;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static STEP_NOTED_FULL_BUILD: Cell<bool> = const { Cell::new(false) };
}
#[inline]
pub(super) unsafe fn note_scope_full_build(
    kind: *const c_char,
    rebuilt_parts: u64,
    count_full: bool,
) {
    STEP_NOTED_FULL_BUILD.with(|f| f.set(true));
    unsafe { sift_pg_w6a_note_full_build(kind, rebuilt_parts) };
    if count_full {
        with_refreshes(|r| r.full += 1);
    }
}
pub(super) unsafe fn track_scope_record(
    index: *mut sift_abi::HostRel,
    build: &mut CDerivedBuild,
    rec: &mut CDerivedRecord,
) {
    if rec.part.part_gen != rec.link.derived_gen {
        build.publication_admitted = true;
        rec.link.derived_gen = rec.part.part_gen;
        unsafe {
            pg_rs_call(index, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w6a_uncommitted_track(build.guard.as_mut_ptr().cast(), &rec.part),
                )
            });
            sift_f2s_unnamed_named(index);
        }
    }
}
pub(super) unsafe fn link_covered_rows(
    index: *mut sift_abi::HostRel,
    base: *mut u8,
    root: &CDerivedRecord,
    build: &mut CDerivedBuild,
) {
    if build.ledger.links_base_rows {
        return;
    }
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
    let mut plan = ptr::null();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        pg_rs_call(base.cast(), |eb| {
            crate::status_of(eb, sift_pg_w4_plan_cache_get(base.cast(), &mut plan))
        });
        build.ledger.header.total_linked_rows = sift_f2s_named_rows(plan, &meta);
        build.ledger.links_base_rows = true;
        build.ledger.scope_absorbed = meta.absorbed.len > 0;
        sift_scope_meta_close(&mut meta);
    }
}
pub unsafe extern "C" fn sift_rs_f2b_am_build(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base_ptr: *const CDerivedBase,
    previous: *const CDerivedLedger,
    plan: *const CPlanSnapshot,
    build_ptr: *mut CDerivedBuild,
    info: *const sift_abi::PgIndexInfo,
    cap: u64,
) -> i32 {
    STEP_NOTED_FULL_BUILD.with(|f| f.set(false));
    unsafe {
        let (base, build) = (&*base_ptr, &mut *build_ptr);
        let storage = CScopeStorageFull {
            base: base.rel.cast(),
            summaries: index.cast(),
            summary_gen: 0,
            build: build_ptr,
            publication_cost: build.publication_cost,
        };
        let mut parts: CManifestRead = FromZeros::new_zeroed();
        parts.entries = if !plan.is_null() {
            (*plan).partitions
        } else {
            ptr::null_mut()
        };
        parts.n = if !plan.is_null() {
            (*plan).npartitions
        } else {
            0
        };
        parts.version = build.ledger.header.synced_base_manifest_version;
        let run = if !info.is_null() {
            let (mut workers, mut concurrent) = (0i32, false);
            sift_pg_w6a_index_info_read(info, &mut workers, &mut concurrent);
            CF2ScopeRun {
                workers,
                concurrent,
                sort_resident: false,
                maintenance: false,
                _pad: 0,
            }
        } else {
            let workers = sift_f2s_par_bg_workers((&raw const storage).cast(), heap);
            CF2ScopeRun {
                workers,
                concurrent: true,
                sort_resident: false,
                maintenance: true,
                _pad: 0,
            }
        };
        let old = if !previous.is_null() {
            sift_pg_w6a_derived_record(previous, 1)
        } else {
            ptr::null()
        };
        let prev_staging = if !previous.is_null() {
            sift_pg_w6a_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN)
        } else {
            ptr::null()
        };
        let keep_ready = !old.is_null() && (*previous).header.derived_state == SIFT_DERIVED_READY;
        let mut record: CDerivedRecord = if !old.is_null() {
            *old
        } else {
            let mut r: CDerivedRecord = FromZeros::new_zeroed();
            r.link.src_gen = 1;
            r
        };
        let mut staging: CDerivedRecord = if !prev_staging.is_null() {
            *prev_staging
        } else {
            let mut r: CDerivedRecord = FromZeros::new_zeroed();
            r.link.src_gen = SIFT_SCOPE_STAGING_SRC_GEN;
            r
        };
        if build.trigger == NO_DERIVED_TRIGGER && (old.is_null() || !prev_staging.is_null()) {
            build.trigger = SIFT_DTRIG_SCOPE_PAIRS;
        }
        let snap = sift_f2s_fresh_snapshot();
        if snap.is_null() {
            return SIFT_MSTEP_MORE;
        }
        let mut cfg = CScopeCfgFull::default();
        sift_f2s_storage_cfg((&raw const storage).cast(), base.store, 0, &mut cfg);
        if !sift_f2s_input_buildable(
            heap,
            base.rel,
            base.store.cast(),
            &cfg,
            &parts,
            snap,
            build.am_state,
        ) {
            sift_pg_base::pg::frame::pg_result(index, || {
                sift_pg_w5b_unregister_snapshot(snap);
                Ok(())
            });
            build.ledger.header.derived_state = SIFT_DERIVED_STALE;
            return SIFT_MSTEP_DONE;
        }
        let building =
            !previous.is_null() && (*previous).header.derived_state == SIFT_DERIVED_BUILDING;
        let step_cap = if info.is_null() { cap } else { 0 };
        let entry_bytes = sift_pg_w6a_maint_step_bytes();
        let (mut has_staging, mut result) = (false, SIFT_SCOPE_REFRESH_REBUILD);
        if !prev_staging.is_null() {
            result = sift_scope_storage_refresh(
                &storage,
                heap,
                base.store,
                &cfg,
                &parts,
                snap,
                &mut staging.part,
                step_cap,
                true,
                staging.link.src_dv_gen,
            );
            if result == SIFT_SCOPE_REFRESH_MORE {
                has_staging = true;
            } else if result == SIFT_SCOPE_REFRESH_READY || result == SIFT_SCOPE_REFRESH_FRONTIER {
                record.part = staging.part;
                if staging.part.part_gen == (*prev_staging).part.part_gen {
                    record.link.derived_gen = staging.part.part_gen;
                    build.publication_admitted = true;
                }
                note_scope_full_build(c"fallback".as_ptr(), parts.n.max(0) as u64, true);
            }
        } else if sift_f2_cube::part_local::should_refresh_old(
            !old.is_null(),
            building,
            step_cap,
            run.workers,
        ) {
            let started = sift_pg_w6a_maint_step_bytes();
            result = sift_scope_storage_refresh(
                &storage,
                heap,
                base.store,
                &cfg,
                &parts,
                snap,
                &mut record.part,
                step_cap,
                building,
                record.link.src_dv_gen,
            );
            if result != SIFT_SCOPE_REFRESH_MORE {
                record.link.src_dv_gen = 0;
            }
            if result == SIFT_SCOPE_REFRESH_READY
                && record.part.part_gen == (*old).part.part_gen
                && !building
                && sift_scope_cow_needs_repack(index, (&raw const record.part).cast())
                && !sift_scope_cow_repack(
                    index,
                    build_ptr.cast(),
                    (&raw mut record.part).cast(),
                    storage.publication_cost,
                    started,
                )
            {
                result = SIFT_SCOPE_REFRESH_DEFERRED;
            }
        }
        if result == SIFT_SCOPE_REFRESH_REBUILD {
            let saved_state = build.am_state;
            let (mut slice_cx, mut partial_build) = (ptr::null_mut(), false);
            let (mut slice_nparts, mut total_parts, mut frontier) = (0u32, 0u32, 0u64);
            if sift_f2_cube::part_local::should_slice_rebuild(
                step_cap,
                !old.is_null(),
                keep_ready,
                building,
                run.workers,
            ) {
                let avail = if step_cap > storage.publication_cost {
                    step_cap - storage.publication_cost
                } else {
                    1
                };
                let cur = sift_host_current_mcxt();
                pg_rs_call(index, |eb| {
                    sift_pg_mcxt_create(
                        cur,
                        c"sift scope quantum slice".as_ptr(),
                        false,
                        &mut slice_cx,
                        eb,
                    )
                });
                let prev_cx = sift_pg_mcxt_switch(slice_cx);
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
            let built_ref = sift_scope_storage_build(
                &storage,
                heap.cast(),
                base.store,
                &cfg,
                &parts,
                ptr::null_mut(),
                snap,
                &mut target.part,
            );
            build.am_state = saved_state;
            if !slice_cx.is_null() {
                delete_mcxt(index, slice_cx);
            }
            if (built_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                let total_in = if total_parts > 0 {
                    u64::from(total_parts)
                } else if !saved_state.is_null() {
                    u64::from((*saved_state.cast::<CScopeInput>()).nparts)
                } else {
                    sift_f2s_parts_in_manifest(&parts).max(0) as u64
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
                    note_scope_full_build(kind, parts.n.max(0) as u64, !old.is_null());
                }
            } else {
                result = SIFT_SCOPE_REFRESH_DEFERRED;
            }
        }
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_pg_w5b_unregister_snapshot(snap);
            Ok(())
        });
        if result == SIFT_SCOPE_REFRESH_DEFERRED {
            if sift_pg_w6a_maint_step_lock_waiter() {
                return SIFT_MSTEP_BUSY;
            }
            if sift_pg_w6a_maint_step_active()
                && entry_bytes == 0
                && sift_pg_w6a_maint_step_bytes() == 0
            {
                let budget = sift_pg_w6a_f2_step_budget();
                pg_rs_call(index, |eb| {
                    crate::status_of(
                        eb,
                        sift_pg_w6a_err_budget_small(budget, storage.publication_cost),
                    )
                });
            }
            return SIFT_MSTEP_MORE;
        }
        if has_staging {
            track_scope_record(index, build, &mut staging);
            pg_rs_call(index, |eb| {
                crate::status_of(eb, sift_pg_w6a_derived_append(build_ptr, &record))
            });
            sift_scope_cow_link(
                index,
                (&raw const record.part).cast(),
                (&raw const staging.part).cast(),
                build_ptr.cast(),
            );
            pg_rs_call(index, |eb| {
                crate::status_of(eb, sift_pg_w6a_derived_append(build_ptr, &staging))
            });
            link_covered_rows(index, base.rel.cast(), &record, build);
            return SIFT_MSTEP_MORE;
        }
        track_scope_record(index, build, &mut record);
        append_and_link_record(index, base.rel.cast(), build_ptr, build, &record);
        if result == SIFT_SCOPE_REFRESH_MORE || result == SIFT_SCOPE_REFRESH_FRONTIER {
            SIFT_MSTEP_MORE
        } else {
            SIFT_MSTEP_DONE
        }
    }
}
pub(crate) unsafe fn sift_scope_am_replay_lineage(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base_ptr: *const CDerivedBase,
    build_ptr: *mut CDerivedBuild,
    superseded: *mut SiftPartDesc,
) -> bool {
    unsafe {
        let (base, build) = (&*base_ptr, &mut *build_ptr);
        if base.rel.is_null() || build.ledger.n == 0 || build.ledger.records.is_null() {
            return false;
        }
        let bmeta = read_col_meta(base.rel);
        if bmeta.manifest_version <= build.ledger.header.synced_base_manifest_version {
            return false;
        }
        let mut root = *build.ledger.records;
        let (before, mut plan) = (root.part, ptr::null());
        pg_rs_call(base.rel, |eb| {
            crate::status_of(eb, sift_pg_w4_plan_cache_get(base.rel, &mut plan))
        });
        pg_rs_call(base.rel, |eb| {
            crate::status_of(eb, sift_pg_w6a_plan_ensure_hydrated(base.rel, &mut plan))
        });
        let mut parts: CManifestRead = FromZeros::new_zeroed();
        parts.entries = (*plan).partitions;
        parts.n = (*plan).npartitions;
        parts.version = (*plan).manifest_version;
        let storage = CScopeStorageFull {
            base: base.rel.cast(),
            summaries: index.cast(),
            summary_gen: 0,
            build: build_ptr,
            publication_cost: build.publication_cost,
        };
        let snap = sift_f2s_fresh_snapshot();
        if snap.is_null() {
            return false;
        }
        let mut cfg = CScopeCfgFull::default();
        sift_f2s_storage_cfg((&raw const storage).cast(), base.store, 0, &mut cfg);
        let mut res = sift_scope_storage_refresh(
            &storage,
            heap,
            base.store,
            &cfg,
            &parts,
            snap,
            &mut root.part,
            0,
            false,
            0,
        );
        if res == SIFT_SCOPE_REFRESH_REBUILD {
            let run = CF2ScopeRun {
                workers: sift_f2s_par_bg_workers((&raw const storage).cast(), heap),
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
            let built_ref = sift_scope_storage_build(
                &storage,
                heap.cast(),
                base.store,
                &cfg,
                &parts,
                ptr::null_mut(),
                snap,
                &mut root.part,
            );
            build.am_state = saved_state;
            if (built_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                if !STEP_NOTED_FULL_BUILD.with(|f| f.replace(true)) {
                    note_scope_full_build(c"fallback".as_ptr(), parts.n.max(0) as u64, true);
                }
                res = SIFT_SCOPE_REFRESH_READY;
            } else {
                res = SIFT_SCOPE_REFRESH_DEFERRED;
            }
        }
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_pg_w5b_unregister_snapshot(snap);
            Ok(())
        });
        if res != SIFT_SCOPE_REFRESH_READY {
            return false;
        }
        build.ledger.header.synced_base_manifest_version = (*plan).manifest_version;
        if root.part.part_gen == before.part_gen {
            return false;
        }
        *superseded = before;
        root.link.derived_gen = root.part.part_gen;
        pg_rs_call(index, |eb| {
            crate::status_of(
                eb,
                sift_pg_w6a_uncommitted_track(build.guard.as_mut_ptr().cast(), &root.part),
            )
        });
        sift_f2s_unnamed_named(index);
        build.ledger.n = 0;
        build.ledger.header.total_derived_bytes = 0;
        build.ledger.total_slack_bytes = 0;
        append_and_link_record(index, base.rel.cast(), build_ptr, build, &root);
        true
    }
}
unsafe fn append_and_link_record(
    index: *mut sift_abi::HostRel,
    base_rel: *mut u8,
    build_ptr: *mut CDerivedBuild,
    build: &mut CDerivedBuild,
    rec: &CDerivedRecord,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            crate::status_of(eb, sift_pg_w6a_derived_append(build_ptr, rec))
        });
        sift_scope_cow_link(
            index,
            (&raw const rec.part).cast(),
            ptr::null(),
            build_ptr.cast(),
        );
        link_covered_rows(index, base_rel, rec, build);
    }
}
unsafe fn release_old_blocks(
    index: *mut sift_abi::HostRel,
    vec: &CExtVec,
    old_cx: *mut sift_abi::HostMemCtx,
    cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        if vec.n > 0 {
            pg_rs_call(index, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w6a_fsm_release(index, vec.ext.cast_const().cast(), vec.n),
                )
            });
        }
        let _ = sift_pg_mcxt_switch(old_cx);
        delete_mcxt(index, cx);
    }
}
pub(crate) unsafe fn sift_scope_am_release_superseded(
    index: *mut sift_abi::HostRel,
    old_root_ptr: *const SiftPartDesc,
    new_root_ptr: &SiftPartDesc,
) {
    unsafe {
        let (old_root, new_root) = (&*old_root_ptr, &*new_root_ptr);
        let (cx, old_cx) = crate::f2::scope::store::common::mcxt_create_switch(
            index,
            c"sift scope release superseded",
            false,
        );
        let (mut old_p, mut new_p) = (ptr::null_mut(), ptr::null_mut());
        let mut old_dj = CScopeDeltaJournalHdr::default();
        let mut new_dj = CScopeDeltaJournalHdr::default();
        let open_part =
            |blk: u32, gen_id: u64, dst: &mut *mut sift_pg_col::host::types::CSiftPart| {
                pg_rs_call(index, |eb| {
                    crate::status_of(eb, sift_pg_w5b_part_open(index, blk, gen_id, dst))
                });
            };
        open_part(old_root.header_blk, old_root.part_gen, &mut old_p);
        open_part(new_root.header_blk, new_root.part_gen, &mut new_p);
        let old_is_dj = sift_scope_dj_read_hdr(index, old_p, &mut old_dj);
        let new_is_dj = sift_scope_dj_read_hdr(index, new_p, &mut new_dj);
        if new_is_dj && !old_is_dj && new_dj.base_header_blk == old_root.header_blk {
            let _ = sift_pg_mcxt_switch(old_cx);
            delete_mcxt(index, cx.cast());
            return;
        }
        let mut vec = CExtVec {
            ext: ptr::null_mut(),
            n: 0,
            cap: 0,
        };
        pg_rs_call(index, |eb| {
            crate::status_of(
                eb,
                sift_pg_w6a_part_blocks_init(index.cast(), old_p, &mut vec),
            )
        });
        if old_is_dj {
            if new_is_dj && new_dj.base_header_blk == old_dj.base_header_blk {
                release_old_blocks(index, &vec, old_cx, cx.cast());
                return;
            }
            pg_rs_call(index, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w6a_part_blocks_add(
                        index,
                        old_dj.base_header_blk,
                        old_dj.base_part_gen,
                        &mut vec,
                    ),
                )
            });
            open_part(old_dj.base_header_blk, old_dj.base_part_gen, &mut old_p);
        }
        if new_is_dj {
            pg_rs_call(index, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5b_part_open(
                        index,
                        new_dj.base_header_blk,
                        new_dj.base_part_gen,
                        &mut new_p,
                    ),
                )
            });
        }
        let old_sec = sift_pg_w5a_part_section(old_p, SEC_SCOPE_COW_DIR);
        let new_sec = sift_pg_w5a_part_section(new_p, SEC_SCOPE_COW_DIR);
        if !old_sec.is_null() {
            let old_dir = &*sift_scope_cow_open(
                index,
                old_p,
                sift_pg_w5a_part_section(old_p, SEC_SCOPE_HDR).cast(),
            );
            let new_dir = if !new_sec.is_null() {
                Some(&*sift_scope_cow_open(
                    index,
                    new_p,
                    sift_pg_w5a_part_section(new_p, SEC_SCOPE_HDR).cast(),
                ))
            } else {
                None
            };
            let old_n = old_dir.n;
            let new_n = new_dir.map_or(0, |d| d.n);
            let mut old_refs: *mut CCowBlockRef = ptr::null_mut();
            let mut new_blks: *mut u32 = ptr::null_mut();
            if old_n > 0 {
                old_refs = crate::f2::scope::store::common::host_alloc_cur_a8(
                    old_n as usize * size_of::<CCowBlockRef>(),
                    false,
                )
                .cast();
                let spans = (old_dir as *const CScopeCowDir)
                    .add(1)
                    .cast::<CScopeCowSpan>();
                for (i, sp) in opt_slice(spans, old_n as usize).iter().enumerate() {
                    *old_refs.add(i) = CCowBlockRef {
                        header_blk: sp.header_blk,
                        pad: 0,
                        part_gen: sp.part_gen,
                    };
                }
            }
            if let Some(nd) = new_dir
                && new_n > 0
            {
                let mut eb = SiftErrBuf::default();
                new_blks = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    new_n as usize * size_of::<u32>(),
                    4,
                    false,
                    &mut eb,
                )
                .cast();
                let spans = (nd as *const CScopeCowDir).add(1).cast::<CScopeCowSpan>();
                for i in 0..new_n as usize {
                    *new_blks.add(i) = (*spans.add(i)).header_blk;
                }
            }
            let (mut drop_refs, mut ndrop) = (ptr::null_mut(), 0u32);
            crate::pg_result(index, || {
                sift_rs_f2b_diff_cow_superseded(
                    opt_slice(old_refs, old_n as usize),
                    opt_slice(new_blks, new_n as usize),
                    INVALID_BLOCK_NUMBER,
                    &mut drop_refs,
                    &mut ndrop,
                )
            });
            for &dr in opt_slice(drop_refs, ndrop as usize) {
                pg_rs_call(index, |eb| {
                    crate::status_of(
                        eb,
                        sift_pg_w6a_part_blocks_add(index, dr.header_blk, dr.part_gen, &mut vec),
                    )
                });
            }
            sift_pg_base::guard::free_opt(drop_refs);
            sift_pg_base::guard::free_opt(old_refs);
            sift_pg_base::guard::free_opt(new_blks);
        }
        release_old_blocks(index, &vec, old_cx, cx.cast());
    }
}
