//! What the row buffer asks of PostgreSQL and of the state that C keeps for it.
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta_helpers::xid_fxid_at;
use sift_f2_manifest::{BoundBytes, SiftPartitionEntry};
use sift_host::SiftError;
use sift_pg_base::pg::{RelFields as _, guard};
use sift_pg_sys::pg;

use crate::abi::consts::SIFT_MK_SLAB_FLUSH;
use crate::f2::manifest::mf::io::sift_route_stats;
use crate::f2::storage::l0::ops::{SIFT_COMB_HOT_EPOCHS, SIFT_COMB_HOT_STREAK};
use crate::guard::call_host;

/// What a writer or a flush of the row buffer counts, for tests to read; `SiftL0Event` in C.
#[repr(i32)]
#[derive(Copy, Clone, Debug)]
pub enum L0Event {
    SlabFlush,
    HrefFlush,
    ColdHrefFlush,
    DirectL1,
    StormDefer,
}

/// Where a test can hold the process, with the numbers of `include/core/span.h`.
#[repr(i32)]
#[derive(Copy, Clone, Debug)]
pub enum L0Gate {
    SlabFlush = 15,
    HotShard = 18,
    HotFlushPrepare = 27,
    HotFlush = 62,
    HotSeal = 67,
}

sift_pg_base::pg_status! {
    fn sift_l0_hot_table(out: &mut *mut c_void);
    fn sift_l0_part_queue(rel: *mut HostRel, part_id: u64, streak: &mut *mut AtomicU32, epochs: &mut *mut AtomicU32);
    #[cfg(feature = "testing")]
    fn sift_test_shard_wait(rel: *mut HostRel, part_id: u64, shard: u32, second: bool);
    #[cfg(feature = "testing")]
    fn sift_test_hot_exit(part_id: u64);
}

unsafe extern "C" {
    safe fn sift_l0_note(event: c_int);
    safe fn sift_l0_phase_visit(group: c_int, which: c_int);
    safe fn sift_l0_my_shard() -> u32;
    safe fn sift_stage_note_flush();
    safe fn sift_stage_note_sub_scan();
    fn sift_test_dsm_fails(tag: *const c_char) -> bool;
}

pub fn note(event: L0Event) {
    sift_l0_note(event as c_int);
}
pub fn note_stage_flush() {
    sift_stage_note_flush();
}
pub fn note_sub_scan() {
    sift_stage_note_sub_scan();
}
/// Counts a step of the deletes and updates that a transaction holds back.
pub fn sift_r3_l0_phase_visit(which: c_int) {
    sift_l0_phase_visit(1, which);
}
/// Counts a step of the flush of what a transaction holds back.
pub fn sift_r3_sf_phase_visit(which: c_int) {
    sift_l0_phase_visit(2, which);
}

/// Whether a test wants the step `tag` to fail.
pub fn test_fails(tag: &CStr) -> bool {
    // SAFETY: the function reads the string and a setting.
    unsafe { sift_test_dsm_fails(tag.as_ptr()) }
}
#[cfg(feature = "testing")]
pub fn gate(at: L0Gate) -> Result<(), SiftError> {
    // SAFETY: waits on the backend thread until the test lets it go on.
    Ok(guard(|| unsafe { sift_pg_base::pg::externs::sift_test_phase_wait(at as c_int) })?)
}
#[cfg(not(feature = "testing"))]
pub const fn gate(_: L0Gate) -> Result<(), SiftError> {
    Ok(())
}

/// Fails when a test wants that a shard gets no new page.
pub fn test_rotation() -> Result<(), SiftError> {
    if test_fails(c"l0_shard_rotate") {
        return Err(SiftError::limit(
            "sift test: hot shard rotate_slab failed (l0_shard_rotate)",
            "Reset sift.test_dsm_fail.",
        ));
    }
    Ok(())
}
/// Waits until another backend collects what writers of the shard queue, and with `second` until one of them has.
#[cfg(feature = "testing")]
pub fn wait_for_gathering(rel: &HostRel, part_id: u32, shard: u16, second: bool) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    call_host(|err| unsafe { sift_test_shard_wait(rel.as_ptr(), part_id.into(), shard.into(), second, err) })
}
/// Ends the backend, which holds the slab of a partition.
#[cfg(feature = "testing")]
pub fn exit_holding_slab(part_id: u64) -> Result<(), SiftError> {
    // SAFETY: raises on the backend thread.
    call_host(|err| unsafe { sift_test_hot_exit(part_id, err) })
}

