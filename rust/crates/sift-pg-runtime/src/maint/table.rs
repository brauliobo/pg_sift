//! The maintenance queue in the shared memory of the server, and what it asks of the server.

use super::pacer::{sift_pacer_clear_starved, sift_pacer_cold_ready, sift_pacer_note_starved};
use super::runtime::{RT, count_other_bgworkers, sift_maint_table, spawn_worker, worker_setting};
use super::{maintenance_reads, my_db_id, my_proc_num, my_proc_pid, now_ts};
use crate::crt::host::pg_syms::{sift_pg_tranche_new, sift_pg_tranche_register};
use crate::crt::worker::sift_worker_legacy_active;
use crate::shm::segments::{Segment, segment};
use core::cell::{Cell, RefCell};
use core::sync::atomic::Ordering;
use sift_host::SiftError;
use sift_maint::maint_shm_types::CMaintTicket;
use sift_maint::sched::request::{CMaintClaim, REFRESH_BUILDING_FAST, REFRESH_BUILDING_SCOPE, TIER_P2};
use sift_maint::sched::stamps::{CTailCursor, CleanRing};
use sift_maint::sched::table::MaintCounters;
use sift_maint::sched::{MaintHost, MaintShared, MaintState, MaintTable, StateLock};
use sift_maint::sched_abi_types::CMaintCleanStamp;
use sift_maint::shm_defer::CMaintRelState;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_rs_sched_effective_cap;
use sift_pg_base::pg::shmem::{ShmGuard, ShmLock, ShmReadGuard};

/// The lock of the queue, in shared memory together with the queue.
#[repr(transparent)]
#[derive(Debug)]
pub struct TableLock(ShmLock<MaintState>);

impl StateLock for TableLock {
    type Write<'a> = ShmGuard<'a, MaintState>;
    type Read<'a> = ShmReadGuard<'a, MaintState>;

    fn write(&self) -> Self::Write<'_> {
        self.0.lock()
    }

    fn read(&self) -> Self::Read<'_> {
        self.0.read()
    }
}

pub type SharedTable = MaintShared<TableLock>;
pub type Table = MaintTable<'static, TableLock, Server>;

// SAFETY: zero bytes are a valid value of every part, and `init` makes the lock ready and the queue empty.
unsafe impl Segment for SharedTable {
    unsafe fn init(at: *mut Self) {
        let (async_on, max_workers, naptime_ms) = RT.with(|r| {
            let mut s = r.borrow_mut();
            s.table_made_here = true;
            (s.async_on, worker_setting(s.max_workers), s.naptime_ms as u32)
        });
        // SAFETY: the caller passes the new segment.
        unsafe {
            let tranche = sift_pg_tranche_new(c"SiftMaintShmem".as_ptr());
            let counters = &(*at).counters;
            counters.tranche.store(tranche, Ordering::Relaxed);
            counters.max_workers.store(max_workers, Ordering::Relaxed);
            counters.launcher_async.store(u32::from(async_on), Ordering::Relaxed);
            ShmLock::init(&raw mut (*at).lock.0, tranche, |queue| {
                queue.init();
                queue.set_limits(max_workers, naptime_ms);
            });
        }
    }
}

/// Maps the table into this process. None when the server has no room for it.
pub(super) fn map() -> Result<Option<&'static SharedTable>, SiftError> {
    let Some(at) = segment::<SharedTable>(c"sift_maint")? else { return Ok(None) };
    // SAFETY: the segment holds a valid table, and it stays mapped until the process ends.
    let shared = unsafe { at.as_ref() };
    // SAFETY: names the lock tranche in this process.
    unsafe {
        sift_pg_tranche_register(shared.counters.tranche.load(Ordering::Relaxed), c"SiftMaintShmem".as_ptr());
    }
    Ok(Some(shared))
}

/// The server as the queue sees it.
#[derive(Clone, Copy, Debug)]
pub struct Server;

impl MaintHost for Server {
    fn now(&self) -> i64 {
        now_ts()
    }

    fn pid(&self) -> i32 {
        my_proc_pid()
    }

    fn procno(&self) -> i32 {
        my_proc_num()
    }

    fn is_alive(&self, pid: i32) -> bool {
        // SAFETY: looks for the process in shared memory; the pointer is not used.
        !unsafe { sift_pg_sys::pg::BackendPidGetProc(pid) }.is_null()
    }

    fn spawn(&self, db: u32, ticket: CMaintTicket) -> bool {
        spawn_worker(db, ticket)
    }

    fn wake(&self, procno: i32) {
        crate::crt::host::shm::sift_shm_host_wake(procno);
    }

