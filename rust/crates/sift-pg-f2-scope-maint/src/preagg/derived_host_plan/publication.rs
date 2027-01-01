use super::*;
use crate::f2::preagg::common::host_alloc_array;
#[derive(Copy, Clone, Debug)]
pub(crate) struct ColDeltaParts {
    pub nparts: c_int,
    pub parts: *mut u32,
    pub ncd: c_int,
}
pub(crate) unsafe fn plan_col_delta_parts(ops: &CDerivedOps, plan: *const CPlanSnapshot) -> ColDeltaParts {
    unsafe {
        let pv = PlanSnapshotView::new(&*plan);
        let nparts = pv.raw().npartitions() as i32;
        if !sift_derived_track_col_delta(ops) {
            return ColDeltaParts { nparts, parts: ptr::null_mut(), ncd: 0 };
        }
        let mut cd_parts: *mut u32 = ptr::null_mut();
        let mut ncd: c_int = 0;
        for (pe, tv) in pv.partitions().iter().zip(pv.tails().iter()) {
            if tv.has_col_delta {
                if cd_parts.is_null() {
                    cd_parts = host_alloc_array::<u32>(nparts.max(1) as usize, false);
                }
                *cd_parts.add(ncd as usize) = pe.part_id as u32;
                ncd += 1;
            }
        }
        ColDeltaParts { nparts, parts: cd_parts, ncd }
    }
}
pub(crate) unsafe fn sift_host_derived_l1_parts_current_pg(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const CDerivedBase,
    ops: &CDerivedOps,
    ledger: &SiftDerivedLedger,
    plan: *const CPlanSnapshot,
    sync_stamps: bool,
    unchanged: &[u64],
    prev_gens: c_int,
) -> bool {
    unsafe {
        let o = ops;
        let mut spec: *const crate::preagg::api::abi::CPreaggIndexSpec = ptr::null();
        let mut bloom = 0u64;
        if o.col_delta_bloom.is_some() || (o.kind == SIFT_AM_PREAGG && sync_stamps) {
            spec = sift_host_derived_ops_prepare(ops, heap, index, base.cast());
            if spec.is_null() {
                return false;
            }
            if let Some(f) = o.col_delta_bloom {
                bloom = f(spec);
            }
        }
        let base_rel = (*base).rel;
        let mut vis = [0u64; 73];
        bloom =
            open_cd_vis(sift_pg_base::pg::held(base_rel.cast::<sift_abi::HostRel>()), bloom, vis.as_mut_ptr().cast());
        let pv = PlanSnapshotView::new(&*plan);
        let preagg = if o.kind == SIFT_AM_PREAGG { spec.as_ref() } else { None };
        let check = SourceCheck::new(&*index.as_ptr(), o, &*base, Some(pv.raw()), preagg, ledger, true);
        let mut count: c_int = 0;
        for i in 0..pv.npartitions() {
            if crate::pg_result_val(Some(index), || {
                pv.visit_parts(&*base_rel, i, |part| {
                    let i = i as c_int;
                    if part.level == 0 {
                        return core::ops::ControlFlow::Continue(());
                    }
                    #[cfg(feature = "testing")]
                    {
                        sift_test_derived_l1_parts_walked += 1;
                    }
                    count += 1;
                    if unchanged.binary_search(&part.part_gen).is_ok() {
                        return core::ops::ControlFlow::Continue(());
                    }
                    let Some((_, old)) = crate::pg_result_val(Some(index), || ledger.find(part.part_gen)) else {
                        return core::ops::ControlFlow::Break(());
                    };
                    let src = sift_derived_source_part(
                        base_rel.cast::<sift_abi::HostRel>().as_ref(),
                        plan.cast(),
                        i,
                        core::ptr::from_ref(part).cast(),
                        bloom,
                        vis.as_mut_ptr().cast(),
                    );
                    if !crate::pg_result_val(Some(index), || check.current(&src, &old)) {
                        return core::ops::ControlFlow::Break(());
                    }
                    core::ops::ControlFlow::Continue(())
                })
            })
            .is_break()
            {
                return false;
            }
        }
        count == prev_gens
    }
}
pub(crate) unsafe fn sift_host_derived_plan_get(
    base_rel: Option<&sift_abi::HostRel>,
    hydrate: bool,
    count_hydration: bool,
    manifest_ver_out: &mut u64,
    total_rows_out: &mut u64,
) -> *const c_void {
    unsafe {
        let mut plan = sift_plan_cache_get::<CPlanSnapshot>(
            base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            sift_f2c_current_mem_ctx(),
        );
        #[cfg(feature = "testing")]
        if count_hydration && !(*plan).has_tails() {
            sift_test_derived_plan_hydrations += 1;
        }
        #[cfg(not(feature = "testing"))]
        let _ = count_hydration;
        if hydrate {
            crate::host::sift_plan_ensure_hydrated(
                base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                (&raw mut plan).cast(),
                sift_f2c_current_mem_ctx(),
            );
        }
        *manifest_ver_out = (*plan).manifest_version;
        *total_rows_out = (*plan).total_rows;
        plan.cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_plan_hydrate(
    base_rel: Option<&sift_abi::HostRel>,
    plan_ptr: *mut *const c_void,
) {
    unsafe {
        crate::host::sift_plan_ensure_hydrated(
            base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
            plan_ptr.cast(),
            sift_f2c_current_mem_ctx(),
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_snapshot_end(build: *mut SiftDerivedBuild<'_>) {
    unsafe {
        let m = (*build).mem.as_ptr();
        if !m.is_null() {
            sift_mem_end(m);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_delta_only(
    base_rel: Option<&sift_abi::HostRel>,
    index: &sift_abi::HostRel,
    prev: &SiftDerivedLedger,
    plan: *const sift_pg_sys::pg::Plan,
) -> bool {
    unsafe {
        crate::f2::scope::store::am_rt::sift_scope_am_delta_only(
            base_rel,
            index,
            &*core::ptr::from_ref(prev).cast(),
            &*plan.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_pre_publish(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
    build: *mut c_void,
    superseded_out: &mut SiftPartDesc,
) -> bool {
    unsafe {
        crate::f2::scope::store::am_rt::sift_scope_am_replay_lineage(
            heap,
            index,
            &*base.cast(),
            build.cast(),
            superseded_out,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_post_publish(
    index: &sift_abi::HostRel,
    superseded: &SiftPartDesc,
    build: *const SiftDerivedBuild<'_>,
) {
    unsafe {
        if let Some(root) = (*build).ledger.records.first() {
            sift_scope_am_release_superseded(index, superseded, &root.part);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_needs_repack(
    index: &sift_abi::HostRel,
    build: *const SiftDerivedBuild<'_>,
) -> bool {
    unsafe {
        (*build)
            .ledger
            .records
            .first()
            .is_some_and(|root| crate::f2::scope::store::cow::api::sift_scope_cow_needs_repack(index, &root.part))
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_is_preagg_global(index: &sift_abi::HostRel) -> bool {
    unsafe { sift_preagg_index_granularity(index.as_ptr()) == SIFT_PREAGG_GLOBAL }
}
#[inline]
pub(crate) fn sift_host_derived_backpressure(index: &sift_abi::HostRel) -> bool {
    if sift_fsm_quarantine_backpressure_min(index, 1) {
        crate::host::sift_maint_skip(SKIP_STORAGE_PRESSURE as _);
        return true;
    }
    false
}
#[inline]
pub(crate) unsafe fn sift_host_derived_max_transform_seq(base_rel: *mut sift_abi::HostRel, ver: u64) -> u64 {
    unsafe { sift_transform_max_seq_at_version(&*base_rel, ver) }
}
#[inline]
pub(crate) fn sift_host_derived_pub_can_write(cost: u64) -> bool {
    sift_maint_step_can_write_est(sift_f2_step_budget(), cost, true)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_phase(name: *const c_char, total: u64) {
    unsafe { sift_progress_build_phase(name, total) }
}
#[inline]
pub(crate) fn sift_host_derived_stat_add_rescanned(rows: u64) {
    sift_stat_add(SIFT_STAT_BASE_ROWS_RESCANNED, rows as i64)
}
#[inline]
pub(crate) fn sift_host_derived_step_watch_rel(oid: u32) {
    sift_maint_step_watch_rel(oid)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_index_quarantined(index: &sift_abi::HostRel) -> bool {
    unsafe { sift_index_quarantined(index.as_ptr()) }
}
#[inline]
pub(crate) fn sift_host_derived_skip_dep_quarantined() {
    crate::host::sift_maint_skip(SKIP_QUARANTINED_DEPENDENCY as _)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_begin_rollup(index: &sift_abi::HostRel) -> bool {
    unsafe { sift_progress_begin(index.as_ptr(), SIFT_JOB_ROLLUP) }
}
#[inline]
pub(crate) fn sift_host_derived_progress_end_more(began: bool, more: bool) {
    sift_progress_end_more(began, more)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_new_gen(index: &sift_abi::HostRel) -> u64 {
    unsafe { sift_manifest_new_gen(index.as_ptr(), 1) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_tail_shrink_standby(index: &sift_abi::HostRel) -> bool {
    unsafe { pod_cast::<_, CTailShrinkRes>(crate::host::sift_fsm_tail_shrink(&*index.as_ptr(), false)).standby_skipped }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_request_tail_shrink(index: &sift_abi::HostRel) {
    unsafe {
        let _ = crate::host::sift_f2_maint_request(index.as_ptr(), SIFT_MK_TAIL_SHRINK, 0, ptr::null());
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_meta_note_ok(index: &sift_abi::HostRel, start_ts: i64) {
    unsafe { sift_col_meta_note_ok(&*index.as_ptr(), SIFT_JOB_ROLLUP, start_ts, false) }
}
#[inline]
pub(crate) fn sift_host_derived_maint_budget_bytes() -> u64 {
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64
}
