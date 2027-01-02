use super::pacer::sift_pacer_defer;
use super::runtime::enqueue;
use super::step_drain::{sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end};
use super::{
    EXCLUSIVE_LOCK, RELPERSISTENCE_TEMP, SIFT_JOB_VACUUM, SIFT_WK_BM25_READ_PROMOTE, maint_opts, maintenance_reads,
    my_db_id, pg_call, recovery_in_progress, sift_xid_unassignable,
};
use crate::abi::consts::XACT_EVENT_PRE_COMMIT;
use crate::crt::dispatch::sift_xact_touch;
use crate::crt::host::memory_transactions::sift_mem_allocset_create;
use crate::crt::progress_ops::sift_progress_end;
use crate::crt::worker::sift_worker_paced;
use crate::f1::store::space_ops::{sift_maint_cut_lock_busy, sift_maint_online_fallback};
use crate::maint::core::{maint_lock_mode, maint_unlock_mode, named_in_errors, ops_head};
use crate::maint::pg;
use crate::runtime::maint::policy::{
    sift_rs_vacuum_parallel_defer, sift_rs_vacuum_rewrite_budget, sift_rs_vacuum_rewrite_cap,
};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::DEBUG1;
use sift_abi::{HostMaintOps, HostRel};
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_MAINT_TIER_DEFAULT;
use sift_maint::sched::request::{CMaintReq, TIER_P3};
use sift_maint::shm_defer::SIFT_MK_BM25_MERGE;
use sift_pg_agg_plan_cold::plan::maint::orch::sift_rs_mops_promote_locked;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_rs_maint_vacuum_merge;
use sift_pg_agg_plan_cold::plan::maint::step::sift_maint_step_cold_admitted;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::{PgMcxtGuard, RelFields, externs, mcxt, pg_try_call};
use sift_pg_f2_storage::storage::common::{pg_alloc_cur, pg_mcxt_delete};
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CBulkDelete {
    ops: *const c_void,
    info: *mut IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
    callback: *const c_void,
    callback_state: *mut c_void,
    caller: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CVacuumCleanup<'a> {
    ops: &'a HostMaintOps,
    info: *mut IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
    skipped: bool,
}
pub use sift_pg_f2_storage::host::IndexBulkDeleteResult;
use sift_pg_sys::pg::IndexVacuumInfo;
#[derive(Copy, Clone)]
struct OwedItem {
    index: u32,
    heap: u32,
    message_level: c_int,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
}
#[repr(C)]
pub(crate) struct OwedRun<'a> {
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
    message_level: c_int,
    index: &'a HostRel,
}
sift_pg_base::pg_backend_local! {
    static VAC_OWED: StateCell<Vec<OwedItem>> = const { StateCell::new(Vec::new()) };
    static OWED_HOOKED: Cell<bool> = const { Cell::new(false) };
}
pub fn host_vac_ops_flags(ops: &HostMaintOps) -> (bool, bool) {
    let h = ops_head(ops);
    (h.vacuum_to_fixed_point, h.vacuum_budget)
}
pub fn host_vac_budget_try() -> u64 {
    sift_vacuum_rewrite_budget(false)
}
pub fn host_vac_say_deferred_try(msg_level: c_int, written: u64) -> Result<(), SiftError> {
    pg::ereport(i64::from(msg_level), written)
}
pub fn host_claim_wait_try(index: &HostRel, generation: u64) -> Result<(), SiftError> {
    pg::claim(index, generation)
}
/* ---- bulkdelete / vacuumcleanup ---- */
#[repr(C, align(8))]
struct Scratch256([u8; 256]);
/// Runs one part of VACUUM under the quarantine of the index. `which` names the type of `state`.
fn quarantine_run<T>(index: &HostRel, which: i32, state: &mut T) -> Result<(), SiftError> {
    // SAFETY: the callers pass the state type that `which` stands for.
    let _ = pg::quarantine_run(index, state, which)?;
    Ok(())
}
fn vac_alloc_switch_ctx() -> Result<(*mut sift_abi::HostMemCtx, PgMcxtGuard), SiftError> {
    unsafe {
        let cx = pg_try_call(|| sift_mem_allocset_create(mcxt::mcxt_current(), c"sift index vacuum".as_ptr()))?;
        Ok((cx, PgMcxtGuard::switch(cx)))
    }
}
pub(crate) extern "C" fn sift_rs_maint_bulkdelete_cb(arg: Option<&mut CBulkDelete>) {
    let Some(bd) = arg else { return };
    unsafe {
        pg_call(|| {
            let arg_p = ptr::from_mut(bd).cast();
            // SAFETY: PostgreSQL vacuums an open index.
            let index = &*(*bd.info).index.cast::<HostRel>();
            let (report_prog, removed) = ((*bd.info).report_progress, (*bd.stats).tuples_removed);
            let (cx, _mcxt) = vac_alloc_switch_ctx()?;
            let mut mt = Scratch256([0; 256]);
            pg::mem_init_sub((&raw mut mt).cast(), cx.cast())?;
            maint_lock_mode(index, true, EXCLUSIVE_LOCK);
            let mut dir = None;
            let mut out = false;
            let body_res: Result<(), SiftError> = named_in_errors(index, || {
                let d = dir.insert(pg::dir_read(index)?);
                let (snap, nsegs) = (d.as_ptr(), d.snap().nsegs);
                let seg_cx = pg_try_call(|| sift_mem_allocset_create(cx, c"sift index vacuum segment".as_ptr()))?;
                let segs = sift_pg_base::guard::opt_slice(d.snap().segs_ptr().cast(), nsegs.max(0) as usize);
                let order: Vec<_> = sift_pg_table::col::live::dir_clear_order_rs(segs).collect();
                for ord in order {
                    let _seg_mcxt = PgMcxtGuard::switch(seg_cx);
                    if pg::index_known_out(arg_p, snap.cast(), i64::from(ord))? {
                        out = true;
                        break;
                    }
                    #[cfg(feature = "testing")]
                    pg_try_call(|| crate::crt::test::mem_leak::sift_mem_assert_within((&raw mut mt).cast()))?;
                    drop(_seg_mcxt);
                    pg_try_call(|| crate::crt::host::pg_syms::MemoryContextReset(seg_cx))?;
                }
                if !out && !report_prog {
                    for (i, seg) in d.segs().iter().enumerate() {
                        if seg.kind == 4 {
                            pg::bulkdelete_tomb(arg_p, snap.cast(), i as i64)?;
                        }
                    }
                }
                if (*bd.stats).tuples_removed > removed && !out {
                    pg::dir_update(index)?;
                }
                Ok(())
            });
            maint_unlock_mode(index, EXCLUSIVE_LOCK);
            drop(dir);
            drop(_mcxt);
            pg_mcxt_delete(cx.cast());
            body_res?;
            if out {
                sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_stopped(index.as_ptr(), 10);
            }
            Ok(())
        });
    }
}
macro_rules! run_vacuum_op {
    ($index:expr, $stats:expr, $kind:expr, |$s:ident| $make:expr) => {{
        let mut $s = $stats;
        pg_call(|| {
            if $s.is_null() {
                $s = pg_alloc_cur(size_of::<IndexBulkDeleteResult>(), true)?.cast();
            }
            let mut ctx = $make;
            quarantine_run($index, $kind, &mut ctx)
        });
        $s
    }};
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_mops_bulkdelete(
    ops: *const c_void,
    info: Option<&mut IndexVacuumInfo>,
    stats: *mut IndexBulkDeleteResult,
    callback: *const c_void,
    callback_state: *mut c_void,
) -> *mut IndexBulkDeleteResult {
    let Some(info) = info else { return stats };
    // SAFETY: PostgreSQL vacuums an open index.
    let index = unsafe { &*info.index.cast::<HostRel>() };
    let caller = unsafe { externs::CurrentResourceOwner.cast() };
    run_vacuum_op!(index, stats, 0, |stats| CBulkDelete {
        ops,
        info: ptr::from_mut(info),
        stats,
        callback,
        callback_state,
        caller
    })
}
pub extern "C" fn sift_vacuum_rewrite_cap() -> u64 {
    sift_rs_vacuum_rewrite_cap(maintenance_reads::vacuum_rewrite_limit() as i64 as i32)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64 {
    sift_rs_vacuum_rewrite_budget(
        maintenance_reads::vacuum_rewrite_limit() as i64 as i32,
        aggressive,
        maintenance_reads::am_auto_vacuum_worker_process() != 0,
    )
}
pub extern "C" fn sift_vacuum_say_deferred(message_level: c_int, written: u64) {
    pg_call(|| pg::ereport(i64::from(message_level), written));
}
#[repr(C)]
pub(crate) struct VacCleanupState {
    vc: *mut CVacuumCleanup<'static>,
    cx: *mut sift_abi::HostMemCtx,
    relid: u32,
    vac_hold: bool,
    keep_hold: bool,
    vac_succeeded: bool,
}
pub(crate) extern "C" fn sift_rs_maint_vaccleanup_body_cb(arg: Option<&mut VacCleanupState>) {
    let Some(st) = arg else { return };
    unsafe {
        pg_call(|| {
            let vc = &mut *st.vc;
            let info = &*vc.info;
            let (index, msg_level) = (&*info.index.cast::<HostRel>(), info.message_level);
            let mut mt = Scratch256([0; 256]);
            pg::mem_init_sub((&raw mut mt).cast(), st.cx.cast())?;
            let (step_lock, worker_kind) = (ops_head(vc.ops).step_lock, ops_head(vc.ops).worker);
            maint_lock_mode(index, true, step_lock);
            let mut cur_lock = step_lock;
            let mut began = false;
            let mut limited = false;
            let mut vac_owed = false;
            let body_res: Result<(), SiftError> = named_in_errors(index, || {
                began = pg::progress_begin(index, c"promote", SIFT_JOB_VACUUM)?;
                pg::vacuum_seal(vc.ops, index)?;
                let _ = sift_rs_mops_promote_locked(vc.ops, index, false, false)?;
                pg::vacuum_log(vc.ops, info, index, vc.skipped)?;
                let _ = pg::progress_begin(index, c"merge", -1)?;
                let mut ti = [0u64; 6];
                let _ = maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast());
                if ti[4] == 0 {
                    limited = sift_rs_maint_vacuum_merge(vc.ops, index, msg_level)?;
                }
                #[cfg(feature = "testing")]
                // SAFETY: `mt` is a valid initialized `HostMemTracker`; runs inside `PG_TRY`.
                sift_pg_base::pg::pg_try_call(|| {
                    crate::crt::test::mem_leak::sift_mem_assert_within((&raw mut mt).cast());
                })?;
                pg::sift_test_gate(vc.ops, index)?;
                if cur_lock != EXCLUSIVE_LOCK {
                    maint_unlock_mode(index, cur_lock);
                    maint_lock_mode(index, true, EXCLUSIVE_LOCK);
                    cur_lock = EXCLUSIVE_LOCK;
                }
                sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_f1::store::entry::sift_recycle(index.as_ptr());
                    sift_pg_f1::store::entry::sift_maint_orphan_sweep(index.as_ptr().cast());
                })?;
                let _ = pg::progress_begin(index, c"space", -1)?;
                vac_owed = pg::vacuum_owes(vc.ops, vc.info)?;
                if !vac_owed {
                    reclaim_space_impl(vc.ops, &*index, msg_level)?;
                }
                Ok(())
            });
            sift_progress_end(began);
            maint_unlock_mode(index, cur_lock);
            body_res?;
            let pers = index.persistence();
            if limited
                && worker_kind == SIFT_WK_BM25_READ_PROMOTE
                && maint_opts(index).enabled
                && pers != RELPERSISTENCE_TEMP
            {
                let req = CMaintReq {
                    db: my_db_id(),
                    rel: st.relid,
                    kind: SIFT_MK_BM25_MERGE,
                    tier: SIFT_MAINT_TIER_DEFAULT,
                    ..CMaintReq::default()
                };
                let _ = enqueue(&req);
            }
            pg::vacuum_done(vc.ops, index)?;
            let d = pg::dir_read(index)?;
            // SAFETY: `index` is a valid open `Relation`.
            let nblocks = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork(index.as_ptr().cast(), 0)
            })?;
            (*vc.stats).num_pages = nblocks;
            (*vc.stats).estimated_count = false;
            if (*vc.stats).num_index_tuples == 0.0 {
                for seg in d.segs() {
                    (*vc.stats).num_index_tuples += seg.ndocs as f64;
                }
            }
            st.vac_succeeded = !limited;
            st.keep_hold = vac_owed;
            Ok(())
        });
    }
}
pub(crate) extern "C" fn sift_rs_maint_vaccleanup_cb(arg: Option<&mut CVacuumCleanup<'static>>) {
    let Some(vc) = arg else { return };
    unsafe {
        pg_call(|| {
            let relid = (&*(*vc.info).index.cast::<HostRel>()).oid();
            let (cx, _mcxt) = vac_alloc_switch_ctx()?;
            let is_av = maintenance_reads::am_auto_vacuum_worker_process() != 0;
            let vac_hold = !is_av && sift_maint_rel_vacuum_begin(relid, true);
            let mut st =
                VacCleanupState { vc: ptr::from_mut(vc), cx, relid, vac_hold, keep_hold: false, vac_succeeded: false };
            let res = pg::rs_maint_vaccleanup_body_cb(
                (&raw mut st).cast(),
                ptr::null_mut(),
                0,
                0,
                if vac_hold { relid } else { 0 },
            );
            drop(_mcxt);
            pg_mcxt_delete(cx.cast());
            if vac_hold && res.is_ok() {
                sift_maint_rel_vacuum_end(relid, st.vac_succeeded, st.keep_hold);
            }
            res
        });
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_mops_vacuumcleanup(
    ops: Option<&sift_abi::HostMaintOps>,
    info: Option<&mut IndexVacuumInfo>,
    stats: *mut IndexBulkDeleteResult,
) -> *mut IndexBulkDeleteResult {
    let (Some(ops), Some(info)) = (ops, info) else { return stats };
    if info.analyze_only {
        return stats;
    }
    let skipped = stats.is_null();
    // SAFETY: PostgreSQL vacuums an open index.
    let index = unsafe { &*info.index.cast::<HostRel>() };
    run_vacuum_op!(index, stats, 1, |stats| CVacuumCleanup { ops, info: ptr::from_mut(info), stats, skipped })
}
/* ---- Parallel VACUUM Owed Pre-Commit & Online Cut ---- */
pub(crate) extern "C" fn sift_rs_maint_owed_space_cb(arg: Option<&OwedRun<'_>>) {
    if let Some(r) = arg {
        unsafe { (r.space)(r.index.as_ptr(), r.arg, r.message_level) };
    }
}
pub extern "C" fn sift_rs_maint_owed_xact_cb(event: c_int) {
    let due = VAC_OWED.take();
    if event != XACT_EVENT_PRE_COMMIT || due.is_empty() {
        return;
    }
    pg_call(|| {
        for o in due {
            let (heap, idx) = unsafe { pg::table_open_pair(o.heap, o.index)? };
            // SAFETY: both relations are open until `vac_update_relstats` closes them.
            let (heap, idx) = unsafe { (&*heap, &*idx) };
            let mut run = OwedRun { space: o.space, arg: o.arg, message_level: o.message_level, index: idx };
            // SAFETY: 2 stands for the owed state.
            let qres = pg::quarantine_run(idx, &mut run, 2);
            let cres = pg::vac_update_relstats(heap, idx, matches!(qres, Ok(true)));
            qres?;
            cres?;
        }
        Ok(())
    });
}
fn owe(
    info: &IndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    pg_call(|| {
        sift_xact_touch();
        // SAFETY: the caller passes the record of a VACUUM, whose two relations are open.
        let (idx_oid, heap_oid, msg_lvl) = unsafe {
            let (index, heap) = (&*info.index.cast::<HostRel>(), &*info.heaprel.cast::<HostRel>());
            (index.oid(), heap.oid(), info.message_level)
        };
        VAC_OWED.with_data(|s| {
            s.push(OwedItem { index: idx_oid, heap: heap_oid, message_level: msg_lvl, space, arg });
        });
        if !OWED_HOOKED.with(Cell::get) {
            pg::xact_callback(0)?;
            OWED_HOOKED.with(|h| h.set(true));
        }
        Ok(())
    });
    true
}
pub fn sift_vacuum_snapshot_blocked() -> bool {
    sift_pg_sys::pg::IsInParallelMode() && sift_rs_vacuum_parallel_defer(true, sift_pg_sys::pg::ActiveSnapshotSet())
}
pub extern "C" fn sift_vacuum_maint_snap(latest: bool) -> *mut sift_abi::HostSnap {
    if sift_pg_sys::pg::IsInParallelMode() {
        if !sift_pg_sys::pg::ActiveSnapshotSet() {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_call(|| {
            out = unsafe { pg::get_latest_snapshot(true)? };
            Ok(())
        });
        return out;
    }
    let mut out = ptr::null_mut();
    pg_call(|| {
        out = unsafe { pg::get_latest_snapshot(!latest)? };
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_vacuum_owes(
    info: *mut IndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    let Some(info) = (unsafe { info.as_ref() }) else { return false };
    (unsafe { sift_xid_unassignable() }) && owe(info, space, arg)
}
pub extern "C" fn sift_vacuum_defer(
    info: Option<&IndexVacuumInfo>,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    let Some(info) = info else { return false };
    sift_vacuum_snapshot_blocked() && !unsafe { externs::sift_pg_is_parallel_worker() } && owe(info, space, arg)
}
fn online_shrink_impl(ops: &HostMaintOps, index: &HostRel, elevel: c_int) -> Result<u64, SiftError> {
    pg::maint_buffer_above_shrink(ops, index, i64::from(elevel))
}
pub extern "C" fn sift_rs_maint_online_fallback_body(
    ops: Option<&HostMaintOps>,
    index: Option<&HostRel>,
    elevel: c_int,
) {
    let (Some(ops), Some(index)) = (ops, index) else { return };
    pg_call(|| {
        let moved = online_shrink_impl(ops, index, elevel)?;
        let budget = pg::maint_space_budget(index, elevel, false)?;
        // SAFETY: the index is open, and a raise comes back as the error.
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f1::store::entry::sift_maint_report_fallback(index, elevel, moved, budget as u32);
        })
    });
}
fn online_fallback_impl(ops: &HostMaintOps, index: &HostRel, elevel: c_int) -> Result<(), SiftError> {
    if !sift_maint_cut_lock_busy() {
        return Ok(());
    }
    sift_maint_online_fallback(true);
    let (ops, index) = (ptr::from_ref(ops).cast_mut().cast(), index.as_ptr().cast());
    // SAFETY: the callback takes the two back as the types they were.
    let res = unsafe { pg::rs_maint_vaccleanup_body_cb(ops, index, 1, i64::from(elevel), 0) };
    sift_maint_online_fallback(false);
    res
}
fn reclaim_space_impl(ops: &HostMaintOps, index: &HostRel, elevel: c_int) -> Result<(), SiftError> {
    if !pg::vacuum_truncate(ops, index)? {
        return Ok(());
    }
    online_shrink_impl(ops, index, elevel)?;
    let cap = sift_vacuum_rewrite_cap();
    // SAFETY: the index is open, and a raise comes back as the error.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f1::store::entry::sift_maint_space_rounds(index.as_ptr().cast(), elevel, cap);
        })
    }?;
    online_fallback_impl(ops, index, elevel)
}
/// Gives back the free space of an index. An error is raised.
pub(crate) fn reclaim_space(ops: &HostMaintOps, index: &HostRel, elevel: c_int) {
    pg_call(|| reclaim_space_impl(ops, index, elevel));
}
pub extern "C" fn sift_mops_reclaim_space(ops: Option<&HostMaintOps>, index: Option<&HostRel>, elevel: c_int) {
    if let (Some(ops), Some(index)) = (ops, index) {
        reclaim_space(ops, index, elevel);
    }
}
pub(crate) fn cut_free_end_impl(ops: &HostMaintOps, index: &HostRel, released: bool) -> Result<(), SiftError> {
    if !pg::vacuum_truncate(ops, index)? || recovery_in_progress() {
        return Ok(());
    }
    if sift_worker_paced() && !sift_maint_step_cold_admitted() && sift_pacer_defer(TIER_P3, index.oid()) {
        return Ok(());
    }
    maint_lock_mode(index, true, EXCLUSIVE_LOCK);
    let r1 = pg::maint_space_budget(index, DEBUG1, released);
    let r2 = if r1.is_ok() { online_fallback_impl(ops, index, DEBUG1) } else { Ok(()) };
    maint_unlock_mode(index, EXCLUSIVE_LOCK);
    r1?;
    r2
}
pub fn cut_free_end(ops: &HostMaintOps, index: &HostRel, released: bool) {
    pg_call(|| cut_free_end_impl(ops, index, released));
}
