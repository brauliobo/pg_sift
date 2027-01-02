use super::*;
#[derive(Clone, Debug)]
pub(crate) struct ColDeltaParts {
    pub nparts: c_int,
    pub parts: Vec<u32>,
}
pub(crate) fn plan_col_delta_parts(ops: &CDerivedOps, plan: &CPlanSnapshot) -> ColDeltaParts {
    let pv = PlanSnapshotView::new(plan);
    let nparts = pv.raw().npartitions() as i32;
    if !sift_derived_track_col_delta(ops) {
        return ColDeltaParts { nparts, parts: Vec::new() };
    }
    let mut parts = Vec::new();
    for (pe, tv) in pv.partitions().iter().zip(pv.tails().iter()) {
        if tv.has_col_delta {
            parts.push(pe.part_id as u32);
        }
    }
    ColDeltaParts { nparts, parts }
}
pub(crate) fn sift_host_derived_l1_parts_current_pg(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    ops: &CDerivedOps,
    ledger: &SiftDerivedLedger,
    plan: &CPlanSnapshot,
    sync_stamps: bool,
    unchanged: &[u64],
    prev_gens: c_int,
) -> bool {
    unsafe {
        let o = ops;
        let mut spec: *const crate::preagg::api::abi::CPreaggIndexSpec = ptr::null();
        let mut bloom = 0u64;
        if o.col_delta_bloom.is_some() || (o.kind == SIFT_AM_PREAGG && sync_stamps) {
            spec = sift_host_derived_ops_prepare(ops, heap, index, base);
            if spec.is_null() {
                return false;
            }
            if let Some(f) = o.col_delta_bloom {
                bloom = f(spec);
            }
        }
        let base_rel = base.rel;
        let mut vis = [0u64; 73];
        bloom = open_cd_vis(sift_pg_base::pg::held(base_rel.cast::<sift_abi::HostRel>()), bloom, &mut vis);
        let pv = PlanSnapshotView::new(plan);
        let preagg = if o.kind == SIFT_AM_PREAGG { spec.as_ref() } else { None };
        let check = SourceCheck::new(&*index.as_ptr(), o, base, Some(pv.raw()), preagg, ledger, true);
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
                        plan,
                        i,
                        &*core::ptr::from_ref(part).cast::<SiftPartDesc>(),
                        bloom,
                        &mut vis,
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
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_host_derived_plan_get(base_rel: Option<&sift_abi::HostRel>, hydrate: bool, count_hydration: bool, manifest_ver_out: &mut u64, total_rows_out: &mut u64,) -> *const c_void => { { let mut plan = sift_plan_cache_get::<CPlanSnapshot>( base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), sift_f2c_current_mem_ctx(), ); #[cfg(feature = "testing")] if count_hydration && !(*plan).has_tails() { sift_test_derived_plan_hydrations += 1; } #[cfg(not(feature = "testing"))] let _ = count_hydration; if hydrate { crate::host::sift_plan_ensure_hydrated( base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), (&raw mut plan).cast(), sift_f2c_current_mem_ctx(), ); } *manifest_ver_out = (*plan).manifest_version; *total_rows_out = (*plan).total_rows; plan.cast() } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_plan_hydrate(base_rel: Option<&sift_abi::HostRel>, plan_ptr: &mut *const c_void) => { { crate::host::sift_plan_ensure_hydrated( base_rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), ptr::from_mut(plan_ptr).cast(), sift_f2c_current_mem_ctx(), ); } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_scope_snapshot_end(build: &SiftDerivedBuild<'_>) => { { build.mem.finish(); } };
}
#[inline]
pub(crate) fn sift_host_derived_scope_post_publish(
    index: &sift_abi::HostRel,
    superseded: &SiftPartDesc,
    build: &SiftDerivedBuild<'_>,
) {
    {
        if let Some(root) = (*build).ledger.records.first() {
            sift_scope_am_release_superseded(index, superseded, &root.part);
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_scope_needs_repack(index: &sift_abi::HostRel, build: &SiftDerivedBuild<'_>) -> bool => { (*build).ledger.records.first().is_some_and(|root| { crate::f2::scope::store::cow::api::sift_scope_cow_needs_repack(index, &root.part) }) };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_is_preagg_global(index: &sift_abi::HostRel) -> bool => { { sift_preagg_index_granularity(index.as_ptr()) == SIFT_PREAGG_GLOBAL } };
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
pub(crate) fn sift_host_derived_pub_can_write(cost: u64) -> bool {
    sift_maint_step_can_write_est(sift_f2_step_budget(), cost, true)
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_progress_phase(name: &core::ffi::CStr, total: u64) => { { sift_progress_build_phase(name.as_ptr(), total) } };
}
#[inline]
pub(crate) fn sift_host_derived_stat_add_rescanned(rows: u64) {
    sift_stat_add(SIFT_STAT_BASE_ROWS_RESCANNED, rows as i64)
}
#[inline]
pub(crate) fn sift_host_derived_step_watch_rel(oid: u32) {
    sift_maint_step_watch_rel(oid)
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_index_quarantined(index: &sift_abi::HostRel) -> bool => { { sift_index_quarantined(index.as_ptr()) } };
}
#[inline]
pub(crate) fn sift_host_derived_skip_dep_quarantined() {
    crate::host::sift_maint_skip(SKIP_QUARANTINED_DEPENDENCY as _)
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_progress_begin_rollup(index: &sift_abi::HostRel) -> bool => { { sift_progress_begin(index.as_ptr(), SIFT_JOB_ROLLUP) } };
}
#[inline]
pub(crate) fn sift_host_derived_progress_end_more(began: bool, more: bool) {
    sift_progress_end_more(began, more)
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_new_gen(index: &sift_abi::HostRel) -> u64 => { { sift_manifest_new_gen(index.as_ptr(), 1) } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_tail_shrink_standby(index: &sift_abi::HostRel) -> bool => { { pod_cast::<_, CTailShrinkRes>(crate::host::sift_fsm_tail_shrink(&*index.as_ptr(), false)).standby_skipped } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_request_tail_shrink(index: &sift_abi::HostRel) => { { let _ = crate::host::sift_f2_maint_request(index.as_ptr(), SIFT_MK_TAIL_SHRINK, 0, ptr::null()); } };
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) sift_host_derived_meta_note_ok(index: &sift_abi::HostRel, start_ts: i64) => { { sift_col_meta_note_ok(&*index.as_ptr(), SIFT_JOB_ROLLUP, start_ts, false) } };
}
#[inline]
pub(crate) fn sift_host_derived_maint_budget_bytes() -> u64 {
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64
}
