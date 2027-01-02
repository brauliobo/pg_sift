use crate::scope::store::caches::CProbeEnv;
use crate::scope::store::cfg::structs::{CColDef, CF2Store};
use crate::scope::store::unnamed::CParBgPolicyEnv;
use crate::shared::CSiftPartTailView;
use core::ffi::{c_char, c_void};
use sift_abi::HostRel;
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
pub(crate) fn sift_pg_part_swap_read_page(
    part: &mut sift_pg_col::host::types::CSiftPart,
    rp: Option<&mut c_void>,
    mask: u8,
    saved_rp: &mut *mut c_void,
    saved_mask: &mut u8,
) {
    let mut a_p2 = core::ptr::null_mut();
    let mut a_u2: u64 = 0;
    let rp_p = rp.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_part_set_read_page_part_swap_read_page(
            part,
            rp_p.cast(),
            u64::from(mask),
            &raw mut a_p2,
            &raw mut a_u2,
        );
        *saved_rp = a_p2.cast();
        *saved_mask = a_u2 as u8;
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_part_granule_hdrlen(part: *const sift_pg_col::host::types::CSiftPart) -> u32 => crate::scope::store::pg::reads::sift_f2s_pg_part_granule_hdrlen(part) as u32;
    pub(crate) sift_pg_preagg_ngranules(pp: *const c_void) -> u32 => crate::scope::store::pg::reads::sift_f2s_pg_preagg_ngranules(pp.cast()) as u32;
}
#[inline]
pub(crate) fn sift_pg_w6a_index_info_read(
    info: &sift_abi::PgIndexInfo,
    workers_out: &mut i32,
    concurrent_out: &mut bool,
) {
    let info = core::ptr::from_ref(info);
    unsafe {
        *workers_out = sift_pg_sys::pg_iinfo_parallel_workers(info.cast());
        *concurrent_out = info.cast::<u8>().byte_add(sift_pg_sys::pg_layout().index_concurrent).cast::<bool>().read();
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_partentry_at_watermark(e: *const c_void) -> bool => crate::scope::store::pg::reads::sift_f2s_pg_partentry_has_l1_count(e.cast()) != 0;
}
/* ---- Pure-Query Small Helpers (op 24 & 25 & 26-33) ---- */
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_store_is_table(st: *const sift_pg_table::types::CSiftF2Store) -> bool => (*(*st).host).host_kind == crate::f2::consts::SIFT_F2_HOST_TABLE;
    pub(crate) sift_pg_list_meas_slots(lm: *const c_void) -> u32 => crate::scope::store::pg::reads::sift_f2s_pg_scope_list_meas_slots(lm.cast()) as u32;
    pub(crate) sift_pg_f2_delta_attnum(st: *const sift_pg_table::types::CSiftF2Store, leaf: i32) -> i16 => crate::scope::store::pg::reads::sift_f2s_pg_f2_delta_attnum(i64::from(leaf), st) as i16;
    pub(crate) sift_pg_col_value_lanes(d: *const CColDef) -> i32 => crate::scope::store::pg::reads::sift_f2s_pg_col_def_value_lanes(d.cast()) as i32;
    pub(crate) sift_pg_rowbuf_is_group(rb: *const c_void, leaf: i32) -> bool => crate::scope::store::pg::reads::sift_f2s_pg_rowbuf_is_group(i64::from(leaf), rb.cast(),) != 0;
    pub(crate) sift_pg_col_def_is_present(d: *const c_void) -> bool => crate::scope::store::pg::reads::sift_f2s_pg_col_def_is_present(d.cast()) != 0;
    pub(crate) sift_pg_scope_njournals(sp: *const sift_abi::handles::SiftAggSpec) -> i32 => crate::scope::store::pg::reads::sift_f2s_pg_scope_njournals(sp.cast()) as i32;
}
pub(crate) fn sift_pg_w4_pair_types(member: u32, key: u32) -> bool {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_f2s_int_type(u64::from(member), u64::from(key)) != 0 }
}
pub(crate) fn sift_pg_w4_preagg_dv_current<R>(rec: &R, d: &CSiftPartDesc) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_preagg_dv_current(
            core::ptr::from_ref(rec).cast(),
            core::ptr::from_ref(d).cast(),
        ) != 0
    }
}
pub(crate) fn sift_pg_w4_derived_is_slice<R>(rec: &R) -> bool {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_derived_is_slice(core::ptr::from_ref(rec).cast()) != 0 }
}
pub(crate) fn sift_pg_w4_derived_granule_span<R>(rec: &R) -> u32 {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_derived_granule_span(core::ptr::from_ref(rec).cast()) as u32 }
}
pub(crate) fn sift_pg_w4_derived_payload_slot<R>(rec: &R, phys_g: u32) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_derived_payload_slot(
            core::ptr::from_ref(rec).cast(),
            u64::from(phys_g),
        ) as u32
    }
}
pub(crate) fn sift_pg_w4_pag_cell_size<C>(cd: &C) -> u32 {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_pag_cell_size(core::ptr::from_ref(cd).cast()) as u32 }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_pdel_idx_has(px: *const c_void, tid: u64) -> bool => crate::scope::store::pg::reads::sift_f2s_pg_pdel_idx_has(px.cast(), tid) != 0;
    pub(crate) sift_pg_w5a_pdel_may_hit_part(px: *const c_void, d: *const CSiftPartDesc) -> bool => crate::scope::store::pg::reads::sift_f2s_pg_part_tid_excludes(px.cast(), d.cast(),) != 0;
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_l0_bounds_wanted(store: *const CF2Store, tail: *const CSiftPartTailView, ks: *const c_void) -> bool => crate::scope::store::pg::reads::sift_f2s_pg_f2_l0_bounds_wanted(store.cast(), tail.cast(), ks.cast(),) != 0;
}
pub(crate) fn sift_pg_reconcile_should_rebuild<C>(cost: &C) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_scope_reconcile_should_rebuild(core::ptr::from_ref(cost).cast())
            != 0
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_par_maint_ok(storage: *const c_void, heap: *mut HostRel) -> bool => crate::scope::store::refresh::main_rt::sift_f2s_par_maint_ok(&*storage.cast(), sift_pg_base::pg::held(heap));
    pub(crate) sift_pg_tail_blocks_from(ext: *const CSiftExtent, next: u32, cut: u32) -> u64 => crate::scope::store::pg::reads::sift_f2s_pg_tail_blocks_from(ext.cast(), u64::from(next), u64::from(cut),);
}
/* ---- Close / Release / Env / Registration / Bridge Sync / Progress ---- */
#[inline]
pub(crate) fn sift_pg_w4_table_close_nolock(heap: &HostRel) {
    unsafe {
        sift_pg_base::pg::externs::table_close(heap.as_ptr(), sift_pg_base::pg::LockMode::NO_LOCK.as_raw());
    }
}
#[inline]
#[cfg(feature = "testing")]
pub(crate) fn sift_pg_w4_rel_close_nolock(rel: &HostRel) {
    unsafe {
        sift_pg_base::pg::externs::relation_close(rel.as_ptr(), sift_pg_base::pg::LockMode::NO_LOCK.as_raw());
    }
}
#[inline]
#[cfg(feature = "testing")]
pub(crate) fn sift_pg_w4_index_close_nolock(rel: &HostRel) {
    unsafe {
        sift_pg_base::pg::externs::index_close(rel.as_ptr(), sift_pg_base::pg::LockMode::NO_LOCK.as_raw());
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_index_close_share(rel: *mut HostRel) {
    unsafe {
        sift_pg_base::pg::externs::index_close(rel, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
    }
}
pub(crate) fn sift_pg_file_close(f: i32) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_file_close(i64::from(f)) };
}
#[inline]
pub(crate) fn sift_pg_mc_spans_release(sp_buf: &mut [u64]) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_f2_spans_release(sp_buf.as_mut_ptr().cast());
    }
}
#[inline]
pub(crate) fn sift_pg_fsm_note_orphans(rel: &HostRel) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_fsm_note_orphans(rel.as_ptr());
    }
}
pub(crate) fn sift_pg_delta_stats_merge(into: &mut [u64; 16], x: &[u64; 16]) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_delta_stats_merge(into.as_mut_ptr().cast(), x.as_ptr().cast())
    };
}
#[inline]
pub(crate) fn sift_pg_probe_env(rel: &HostRel, ix: &sift_abi::HostRel, snap: &sift_abi::HostSnap, out: &mut CProbeEnv) {
    unsafe {
        let _ = crate::scope::store::pg::reads::sift_f2s_pg_f2_rel_hash(rel.as_ptr(), ix.as_ptr(), snap.as_ptr(), out);
    }
}
#[inline]
pub(crate) fn sift_pg_par_bg_env<S>(storage: Option<&S>, heap: &HostRel, out: &mut CParBgPolicyEnv) {
    let sp = storage.map_or(core::ptr::null(), |s| core::ptr::from_ref(s).cast());
    unsafe {
        let _ = crate::scope::store::pg::reads::sift_f2s_pg_worker_paced(sp, heap.as_ptr(), out);
    }
}
pub(crate) struct ReadinessContext {
    pub serializable: bool,
    pub mvcc: bool,
    pub cacheable: bool,
    pub epoch: u64,
    pub base_oid: u32,
    pub summary_oid: u32,
    pub invalidation: u64,
    pub command: u32,
    pub snapshot_command: u32,
}