    fn defers_cold(&self, db: u32) -> bool {
        !sift_pacer_cold_ready(db, TIER_P2, 0)
    }

    fn note_starved(&self, tier: u32, db: u32, now: i64) {
        sift_pacer_note_starved(tier, db, now);
    }

    fn clear_starved(&self, tier: u32, db: u32, now: i64) {
        sift_pacer_clear_starved(tier, db, now);
    }

    fn other_workers(&self) -> i32 {
        sift_worker_legacy_active()
    }

    fn effective_max(&self, configured: i32) -> i32 {
        let max_worker_processes = maintenance_reads::max_worker_processes() as i32;
        sift_rs_sched_effective_cap(
            configured,
            max_worker_processes,
            count_other_bgworkers(),
            sift_worker_legacy_active(),
        )
    }

    fn max_derived_workers(&self) -> i32 {
        maintenance_reads::max_derived_workers() as i32
    }
}

/// Serves up to 16 requests of the database of this worker.
pub(super) fn serve(table: &Table, db: u32) -> Result<(u32, bool), sift_host::SiftError> {
    let step = |claim: &CMaintClaim| super::runtime_loops::paced_step(claim);
    let pause = |tier| {
        super::runtime::pace(tier);
        Ok(super::runtime::should_yield(tier, now_ts()))
    };
    table.run(db, 16, step, pause)
}

pub extern "C" fn sift_maint_rel_claimed(rel: u32) -> bool {
    sift_maint_table().is_some_and(|table| table.read().rel_claimed(my_db_id(), rel))
}

pub extern "C" fn sift_maint_rel_state(rel: u32) -> CMaintRelState {
    sift_maint_table().map_or_else(CMaintRelState::default, |table| table.read().rel_state(my_db_id(), rel))
}

pub extern "C" fn sift_maint_clear_job_err(rel: u32, kind: u32) {
    if let Some(table) = sift_maint_table() {
        table.write().clear_job_err(my_db_id(), rel, kind);
    }
}

pub extern "C" fn sift_maint_tail_cursor(rel: u32) -> CTailCursor {
    sift_maint_table().map_or_else(CTailCursor::default, |table| table.read().tail.get(my_db_id(), rel))
}

/// # Safety
/// `cursor` must point to a cursor.
pub unsafe extern "C" fn sift_maint_tail_cursor_set(rel: u32, cursor: *const CTailCursor) {
    if let Some(table) = sift_maint_table() {
        // SAFETY: the caller passes a cursor.
        table.write().tail.set(my_db_id(), rel, unsafe { *cursor });
    }
}

sift_pg_base::pg_backend_local! {
    /// For a server without the table.
    static CLEAN_HERE: RefCell<CleanRing<32>> = RefCell::new(CleanRing::default());
}

/// The stamp of a relation that was found clean.
pub fn sift_maint_clean_get(db: u32, spc: u32, relnum: u32) -> Option<CMaintCleanStamp> {
    match sift_maint_table() {
        Some(table) => table.read().clean.get(db, spc, relnum),
        None => CLEAN_HERE.with(|ring| ring.borrow().get(db, spc, relnum)),
    }
}

pub fn sift_maint_clean_set(stamp: &CMaintCleanStamp) {
    match sift_maint_table() {
        Some(table) => table.write().clean.set(*stamp),
        None => CLEAN_HERE.with(|ring| ring.borrow_mut().set(*stamp)),
    }
}

/// A refresh of an index began to build its scope, or else its rows.
pub fn sift_maint_note_derived_building(rel: u32, is_scope: bool) {
    if let Some(table) = sift_maint_table() {
        let flag = if is_scope { REFRESH_BUILDING_SCOPE } else { REFRESH_BUILDING_FAST };
        table.write().note_building(my_db_id(), rel, flag);
    }
}

/// Lets `f` work on the queue, if the server has one.
pub fn with_queue(f: &mut dyn FnMut(&mut MaintState)) {
    if let Some(table) = sift_maint_table() {
        f(&mut table.write());
    }
}

sift_pg_base::pg_backend_local! {
    static READS: Cell<u32> = const { Cell::new(0) };
}

/// A relation was read; every 128th read of this process counts.
pub fn note_heat(rel: u32) {
    let reads = READS.with(|reads| reads.replace(reads.get().wrapping_add(1)));
    if reads % 128 == 127
        && let Some(counters) = counters()
    {
        counters.note_heat(rel);
    }
}

pub fn counters() -> Option<&'static MaintCounters> {
    sift_maint_table().map(|table| table.counters())
}
