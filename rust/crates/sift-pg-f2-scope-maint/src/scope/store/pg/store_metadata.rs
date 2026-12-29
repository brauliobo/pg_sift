use crate::scope::store::caches::{CProbeEnv, CSiftScopeSpan};
use crate::scope::store::cfg::structs::{CColDef, CF2Store};
use crate::scope::store::unnamed::CParBgPolicyEnv;
use crate::shared::CSiftPartTailView;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::{CRelFileLocator, CSiftExtent, CSiftManifestScopeRef};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
pub(crate) unsafe fn sift_pg_part_swap_read_page(
    part: *mut sift_pg_col::host::types::CSiftPart,
    rp: *mut c_void,
    mask: u8,
    saved_rp: &mut *mut c_void,
    saved_mask: &mut u8,
) {
    let mut a_p2 = core::ptr::null_mut();
    let mut a_u2: u64 = 0;
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_part_set_read_page_part_swap_read_page(
            part,
            rp.cast(),
            u64::from(mask),
            &raw mut a_p2,
            &raw mut a_u2,
        );
        *saved_rp = a_p2.cast();
        *saved_mask = a_u2 as u8;
    }
}
pub(crate) unsafe fn sift_pg_w5a_part_granule_hdrlen(
    part: *const sift_pg_col::host::types::CSiftPart,
) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_part_granule_hdrlen(part.cast_mut()) as u32
    }
}
pub(crate) unsafe fn sift_pg_preagg_ngranules(pp: *const c_void) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_preagg_ngranules(pp.cast_mut().cast()) as u32
    }
}
pub(crate) unsafe fn sift_pg_plan_scopes(
    plan: *const sift_abi::handles::Plan,
    scopes_out: *mut *const CSiftManifestScopeRef,
    nscopes_out: *mut i32,
) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_plan_scopes(
            plan.cast(),
            scopes_out.cast(),
            nscopes_out,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6a_index_info_read(
    info: *const sift_abi::PgIndexInfo,
    workers_out: &mut i32,
    concurrent_out: &mut bool,
) {
    unsafe {
        *workers_out = sift_pg_sys::pg_iinfo_parallel_workers(info.cast());
        *concurrent_out = info
            .cast::<u8>()
            .byte_add(sift_pg_sys::pg_layout().index_concurrent)
            .cast::<bool>()
            .read();
    }
}
pub(crate) unsafe fn sift_pg_partentry_at_watermark(e: *const c_void) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_partentry_has_l1_count(e.cast_mut().cast()) != 0
    }
}
pub(crate) unsafe fn sift_pg_w5a_col_map_info(
    map: *const c_void,
    leaf: i32,
    phys_out: *mut i32,
    mode_out: *mut i32,
    missing_null_out: *mut bool,
) {
    let mut a_i0: i64 = 0;
    let mut a_i1: i64 = 0;
    let mut a_i2: i64 = 0;
    let mut a_u1: u64 = 0;
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_w5a_col_map_info(
            i64::from(leaf),
            map.cast_mut().cast(),
            &raw mut a_i0,
            &raw mut a_i1,
            &raw mut a_i2,
            &raw mut a_u1,
        );
        sift_pg_base::guard::write_opt(phys_out, a_i1 as i32);
        sift_pg_base::guard::write_opt(mode_out, a_i2 as i32);
        sift_pg_base::guard::write_opt(missing_null_out, a_u1 != 0);
    }
}
/* ---- Pure-Query Small Helpers (op 24 & 25 & 26-33) ---- */
pub(crate) unsafe fn sift_pg_store_is_table(st: *const sift_pg_table::types::CSiftF2Store) -> bool {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_store_is_table(st.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_list_meas_slots(lm: *const c_void) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_scope_list_meas_slots(lm.cast_mut().cast())
            as u32
    }
}
pub(crate) unsafe fn sift_pg_f2_delta_attnum(
    st: *const sift_pg_table::types::CSiftF2Store,
    leaf: i32,
) -> i16 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_f2_delta_attnum(i64::from(leaf), st.cast_mut())
            as i16
    }
}
pub(crate) unsafe fn sift_pg_col_value_lanes(d: *const CColDef) -> i32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_col_def_value_lanes(d.cast_mut().cast()) as i32
    }
}
pub(crate) unsafe fn sift_pg_rowbuf_is_group(rb: *const c_void, leaf: i32) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_rowbuf_is_group(
            i64::from(leaf),
            rb.cast_mut().cast(),
        ) != 0
    }
}
pub(crate) unsafe fn sift_pg_u64set_has(set: *const c_void, key: u64) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_u64set_has(set.cast_mut().cast(), key) != 0
    }
}
pub(crate) unsafe fn sift_pg_col_def_is_present(d: *const c_void) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_col_def_is_present(d.cast_mut().cast()) != 0
    }
}
pub(crate) unsafe fn sift_pg_scope_njournals(sp: *const sift_abi::handles::SiftAggSpec) -> i32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_scope_njournals(sp.cast_mut().cast()) as i32
    }
}
pub(crate) fn sift_pg_w4_pair_types(member: u32, key: u32) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_f2s_int_type(u64::from(member), u64::from(key))
            != 0
    }
}
pub(crate) unsafe fn sift_pg_w4_preagg_dv_current<R>(
    rec: *const R,
    d: *const CSiftPartDesc,
) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_preagg_dv_current(
            rec.cast_mut().cast(),
            d.cast_mut().cast(),
        ) != 0
    }
}
pub(crate) unsafe fn sift_pg_w4_derived_is_slice<R>(rec: *const R) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_derived_is_slice(rec.cast_mut().cast()) != 0
    }
}
pub(crate) unsafe fn sift_pg_w4_derived_granule_span<R>(rec: *const R) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_derived_granule_span(rec.cast_mut().cast())
            as u32
    }
}
pub(crate) unsafe fn sift_pg_w4_derived_payload_slot<R>(rec: *const R, phys_g: u32) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_derived_payload_slot(
            rec.cast_mut().cast(),
            u64::from(phys_g),
        ) as u32
    }
}
pub(crate) unsafe fn sift_pg_w4_pag_cell_size<C>(cd: *const C) -> u32 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_pag_cell_size(cd.cast_mut().cast()) as u32
    }
}
pub(crate) unsafe fn sift_pg_pdel_may_hit_granule<P>(px: *const P, tix: *const c_void) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_pdel_idx_may_hit_granule(
            px.cast_mut().cast(),
            tix.cast_mut().cast(),
        ) != 0
    }
}
pub(crate) unsafe fn sift_pg_w5a_pdel_idx_has(px: *const c_void, tid: u64) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_pdel_idx_has(px.cast_mut().cast(), tid) != 0
    }
}
pub(crate) unsafe fn sift_pg_w5a_pdel_may_hit_part(
    px: *const c_void,
    d: *const CSiftPartDesc,
) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_part_tid_excludes(
            px.cast_mut().cast(),
            d.cast_mut().cast(),
        ) != 0
    }
}
pub(crate) unsafe fn sift_pg_w5a_cdi_changes(cd: *const c_void, g: u32) -> *const c_void {
    let mut a_p1 = core::ptr::null_mut();
    unsafe {
        (crate::scope::store::pg::reads::sift_f2s_pg_changes(
            cd.cast_mut(),
            u64::from(g),
            &raw mut a_p1,
        ) as usize as *const u8)
            .cast()
    }
}
pub(crate) unsafe fn sift_pg_w5a_cdi_gran_remaps(gm: *const c_void) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_cdi_gran_remaps(gm.cast_mut().cast()) != 0
    }
}
pub(crate) unsafe fn sift_pg_w5a_l0_bounds_wanted(
    store: *const CF2Store,
    tail: *const CSiftPartTailView,
    ks: *const c_void,
) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_f2_l0_bounds_wanted(
            store.cast_mut().cast(),
            tail.cast_mut().cast(),
            ks.cast_mut().cast(),
        ) != 0
    }
}
pub(crate) unsafe fn sift_pg_reconcile_should_rebuild<C>(cost: *const C) -> bool {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_scope_reconcile_should_rebuild(
            cost.cast_mut().cast(),
        ) != 0
    }
}
pub(crate) unsafe fn sift_pg_par_maint_ok(storage: *const c_void, heap: *mut HostRel) -> bool {
    unsafe { crate::scope::store::refresh::main_rt::sift_f2s_par_maint_ok(storage.cast(), heap) }
}
pub(crate) unsafe fn sift_pg_tail_blocks_from(ext: *const CSiftExtent, next: u32, cut: u32) -> u64 {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_tail_blocks_from(
            ext.cast_mut().cast(),
            u64::from(next),
            u64::from(cut),
        )
    }
}
/* ---- Close / Release / Env / Registration / Bridge Sync / Progress ---- */
pub(crate) unsafe fn sift_pg_w4_table_close_nolock(heap: *mut HostRel) {
    unsafe { sift_pg_base::pg::externs::table_close(heap, 0) };
}
pub(crate) unsafe fn sift_pg_w4_rel_close_nolock(rel: *mut HostRel) {
    unsafe { sift_pg_base::pg::externs::relation_close(rel, 0) };
}
pub(crate) unsafe fn sift_pg_w4_index_close_nolock(rel: *mut HostRel) {
    unsafe { sift_pg_base::pg::externs::index_close(rel, 0) };
}
pub(crate) unsafe fn sift_pg_w6b_index_close_share(rel: *mut HostRel) {
    unsafe {
        sift_pg_base::pg::externs::index_close(rel, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK)
    };
}
pub(crate) unsafe fn sift_pg_w6b_buffile_close(f: *mut *mut sift_abi::HostBufFile, unwind: bool) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_buffile_close_unwind(
            f.cast(),
            u64::from(unwind),
        )
    };
}
pub(crate) unsafe fn sift_pg_w6b_buffile_delete_fs(fs: *mut c_void, name: *const c_char) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_buf_file_delete_file_set(
            fs.cast(),
            name.cast_mut().cast(),
        )
    };
}
pub(crate) fn sift_pg_file_close(f: i32) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_file_close(i64::from(f)) };
}
pub(crate) unsafe fn sift_pg_mc_spans_release(sp_buf: *mut c_void) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_f2_spans_release(sp_buf.cast()) };
}
pub(crate) unsafe fn sift_pg_cd_part_map_free(map: *mut c_void) {
    if !map.is_null() {
        unsafe { sift_pg_base::pg::externs::sift_col_delta_part_map_free(map.cast()) };
    }
}
pub(crate) unsafe fn sift_pg_replace_delta_close(rdr_buf: *mut c_void) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_close(rdr_buf.cast()) };
}
pub(crate) unsafe fn sift_pg_fsm_note_orphans(rel: *mut HostRel) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_fsm_note_orphans(rel) };
}
pub(crate) unsafe fn sift_pg_delta_stats_merge<D>(into: *mut D, x: *const D) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_delta_stats_merge(
            into.cast(),
            x.cast_mut().cast(),
        )
    };
}
pub(crate) unsafe fn sift_pg_probe_env(
    rel: *mut HostRel,
    ix: *mut sift_abi::HostRel,
    snap: *const sift_abi::HostSnap,
    out: *mut CProbeEnv,
) {
    let _ = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_f2_rel_hash(rel, ix, snap.cast_mut(), out)
    };
}
pub(crate) unsafe fn sift_pg_par_bg_env(
    storage: *const c_void,
    heap: *mut HostRel,
    out: *mut CParBgPolicyEnv,
) {
    let _ = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_worker_paced(
            storage.cast_mut().cast(),
            heap,
            out,
        )
    };
}
pub(crate) unsafe fn sift_pg_readiness_env(
    base: *mut sift_abi::HostRel,
    sum: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    ser: &mut bool,
    mvcc: &mut bool,
    hm: &mut bool,
    ep: &mut u64,
    bo: &mut u32,
    so: &mut u32,
    inv: &mut u64,
    cid: &mut u32,
    scid: &mut u32,
) {
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    let mut a_u3: u64 = 0;
    let mut a_u4: u64 = 0;
    let mut a_u5: u64 = 0;
    let mut a_u6: u64 = 0;
    let mut a_u7: u64 = 0;
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_col_plan_memo_readiness_env(
            base,
            sum.cast(),
            snap,
            &raw mut a_u1,
            &raw mut a_u2,
            &raw mut a_u3,
            &raw mut a_u4,
            &raw mut a_u5,
            &raw mut a_u6,
            &raw mut a_u7,
        );
        *ser = (a_u1 & 1) != 0;
        *mvcc = (a_u1 & 2) != 0;
        *hm = (a_u1 & 12) == 12;
        *ep = a_u2;
        *bo = a_u3 as u32;
        *so = a_u4 as u32;
        *inv = a_u5;
        *cid = a_u6 as u32;
        *scid = a_u7 as u32;
    }
}
pub(crate) fn sift_pg_w6a_plan_memo_ctx(
    plan_out: &mut u64,
    inval_out: &mut u64,
    cid_out: &mut u32,
) -> bool {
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
pub(crate) unsafe fn sift_pg_xs_explain_info(
    es: *mut sift_abi::PgExplainState,
    details_out: &mut bool,
    is_text_out: &mut bool,
) {
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_explain_wanted(
            es,
            &raw mut a_u1,
            &raw mut a_u2,
        );
        *details_out = a_u1 != 0;
        *is_text_out = a_u2 != 0;
    }
}
pub(crate) fn sift_pg_probe_register_syscache() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_syscache_register() };
}
pub(crate) fn sift_pg_unnamed_register() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_callback_unnamed_register() };
}
pub(crate) fn sift_pg_unnamed_xact_touch() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_touch_unnamed_xact_touch() };
}
pub(crate) unsafe fn sift_pg_unnamed_rel_info(
    rel: *mut HostRel,
    loc_out: *mut CRelFileLocator,
    subid_out: &mut u32,
) {
    unsafe {
        crate::scope::store::pg::phase_stats::sift_pg_rel_locator_copy(rel, loc_out);
        *subid_out = sift_pg_base::pg::externs::GetCurrentSubTransactionId();
    }
}
pub(crate) fn sift_pg_bridge_register_cbs() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_xact_callback_bridge_register_cbs() };
}
pub(crate) fn sift_pg_bridge_unpin_lockrel(lock_rel: u64) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_horizon_vacuum_read_end_lockrel(lock_rel)
    };
}
pub(crate) fn sift_pg_w6a_bridge_register_exit() {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_shm_register_before_exit_w6a_bridge_register_exit()
    };
}
pub(crate) fn sift_pg_w6a_bridge_register_xact() {
    let _ = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_xact_touch_w6a_bridge_register_xact()
    };
}
pub(crate) fn sift_pg_w6b_par_worker_reg_exit() {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_shm_register_before_exit_w6b_par_worker_reg_exit(
        )
    };
}
pub(crate) unsafe fn sift_pg_w6b_pool_detach_register(
    ldr: *mut c_void,
    pool: *mut c_void,
    cancel: bool,
) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_cancel_on_dsm_detach(
            ldr.cast(),
            pool,
            u64::from(cancel),
        )
    };
}
pub(crate) unsafe fn sift_pg_w6b_sfs_init(sfs: *mut c_void, ldr: *mut c_void) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_shared_file_set_init(sfs.cast(), ldr.cast())
    };
}
pub(crate) unsafe fn sift_pg_w6b_sfs_attach(sfs: *mut c_void, seg: *mut c_void) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_shared_file_set_attach(sfs.cast(), seg) };
}
pub(crate) fn sift_pg_w6a_bridge_shm_cached() -> *mut c_void {
    let mut a_p0 = core::ptr::null_mut();
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_w6a_bridge_payload(&raw mut a_p0);
        a_p0
    }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_stripe(loc: *const CRelFileLocator) -> i32 {
    unsafe {
        (sift_pg_base::pg::externs::hash_bytes(
            loc.cast(),
            core::mem::size_of::<CRelFileLocator>() as core::ffi::c_int,
        ) % 8) as i32
    }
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
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_lwlock_release(
            i64::from(stripe),
            u64::from(raw_lwlock),
        )
    };
}
pub(crate) fn sift_pg_w6a_bridge_cv_prepare(stripe: i32) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_condition_variable_prepare_to_sleep(i64::from(
            stripe,
        ))
    };
}
pub(crate) fn sift_pg_w6a_bridge_cv_sleep(stripe: i32, ms: i32) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_condition_variable_timed_sleep(
            i64::from(stripe),
            i64::from(ms),
        )
    };
}
pub(crate) fn sift_pg_w6a_bridge_cv_cancel() {
    unsafe {
        let _ = sift_pg_base::pg::externs::ConditionVariableCancelSleep();
    }
}
pub(crate) fn sift_pg_w6a_bridge_cv_broadcast(stripe: i32) {
    unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_condition_variable_broadcast(i64::from(stripe))
    };
}
pub(crate) unsafe fn sift_pg_lineage_lock_try(rel: *mut HostRel) -> bool {
    unsafe {
        sift_pg_base::pg::externs::ConditionalLockPage(
            rel,
            0xFFFF_F805,
            sift_pg_base::abi::consts::EXCLUSIVE_LOCK,
        )
    }
}
pub(crate) unsafe fn sift_pg_lineage_unlock(rel: *mut HostRel) {
    unsafe {
        sift_pg_base::pg::externs::UnlockPage(
            rel,
            0xFFFF_F805,
            sift_pg_base::abi::consts::EXCLUSIVE_LOCK,
        )
    };
}
pub(crate) unsafe fn sift_pg_w6a_unlock_heap(heap_oid: u32, heap: *mut HostRel, locked: bool) {
    unsafe {
        if !heap.is_null() {
            sift_pg_base::pg::externs::relation_close(heap, 0);
        }
        if locked {
            sift_pg_base::pg::externs::UnlockRelationOid(
                heap_oid,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            );
        }
    }
}
pub(crate) fn sift_pg_w6b_scan_progress(blocks: u64, rows: u64) {
    let _ = unsafe { crate::scope::store::pg::reads::sift_f2s_pg_w6b_scan_progress(blocks, rows) };
}
pub(crate) fn sift_pg_w6b_granule_progress(rows: u32, blocks: u64, report: bool) {
    let _ = unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_progress_build_rows(
            u64::from(rows),
            blocks,
            u64::from(report),
        )
    };
}
pub(crate) unsafe fn sift_pg_w6b_progress_incr_part_done(heap: *mut HostRel) {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_pgstat_progress_incr_param(heap) };
}
pub(crate) fn sift_pg_w6b_progress_par_incr_part() {
    unsafe { crate::scope::store::pg::reads::sift_f2s_pg_pgstat_progress_parallel_incr_param() };
}
pub(crate) unsafe fn sift_pg_w6b_progress_set_parts_total(
    heap: *mut HostRel,
    total: i64,
    is_part_out: &mut bool,
) {
    unsafe {
        *is_part_out =
            crate::scope::store::pg::reads::sift_f2s_pg_w6b_progress_set_parts_total(total, heap)
                != 0
    };
}
/* ---- Throwing Part A Leaves (Errors, Gates, Callbacks, Mcxt, IO, Part/Manifest) ---- */
pub(crate) unsafe fn sift_pg_seg_corrupt(
    rel: *mut HostRel,
    part_gen: u64,
    msg: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_seg_corrupt(
            ((rel as *const u8).cast_mut()).cast(),
            msg.cast_mut().cast(),
            part_gen,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_corrupt(
    rel: *mut HostRel,
    msg: *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_corrupt(
            ((rel as *const u8).cast_mut()).cast(),
            msg.cast_mut().cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_damage_other_data(
    msg: *const c_char,
    hint: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_damage_other_data(
            msg.cast_mut().cast(),
            hint.cast_mut().cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_invariant_fail(
    msg: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_invariant_fail(
            msg.cast_mut().cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_bad_opt_err(
    opt: *const c_char,
    val: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_bad_opt_err(
            opt.cast_mut().cast(),
            val.cast_mut().cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_unsupported_member_err(
    key_name: *const c_char,
    is_table: bool,
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_unsupported_member_err(
            key_name.cast_mut().cast(),
            ((rel as *const u8).cast_mut()).cast(),
            u64::from(is_table),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_limit_exceeded_err(
    msg: *const c_char,
    detail: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_limit_exceeded_err(
            msg.cast_mut().cast(),
            detail.cast_mut().cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_w4_unsupported_dims_err() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_w4_unsupported_dims_err(err)
    })
}
pub(crate) unsafe fn sift_pg_w5b_open_stale_err(
    rel: *mut HostRel,
    ord: i32,
    state: u8,
    missing: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_w5b_open_stale_err(
            i64::from(ord),
            ((rel as *const u8).cast_mut()).cast(),
            u64::from(state),
            missing,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_w6a_err_budget_small(
    budget: u64,
    pub_cost: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_error_w6a_err_budget_small(
            budget, pub_cost, err,
        )
    })
}
pub(crate) unsafe fn gate_scope() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_scope(err)
    })
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn gate_scope_lookup() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_scope_lookup(err)
    })
}
pub(crate) unsafe fn gate_scope_handoff() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_scope_handoff(err)
    })
}
pub(crate) unsafe fn gate_scope_handoff_end() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_scope_handoff_end(err)
    })
}
pub(crate) unsafe fn gate_scope_next() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_scope_next(err)
    })
}
pub(crate) unsafe fn gate_build_scan() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_build_scan(err)
    })
}
pub(crate) unsafe fn gate_scope_deltas() -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_gate_scope_deltas(err)
    })
}

