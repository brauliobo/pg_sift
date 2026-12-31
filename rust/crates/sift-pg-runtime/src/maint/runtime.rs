use super::pace_crash::{
    sift_f2_pace_pages, sift_f2_pace_pay_tier, sift_maint_crash_reap_leftovers, sift_standby_horizon_attach,
};
use super::pacer::{sift_pacer_should_yield, sift_pacer_throttled};
use super::step_drain::sift_maint_spawn_dynamic;
use super::table::{Server, SharedTable, Table, map};
use super::{
    PGC_S_DATABASE, PGC_S_USER, SIFT_F2_PACE_UNIT_PAGES, SIFT_MAINT_MODE_DYNAMIC, SIFT_SKIP_NONE, maintenance_reads,
    my_db_id, my_proc_pid, now_ts, pg_call, recovery_in_progress,
};
use crate::crt::worker::{sift_worker_in_queue, sift_worker_legacy_active};
use crate::maint::pg;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem;
use core::sync::atomic::Ordering;
use sift_maint::maint_shm_consts::{SIFT_ENQ_COALESCED, SIFT_ENQ_UNAVAILABLE};
use sift_maint::maint_shm_types::{CMaintRecent, CMaintTicket};
use sift_maint::orch;
use sift_maint::sched::request::{CMaintClaim, CMaintReq};
use sift_pg_agg_plan_cold::plan::maint::inspect::CMaintDiag;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::{
    sift_maint_async_enabled, sift_rs_sched_cfg_set, sift_rs_sched_effective_cap, sift_rs_sched_should_dispatch_enq,
    sift_rs_sched_should_yield_early,
};
use sift_pg_agg_plan_cold::plan::maint::step::{sift_rs_maint_acct_take_last_yielded, sift_rs_maint_blocker_slug};
use sift_pg_sys::pg::BackendType;
const SIFT_MK_BUILD: u32 = 14;
pub(super) const SIFT_PHASE_WAITING_PACE: u32 = 5;
#[derive(Copy, Clone)]
pub(super) struct RuntimeState {
    pub(super) async_on: bool,
    async_source: u64,
    pub(super) max_workers: c_int,
    pub(super) naptime_ms: c_int,
    pub(super) table: Option<&'static SharedTable>,
    pub(super) table_tried: bool,
    pub(super) table_made_here: bool,
    pub(super) launcher_registered: bool,
    pub(super) worker_db: u32,
    pub(super) worker_ticket: CMaintTicket,
    pub(super) step_claim: CMaintClaim,
    pub(super) worker_connected: bool,
}
sift_pg_base::pg_backend_local! {
    pub(super) static RT: RefCell<RuntimeState> = RefCell::new(RuntimeState {
        async_on: true,
        async_source: 0,
        max_workers: 2,
        naptime_ms: 2000,
        table: None,
        table_tried: false,
        table_made_here: false,
        launcher_registered: false,
        worker_db: 0,
        worker_ticket: CMaintTicket::default(),
        step_claim: CMaintClaim::default(),
        worker_connected: false,
    });
}
pub(super) fn rt_snap() -> RuntimeState {
    RT.with(|r| *r.borrow())
}
/// Where the value of `sift.async_maintenance` comes from, as its assign hook was told.
fn async_guc_source() -> u64 {
    RT.with(|r| r.borrow().async_source)
}
fn note_dynamic_async(table: &Table, async_on: bool, src: u64) {
    if !RT.with(|r| r.borrow().launcher_registered) && src < PGC_S_USER {
        table.counters().launcher_async.store(u32::from(async_on), Ordering::Relaxed);
    }
}
fn is_client() -> bool {
    maintenance_reads::is_under_postmaster() != 0
        && maintenance_reads::my_proc() != 0
        && maintenance_reads::my_backend_type() == BackendType::B_BACKEND
}
/// The queue, mapped at the first use. None when the server has no room for it.
pub fn sift_maint_table() -> Option<Table> {
    let table = |shared| Table::new(shared, Server);
    let (known, tried) = RT.with(|r| {
        let mut s = r.borrow_mut();
        (s.table, core::mem::replace(&mut s.table_tried, true))
    });
    if known.is_some() || tried {
        return known.map(table);
    }
    let mut shared = None;
    pg_call(|| {
        shared = map()?;
        Ok(())
    });
    RT.with(|r| r.borrow_mut().table = shared);
    let table = table(shared?);
    let had_workers = table.counters().max_workers.load(Ordering::Relaxed) != 0;
    let was_async = table.counters().launcher_async.load(Ordering::Relaxed) != 0;
    let st = rt_snap();
    let dynamic = st.async_on && !st.launcher_registered;
    table.write().set_limits(worker_setting(st.max_workers), st.naptime_ms as u32);
    note_dynamic_async(&table, st.async_on, async_guc_source());
    sift_standby_horizon_attach(&table.counters().horizon);
    if st.table_made_here {
        sift_maint_crash_reap_leftovers(&table);
        if dynamic && my_db_id() != 0 {
            table.write().mark_rescan(my_db_id());
        }
    }
    let starts_now = !had_workers || (!was_async && async_guc_source() < PGC_S_USER);
    if starts_now && st.max_workers > 0 && dynamic && is_client() && !table.read().is_idle() {
        table.dispatch(SIFT_MAINT_MODE_DYNAMIC, 0);
    }
    Some(table)
}
fn configure(async_on: bool, max_workers: c_int, naptime_ms: c_int, async_src: u64) {
    let old = RT.with(|r| {
        let mut s = r.borrow_mut();
        let old = *s;
        s.async_on = async_on;
        s.max_workers = max_workers;
        s.naptime_ms = naptime_ms;
        s.table_tried = false;
        old
    });
    let table = old.table.map(|shared| Table::new(shared, Server));
    let had_workers = configured_max(table.as_ref(), old.max_workers) != 0;
    sift_rs_sched_cfg_set(async_on, max_workers, naptime_ms);
    if let Some(table) = &table {
        table.write().set_limits(worker_setting(max_workers), naptime_ms as u32);
        note_dynamic_async(table, async_on, async_src);
    }
    let starts_now = !had_workers || (!old.async_on && async_src < PGC_S_USER);
    if starts_now && max_workers > 0 && async_on && !old.launcher_registered && is_client() {
        dispatch_if_busy(sift_maint_table());
    }
}
/// The most workers a setting may ask for on this server.
pub(super) fn worker_setting(max_workers: c_int) -> u32 {
    max_workers.clamp(0, maintenance_reads::limit() as c_int).cast_unsigned()
}
pub fn effective_max(configured: c_int, worker_processes: c_int, others: c_int) -> c_int {
    orch::worker_limit(worker_setting(configured) as c_int, worker_processes, others)
}
fn dispatch_if_busy(table: Option<Table>) {
    if let Some(table) = table.filter(|table| !table.read().is_idle()) {
        table.dispatch(SIFT_MAINT_MODE_DYNAMIC, 0);
    }
}
fn configured_max(table: Option<&Table>, setting: c_int) -> c_int {
    table.map_or(setting, |table| table.counters().max_workers.load(Ordering::Relaxed) as c_int)
}
pub unsafe extern "C-unwind" fn sift_maint_check_async(
    _newval: *mut bool,
    extra: *mut *mut c_void,
    src: sift_pg_base::sys::pg::GucSource,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let p = unsafe { pg::guc_malloc_res(mem::size_of::<c_int>())? }.cast::<c_int>();
        if !p.is_null() {
            unsafe {
                *p = src.0 as c_int;
                *extra = p.cast();
            }
            ok = true;
        }
        Ok(())
    });
    ok
}
pub unsafe extern "C-unwind" fn sift_maint_assign_async(newval: bool, extra: *mut c_void) {
    let (mw, nap) = RT.with(|r| {
        let s = r.borrow();
        (s.max_workers, s.naptime_ms)
    });
    // SAFETY: the check hook left the source there, or nothing.
    let src = unsafe { extra.cast::<c_int>().as_ref() }.map_or(0, |&src| src as u64);
    RT.with(|r| r.borrow_mut().async_source = src);
    configure(newval, mw, nap, src);
}
pub unsafe extern "C-unwind" fn sift_maint_assign_max_workers(newval: c_int, _extra: *mut c_void) {
    let (a, nap) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.naptime_ms)
    });
    configure(a, newval, nap, async_guc_source());
}
pub unsafe extern "C-unwind" fn sift_maint_assign_naptime(newval: c_int, _extra: *mut c_void) {
    let (a, mw) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers)
    });
    configure(a, mw, newval, async_guc_source());
}
/* ---- Server host callbacks ---- */
pub(super) fn reload_config() -> bool {
    if maintenance_reads::config_reload_pending() == 0 || maintenance_reads::is_in_parallel_mode() {
        return false;
    }
    pg_call(|| pg::process_config_file(false));
    true
}
/// Starts a worker of `db` in the place of the ticket.
pub(super) fn spawn_worker(db: u32, mut t: CMaintTicket) -> bool {
    let (async_on, wt_sl) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.worker_ticket.session_launched)
    });
    t.session_launched = if sift_worker_in_queue() {
        wt_sl
    } else if maintenance_reads::my_backend_type() == BackendType::B_BACKEND {
        u8::from(async_on && async_guc_source() >= PGC_S_USER)
    } else {
        u8::from(!async_on)
    };
    let name = format!("sift maintenance of database {db}\0");
    unsafe {
        sift_maint_spawn_dynamic(
            c"sift_maint_sched_worker_main".as_ptr(),
            name.as_ptr().cast(),
            c"sift maintenance".as_ptr(),
            db,
            &t,
        )
    }
}
pub(super) fn should_yield(tier: u32, now: i64) -> bool {
    let (shared, worker) = RT.with(|r| {
        let s = r.borrow();
        (s.table, s.worker_ticket.worker)
    });
    let (active, max_workers) = shared.map_or((0, 0), |s| {
        let load = |n: &core::sync::atomic::AtomicU32| n.load(Ordering::Relaxed);
        (load(&s.counters.active_workers), load(&s.counters.max_workers))
    });
    let throttled = shared.is_some() && worker > 0 && sift_pacer_throttled(my_db_id());
    let earlier = throttled && shared.is_some_and(|s| s.read().has_earlier_worker(worker, my_db_id()));
    let _ = reload_config();
    let worker = u32::from(worker.max(0) as u16);
    sift_rs_sched_should_yield_early(shared.is_some(), active, max_workers, worker, throttled, earlier)
        || sift_pacer_should_yield(tier, 0, now)
}
pub(super) fn pace(tier: u32) {
    let _ = reload_config();
    let yielded = sift_rs_maint_acct_take_last_yielded();
    if !sift_maint_async_enabled() || yielded {
        return;
    }
    sift_f2_pace_pages(SIFT_F2_PACE_UNIT_PAGES);
    sift_f2_pace_pay_tier(tier);
}
pub(super) fn count_other_bgworkers() -> c_int {
    let exiting = maintenance_reads::proc_exit_inprogress() != 0;
    let my_pid = my_proc_pid();
    let mut n: c_int = 0;
    super::visit_bgw_types(|act, s| {
        if !(exiting && act.pid == my_pid) && s != b"sift maintenance" && s != b"sift maintenance launcher" {
            n += 1;
        }
    });
    n
}
pub(super) fn maint_mode_of(table: Option<&Table>) -> u32 {
    let (async_on, cfg_max, lreg) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers, s.launcher_registered)
    });
    let limit = effective_max(configured_max(table, cfg_max), maintenance_reads::max_worker_processes() as i32, 0);
    let available = table.is_some_and(|table| !table.refuses_workers());
    orch::mode((async_on || sift_worker_in_queue()) && !recovery_in_progress(), lreg, available, limit)
}
pub fn sift_maint_other_bgworkers() -> c_int {
    sift_maint_table()
        .map_or_else(count_other_bgworkers, |t| t.counters().other_bgworkers(now_ts(), count_other_bgworkers))
}
pub extern "C" fn sift_maint_active_workers() -> c_int {
    sift_maint_table().map_or(0, |table| table.counters().active_workers.load(Ordering::Relaxed) as i32)
}
pub extern "C" fn sift_maint_diag() -> CMaintDiag {
    let table = sift_maint_table();
    let (async_on, cfg_max) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers)
    });
    let configured = configured_max(table.as_ref(), cfg_max);
    let (others, legacy, effective_max) = table.as_ref().map_or((0, 0, 0), |table| {
        let others = table.counters().other_bgworkers(now_ts(), count_other_bgworkers);
        let (legacy, processes) = (sift_worker_legacy_active(), maintenance_reads::max_worker_processes() as i32);
        (others, legacy, sift_rs_sched_effective_cap(configured, processes, others, legacy))
    });
    CMaintDiag {
        mode: maint_mode_of(table.as_ref()),
        configured_max: configured,
        effective_max,
        other_bgworkers: others,
        legacy_workers: legacy,
        async_on,
        _pad: [0; 3],
    }
}
pub extern "C" fn sift_maint_here_available() -> bool {
    maint_mode_of(sift_maint_table().as_ref()) >= SIFT_MAINT_MODE_DYNAMIC
}
pub fn sift_maint_blocker_reason() -> *const c_char {
    let (cfg_max, lreg) = RT.with(|r| {
        let s = r.borrow();
        (s.max_workers, s.launcher_registered)
    });
    let table = if cfg_max == 0 { None } else { sift_maint_table() };
    let (launcher, launcher_async, effective_max) = table.as_ref().map_or((0, 0, 0), |table| {
        let counters = table.counters();
        let others = counters.other_bgworkers(now_ts(), count_other_bgworkers);
        (
            counters.launcher.load(Ordering::Relaxed),
            counters.launcher_async.load(Ordering::Relaxed),
            effective_max(cfg_max, maintenance_reads::max_worker_processes() as i32, others),
        )
    });
    let mut reset_off = false;
    if !lreg && table.is_some() {
        pg_call(|| {
            reset_off = unsafe { pg::async_maint_reset_is_off()? };
            Ok(())
        });
    }
    sift_rs_maint_blocker_slug(cfg_max, table.is_some(), lreg, launcher, launcher_async, reset_off, effective_max)
        .map_or(core::ptr::null(), core::ffi::CStr::as_ptr)
}
pub fn sift_maint_last_run(rel: u32, kind: u32) -> i64 {
    sift_maint_table().and_then(|table| table.read().last_run(my_db_id(), rel, kind)).unwrap_or(0)
}
pub extern "C" fn sift_maint_record_build(rel: u32) {
    if let Some(table) = sift_maint_table() {
        let run = CMaintRecent { db: my_db_id(), rel, at: now_ts(), kind: SIFT_MK_BUILD, skip: SIFT_SKIP_NONE };
        table.write().note_recent(run);
    }
}
fn note_launcher_session(table: &Table) -> bool {
    let (lreg, async_on) = RT.with(|r| {
        let s = r.borrow();
        (s.launcher_registered, s.async_on)
    });
    let asks = lreg && async_on && async_guc_source() >= PGC_S_DATABASE;
    if asks {
        table.counters().session_gen.fetch_add(1, Ordering::Relaxed);
    }
    asks
}
/// Asks for maintenance in the background, and sees to it that a worker comes.
pub fn enqueue(req: &CMaintReq) -> u32 {
    let table = sift_maint_table();
    let mode = maint_mode_of(table.as_ref());
    let Some(table) = table.filter(|_| mode >= SIFT_MAINT_MODE_DYNAMIC) else { return SIFT_ENQ_UNAVAILABLE };
    let result = table.enqueue(req);
    let session = note_launcher_session(&table);
    if sift_rs_sched_should_dispatch_enq(mode as i32, result == SIFT_ENQ_COALESCED, session) {
        table.dispatch(mode, 0);
    }
    result
}
/// # Safety
/// `req` must point to a request.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_enqueue_here(req: *const CMaintReq) -> u32 {
    // SAFETY: the caller passes a request.
    enqueue(unsafe { &*req })
}
pub extern "C" fn sift_maint_wake_here() {
    let table = sift_maint_table();
    let mode = maint_mode_of(table.as_ref());
    if let Some(table) = table.filter(|table| mode >= SIFT_MAINT_MODE_DYNAMIC && !table.read().is_idle()) {
        let _ = note_launcher_session(&table);
        table.dispatch(mode, 0);
    }
}
pub use super::runtime_loops::*;
pub(super) use crate::abi::consts::{SIFT_KICK_SPAWNED, SIFT_MK_DERIVED_REFRESH};
