use super::*;
use crate::abi::consts::SIFT_DTRIG_NONE;
use crate::scope::store::chunk::cow::open_directory;
use crate::scope::store::cow::rt::{link, repack};
use core::cell::Cell;
use sift_f2_scope_store::cur_bridge_alg::diff_superseded_cow_spans;
use sift_pg_base::pg::RegisteredSnap;
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static STEP_NOTED_FULL_BUILD: Cell<bool> = const { Cell::new(false) };
}
#[inline]
pub(super) unsafe fn note_scope_full_build(kind: &core::ffi::CStr, rebuilt_parts: u64, count_full: bool) {
    STEP_NOTED_FULL_BUILD.with(|f| f.set(true));
    unsafe { sift_pg_w6a_note_full_build(kind, rebuilt_parts) };
    if count_full {
        with_refreshes(|r| r.full += 1);
    }
}
pub(super) unsafe fn track_scope_record(
    index: &sift_abi::HostRel,
    build: &mut SiftDerivedBuild<'_>,
    rec: &mut SiftDerivedRecord,
) {
    if rec.part.part_gen != rec.link.derived_gen {
        build.publication_admitted = true;
        rec.link.derived_gen = rec.part.part_gen;
        unsafe {
            crate::pg_result(index.as_ptr(), || build.guard.track_part(&rec.part, 0));
            sift_f2s_unnamed_named(index.as_ptr());
        }
    }
}
pub(super) unsafe fn link_covered_rows(
    index: &sift_abi::HostRel,
    base: &sift_abi::HostRel,
    root: &SiftDerivedRecord,
    build: &mut SiftDerivedBuild<'_>,
) {
    if build.ledger.links_base_rows {
        return;
    }
    let (mut meta, plan) = unsafe { super::open_summary_plan(base, index, root) };
    unsafe {
        build.ledger.header.total_linked_rows = sift_f2s_named_rows(base, &*plan, &meta);
        build.ledger.links_base_rows = true;
        build.ledger.scope_absorbed = meta.absorbed.len() > 0;
        sift_scope_meta_close(&mut meta);
    }
}
pub unsafe extern "C" fn sift_rs_f2b_am_build(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base_ptr: *const CDerivedBase,
    previous: *const SiftDerivedLedger,
    plan: *const CPlanSnapshot,
    build_ptr: *mut SiftDerivedBuild<'_>,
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
            build: build_ptr.cast(),
            publication_cost: build.publication_cost,
        };
        let mut parts: CManifestRead = FromZeros::new_zeroed();
        parts.entries = if !plan.is_null() { (*plan).raw_partitions() } else { ptr::null_mut() };
        parts.n = if !plan.is_null() { (*plan).npartitions() as i32 } else { 0 };
        parts.version = build.ledger.header.synced_base_manifest_version;
        let run = if !info.is_null() {
            let (mut workers, mut concurrent) = (0i32, false);
            sift_pg_w6a_index_info_read(info, &mut workers, &mut concurrent);
            CF2ScopeRun { workers, concurrent, sort_resident: false, maintenance: false, _pad: 0 }
        } else {
            let workers = sift_f2s_par_bg_workers((&raw const storage).cast(), &*heap);
            CF2ScopeRun { workers, concurrent: true, sort_resident: false, maintenance: true, _pad: 0 }
        };
        let old = if !previous.is_null() { sift_pg_w6a_derived_record(&*previous, 1) } else { ptr::null() };
        let prev_staging = if !previous.is_null() {
            sift_pg_w6a_derived_record(&*previous, SIFT_SCOPE_STAGING_SRC_GEN)
        } else {
            ptr::null()
        };
        let keep_ready = !old.is_null() && (*previous).header.derived_state == SIFT_DERIVED_READY;
        let mut record: SiftDerivedRecord = if !old.is_null() {
            *old
        } else {
            let mut r: SiftDerivedRecord = FromZeros::new_zeroed();
            r.link.src_gen = 1;
            r
        };
        let mut staging: SiftDerivedRecord = if !prev_staging.is_null() {
            *prev_staging
        } else {
            let mut r: SiftDerivedRecord = FromZeros::new_zeroed();
            r.link.src_gen = SIFT_SCOPE_STAGING_SRC_GEN;
            r
        };
        if build.trigger == SIFT_DTRIG_NONE && (old.is_null() || !prev_staging.is_null()) {
            build.trigger = SIFT_DTRIG_SCOPE_PAIRS;
        }
        let Some(snap) =
            crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || Ok(RegisteredSnap::fresh()?))
        else {
            return SIFT_MSTEP_MORE;
        };
        let mut cfg = CScopeCfgFull::default();
        sift_f2s_storage_cfg((&raw const storage).cast(), base.store, 0, &mut cfg);
        let scope =
            ScopeBuild { heap, rel: base.rel, store: &*base.store, base: &cfg, mr: &parts, snap: snap.as_ptr() };
        if !scope.buildable(build.am_state.cast::<CScopeInput>().as_mut()) {
            build.ledger.header.derived_state = SIFT_DERIVED_STALE;
            return SIFT_MSTEP_DONE;
        }
        let building = !previous.is_null() && (*previous).header.derived_state == SIFT_DERIVED_BUILDING;
        let step_cap = if info.is_null() { cap } else { 0 };
        let entry_bytes = sift_pg_w6a_maint_step_bytes();
        let (mut has_staging, mut result) = (false, SIFT_SCOPE_REFRESH_REBUILD);
        if !prev_staging.is_null() {
            result = scope.refresh_separate(&storage, &mut staging.part, step_cap, true, staging.link.src_dv_gen);
            if result == SIFT_SCOPE_REFRESH_MORE {
                has_staging = true;
            } else if result == SIFT_SCOPE_REFRESH_READY || result == SIFT_SCOPE_REFRESH_FRONTIER {
                record.part = staging.part;
                if staging.part.part_gen == (*prev_staging).part.part_gen {
                    record.link.derived_gen = staging.part.part_gen;
                    build.publication_admitted = true;
                }
                note_scope_full_build(c"fallback", parts.n.max(0) as u64, true);
            }
        } else if sift_f2_cube::part_local::should_refresh_old(!old.is_null(), building, step_cap, run.workers) {
            let started = sift_pg_w6a_maint_step_bytes();
            result = scope.refresh_separate(&storage, &mut record.part, step_cap, building, record.link.src_dv_gen);
            if result != SIFT_SCOPE_REFRESH_MORE {
                record.link.src_dv_gen = 0;
            }
            if result == SIFT_SCOPE_REFRESH_READY
                && record.part.part_gen == (*old).part.part_gen
                && !building
                && sift_scope_cow_needs_repack(&*index, &record.part)
                && !crate::pg_result_val(Some(&*index), || {
                    repack(&*index, build_ptr.cast(), &mut record.part, storage.publication_cost, started)
                })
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
                let avail = if step_cap > storage.publication_cost { step_cap - storage.publication_cost } else { 1 };
                let cur = sift_host_current_mcxt();
                pg_rs_call(index, |eb| {
                    sift_pg_mcxt_create(
                        sift_pg_base::pg::context(cur),
                        c"sift scope quantum slice".as_ptr(),
                        false,
                        &mut slice_cx,
                        eb,
                    )
                });
                let sliced = crate::pg_result_val(base.rel.cast::<sift_abi::HostRel>().as_ref(), || {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(slice_cx);
                    crate::scope::store::refresh::rt::sift_f2b_hook_input_slice_budget_run(
                        base.rel.cast::<sift_abi::HostRel>().as_ref(),
                        saved_state.cast(),
                        (&raw const parts).cast(),
                        avail,
                        &mut partial_build,
                        &mut total_parts,
                    )
                });
                if !sliced.is_null() {
                    slice_nparts = (*sliced).nparts();
                    frontier = (*(*sliced).frontier).sums.max_gen;
                    build.am_state = sliced.cast();
                } else {
                    delete_mcxt(&*index, sift_pg_base::pg::context(slice_cx));
                    slice_cx = ptr::null_mut();
                }
            }
            let target = if partial_build && keep_ready { &mut staging } else { &mut record };
            target.link.src_dv_gen = frontier;
            let built_ref = scope.build_separate(&storage, None, Some((&run, !info.is_null(), &mut target.part)));
            build.am_state = saved_state;
            if !slice_cx.is_null() {
                delete_mcxt(&*index, sift_pg_base::pg::context(slice_cx));
            }
            if (built_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                let total_in = if total_parts > 0 {
                    u64::from(total_parts)
                } else if !saved_state.is_null() {
                    u64::from((*saved_state.cast::<CScopeInput>()).nparts())
                } else {
                    u64::from(parts.part_count())
                };
                sift_pg_w6a_progress_build_inputs(
                    if partial_build { u64::from(slice_nparts) } else { total_in },
                    if partial_build && total_in > u64::from(slice_nparts) {
                        total_in - u64::from(slice_nparts)
                    } else {
                        0
                    },
                );
                result = if partial_build { SIFT_SCOPE_REFRESH_MORE } else { SIFT_SCOPE_REFRESH_READY };
                if partial_build {
                    if !keep_ready {
                        build.ledger.header.derived_state = SIFT_DERIVED_BUILDING;
                    }
                    has_staging = keep_ready;
                } else {
                    let kind = if old.is_null() { c"initial" } else { c"fallback" };
                    note_scope_full_build(kind, parts.n.max(0) as u64, !old.is_null());
                }
            } else {
                result = SIFT_SCOPE_REFRESH_DEFERRED;
            }
        }
        drop(snap);
        if result == SIFT_SCOPE_REFRESH_DEFERRED {
            if sift_pg_w6a_maint_step_lock_waiter() {
                return SIFT_MSTEP_BUSY;
            }
            if sift_pg_w6a_maint_step_active() && entry_bytes == 0 && sift_pg_w6a_maint_step_bytes() == 0 {
                let budget = sift_pg_w6a_f2_step_budget();
                crate::pg_result(index, || sift_pg_w6a_err_budget_small(budget, storage.publication_cost));
            }
            return SIFT_MSTEP_MORE;
        }
        if has_staging {
            track_scope_record(&*index, build, &mut staging);
            crate::pg_result(index, || build.append(&record, false));
            crate::pg_result(index, || link(&*index, &record.part, Some(&staging.part), build));
            crate::pg_result(index, || build.append(&staging, false));
            link_covered_rows(&*index, &*base.rel.cast(), &record, build);
            return SIFT_MSTEP_MORE;
        }
        track_scope_record(&*index, build, &mut record);
        append_and_link_record(&*index, &*base.rel, build, &record);
        if result == SIFT_SCOPE_REFRESH_MORE || result == SIFT_SCOPE_REFRESH_FRONTIER {
            SIFT_MSTEP_MORE
        } else {
            SIFT_MSTEP_DONE
        }
    }
}
pub(crate) unsafe fn sift_scope_am_replay_lineage(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base_ptr: &CDerivedBase,
    build_ptr: *mut SiftDerivedBuild<'_>,
    superseded: &mut SiftPartDesc,
) -> bool {
    unsafe {
        let (base, build) = (base_ptr, &mut *build_ptr);
        let Some(base_rel) = base.rel.as_ref() else { return false };
        let Some(mut root) = build.ledger.records.first().copied() else {
            return false;
        };
        let bmeta = read_col_meta(base_rel);
        if bmeta.manifest_version <= build.ledger.header.synced_base_manifest_version {
            return false;
        }
        let (before, mut plan) = (root.part, ptr::null());
        crate::pg_result(base.rel, || {
            sift_pg_w4_plan_cache_get(base.rel.cast::<sift_abi::HostRel>().as_ref(), &mut plan)
        });
        crate::pg_result(base.rel, || {
            sift_pg_w6a_plan_ensure_hydrated(base.rel.cast::<sift_abi::HostRel>().as_ref(), &mut plan)
        });
        let mut parts: CManifestRead = FromZeros::new_zeroed();
        parts.entries = (*plan).raw_partitions();
        parts.n = (*plan).npartitions() as i32;
        parts.version = (*plan).manifest_version;
        let storage = CScopeStorageFull {
            base: base.rel.cast(),
            summaries: index.as_ptr().cast(),
            summary_gen: 0,
            build: build_ptr.cast(),
            publication_cost: build.publication_cost,
        };
        let Some(snap) = crate::pg_result_val(Some(index), || Ok(RegisteredSnap::fresh()?)) else {
            return false;
        };
        let mut cfg = CScopeCfgFull::default();
        sift_f2s_storage_cfg((&raw const storage).cast(), base.store, 0, &mut cfg);
        let scope = ScopeBuild {
            heap: heap.as_ptr(),
            rel: base.rel,
            store: &*base.store,
            base: &cfg,
            mr: &parts,
            snap: snap.as_ptr(),
        };
        let mut res = scope.refresh_separate(&storage, &mut root.part, 0, false, 0);
        if res == SIFT_SCOPE_REFRESH_REBUILD {
            let run = CF2ScopeRun {
                workers: sift_f2s_par_bg_workers((&raw const storage).cast(), heap),
                concurrent: true,
                sort_resident: false,
                maintenance: true,
                _pad: 0,
            };
            let saved_state = build.am_state;
            build.am_state = ptr::null_mut();
            let built_ref = scope.build_separate(&storage, None, Some((&run, cfg.report_progress, &mut root.part)));
            build.am_state = saved_state;
            if (built_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                if !STEP_NOTED_FULL_BUILD.with(|f| f.replace(true)) {
                    note_scope_full_build(c"fallback", parts.n.max(0) as u64, true);
                }
                res = SIFT_SCOPE_REFRESH_READY;
            } else {
                res = SIFT_SCOPE_REFRESH_DEFERRED;
            }
        }
        drop(snap);
        if res != SIFT_SCOPE_REFRESH_READY {
            return false;
        }
        build.ledger.header.synced_base_manifest_version = (*plan).manifest_version;
        if root.part.part_gen == before.part_gen {
            return false;
        }
        *superseded = before;
        root.link.derived_gen = root.part.part_gen;
        crate::pg_result(index.as_ptr(), || build.guard.track_part(&root.part, 0));
        sift_f2s_unnamed_named(index.as_ptr());
        build.ledger.reset_scope_records();
        append_and_link_record(index, &*base.rel, build, &root);
        true
    }
}
unsafe fn append_and_link_record(
    index: &sift_abi::HostRel,
    base_rel: &sift_abi::HostRel,
    build: &mut SiftDerivedBuild<'_>,
    rec: &SiftDerivedRecord,
) {
    unsafe {
        crate::pg_result(index.as_ptr(), || build.append(rec, false));
        crate::pg_result(index.as_ptr(), || link(index, &rec.part, None, build));
        link_covered_rows(index, base_rel, rec, build);
    }
}
unsafe fn release_old_blocks(
    index: &sift_abi::HostRel,
    vec: &CExtVec,
    old_cx: sift_pg_base::pg::PgMcxtGuard,
    cx: &sift_abi::HostMemCtx,
) {
    unsafe {
        let (ext, n) = (vec.ext.cast_const().cast(), vec.n);
        drop(old_cx);
        if n > 0 {
            crate::pg_result(index.as_ptr(), || {
                crate::scope::store::types::sift_pg_fsm_release(
                    index,
                    sift_pg_base::guard::opt_slice(ext, n as usize),
                    0,
                )
            });
        }
        delete_mcxt(index, cx);
    }
}
pub(crate) unsafe fn sift_scope_am_release_superseded(
    index: &sift_abi::HostRel,
    old_root_ptr: &SiftPartDesc,
    new_root_ptr: &SiftPartDesc,
) {
    unsafe {
        let (old_root, new_root) = (old_root_ptr, &*new_root_ptr);
        let (cx, old_cx) =
            crate::f2::scope::store::common::mcxt_create_switch(Some(index), c"sift scope release superseded", false);
        let open_part = |blk, gen_id| {
            crate::pg_result_val(Some(index), || {
                crate::scope::store::pg_leaf::sift_pg_part_open(Some(index), blk, gen_id)
            })
            .as_ptr()
        };
        let mut old_p = open_part(old_root.header_blk, old_root.part_gen);
        let mut new_p = open_part(new_root.header_blk, new_root.part_gen);
        let old_dj = crate::pg_result_val(Some(index), || journal_header(Some(index), &*old_p));
        let new_dj = crate::pg_result_val(Some(index), || journal_header(Some(index), &*new_p));
        if old_dj.is_none() && new_dj.is_some_and(|dj| dj.base_header_blk == old_root.header_blk) {
            drop(old_cx);
            delete_mcxt(index, sift_pg_base::pg::context(cx.cast()));
            return;
        }
        let mut vec = CExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
        crate::pg_result(index.as_ptr(), || sift_pg_w6a_part_blocks_init(index.as_ptr().cast(), old_p, &mut vec));
        if let Some(old_dj) = old_dj {
            if new_dj.is_some_and(|dj| dj.base_header_blk == old_dj.base_header_blk) {
                release_old_blocks(index, &vec, old_cx, sift_pg_base::pg::context(cx.cast()));
                return;
            }
            crate::pg_result(index.as_ptr(), || {
                sift_pg_w6a_part_blocks_add(index, old_dj.base_header_blk, old_dj.base_part_gen, &mut vec)
            });
            old_p = open_part(old_dj.base_header_blk, old_dj.base_part_gen);
        }
        if let Some(new_dj) = new_dj {
            new_p = open_part(new_dj.base_header_blk, new_dj.base_part_gen);
        }
        crate::pg_result(index.as_ptr(), || {
            if let Some(old) = open_directory(Some(index), &*old_p)? {
                let new = open_directory(Some(index), &*new_p)?;
                let old_refs: Vec<_> = old.spans.iter().map(|s| (s.header_blk, s.part_gen)).collect();
                let new_blks: Vec<_> = new.into_iter().flat_map(|d| d.spans).map(|s| s.header_blk).collect();
                for (blk, gen_id) in diff_superseded_cow_spans(&old_refs, &new_blks, INVALID_BLOCK_NUMBER) {
                    sift_pg_w6a_part_blocks_add(index, blk, gen_id, &mut vec)?;
                }
            }
            Ok(())
        });
        release_old_blocks(index, &vec, old_cx, sift_pg_base::pg::context(cx.cast()));
    }
}