pub(crate) fn readiness_context(
    base: &HostRel,
    summary: Option<&HostRel>,
    snap: Option<&sift_abi::HostSnap>,
) -> ReadinessContext {
    let (mut flags, mut epoch, mut base_oid, mut summary_oid, mut invalidation, mut command, mut snapshot_command) =
        (0, 0, 0, 0, 0, 0, 0);
    unsafe {
        super::reads::sift_f2s_pg_col_plan_memo_readiness_env(
            base.as_ptr(),
            summary.map_or(core::ptr::null_mut(), HostRel::as_ptr),
            snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
            &mut flags,
            &mut epoch,
            &mut base_oid,
            &mut summary_oid,
            &mut invalidation,
            &mut command,
            &mut snapshot_command,
        );
    }
    ReadinessContext {
        serializable: flags & 1 != 0,
        mvcc: flags & 2 != 0,
        cacheable: flags & 12 == 12,
        epoch,
        base_oid: base_oid as u32,
        summary_oid: summary_oid as u32,
        invalidation,
        command: command as u32,
        snapshot_command: snapshot_command as u32,
    }
}
pub(crate) fn sift_pg_w6a_plan_memo_ctx(plan_out: &mut u64, inval_out: &mut u64, cid_out: &mut u32) -> bool {
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    let mut a_u3: u64 = 0;
    let ok = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_col_plan_memo_w6a_plan_memo_ctx(
            &raw mut a_u1,
            &raw mut a_u2,
            &raw mut a_u3,
        ) != 0
    };
    if ok {
        *plan_out = a_u1;
        *inval_out = a_u2;
        *cid_out = a_u3 as u32;
    }
    ok
}
#[inline]
pub(crate) fn sift_pg_probe_register_syscache() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_syscache_register() };
}
pub(crate) fn sift_pg_unnamed_register() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_callback_unnamed_register() };
}
pub(crate) fn sift_pg_unnamed_xact_touch() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_touch_unnamed_xact_touch() };
}
pub(crate) fn sift_pg_bridge_register_cbs() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_callback_bridge_register_cbs() };
}
pub(crate) fn sift_pg_bridge_unpin_lockrel(lock_rel: u64) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_horizon_vacuum_read_end_lockrel(lock_rel) };
}
pub(crate) fn sift_pg_w6a_bridge_register_exit() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_shm_register_before_exit_w6a_bridge_register_exit() };
}
pub(crate) fn sift_pg_w6a_bridge_register_xact() {
    let _ = unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_touch_w6a_bridge_register_xact() };
}
pub(crate) fn sift_pg_w6b_par_worker_reg_exit() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_shm_register_before_exit_w6b_par_worker_reg_exit() };
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_pool_detach_register(ldr: *mut c_void, pool: *mut c_void, cancel: bool) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_cancel_on_dsm_detach(ldr.cast(), pool, u64::from(cancel));
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_sfs_init(sfs: *mut c_void, ldr: *mut c_void) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_shared_file_set_init(sfs.cast(), ldr.cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_sfs_attach(sfs: *mut c_void, seg: *mut c_void) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_shared_file_set_attach(sfs.cast(), seg);
    }
}
pub(crate) fn sift_pg_w6a_bridge_shm_cached() -> *mut c_void {
    let mut a_p0 = core::ptr::null_mut();
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_w6a_bridge_payload(&raw mut a_p0);
        a_p0
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w6a_bridge_stripe(loc: *const CRelFileLocator) -> i32 => (sift_pg_base::hash::locator_hash((*loc).spc_oid, (*loc).db_oid, (*loc).rel_number) % 8) as i32;
}
pub(crate) fn sift_pg_w6a_bridge_lock(stripe: i32, exclusive: bool, raw_lwlock: bool) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_f2s_bridge_lock_acquire(
            i64::from(stripe),
            u64::from(exclusive),
            u64::from(raw_lwlock),
        )
    };
}
pub(crate) fn sift_pg_w6a_bridge_unlock(stripe: i32, raw_lwlock: bool) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_lwlock_release(i64::from(stripe), u64::from(raw_lwlock)) };
}
pub(crate) fn sift_pg_w6a_bridge_cv_prepare(stripe: i32) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_condition_variable_prepare_to_sleep(i64::from(stripe)) };
}
pub(crate) fn sift_pg_w6a_bridge_cv_sleep(stripe: i32, ms: i32) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_condition_variable_timed_sleep(i64::from(stripe), i64::from(ms))
    };
}
pub(crate) fn sift_pg_w6a_bridge_cv_cancel() {
    unsafe {
        let _ = sift_pg_sys::pg::ConditionVariableCancelSleep();
    }
}
pub(crate) fn sift_pg_w6a_bridge_cv_broadcast(stripe: i32) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_condition_variable_broadcast(i64::from(stripe)) };
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_lineage_lock_try(rel: *mut HostRel) -> bool => sift_pg_base::pg::externs::ConditionalLockPage(rel, 0xFFFF_F805, sift_pg_base::abi::consts::EXCLUSIVE_LOCK,);
}
#[inline]
pub(crate) fn sift_pg_lineage_unlock(rel: &HostRel) {
    unsafe {
        sift_pg_base::pg::externs::UnlockPage(rel.as_ptr(), 0xFFFF_F805, sift_pg_base::abi::consts::EXCLUSIVE_LOCK);
    }
}
#[inline]
pub(crate) fn sift_pg_w6a_unlock_heap(heap_oid: u32, heap: Option<&HostRel>, locked: bool) {
    unsafe {
        if !heap.is_none() {
            sift_pg_base::pg::externs::relation_close(
                heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                sift_pg_base::pg::LockMode::NO_LOCK.as_raw(),
            );
        }
        if locked {
            sift_pg_sys::pg::UnlockRelationOid(heap_oid, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
        }
    }
}
pub(crate) fn sift_pg_w6b_scan_progress(blocks: u64, rows: u64) {
    let _ = unsafe { crate::scope::store::pg::reads::sift_f2s_pg_w6b_scan_progress(blocks, rows) };
}
pub(crate) fn sift_pg_w6b_granule_progress(rows: u32, blocks: u64, report: bool) {
    let _ = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_progress_build_rows(u64::from(rows), blocks, u64::from(report))
    };
}
pub(crate) fn sift_pg_w6b_progress_incr_part_done(heap: &HostRel) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_pgstat_progress_incr_param(heap.as_ptr()) };
}
pub(crate) fn sift_pg_w6b_progress_par_incr_part() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_pgstat_progress_parallel_incr_param() };
}
#[inline]
pub(crate) fn sift_pg_w6b_progress_set_parts_total(heap: &HostRel, total: i64, is_part_out: &mut bool) {
    unsafe {
        *is_part_out =
            crate::scope::store::pg::reads::sift_f2s_pg_w6b_progress_set_parts_total(total, heap.as_ptr()) != 0;
    }
}
/* ---- Throwing Part A Leaves (Errors, Gates, Callbacks, Mcxt, IO, Part/Manifest) ---- */
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_seg_corrupt(rel: *mut HostRel, part_gen: u64, msg: *const c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_seg_corrupt(rel, msg.cast(), part_gen, err,) });
    pub(crate) sift_pg_corrupt(rel: *mut HostRel, msg: *const c_char) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_corrupt(rel, msg.cast(), err,) });
    pub(crate) sift_pg_damage_other_data(msg: *const c_char, hint: *const c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_damage_other_data(msg.cast(), hint.cast(), err,) });
    pub(crate) sift_pg_invariant_fail(msg: *const c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_invariant_fail(msg.cast(), err,) });
    pub(crate) sift_pg_bad_opt_err(opt: *const c_char, val: *const c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_bad_opt_err(opt.cast(), val.cast(), err,) });
    pub(crate) sift_pg_unsupported_member_err(key_name: *const c_char, is_table: bool, rel: *mut HostRel) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_unsupported_member_err(key_name.cast(), rel, u64::from(is_table), err,) });
    pub(crate) sift_pg_limit_exceeded_err(msg: *const c_char, detail: *const c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_limit_exceeded_err(msg.cast(), detail.cast(), err,) });
    pub(crate) sift_pg_w4_unsupported_dims_err() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_w4_unsupported_dims_err(err) });
    pub(crate) sift_pg_w5b_open_stale_err(rel: *mut HostRel, ord: i32, state: u8, missing: u64) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_w5b_open_stale_err(i64::from(ord), rel, u64::from(state), missing, err,) });
    pub(crate) sift_pg_w6a_err_budget_small(budget: u64, pub_cost: u64) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_error_w6a_err_budget_small(budget, pub_cost, err,) });
    pub(crate) gate_scope() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_scope(err) });
    #[cfg(feature = "testing")] pub(crate) gate_scope_lookup() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_scope_lookup(err) });
    pub(crate) gate_scope_handoff() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_scope_handoff(err) });
    pub(crate) gate_scope_handoff_end() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_scope_handoff_end(err) });
    pub(crate) gate_scope_next() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_scope_next(err) });
    pub(crate) gate_build_scan() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_build_scan(err) });
    pub(crate) gate_scope_deltas() -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_gate_scope_deltas(err) });
}