/// Adds to the count of deletes written, which tests read.
pub fn count_deletes(count: usize) {
    // SAFETY: only the backend thread counts.
    unsafe { sift_route_stats.deletes += count as u64 };
}

pub fn work_mem_bytes() -> u64 {
    // SAFETY: a setting, which only this thread writes.
    unsafe { (&raw const pg::work_mem).read() as u64 * 1024 }
}

/// Makes the snapshot of the transaction the active one until [`pop_snapshot`].
pub fn push_transaction_snapshot() -> Result<(), SiftError> {
    // SAFETY: the stack copies the snapshot.
    Ok(guard(|| unsafe { pg::PushActiveSnapshot(pg::GetTransactionSnapshot()) })?)
}
pub fn pop_snapshot() -> Result<(), SiftError> {
    // SAFETY: only frees the top of the stack.
    Ok(guard(|| unsafe { pg::PopActiveSnapshot() })?)
}
pub fn has_snapshot() -> bool {
    // SAFETY: reads the state of this backend.
    pg::ActiveSnapshotSet()
}
/// Whether reading a table needs a snapshot that nobody has made active, and one can be taken.
pub fn needs_snapshot() -> bool {
    // SAFETY: the calls read the state of this backend.
    unsafe { !has_snapshot() && (!pg::IsInParallelMode() || (&raw const pg::FirstSnapshotSet).read()) }
}

/// The transaction that everything a stage writes at its end belongs to.
pub fn top_xid() -> Result<u32, SiftError> {
    // SAFETY: a call on the backend thread.
    Ok(guard(|| unsafe { pg::GetTopTransactionId() })?)
}

/// Whether the server knows how to replay the records of this extension.
pub fn logs_own_records() -> bool {
    // SAFETY: reads what was set when the server started.
    unsafe { crate::f2::manifest::core_f2::sift_vm_rmgr_active() }
}

/// The next transaction, with its epoch.
pub fn next_fxid() -> u64 {
    // SAFETY: reads a counter in shared memory.
    unsafe { crate::pg::externs::sift_r3_host_read_next_fxid() }
}
/// The oldest transaction that a snapshot of any database can still need.
pub fn oldest_xid() -> Result<u64, SiftError> {
    // SAFETY: a call on the backend thread, for all relations.
    let oldest = guard(|| unsafe { pg::GetOldestNonRemovableTransactionId(ptr::null_mut()) })?;
    Ok(xid_fxid_at(next_fxid(), oldest))
}

/// Fails when a serializable transaction has read `blk`, or without one any row of the relation.
pub fn check_serializable(rel: &HostRel, blk: Option<u32>) -> Result<(), SiftError> {
    let blk = blk.unwrap_or(INVALID_BLOCK_NUMBER);
    // SAFETY: the relation is open.
    Ok(guard(|| unsafe { pg::CheckForSerializableConflictIn(rel.as_ptr().cast(), ptr::null_mut(), blk) })?)
}

/// Tells the pacer how much a writer added to the relation.
pub fn note_written(rel: &HostRel, bytes: u64) -> Result<(), SiftError> {
    Ok(guard(|| (crate::host::bindings().maint.sift_pacer_note_rel_write)(rel.oid(), bytes))?)
}

/// Asks the maintenance to flush the slab of a partition, `soon` also when it has just failed there.
pub fn request_slab_flush(rel: &HostRel, part_id: u64, key_lo: &BoundBytes, soon: bool) -> Result<(), SiftError> {
    use crate::f2::storage::compact::runner::vac::req_plan_api::{sift_f2_maint_request, sift_f2_maint_wake};
    let ask = if soon { sift_f2_maint_wake } else { sift_f2_maint_request };
    // SAFETY: the relation is open.
    guard(|| unsafe { ask(rel.as_ptr(), SIFT_MK_SLAB_FLUSH as c_int, part_id, key_lo.as_ptr()) })?;
    Ok(())
}

/// Asks the maintenance to flush the slab of a partition when its writers no longer share it.
pub fn request_settle(rel: &HostRel, part_id: u64, key_lo: &BoundBytes) -> Result<(), SiftError> {
    use crate::f2::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request_settle;
    // SAFETY: the relation is open.
    Ok(guard(|| sift_f2_maint_request_settle(rel, part_id, key_lo))?)
}

