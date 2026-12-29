use crate::abi::consts::{
    ACCESS_SHARE_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_BUDGET_MAINT_MEM,
};
use crate::maint::core::{CDirectoryHead, CMaintSwitch, CMetaPageHead};
use crate::maint::vacuum::{CIndexVacuumInfo, sift_mops_reclaim_space, sift_vacuum_owes};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftMetaPageData;
use sift_abi::{HostMemCtx, HostRel, HostSnap, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::PG_LOG;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::pg::{externs, server};
use sift_pg_base::{host_result, pg_try_res_fns, sys};
use sift_pg_bm25::planner_maintenance::pg_syms as bm25_pg;
use sift_pg_f1::store::ops::CSiftDirChange;

unsafe extern "C" {
    pub(crate) fn guc_malloc(elevel: c_int, size: usize) -> *mut u8;
    fn GetLatestSnapshot() -> *mut HostSnap;
    fn BackgroundWorkerInitializeConnection(
        dbname: *const c_char,
        username: *const c_char,
        flags: u32,
    );
    fn GetConfigOptionResetString(name: *const c_char) -> *const c_char;
}

macro_rules! maint_c_void {
    ($($vis:vis $name:ident => $sym:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        unsafe extern "C" { $($vis fn $sym($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;)* }
        $(#[inline] #[allow(clippy::too_many_arguments)] pub(super) unsafe fn $name($($arg: $ty),*) -> Result<(), SiftError> {
            unsafe { host_result!($sym($($arg),*)) }
        })*
    };
}
macro_rules! maint_c_safe {
    ($($vis:vis $name:ident => $sym:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        unsafe extern "C" { $($vis fn $sym($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;)* }
        $(#[inline] pub(super) fn $name($($arg: $ty),*) -> Result<(), SiftError> {
            unsafe { host_result!($sym($($arg),*)) }
        })*
    };
}

unsafe extern "C" {
    fn sift_pg_maint_api_check_desc_5_2(
        p0: *mut u8,
        p1: *mut u8,
        p2: *const c_char,
        i1: i64,
        u0: *mut u64,
        u1: u64,
        u2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_cast_node(
        p0: *mut u8,
        u1: *mut u64,
        u2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_derived_reclaim(
        p0: *mut u8,
        p1: *mut u8,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_derived_step(u1: *mut u64, u2: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_maint_dsm_code_id(
        p0: *const c_char,
        p1: *const c_char,
        p2: *const c_char,
        p3: *const u8,
        u0: u64,
        u1: u64,
        u2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_dsm_try(
        p1: *const c_char,
        u0: *mut u64,
        u1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_index_get_relation(
        i1: i64,
        u1: u64,
        u2: *mut u64,
        u3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_index_known_out(
        p0: *mut u8,
        p1: *mut u8,
        i1: i64,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_is_index(
        p0: *mut u8,
        p1: *mut HostRel,
        u0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_lock_page(
        p0: *mut HostRel,
        i1: i64,
        u0: u64,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_maint_buffer_above_shrink(
        p0: *mut u8,
        p2: *mut HostRel,
        i1: i64,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_maint_run(
        p0: *mut u8,
        p1: *mut u8,
        i1: *mut i64,
        u1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_merge_locked(
        p0: *mut u8,
        p1: *mut HostRel,
        u1: *mut u64,
        u2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_merge_next(
        p0: *mut u8,
        p1: *mut HostRel,
        i2: i64,
        u0: *mut u64,
        u1: u64,
        u2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_promote_next(
        p0: *mut u8,
        p1: *mut HostRel,
        u0: *mut u64,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_quarantine_run(
        p0: *mut HostRel,
        p1: *mut u8,
        i1: i64,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_rel_missing(
        p0: *mut *mut HostRel,
        i1: i64,
        i2: i64,
        u0: u64,
        u1: u64,
        u2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_relation_get_relid(
        p0: *mut HostRel,
        i1: *mut i64,
        u0: *mut u64,
        u1: *mut u64,
        u2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_rewrite_due(
        p0: *mut u8,
        p1: *mut HostRel,
        p2: *mut *const c_char,
        u0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_seal(
        p0: *mut u8,
        p1: *mut HostRel,
        u0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_set_locktag_advisory(
        i1: i64,
        u0: u64,
        u1: u64,
        u2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_u64from_full_transaction_id(u0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_maint_vacuum_truncate(
        p0: *mut u8,
        p2: *mut HostRel,
        u1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_maint_wait_event(i1: i64, u0: u64, u1: *mut u64, err: *mut SiftErrBuf)
    -> SiftStatus;
}

maint_c_safe! {
    cache_create_context => sift_pg_maint_cache_create_context();
    elog => sift_pg_maint_elog();
    elog_2_5 => sift_pg_maint_elog_2_5(i1: i64);
    elog_2_5_2 => sift_pg_maint_elog_2_5_2(i1: i64, u1: u64, u2: u64);
    pub(super) ereport => sift_pg_maint_ereport(elevel: i64, bytes: u64);
    pqsignal => sift_pg_maint_pqsignal(sig_die: i64);
    prev_utility_install => sift_pg_maint_prev_utility_4_3();
    start_xact_cmd => sift_pg_maint_set_current_statement_start_timestamp();
    shm_register_before_exit => sift_pg_maint_shm_register_before_exit(which: i64);
    test_maint_snapshot_gate => sift_pg_maint_test_maint_snapshot_gate(kind: i64);
    test_wait => sift_pg_maint_test_wait();
    xact_callback_raw => sift_pg_maint_xact_callback(which: i64);
}
maint_c_void! {
    am_oid_is_derived => sift_pg_maint_am_oid_is_derived(rel: *mut HostRel, i1: i64, i2: i64);
    api_check_desc_raw => sift_pg_maint_api_check_desc(fc: *mut u8, cols: *const u8, n1: i64, n2: i64);
    bulkdelete_tomb_raw => sift_pg_maint_bulkdelete_tomb(bd: *mut u8, snap: *mut u8, idx: i64);
    pub(super) claim => sift_pg_maint_claim(rel: *mut HostRel, generation: u64);
    pub(super) log_maint_raw => sift_pg_maint_log_maint(rel: *mut HostRel, what: *const c_char, start: i64, docs: i64, fmt: u64, all: u64, n: u64);
    maint_rescan_database_raw => sift_pg_maint_maint_rescan_database(m: *mut u8);
    maint_step_failed_raw => sift_pg_maint_maint_step_failed(p0: *mut u8, p1: *mut u8, which: i64);
    maint_wake_here_raw => sift_pg_maint_maint_wake_here(m: *mut u8, which: i64, u1: u64, u2: u64, u3: u64, u4: u64);
    prev_utility_raw => sift_pg_maint_prev_utility(uargs: *mut u8);
    process_config_file_raw => sift_pg_maint_process_config_file(update_vac: u64);
    rs_maint_vaccleanup_body_cb_raw => sift_pg_maint_rs_maint_vaccleanup_body_cb(p0: *mut u8, p1: *mut u8, which: i64, elevel: i64, oid: u64);
    shm_exit_after_connect_raw => sift_pg_maint_shm_exit_after_connect(db: u64);
    damage_or_log => sift_pg_maint_sift_damage_other_data(p0: *const c_char, p1: *const c_char, i1: i64, i2: i64, u0: u64, u1: u64, u2: u64, u3: u64, u4: u64);
    sift_test_gate_raw => sift_pg_maint_sift_test_gate(ops: *const u8, rel: *mut HostRel);
    switched_raw => sift_pg_maint_switched(ops: *const u8, rel: *mut HostRel);
    switching_raw => sift_pg_maint_switching(ops: *const u8, rel: *mut HostRel, old: *const u64, nold: i64);
    test_phase_wait_raw => sift_pg_maint_test_phase_wait(scope: u64);
    tuplestore_putvalues_raw => sift_pg_maint_tuplestore_putvalues(fc: *mut u8, vals: *mut u64, nulls: *mut bool);
    vac_update_relstats_raw => sift_pg_maint_vac_update_relstats(heap: *mut HostRel, idx: *mut HostRel, update: u64);
    vacuum_done_raw => sift_pg_maint_vacuum_done(ops: *const u8, rel: *mut HostRel);
    vacuum_log_raw => sift_pg_maint_vacuum_log(ops: *const u8, info: *mut u8, rel: *mut HostRel, skipped: u64);
    vacuum_seal_raw => sift_pg_maint_vacuum_seal(ops: *const u8, rel: *mut HostRel);
}

#[inline]
pub(super) unsafe fn api_check_desc(
    fc: *mut u8,
    cols: *const u8,
    n1: i64,
    n2: i64,
) -> Result<(), SiftError> {
    unsafe { api_check_desc_raw(fc, cols, n1, n2) }
}
#[inline]
pub(super) unsafe fn bulkdelete_tomb(
    bd: *mut u8,
    snap: *mut u8,
    idx: i64,
) -> Result<(), SiftError> {
    unsafe { bulkdelete_tomb_raw(bd, snap, idx) }
}
#[inline]
pub(super) unsafe fn log_maint(
    rel: *mut HostRel,
    what: *const c_char,
    start: i64,
    docs: i64,
    fmt: bool,
    all: bool,
    n: u64,
) -> Result<(), SiftError> {
    unsafe { log_maint_raw(rel, what, start, docs, u64::from(fmt), u64::from(all), n) }
}
#[inline]
pub(super) unsafe fn maint_rescan_database(m: *mut u8) -> Result<(), SiftError> {
    unsafe { maint_rescan_database_raw(m) }
}
#[inline]
pub(super) unsafe fn maint_step_failed(
    p0: *mut u8,
    p1: *mut u8,
    which: i64,
) -> Result<(), SiftError> {
    unsafe { maint_step_failed_raw(p0, p1, which) }
}
#[inline]
pub(super) unsafe fn maint_wake_here(
    m: *mut u8,
    which: i64,
    u1: u64,
    u2: u64,
    u3: u64,
    u4: u64,
) -> Result<(), SiftError> {
    unsafe { maint_wake_here_raw(m, which, u1, u2, u3, u4) }
}
#[inline]
pub(super) unsafe fn prev_utility(uargs: *mut u8) -> Result<(), SiftError> {
    unsafe { prev_utility_raw(uargs) }
}
#[inline]
pub(super) fn process_config_file(update_vac: bool) -> Result<(), SiftError> {
    unsafe { process_config_file_raw(u64::from(update_vac)) }
}
#[inline]
pub(super) unsafe fn rs_maint_vaccleanup_body_cb(
    p0: *mut u8,
    p1: *mut u8,
    which: i64,
    elevel: i64,
    oid: u32,
) -> Result<(), SiftError> {
    unsafe { rs_maint_vaccleanup_body_cb_raw(p0, p1, which, elevel, u64::from(oid)) }
}
#[inline]
pub(super) fn shm_exit_after_connect(db: u32) -> Result<(), SiftError> {
    unsafe { shm_exit_after_connect_raw(u64::from(db)) }
}
#[inline]
pub(super) unsafe fn sift_test_gate(ops: *const u8, rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe { sift_test_gate_raw(ops, rel) }
}
#[inline]
pub(super) unsafe fn switched(ops: *const u8, rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe { switched_raw(ops, rel) }
}
#[inline]
pub(super) unsafe fn switching(
    ops: *const u8,
    rel: *mut HostRel,
    old: *const u64,
    nold: i64,
) -> Result<(), SiftError> {
    unsafe { switching_raw(ops, rel, old, nold) }
}
#[inline]
pub(super) fn test_phase_wait(scope: bool) -> Result<(), SiftError> {
    unsafe { test_phase_wait_raw(u64::from(scope)) }
}
#[inline]
pub(super) unsafe fn tuplestore_putvalues(
    fc: *mut u8,
    vals: *mut u64,
    nulls: *mut bool,
) -> Result<(), SiftError> {
    unsafe { tuplestore_putvalues_raw(fc, vals, nulls) }
}
#[inline]
pub(super) unsafe fn vac_update_relstats(
    heap: *mut HostRel,
    idx: *mut HostRel,
    update: bool,
) -> Result<(), SiftError> {
    unsafe { vac_update_relstats_raw(heap, idx, u64::from(update)) }
}
#[inline]
pub(super) unsafe fn vacuum_done(ops: *const u8, rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe { vacuum_done_raw(ops, rel) }
}
#[inline]
pub(super) unsafe fn vacuum_log(
    ops: *const u8,
    info: *mut u8,
    rel: *mut HostRel,
    skipped: bool,
) -> Result<(), SiftError> {
    unsafe { vacuum_log_raw(ops, info, rel, u64::from(skipped)) }
}
#[inline]
pub(super) unsafe fn vacuum_seal(ops: *const u8, rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe { vacuum_seal_raw(ops, rel) }
}
#[inline]
pub(super) fn xact_callback(which: i32) -> Result<(), SiftError> {
    xact_callback_raw(i64::from(which))
}

unsafe extern "C" fn stamp_req_cb(meta: *mut c_void, arg: *mut c_void) -> bool {
    unsafe { (*meta.cast::<CMetaPageHead>()).maint_requested_at = *arg.cast::<i64>() };
    true
}
unsafe extern "C" fn switch_segments_tramp(
    meta: *mut SiftMetaPageData,
    dir: *mut sift_abi::handles::SiftDirectoryData,
    _extra: *mut c_void,
    arg: *mut c_void,
) {
    unsafe { crate::maint::core::sift_rs_maint_switch_segments_cb(meta.cast(), dir.cast(), arg) };
}
unsafe extern "C" fn owed_space_cb(index: *mut HostRel, ops: *const c_void, elevel: c_int) {
    unsafe {
        crate::maint::core::sift_maint_lock(index, true);
        sift_mops_reclaim_space(ops.cast(), index, elevel);
        crate::maint::core::sift_maint_unlock(index);
    }
}

pub(super) struct DirReadOut {
    pub snap: *mut CSiftDirSnapshot,
    pub segs: *mut crate::f1::store::types::CSiftSegEntry,
    pub nsegs: i32,
    pub cap: i32,
    pub flags: u32,
    pub req_at: i64,
}
#[inline]
pub(super) unsafe fn dir_read_raw(index: *mut HostRel) -> DirReadOut {
    unsafe {
        let snap = sift_pg_f1::store::abi::sift_dir_read(index);
        let meta = (*snap).meta.as_ptr().cast::<CMetaPageHead>();
        DirReadOut {
            snap,
            segs: (*snap).segs_ptr().cast_mut().cast(),
            nsegs: (*snap).nsegs,
            cap: sift_pg_f1::store::store::sift_dir_cap(meta.cast()),
            flags: (*meta).flags,
            req_at: (*meta).maint_requested_at,
        }
    }
}

pg_try_res_fns! {
    pub(super) api_am_by_oid(in_xact: bool, oid: u32) -> (bool, i32) => {
        let mut am = 0u32;
        let ok = (in_xact || externs::IsTransactionState()) && crate::csys::sql_api::sift_api_am_by_oid(server::get_rel_relam(oid), &mut am);
        (ok, am as i32)
    };
    pub(super) result_row(fc: *mut u8, vals: *mut u64, nulls: *mut bool) -> u64 =>
        sift_pg_agg_plan_cold::plan::quarantine::pg_entry::sift_result_row(fc.cast(), vals.cast(), nulls) as u64;
    pub(super) may_inspect_rel(oid: u32, check_exists: bool) -> bool => {
        crate::crt::host::sql_inspect::sift_may_inspect_rel(oid) && (!check_exists || {
            let t = externs::SearchSysCache1(crate::table::leaf::dispatch::pg_off::SC_RELOID as c_int, usize::try_from(oid).unwrap_or(0));
            let ok = !t.is_null();
            if ok { bm25_pg::ReleaseSysCache(t.cast()); }
            ok
        })
    };
    pub(super) worker_register(subject: *const c_char, index: *mut HostRel, kind: i32, arg: u32) -> bool => {
        let subj = if !subject.is_null() { subject } else { crate::crt::host::worker_par::sift_worker_subject(index) };
        crate::crt::host::worker_par::sift_worker_register(kind, subj, arg as usize)
    };
    pub(super) index_out(index: *mut HostRel, flags: u32) -> bool => sift_pg_agg_plan_cold::plan::quarantine::orch::sift_index_out(index, flags);
    pub(super) dir_read(index: *mut HostRel) -> DirReadOut => dir_read_raw(index);
    pub(super) progress_begin(index: *mut HostRel, phase: *const c_char, job: i32) -> bool => {
        let began = if job >= 0 { crate::crt::progress_ops::sift_progress_begin(index, job) } else { false };
        crate::crt::progress_ops::sift_progress_phase(index, phase);
        began
    };
    pub(super) dir_part_replace(sw: *const CMaintSwitch, dir: *mut CDirectoryHead, at: i32, k: i32) -> () => {
        let s = &*sw;
        if s.part_n > 0 {
            sift_pg_f1::core::dirpart::sift_dir_part_replace(s.old, s.nold, (*dir).segs.as_ptr().add((at + s.part_first) as usize).cast(), s.part_n, s.part_lo.cast());
        } else {
            sift_pg_f1::core::dirpart::sift_dir_part_inherit(s.old, s.nold, (*dir).segs.as_ptr().add(at as usize).cast(), k);
        }
    };
    pub(super) dir_publish(index: *mut HostRel, sw: *mut CMaintSwitch, release: *const crate::f1::store::types::CSiftExtent, wt: *mut HostWriteTarget, nrelease: i32, nadd: i32) -> () => {
        let chg = CSiftDirChange { fn_cb: Some(switch_segments_tramp), arg: sw.cast(), release: release.cast(), nrelease, nadd, ..Default::default() };
        sift_pg_f1::store::directory_exports::sift_dir_publish(index, &chg, wt);
    };
    pub(super) dir_update(index: *mut HostRel) -> () => {
        let chg = CSiftDirChange::default();
        sift_pg_f1::store::abi::sift_dir_update(index, &chg);
    };
    pub(super) meta_update(index: *mut HostRel, ts: &mut i64) -> () =>
        sift_pg_f1::store::directory_exports::sift_meta_update(index, stamp_req_cb, (ts as *mut i64).cast());
    pub(super) refuse_partitioned_index(index: *mut HostRel, check_maint: bool) -> () => {
        let rk = sys::pg_pg_class_relkind(sys::pg_relation_class(index.cast()));
        crate::crt::host::sql_inspect::sift_refuse_partitioned_index(rk == b'I', externs::sift_r3_host_rel_name(index));
        crate::crt::host::sql_inspect::sift_inspect_require_ready(index);
        if check_maint { crate::crt::host::worker_par::sift_check_maintain(sys::pg_relation_id(index.cast())); }
    };
    pub(super) mem_init_sub(tracker: *mut u8, parent: *mut HostMemCtx) -> () => {
        let budget = crate::crt::memtrack::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        crate::crt::memtrack::sift_mem_init_sub(tracker.cast(), c"index_vacuum".as_ptr(), parent, false, budget);
    };
    pub(super) vacuum_owes(ops: *const u8, info: *mut CIndexVacuumInfo) -> bool => sift_vacuum_owes(info, owed_space_cb, ops.cast());
    pub(super) maint_space_budget(index: *mut HostRel, elevel: i32, is_cut: bool) -> u64 => {
        if !is_cut { u64::from(sift_pg_f1::store::entry::sift_maint_space_budget(index, ptr::null(), elevel, 0)) }
        else { u64::from(sift_pg_f1::store::entry::sift_maint_cut_released(index, elevel)) }
    };
    pub(super) get_latest_snapshot(use_active: bool) -> *mut HostSnap => {
        if !use_active { GetLatestSnapshot() }
        else if server::ActiveSnapshotSet() { server::GetActiveSnapshot() }
        else { bm25_pg::GetTransactionSnapshot() }
    };
    pub(super) table_open_pair(heap_oid: u32, idx_oid: u32) -> (*mut HostRel, *mut HostRel) => {
        let heap = server::table_open(heap_oid, SHARE_UPDATE_EXCLUSIVE_LOCK);
        let idx = server::index_open(idx_oid, ROW_EXCLUSIVE_LOCK);
        bm25_pg::PushActiveSnapshot(bm25_pg::GetTransactionSnapshot());
        (heap, idx)
    };
    pub(super) bgw_connect_none() -> () => {
        BackgroundWorkerInitializeConnection(ptr::null(), ptr::null(), 0);
        crate::crt::host::shm_budget::sift_shm_exit_after_connect();
    };
    pub(super) push_active_snapshot() -> () => bm25_pg::PushActiveSnapshot(bm25_pg::GetTransactionSnapshot());
    pub(super) pop_active_snapshot() -> () => bm25_pg::PopActiveSnapshot();
    pub(super) commit_transaction() -> () => bm25_pg::CommitTransactionCommand();
    pub(super) rel_must_exist_open(oid: u32) -> *mut HostRel => server::relation_open(bm25_pg::sift_rel_must_exist(oid), ACCESS_SHARE_LOCK);
    pub(super) guc_malloc_res(size: usize) -> *mut u8 => guc_malloc(PG_LOG, size);
    pub(super) async_maint_reset_is_off() -> bool => CStr::from_ptr(GetConfigOptionResetString(c"sift.async_maintenance".as_ptr())).to_bytes() == b"off";
}

#[inline]
pub(super) fn check_for_interrupts() -> Result<(), SiftError> {
    sift_pg_base::pg::check_interrupts()
}
#[inline]
pub(super) unsafe fn api_check_desc_5_2(
    fc: *mut u8,
    cols: *const u8,
    name: *const c_char,
    n1: i64,
    is_stats: bool,
    oid: u32,
) -> Result<bool, SiftError> {
    let mut ok = 0u64;
    unsafe {
        host_result!(sift_pg_maint_api_check_desc_5_2(
            fc,
            cols.cast_mut(),
            name,
            n1,
            &mut ok,
            u64::from(is_stats),
            u64::from(oid)
        ))?
    };
    Ok(ok != 0)
}
#[inline]
pub(super) unsafe fn cast_node(stmt: *mut u8) -> Result<(u64, u32), SiftError> {
    let (mut kind, mut db) = (0u64, 0u64);
    unsafe { host_result!(sift_pg_maint_cast_node(stmt, &mut kind, &mut db))? };
    Ok((kind, db as u32))
}
#[inline]
pub(super) unsafe fn derived_reclaim(p0: *mut u8, p1: *mut u8) -> Result<u64, SiftError> {
    let mut out = 0u64;
    unsafe { host_result!(sift_pg_maint_derived_reclaim(p0, p1, &mut out))? };
    Ok(out)
}
#[inline]
pub(super) fn derived_step(oid: u32) -> Result<i32, SiftError> {
    let mut out = 0u64;
    unsafe { host_result!(sift_pg_maint_derived_step(&mut out, u64::from(oid)))? };
    Ok(out as i32)
}
#[inline]
pub(super) unsafe fn dsm_code_id(
    fn_name: *const c_char,
    name: *const c_char,
    btype: *const c_char,
    ticket: *const u8,
    dynamic: bool,
    db: u32,
) -> Result<bool, SiftError> {
    let mut out = 0u64;
    unsafe {
        host_result!(sift_pg_maint_dsm_code_id(
            fn_name,
            name,
            btype,
            ticket,
            u64::from(dynamic),
            u64::from(db),
            &mut out
        ))?
    };
    Ok(out != 0)
}
#[inline]
pub(super) unsafe fn dsm_try(
    name: *const c_char,
    size: usize,
    which: u64,
) -> Result<*mut u8, SiftError> {
    let mut out = size as u64;
    unsafe { host_result!(sift_pg_maint_dsm_try(name, &mut out, which))? };
    Ok(out as usize as *mut u8)
}
#[inline]
pub(super) fn index_get_relation(mode: i64, oid: u32) -> Result<(bool, u32), SiftError> {
    let (mut ok, mut heap) = (0u64, 0u64);
    unsafe {
        host_result!(sift_pg_maint_index_get_relation(
            mode,
            u64::from(oid),
            &mut ok,
            &mut heap
        ))?
    };
    Ok((ok != 0, heap as u32))
}
#[inline]
pub(super) unsafe fn index_known_out(
    bd: *mut u8,
    snap: *mut u8,
    idx: i64,
) -> Result<bool, SiftError> {
    let mut out = 0u64;
    unsafe { host_result!(sift_pg_maint_index_known_out(bd, snap, idx, &mut out))? };
    Ok(out != 0)
}
#[inline]
pub(super) unsafe fn is_index(ops: *const u8, rel: *mut HostRel) -> Result<bool, SiftError> {
    let mut out = 0u64;
    unsafe { host_result!(sift_pg_maint_is_index(ops.cast_mut(), rel, &mut out))? };
    Ok(out != 0)
}
#[inline]
pub(super) unsafe fn lock_page(
    rel: *mut HostRel,
    mode: i32,
    wait: bool,
) -> Result<bool, SiftError> {
    let mut got = 0u64;
    unsafe {
        host_result!(sift_pg_maint_lock_page(
            rel,
            i64::from(mode),
            u64::from(wait),
            &mut got
        ))?
    };
    Ok(got != 0)
}
#[inline]
pub(super) unsafe fn maint_buffer_above_shrink(
    ops: *const u8,
    rel: *mut HostRel,
    elevel: i64,
) -> Result<u64, SiftError> {
    let mut out = 0u64;
    unsafe {
        host_result!(sift_pg_maint_maint_buffer_above_shrink(
            ops.cast_mut(),
            rel,
            elevel,
            &mut out
        ))?
    };
    Ok(out)
}
#[inline]
pub(super) unsafe fn maint_run(m: *mut u8, arg: *mut u8, db: u32) -> Result<i64, SiftError> {
    let mut n = 0i64;
    unsafe { host_result!(sift_pg_maint_maint_run(m, arg, &mut n, u64::from(db)))? };
    Ok(n)
}
#[inline]
pub(super) unsafe fn merge_locked(
    ops: *const u8,
    rel: *mut HostRel,
    force: bool,
) -> Result<i32, SiftError> {
    let mut out = 0u64;
    unsafe {
        host_result!(sift_pg_maint_merge_locked(
            ops.cast_mut(),
            rel,
            &mut out,
            u64::from(force)
        ))?
    };
    Ok(out as i32)
}
#[inline]
pub(super) unsafe fn quarantine_run(
    index: *mut HostRel,
    ctx: *mut u8,
    which: i32,
) -> Result<bool, SiftError> {
    let mut out = 0u64;
    unsafe {
        host_result!(sift_pg_maint_quarantine_run(
            index,
            ctx,
            i64::from(which),
            &mut out
        ))?
    };
    Ok(out != 0)
}
#[inline]
pub(super) unsafe fn rel_missing(
    tbl_lock: i64,
    idx_lock: i64,
    oid: u32,
    missing_ok: bool,
) -> Result<(*mut HostRel, bool), SiftError> {
    let (mut rel, mut retry) = (ptr::null_mut(), 0u64);
    unsafe {
        host_result!(sift_pg_maint_rel_missing(
            &mut rel,
            tbl_lock,
            idx_lock,
            u64::from(oid),
            u64::from(missing_ok),
            &mut retry
        ))?
    };
    Ok((rel, retry != 0))
}
#[inline]
pub(super) unsafe fn relation_get_relid(
    rel: *mut HostRel,
) -> Result<(bool, u32, u32, i32), SiftError> {
    let (mut age, mut ok, mut next, mut frozen) = (0i64, 0u64, 0u64, 0u64);
    unsafe {
        host_result!(sift_pg_maint_relation_get_relid(
            rel,
            &mut age,
            &mut ok,
            &mut next,
            &mut frozen
        ))?
    };
    Ok((ok != 0, next as u32, frozen as u32, age as i32))
}
#[inline]
pub(super) fn set_locktag_advisory(kind: i64, oid: u32, op: u64) -> Result<bool, SiftError> {
    let mut out = 0u64;
    unsafe {
        host_result!(sift_pg_maint_set_locktag_advisory(
            kind,
            u64::from(oid),
            op,
            &mut out
        ))?
    };
    Ok(out != 0)
}
#[inline]
pub(super) fn u64_from_full_xid() -> Result<u64, SiftError> {
    let mut out = 0u64;
    unsafe { host_result!(sift_pg_maint_u64from_full_transaction_id(&mut out))? };
    Ok(out)
}
#[inline]
pub(super) unsafe fn vacuum_truncate(ops: *const u8, rel: *mut HostRel) -> Result<bool, SiftError> {
    let mut out = 0u64;
    unsafe { host_result!(sift_pg_maint_vacuum_truncate(ops.cast_mut(), rel, &mut out))? };
    Ok(out != 0)
}
#[inline]
pub(super) fn wait_event(ms: i64, reset: bool) -> Result<bool, SiftError> {
    let mut timed_out = 0u64;
    unsafe {
        host_result!(sift_pg_maint_wait_event(
            ms,
            u64::from(reset),
            &mut timed_out
        ))?
    };
    Ok(timed_out != 0)
}
