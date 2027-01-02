//! PostgreSQL build, L0, and stage helpers ported from `postgres/buf/store/build.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::{self, NonNull};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
#[cfg(feature = "testing")]
use std::sync::OnceLock;

use sift_abi::handles::{DsmSegment, SiftAggScanStats, SiftL0GroupCommit, SiftL0HotTable};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::SIFT_L0_SHARD_ABS_MAX;
use sift_f2_wire::abi_consts::storage::SIFT_L0_TABLE_HOT_OFF;
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_PART_LOCK_STRIPES;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{guard, pg_entry};
use sift_pg_sys::pg;

use crate::f2::manifest::core_f2_dsm_rt::SIFT_COMB_QUEUE_SIZE;
use crate::f2::manifest::prog_vm_rt::{CSiftF2RowTicker, sift_f2_progress_rows_flush};
use crate::f2::storage::abi::base::SIFT_GRANULE_ROWS;
use crate::f2::storage::l0::gc_retire::sift_l0_gc_init;
use crate::f2::storage::l0::ops::shard_dir::table::{sift_l0_hot_init, sift_r3_l0_hot_release_held_on_exit};

const SIFT_PROGRESS_UNITS: u32 = 4096;
const CACHE_LINE_BYTES: usize = pg::PG_CACHE_LINE_SIZE as usize;
const SIFT_L0_HOT_SLOTS: usize = 2048;
const SIFT_L0_HOT_SLABS_OFF: usize = 128;
const SIFT_L0_TABLE_SIZE: usize = SIFT_L0_TABLE_HOT_OFF + SIFT_L0_HOT_SLABS_OFF + SIFT_L0_HOT_SLOTS * CACHE_LINE_BYTES;
const TABLE_NAME: &CStr = c"sift_l0_gc";
const TRANCHE_NAME: &CStr = c"sift_l0_claim";
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_COL_TAIL: c_int = 4;

#[repr(C)]
struct L0TableLayout {
    gc: [u8; SIFT_L0_TABLE_HOT_OFF],
    hot: pg::LWLock,
}
const _: () = assert!(offset_of!(L0TableLayout, hot) == SIFT_L0_TABLE_HOT_OFF);

#[repr(C)]
struct CombQueueStripe {
    _head: [u8; 24],
    streak: AtomicU32,
    epoch: AtomicU32,
    _tail: [u8; SIFT_COMB_QUEUE_SIZE - 32],
}
const _: () = assert!(
    size_of::<CombQueueStripe>() == SIFT_COMB_QUEUE_SIZE
        && offset_of!(CombQueueStripe, streak) == 24
        && offset_of!(CombQueueStripe, epoch) == 28
);

#[cfg(feature = "testing")]
#[repr(C)]
struct StageStatsLayout {
    _before: [AtomicU64; 13],
    stream_parts_written: AtomicU64,
}
#[cfg(feature = "testing")]
const _: () = assert!(offset_of!(StageStatsLayout, stream_parts_written) == 13 * size_of::<AtomicU64>());

static BL_HOT_TABLE: AtomicPtr<SiftL0HotTable> = AtomicPtr::new(ptr::null_mut());

#[cfg(feature = "testing")]
static BL_LAST_SAMPLE_BYTES: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "testing")]
static BL_LAST_BUILD_INIT_LSN: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
static BL_LAST_CIC_TAIL_HELD_SRE: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_stage_sub_scans: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_stage_flushes: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_l0_events: [core::sync::atomic::AtomicI64; 5] = [const { core::sync::atomic::AtomicI64::new(0) }; 5];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_f2_stage_stats_cur: core::sync::atomic::AtomicPtr<c_void> =
    core::sync::atomic::AtomicPtr::new(ptr::null_mut());
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_derived_entity_batches: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

unsafe extern "C" {
    static mut sift_col_building: u32;
    #[cfg(feature = "testing")]
    static sift_test_build_gate: bool;
    #[cfg(feature = "testing")]
    static sift_test_dsm_fail: *const c_char;
    #[cfg(feature = "testing")]
    static mut sift_test_col_workers: c_int;
}

unsafe extern "C-unwind" {
    #[cfg(feature = "testing")]
    fn sift_test_wait(key: c_int);
}