pub(crate) unsafe fn sift_pg_call_sec_read_raw(
    f: *const c_void,
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_call_sec_read_raw(
            f.cast_mut(),
            arg,
            dst.cast(),
            off,
            len,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_call_sec_read(
    f: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    let fp = f.map_or(ptr::null(), |g| {
        core::ptr::with_exposed_provenance(g as usize)
    });
    unsafe { sift_pg_call_sec_read_raw(fp, arg, off, len, dst.cast()) }
}
pub(crate) unsafe fn sift_pg_call_write_append(
    f: *const c_void,
    arg: *mut c_void,
    data: *const u8,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_call_write_append(
            f.cast_mut(),
            arg,
            data.cast_mut().cast(),
            len,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_call_write_at(
    f: *const c_void,
    arg: *mut c_void,
    off: u64,
    data: *const u8,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_call_write_at(
            f.cast_mut(),
            arg,
            data.cast_mut().cast(),
            off,
            len,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_call_write_mark(
    f: *const c_void,
    arg: *mut c_void,
    off: u64,
    len: u64,
    tag: u16,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_call_write_mark(
            f.cast_mut(),
            arg,
            off,
            len,
            u64::from(tag),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_call_write_mark_reused(
    f: *const c_void,
    arg: *mut c_void,
    old_off: u64,
    len: u64,
    tag: u16,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u4: u64 = 0;
        unsafe {
            let st = crate::scope::store::pg::access::sift_f2s_pg_call_write_mark_reused(
                f.cast_mut(),
                arg,
                old_off,
                len,
                u64::from(tag),
                &raw mut a_u4,
                err,
            );
            *ok_out = a_u4 != 0;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_call_added_cube(
    fn_ptr: *const c_void,
    arg: *mut crate::scope::store::structs::CScopeParts,
    key: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        unsafe {
            let st = crate::scope::store::pg::access::sift_f2s_pg_call_added_cube(
                key,
                fn_ptr.cast_mut(),
                arg.cast(),
                (&raw const span).cast_mut().cast(),
                out.cast(),
                &raw mut a_u1,
                err,
            );
            *has_out = a_u1 != 0;
            st
        }
    })
}
pub unsafe fn sift_pg_call_entity_owns(
    sc: *mut sift_abi::HostScope,
    code: i64,
    key: i64,
    owns: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_owns(code, key, sc, &raw mut a_u1, err)
        };
        *owns = a_u1 != 0;
        st
    })
}
