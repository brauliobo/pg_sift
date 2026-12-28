use super::*;
pub(crate) unsafe fn sift_host_derived_plan_has_col_delta(
    ops: *const c_void,
    plan: *const CPlanSnapshot,
    nparts_out: &mut c_int,
    cd_parts_out: &mut *mut u32,
    ncd_out: &mut c_int,
) -> bool {
    unsafe {
        let pl = plan;
        *nparts_out = (*pl).npartitions;
        *cd_parts_out = ptr::null_mut();
        *ncd_out = 0;
        if !sift_derived_track_col_delta(ops.cast()) {
            return false;
        }
        let mut cd_parts: *mut u32 = ptr::null_mut();
        let mut ncd: c_int = 0;
        for i in 0..(*pl).npartitions {
            if (*(*pl).tails.add(i as usize)).has_col_delta {
                if cd_parts.is_null() {
                    cd_parts = host_alloc_bytes(
                        ((*pl).npartitions.max(1) as usize) * size_of::<u32>(),
                        false,
                    )
                    .cast();
                }
                *cd_parts.add(ncd as usize) = (*(*pl).partitions.add(i as usize)).part_id as u32;
                ncd += 1;
            }
        }
        *cd_parts_out = cd_parts;
        *ncd_out = ncd;
        ncd > 0
    }
}
pub(crate) struct SiftHostDerivedL1PartsCurrentPgArgs {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) ops: *const CDerivedOps,
    pub(crate) ledger: *const SiftDerivedLedger,
    pub(crate) plan: *const CPlanSnapshot,
    pub(crate) sync_stamps: bool,
    pub(crate) unchanged: *const c_void,
    pub(crate) prev_gens: c_int,
}
pub(crate) unsafe fn sift_host_derived_l1_parts_current_pg(
    SiftHostDerivedL1PartsCurrentPgArgs {
        heap,
        index,
        base,
        ops,
        ledger,
        plan,
        sync_stamps,
        unchanged,
        prev_gens,
    }: SiftHostDerivedL1PartsCurrentPgArgs,
) -> bool {
    unsafe {
        let o = &*ops;
        let mut spec: *const crate::preagg::api::abi::CPreaggIndexSpec = ptr::null();
        let mut bloom = 0u64;
        if o.col_delta_bloom.is_some() || (o.kind == SIFT_AM_PREAGG && sync_stamps) {
            spec = sift_host_derived_ops_prepare(ops.cast(), heap, index, base.cast());
            if spec.is_null() {
                return false;
            }
            if let Some(f) = o.col_delta_bloom {
                bloom = f(spec);
            }
        }
        let base_rel = (*base).rel;
        let mut vis = [0u64; 73];
        bloom = open_cd_vis(base_rel.cast(), bloom, vis.as_mut_ptr().cast());
        let pl = plan;
        let mut count: c_int = 0;
        for i in 0..(*pl).npartitions {
            let list = &*(*pl).partlists.add(i as usize);
            for j in 0..(list.nparts as usize) {
                let part = list.parts.add(j);
                if (*part).level == 0 {
                    continue;
                }
                #[cfg(feature = "testing")]
                {
                    sift_test_derived_l1_parts_walked += 1;
                }
                count += 1;
                if !unchanged.is_null() && sift_u64set_has(unchanged.cast(), (*part).part_gen) {
                    continue;
                }
                let old = sift_derived_record(ledger, (*part).part_gen);
                if old.is_null() {
                    return false;
                }
                let src = sift_derived_source_part(
                    base_rel.cast(),
                    plan.cast(),
                    i,
                    part.cast(),
                    bloom,
                    vis.as_mut_ptr().cast(),
                );
                if !sift_derived_source_current(SiftDerivedSourceCurrentArgs {
                    index,
                    base: base.cast(),
                    ops: ops.cast(),
                    ledger,
                    source: &src,
                    old,
                    cd_base: base.cast(),
                    plan: plan.cast(),
                    spec,
                }) {
                    return false;
                }
            }
        }
        count == prev_gens
    }
}
pub(crate) unsafe fn sift_host_derived_plan_get(
    base_rel: *mut sift_abi::HostRel,
    hydrate: bool,
    count_hydration: bool,
    manifest_ver_out: &mut u64,
    total_rows_out: &mut u64,
) -> *const c_void {
    unsafe {
        let mut plan = sift_plan_cache_get(base_rel, sift_f2c_current_mem_ctx());
        #[cfg(feature = "testing")]
        if count_hydration && (*plan).tails.is_null() {
            sift_test_derived_plan_hydrations += 1;
        }
        #[cfg(not(feature = "testing"))]
        let _ = count_hydration;
        if hydrate {
            sift_plan_ensure_hydrated(base_rel, &mut plan, sift_f2c_current_mem_ctx());
        }
        *manifest_ver_out = (*plan).manifest_version;
        *total_rows_out = (*plan).total_rows;
        plan.cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_plan_hydrate(
    base_rel: *mut sift_abi::HostRel,
    plan_ptr: *mut *const c_void,
) {
    unsafe {
        sift_plan_ensure_hydrated(base_rel, plan_ptr.cast(), sift_f2c_current_mem_ctx());
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_snapshot_end(build: *mut SiftDerivedBuildPrefix) {
    unsafe {
        let m = (*build).mem;
        if !m.is_null() {
            sift_mem_end(m.cast());
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_delta_only(
    base_rel: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    prev: *const SiftDerivedLedger,
    plan: *const sift_abi::handles::Plan,
) -> bool {
    unsafe { sift_scope_am_delta_only(base_rel, index, prev, plan) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_pre_publish(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    build: *mut c_void,
    superseded_out: &mut SiftPartDesc,
) -> bool {
    unsafe { sift_scope_am_replay_lineage(heap, index, base, build, superseded_out) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_post_publish(
    index: *mut sift_abi::HostRel,
    superseded: &SiftPartDesc,
    build: *const SiftDerivedBuildPrefix,
) {
    unsafe {
        let rec = (*build).ledger.records;
        sift_scope_am_release_superseded(index, superseded, &(*rec).part);
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_scope_needs_repack(
    index: *mut sift_abi::HostRel,
    build: *const SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        let rec = (*build).ledger.records;
        sift_scope_cow_needs_repack(index, &(*rec).part)
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_is_preagg_global(index: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL }
}
#[inline]
pub(crate) fn sift_host_derived_backpressure(index: *mut sift_abi::HostRel) -> bool {
    if sift_fsm_quarantine_backpressure_min(index, 1) {
        sift_maint_skip(SKIP_STORAGE_PRESSURE);
        return true;
    }
    false
}
#[inline]
pub(crate) unsafe fn sift_host_derived_max_transform_seq(
    base_rel: *mut sift_abi::HostRel,
    ver: u64,
) -> u64 {
    unsafe { sift_transform_max_seq_at_version(base_rel, ver) }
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
pub(crate) unsafe fn sift_host_derived_index_quarantined(index: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_index_quarantined(index) }
}
#[inline]
pub(crate) fn sift_host_derived_skip_dep_quarantined() {
    sift_maint_skip(SKIP_QUARANTINED_DEPENDENCY)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_begin_rollup(
    index: *mut sift_abi::HostRel,
) -> bool {
    unsafe { sift_progress_begin(index, SIFT_JOB_ROLLUP) }
}
#[inline]
pub(crate) fn sift_host_derived_progress_end_more(began: bool, more: bool) {
    sift_progress_end_more(began, more)
}
#[inline]
pub(crate) unsafe fn sift_host_derived_new_gen(index: *mut sift_abi::HostRel) -> u64 {
    unsafe { sift_manifest_new_gen(index, 1) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_tail_shrink_standby(index: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_fsm_tail_shrink(index, false).standby_skipped }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_request_tail_shrink(index: *mut sift_abi::HostRel) {
    unsafe {
        let _ = sift_f2_maint_request(index, SIFT_MK_TAIL_SHRINK, 0, ptr::null());
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_meta_note_ok(index: *mut sift_abi::HostRel, start_ts: i64) {
    unsafe { sift_col_meta_note_ok(index, SIFT_JOB_ROLLUP, start_ts, false) }
}
#[inline]
pub(crate) fn sift_host_derived_maint_budget_bytes() -> u64 {
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64
}