#[pg_entry(export)]
pub unsafe fn sift_f2_build_worker(seg: *mut DsmSegment, toc: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL invokes this parallel worker entry with live DSM segment and TOC pointers.
    unsafe { crate::storage::build::core::par::sift_rs_f2_build_worker(seg, toc) };
    Ok(())
}

#[pg_entry(export)]
pub unsafe fn sift_f2_validate_worker(seg: *mut DsmSegment, toc: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL invokes this parallel worker entry with live DSM segment and TOC pointers.
    unsafe { crate::storage::build::core::validate::sift_rs_f2_validate_worker(seg, toc) };
    Ok(())
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_build_sample_bytes(_call: sift_pg_base::pg::SqlCall<'_>) -> Result<i64, SiftError> {
    Ok(BL_LAST_SAMPLE_BYTES.load(Ordering::Relaxed) as i64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_build_init_lsn(_call: sift_pg_base::pg::SqlCall<'_>) -> Result<i64, SiftError> {
    Ok(BL_LAST_BUILD_INIT_LSN.load(Ordering::Relaxed) as i64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_build_tail_held_sre(_call: sift_pg_base::pg::SqlCall<'_>) -> Result<bool, SiftError> {
    Ok(BL_LAST_CIC_TAIL_HELD_SRE.load(Ordering::Relaxed))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_col_building(_call: sift_pg_base::pg::SqlCall<'_>) -> Result<u32, SiftError> {
    // SAFETY: single-backend global OID tracking the currently building columnar index.
    Ok(unsafe { (&raw const sift_col_building).read() })
}

fn f2_granule_rows() -> u32 {
    // SAFETY: `f2_granule_rows` is a static C string.
    unsafe { crate::c::sift_host_limit_get(c"f2_granule_rows".as_ptr(), SIFT_GRANULE_ROWS as i64) as u32 }
}

/// # Safety
/// `t` must point to a valid `CSiftF2RowTicker`.
pub(crate) unsafe fn sift_f2_progress_row(t: *mut CSiftF2RowTicker) {
    // SAFETY: caller guarantees `t` is valid.
    unsafe {
        (*t).pending += 1;
        if (*t).pending >= f2_granule_rows().min(SIFT_PROGRESS_UNITS) {
            sift_f2_progress_rows_flush(&mut *t);
        }
    }
}

#[cfg(feature = "testing")]
#[inline]
fn pgstat_rel_blocks_fetched(rel: &pg::RelationData) -> u64 {
    // SAFETY: `pgstat_assoc_relation` populates `rel.pgstat_info` for `rel` when enabled.
    unsafe {
        if rel.pgstat_info.is_null() {
            if !rel.pgstat_enabled {
                return 0;
            }
            pg::pgstat_assoc_relation(ptr::from_ref(rel).cast_mut());
        }
        rel.pgstat_info.as_ref().map_or(0, |info| info.counts.blocks_fetched as u64)
    }
}

extern "C" fn bl_hot_exit_cb(_code: i32, _arg: usize) {
    sift_r3_l0_hot_release_held_on_exit();
}

extern "C" fn bl_table_init(raw: *mut c_void, _arg: *mut c_void) {
    let aligned = (raw.addr() + (CACHE_LINE_BYTES - 1)) & !(CACHE_LINE_BYTES - 1);
    let base = raw.with_addr(aligned).cast::<u8>();
    // SAFETY: DSM allocator provided `SIFT_L0_TABLE_SIZE + CACHE_LINE_BYTES` bytes exclusively for initialization.
    unsafe {
        base.write_bytes(0, SIFT_L0_TABLE_SIZE);
        let tbl = &mut *base.cast::<L0TableLayout>();
        sift_l0_gc_init(&mut *(&raw mut tbl.gc).cast::<SiftL0GroupCommit>());
        let tranche = sift_pg_base::pg::externs::sift_pg_tranche_new(TRANCHE_NAME.as_ptr());
        sift_l0_hot_init(&mut *(&raw mut tbl.hot).cast::<SiftL0HotTable>(), tranche);
    }
}

/// # Safety
/// `err` must be valid or null.
pub(crate) unsafe fn sift_bl_build_gate_try(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    let res = guard(|| {
        // SAFETY: runs on the PostgreSQL backend thread; test gates may raise or wait.
        unsafe {
            if (&raw const sift_test_build_gate).read() {
                sift_test_wait(8);
            }
            sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_TEST_PHASE_COL_TAIL);
        }
    })
    .map_err(SiftError::from);
    #[cfg(not(feature = "testing"))]
    let res: Result<(), SiftError> = Ok(());
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) fn sift_bl_note_build_start() {
    #[cfg(feature = "testing")]
    {
        (crate::host::bindings().maint.sift_f2_build_stats_reset)();
        BL_LAST_SAMPLE_BYTES.store(0, Ordering::Relaxed);
    }
}

pub(crate) fn sift_bl_note_init_lsn(lsn: u64) {
    #[cfg(feature = "testing")]
    BL_LAST_BUILD_INIT_LSN.store(lsn, Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = lsn;
}

pub(crate) fn sift_bl_note_cic_tail(held: bool) {
    #[cfg(feature = "testing")]
    BL_LAST_CIC_TAIL_HELD_SRE.store(held, Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = held;
}

/// # Safety
/// `cx` must be a valid PostgreSQL `MemoryContext`.
pub(crate) unsafe fn sift_bl_note_sample_bytes(cx: *mut HostMemCtx) {
    #[cfg(feature = "testing")]
    // SAFETY: caller guarantees `cx` is a live `MemoryContext`.
    BL_LAST_SAMPLE_BYTES.store(unsafe { pg::MemoryContextMemAllocated(cx.cast(), true) }, Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = cx;
}

pub(crate) fn sift_l0_note(event: c_int) {
    #[cfg(feature = "testing")]
    if (0..5).contains(&event) {
        sift_l0_events[event as usize].fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(not(feature = "testing"))]
    let _ = event;
}

#[cfg(feature = "testing")]
const L0_VISIT_SPECS: [(&[u8], &[u8]); 14] = [
    (b"col.stage.delete", b"index_deletes.visits"),
    (b"col.stage.delete", b"stage_del_index_reset.visits"),
    (b"col.stage.delete", b"stage_del_stream.visits"),
    (b"col.stage.update", b"queue_update.visits"),
    (b"col.stage.update", b"take_update.visits"),
    (b"col.stage.update", b"drain_updates.visits"),
    (b"col.stage.update", b"updates_end_sub.visits"),
    (b"col.stage.flush", b"flush_parts.visits"),
    (b"col.stage.flush", b"delete_run.visits"),
    (b"col.stage.flush", b"write_stage.visits"),
    (b"col.stage.flush", b"drop_done_deletes.visits"),
    (b"col.stage.flush", b"reroute.visits"),
    (b"col.stage.flush", b"write_deletes.visits"),
    (b"col.derived.demand", b"flushed_rows.visits"),
];

#[cfg(feature = "testing")]
fn l0_visit_ids() -> &'static [usize; 14] {
    static TABLE: OnceLock<[usize; 14]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let phases = sift_pg_base::pg::bounds::phases();
        let resources = sift_pg_base::pg::bounds::resources();
        let mut out = [usize::MAX; 14];
        for (i, res) in resources.iter().enumerate() {
            let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
            let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else { continue };
            for (k, &(want_p, want_r)) in L0_VISIT_SPECS.iter().enumerate() {
                if p == want_p && rid == want_r {
                    out[k] = i;
                }
            }
        }
        out
    })
}

pub(crate) fn sift_l0_phase_visit(group: c_int, which: c_int) {
    #[cfg(feature = "testing")]
    {
        let idx = if group == 1 {
            which.clamp(0, 6) as usize
        } else if group == 2 {
            7 + which.clamp(0, 5) as usize
        } else {
            13
        };
        let id = l0_visit_ids()[idx];
        if id < 4096 {
            // SAFETY: single-backend visit counter array.
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[id] =
                    sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (group, which);
}

pub(crate) fn sift_l0_my_shard() -> u32 {
    // SAFETY: `MyProcNumber` is a PostgreSQL backend global integer.
    let procno = unsafe { pg::MyProcNumber } as u32;
    procno & ((SIFT_L0_SHARD_ABS_MAX as u32) - 1)
}

pub(crate) fn sift_stage_note_flush() {
    #[cfg(feature = "testing")]
    sift_stage_flushes.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn sift_stage_note_sub_scan() {
    #[cfg(feature = "testing")]
    sift_stage_sub_scans.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn hot_table() -> Result<Option<NonNull<SiftL0HotTable>>, SiftError> {
    let existing = BL_HOT_TABLE.load(Ordering::Relaxed);
    if !existing.is_null() {
        return Ok(NonNull::new(existing));
    }
    let raw = guard(|| {
        // SAFETY: attaches or creates the shared L0 table segment in PostgreSQL DSM.
        unsafe {
            (crate::host::bindings().csys.sift_dsm_try)(
                TABLE_NAME.as_ptr(),
                SIFT_L0_TABLE_SIZE + CACHE_LINE_BYTES,
                bl_table_init,
            )
        }
    })?;
    if raw.is_null() {
        return Ok(None);
    }
    let aligned = (raw.addr() + (CACHE_LINE_BYTES - 1)) & !(CACHE_LINE_BYTES - 1);
    let table = raw.with_addr(aligned).cast::<SiftL0HotTable>();
    guard(|| {
        // SAFETY: registers exit callback and LWLock tranche for the attached L0 table.
        unsafe {
            (crate::host::bindings().crt.sift_shm_register_before_exit)(bl_hot_exit_cb, 0);
            let tranche = (*table.cast::<L0TableLayout>()).hot.tranche;
            sift_pg_base::pg::externs::sift_pg_tranche_register(c_int::from(tranche), TRANCHE_NAME.as_ptr());
        }
    })?;
    BL_HOT_TABLE.store(table, Ordering::Relaxed);
    Ok(NonNull::new(table))
}

pub(crate) fn part_queue(rel: &HostRel, part_id: u64) -> Result<(&'static AtomicU32, &'static AtomicU32), SiftError> {
    let (streak, epochs) = guard(|| {
        // SAFETY: `rel` is an open relation and `sift_part_stripes` returns the static `SIFT_PART_LOCK_STRIPES` array.
        unsafe {
            let pg_rel = rel.as_ptr().cast::<pg::RelationData>();
            let loc = (&raw const (*pg_rel).rd_locator).cast::<sift_abi::ffi::CRelFileLocator>();
            let stripe = (crate::host::bindings().crt.sift_part_shard_stripe)(loc, part_id, 0) as usize;
            let stripes = (crate::host::bindings().crt.sift_part_stripes)().cast::<CombQueueStripe>();
            let queue = &opt_slice(stripes, SIFT_PART_LOCK_STRIPES)[stripe];
            (&queue.streak, &queue.epoch)
        }
    })?;
    Ok((streak, epochs))
}

pub(crate) fn sift_test_dsm_fails(tag: &CStr) -> bool {
    #[cfg(feature = "testing")]
    {
        // SAFETY: `sift_test_dsm_fail` is a PostgreSQL GUC string pointer.
        let fail_ptr = unsafe { (&raw const sift_test_dsm_fail).read() };
        if fail_ptr.is_null() {
            return false;
        }
        // SAFETY: non-null GUC string is NUL-terminated.
        let fail = unsafe { CStr::from_ptr(fail_ptr) }.to_bytes();
        let needle = tag.to_bytes();
        needle.is_empty() || fail.windows(needle.len()).any(|w| w == needle)
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = tag;
        false
    }
}

pub(crate) fn sift_bl_set_col_building(oid: u32) -> u32 {
    // SAFETY: single-backend global OID.
    unsafe {
        let prev = (&raw const sift_col_building).read();
        (&raw mut sift_col_building).write(oid);
        prev
    }
}

/// # Safety
/// `out` and `err` must be valid pointers (`err` may be null).
pub(crate) unsafe fn sift_bl_tuplesort_est(np: c_int, out: *mut usize, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: calls PostgreSQL's `tuplesort_estimate_shared`.
        unsafe { *out = pg::tuplesort_estimate_shared(np) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `lock` must point to a valid `slock_t`.
pub(crate) unsafe fn sift_bl_spin_init(lock: *mut u8) {
    // SAFETY: caller guarantees `lock` points to a `slock_t`.
    unsafe { sift_pg_base::pg::externs::sift_cf2_rt_spin_init(lock.cast()) };
}

/// # Safety
/// `lock` must point to an initialized `slock_t`.
pub(crate) unsafe fn sift_bl_spin_acquire(lock: *mut u8) {
    // SAFETY: caller guarantees `lock` points to an initialized `slock_t`.
    unsafe { sift_pg_base::pg::externs::sift_cf2_rt_spin_acquire(lock) };
}

/// # Safety
/// `lock` must point to a held `slock_t`.
pub(crate) unsafe fn sift_bl_spin_release(lock: *mut u8) {
    // SAFETY: caller guarantees `lock` points to a held `slock_t`.
    unsafe { sift_pg_base::pg::externs::sift_cf2_rt_spin_release(lock) };
}

/// # Safety
/// `heap` must be a valid open relation; `out` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_bl_val_heap_blocks(heap: *mut HostRel, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    let res = guard(|| {
        // SAFETY: `heap` is a live open relation.
        unsafe { *out = pgstat_rel_blocks_fetched(&*heap.cast::<pg::RelationData>()) };
    })
    .map_err(SiftError::from);
    #[cfg(not(feature = "testing"))]
    let res: Result<(), SiftError> = {
        let _ = heap;
        // SAFETY: caller guarantees `out` is valid.
        unsafe { *out = 0 };
        Ok(())
    };
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) fn sift_bl_debug_query_len() -> usize {
    // SAFETY: `debug_query_string` is a PostgreSQL backend global C string or null.
    unsafe {
        let ptr = (&raw const pg::debug_query_string).read();
        if ptr.is_null() { 0 } else { CStr::from_ptr(ptr).to_bytes().len() + 1 }
    }
}

/// # Safety
/// `msg` must be a valid NUL-terminated C string; `err` valid or null.
pub(crate) unsafe fn sift_bl_log_debug1(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `msg` is a valid C string.
    let text = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
    let res = crate::f2::storage::tier::policy::pg_ereport(crate::f2::storage::tier::policy::PG_DEBUG1, 0, &text, None);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) fn sift_bl_stats_monotonic() {
    #[cfg(feature = "testing")]
    (crate::host::bindings().maint.sift_f2_build_stats_monotonic)();
}

/// # Safety
/// `stats` must be null or point to a valid `SiftF2StageStats`.
pub(crate) unsafe fn sift_bl_stats_set(stats: *const SiftAggScanStats, ranges: i32, parts_written: i32, workers: i32) {
    #[cfg(feature = "testing")]
    // SAFETY: caller guarantees `stats` is null or valid.
    unsafe {
        let stage = stats.cast::<sift_abi::handles::SiftF2StageStats>().as_ref();
        (crate::host::bindings().maint.sift_f2_build_set_stats)(stage, ranges, parts_written, workers);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (stats, ranges, parts_written, workers);
}

pub(crate) fn sift_bl_stats_on_error() {
    #[cfg(feature = "testing")]
    // SAFETY: `sift_f2_stage_stats_cur` is null or points to the current build's stage stats.
    unsafe {
        let cur = sift_f2_stage_stats_cur.load(Ordering::Relaxed).cast::<sift_abi::handles::SiftF2StageStats>();
        if let Some(stage) = cur.as_ref() {
            (crate::host::bindings().maint.sift_f2_build_unique_stats_error)(Some(stage));
        }
    }
}

/// # Safety
/// `slot` must point to a valid `c_int`.
pub(crate) unsafe fn sift_bl_par_add_worker_batches(slot: *mut c_int) {
    #[cfg(feature = "testing")]
    // SAFETY: caller guarantees `slot` is valid.
    unsafe {
        *slot = (*slot).max(sift_test_derived_entity_batches.load(Ordering::Relaxed));
    }
    #[cfg(not(feature = "testing"))]
    let _ = slot;
}

pub(crate) fn sift_bl_par_merge_worker_batches(val: c_int) {
    #[cfg(feature = "testing")]
    sift_test_derived_entity_batches.fetch_max(val, Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = val;
}

pub(crate) fn sift_bl_par_set_col_workers(n: c_int) {
    #[cfg(feature = "testing")]
    // SAFETY: backend-local test GUC/counter.
    unsafe {
        (&raw mut sift_test_col_workers).write(n);
    }
    #[cfg(not(feature = "testing"))]
    let _ = n;
}

/// # Safety
/// `stats` must be null or outlive the current build stage.
pub(crate) unsafe fn sift_bl_stage_stats_set_cur(stats: *mut SiftAggScanStats) {
    #[cfg(feature = "testing")]
    sift_f2_stage_stats_cur.store(stats.cast(), Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = stats;
}

/// # Safety
/// `err` must be valid or null.
pub(crate) unsafe fn sift_bl_count_stream_part(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    {
        // SAFETY: `sift_f2_stage_stats_cur` is null or points to a live `SiftF2StageStats`.
        unsafe {
            if let Some(cur) = sift_f2_stage_stats_cur.load(Ordering::Relaxed).cast::<StageStatsLayout>().as_ref() {
                cur.stream_parts_written.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, Ok(()))
}

/// # Safety
/// `heap`, `info`, `req_out`, `blocks_out`, `tuples_out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_bl_par_workers_info(
    heap: *mut HostRel,
    info: *const PgIndexInfo,
    req_out: *mut c_int,
    blocks_out: *mut u32,
    tuples_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: caller guarantees valid `heap`, `info`, and output pointers.
        unsafe {
            let mut pages: pg::BlockNumber = 0;
            let mut allvis = 0.0_f64;
            let pg_info = info.cast::<pg::IndexInfo>();
            *req_out = (*pg_info).ii_ParallelWorkers;
            *blocks_out = pg::RelationGetNumberOfBlocks(heap.cast());
            if *req_out >= 1 && *blocks_out > 0 {
                pg::table_relation_estimate_size(heap.cast(), &mut pages, tuples_out, &mut allvis);
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `heap`, `snap`, `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_bl_par_scan_est(
    heap: *mut HostRel,
    snap: *mut HostSnap,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: calls PostgreSQL's `table_parallelscan_estimate`.
        unsafe { *out = pg::table_parallelscan_estimate(heap.cast(), snap.cast()) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `heap`, `pscan`, `snap` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_bl_par_init_scan(
    heap: *mut HostRel,
    pscan: *mut c_void,
    snap: *mut HostSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: initializes a parallel table scan with `synchronize_seqscans = off` inside a GUC nest level.
        unsafe {
            let nest = pg::NewGUCNestLevel();
            sift_pg_sys::version::set_local_guc_saved(c"synchronize_seqscans", c"off");
            pg::table_parallelscan_initialize(heap.cast(), pscan.cast(), snap.cast());
            pg::AtEOXact_GUC(false, nest);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `heap`, `pscan`, `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_bl_par_beginscan(
    heap: *mut HostRel,
    pscan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: attaches a worker to an initialized parallel table scan.
        unsafe { *out = sift_pg_sys::version::begin_parallel_table_scan(heap.cast(), pscan.cast()).cast() };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

pub(crate) const fn sift_bl_wait_event_par_build() -> u32 {
    pg::WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN
}

/// # Safety
/// `ss` and `seg` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_bl_par_tuplesort_init(
    ss: *mut c_void,
    np: c_int,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: initializes shared tuplesort state in DSM.
        unsafe { pg::tuplesort_initialize_shared(ss.cast(), np, seg.cast()) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `ss` and `seg` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn sift_bl_par_tuplesort_attach(
    ss: *mut c_void,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: attaches worker to shared tuplesort state in DSM.
        unsafe { pg::tuplesort_attach_shared(ss.cast(), seg.cast()) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be a valid open columnar index relation.
pub(crate) unsafe fn sift_bl_shred_reset_keys(rel: *mut HostRel) {
    // SAFETY: `sift_col_rel` returns the live `CSiftColRel` for `rel`.
    unsafe {
        let col = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<sift_pg_col::am::index_options::CSiftColRel>();
        (crate::host::bindings().root.sift_col_shred_reset_keys)(
            (*col).shred.cast::<sift_pg_col::host::types::SiftColShredAdapter>().as_mut(),
        );
    }
}