/// Tells the maintenance that these partitions got parts.
pub fn note_flushes(rel: &HostRel, entries: &[SiftPartitionEntry]) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    Ok(guard(|| unsafe {
        (crate::host::bindings().maint.sift_f2_maint_note_flushes)(
            rel.as_ptr(),
            entries.as_ptr().cast(),
            entries.len() as c_int,
        );
    })?)
}

/// What a flush did to a partition, for what is derived from it; `SIFT_BASE_*` in C.
#[derive(Copy, Clone, Debug)]
pub struct BaseChange(c_int);

impl BaseChange {
    pub const ROWS: Self = Self(1);
    pub const PUBLISHED: Self = Self(2);
    pub const COMPRESSED: Self = Self(4);
    pub const REBUILT: Self = Self(4 | 8);
}

/// Asks for what is derived from the relation to follow.
pub fn request_derived(rel: &HostRel, change: BaseChange) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    Ok(guard(|| unsafe {
        (crate::host::bindings().preagg.sift_derived_request_for_base_part)(rel.as_ptr(), change.0, 0)
    })?)
}
/// Counts rows of a subtransaction that what is derived from the relation has to take in.
pub fn queue_derived(rel: &HostRel, change: BaseChange, runs: &[(u32, usize)]) -> Result<(), SiftError> {
    sift_l0_phase_visit(3, 0);
    // SAFETY: the relation is open.
    Ok(guard(|| {
        for &(subxid, count) in runs {
            unsafe {
                (crate::host::bindings().preagg.sift_derived_queue_change)(
                    rel.as_ptr(),
                    change.0,
                    subxid,
                    count as u64,
                    false,
                )
            };
        }
    })?)
}

/// The shared table of slabs that several writers fill, or null without shared memory.
pub fn hot_table() -> Result<Option<core::ptr::NonNull<sift_abi::handles::SiftL0HotTable>>, SiftError> {
    // SAFETY: attaches to the table once, on the backend thread.
    let mut table = ptr::null_mut();
    call_host(|err| unsafe { sift_l0_hot_table(&mut table, err) })?;
    Ok(core::ptr::NonNull::new(table.cast()))
}
/// The shard that this backend writes to.
pub fn my_shard() -> u32 {
    if test_fails(c"l0_shard_0") {
        return 0;
    }
    if test_fails(c"l0_shard_1") {
        return 1;
    }
    sift_l0_my_shard()
}

struct PartQueue {
    streak: &'static AtomicU32,
    hot_epochs: &'static AtomicU32,
}

impl PartQueue {
    fn of(rel: &HostRel, part_id: u64) -> Result<Self, SiftError> {
        let (mut streak, mut epochs) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: the queue counters stay in shared memory for the lifetime of the server.
        unsafe {
            call_host(|err| sift_l0_part_queue(rel.as_ptr(), part_id, &mut streak, &mut epochs, err))?;
            Ok(Self { streak: &*streak, hot_epochs: &*epochs })
        }
    }
    fn is_streak(&self) -> bool {
        self.streak.load(Ordering::Relaxed) >= SIFT_COMB_HOT_STREAK
    }
    fn note(&self, busy: bool) {
        if !busy {
            if self.streak.load(Ordering::Relaxed) != 0 {
                self.streak.store(0, Ordering::Relaxed);
            }
        } else if self.streak.fetch_add(1, Ordering::Relaxed).wrapping_add(1) >= SIFT_COMB_HOT_STREAK {
            self.hot_epochs.store(SIFT_COMB_HOT_EPOCHS, Ordering::Relaxed);
        }
    }
    fn is_hot(&self) -> bool {
        self.is_streak() || self.hot_epochs.load(Ordering::Relaxed) > 0
    }
    fn cool(&self) {
        let epochs = self.hot_epochs.load(Ordering::Relaxed);
        if !self.is_streak() && epochs > 0 {
            self.hot_epochs.store(epochs - 1, Ordering::Relaxed);
        }
    }
}
/// Counts whether the partition was busy, and says whether its writers share a slab.
pub fn part_is_hot(rel: &HostRel, part_id: u64, busy: bool) -> Result<bool, SiftError> {
    let queue = PartQueue::of(rel, part_id)?;
    queue.note(busy);
    Ok(queue.is_hot())
}
/// Brings the partition closer to one writer after a flush.
pub fn cool_part(rel: &HostRel, part_id: u64) -> Result<(), SiftError> {
    PartQueue::of(rel, part_id)?.cool();
    Ok(())
}
