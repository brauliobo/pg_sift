//! SQL test harnesses for `build_stats`, `compact_stats`, `l0_stats`, `tail`,
//! `track`, `pend`, `unique`, and `stream_abort`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};
use core::{ptr, slice};
use std::sync::Mutex;
use std::time::Instant;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_rows;
use crate::f2::storage::root::pg_prims::SIFT_PART_CHANGE;
use crate::f2::storage::test_sql::common::{
    col_meta_read, find_parts_rs, open_idx_share_nolock, part_pd_head_rs, part_tail_read_rs,
    partentry_disk_tail_blk, read_all_partitions,
};
use crate::f2::storage::test_sql::host::{
    BUF_LOCK_EXCL, BUF_LOCK_SHARE, BufPin, F2tCall, LOCK_ACCESS_SHARE, LOCK_NO, LOCK_ROW_EXCL,
    LOCK_SHARE, REL_CLOSE_INDEX, REL_CLOSE_TABLE, REL_OPEN_PG_INDEX, REL_OPEN_PG_TABLE, RelGuard,
    SqlRet, arg_bool, arg_bytes, arg_i32, arg_i64, arg_oid, check_st, d_bool, d_i32, d_i64,
    datum_record, datum_record_i64s, datum_text, err_msg, host_call, pg_usage, pg_xact_ctx,
    rel_info,
};
use crate::host::sift_rs_r3_cache_discard_all;
use crate::host::sift_rs_r3_part_lock_acquire;

const L0_NEVENTS: usize = 5;
const STATS_BLOCK_BYTES: i32 = sift_abi::pg::BLCKSZ as i32;

#[repr(C)]
struct CStageStats {
    vals: [AtomicU64; 15],
}

#[repr(C)]
struct CRehomeStats {
    vals: [u64; 27],
    reason: *const c_char,
}

#[repr(C)]
struct CPlanSnapshotHead {
    _locator: [u32; 3],
    _pad0: u32,
    manifest_version: u64,
}

#[repr(C)]
struct CPendDelPageHead {
    _magic: u32,
    _flags: u16,
    _nrecs: u16,
    _crc32c: u32,
    next_blk: u32,
}

unsafe extern "C" {
    static mut sift_l0_events: [i64; L0_NEVENTS];
    static mut sift_f2_stage_in_validation: bool;
    static mut sift_f2_stage_stats_cur: *mut c_void;
    static mut sift_test_derived_entity_batches: c_int;
    static sift_rehome_stats: CRehomeStats;
}

#[derive(Copy, Clone, Debug, Default)]
struct BuildStats {
    ambuild_temp_bytes: i64,
    ambuild_temp_files: i64,
    partitions: i32,
    parts_written: i32,
    workers_launched: i32,
    peak_stage_bytes: i64,
    spilled_slices: i64,
    buf_file_seeks: i64,
    chunks_encoded: i64,
    chunks_decoded: i64,
    evictions: i64,
    reduce_passes: i64,
    sample_monotonic: bool,
    first_claim: i32,
    unique_stats: [i64; 4],
}

#[derive(Copy, Clone, Debug, Default)]
struct CompactTotals {
    calls: i64,
    join_calls: i64,
    rewrite_calls: i64,
    deferred: i64,
    granules_copied: i64,
    granules_written: i64,
    rows_in: i64,
    rows_out: i64,
    dead_dropped: i64,
    frozen: i64,
    bytes_out: i64,
    dict_cols_remapped: i64,
    pack_parts_packed: i64,
    pack_pages_freed: i64,
}

static BUILD_STATS: Mutex<BuildStats> = Mutex::new(BuildStats {
    ambuild_temp_bytes: 0,
    ambuild_temp_files: 0,
    partitions: 0,
    parts_written: 0,
    workers_launched: 0,
    peak_stage_bytes: 0,
    spilled_slices: 0,
    buf_file_seeks: 0,
    chunks_encoded: 0,
    chunks_decoded: 0,
    evictions: 0,
    reduce_passes: 0,
    sample_monotonic: false,
    first_claim: 0,
    unique_stats: [0; 4],
});

static COMPACT_TOTALS: Mutex<CompactTotals> = Mutex::new(CompactTotals {
    calls: 0,
    join_calls: 0,
    rewrite_calls: 0,
    deferred: 0,
    granules_copied: 0,
    granules_written: 0,
    rows_in: 0,
    rows_out: 0,
    dead_dropped: 0,
    frozen: 0,
    bytes_out: 0,
    dict_cols_remapped: 0,
    pack_parts_packed: 0,
    pack_pages_freed: 0,
});

#[inline]
fn lock_build() -> std::sync::MutexGuard<'static, BuildStats> {
    match BUILD_STATS.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[inline]
fn lock_compact() -> std::sync::MutexGuard<'static, CompactTotals> {
    match COMPACT_TOTALS.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn read_stage_stat(stage: *const c_void, idx: usize) -> i64 {
    if stage.is_null() {
        return 0;
    }
    // SAFETY: `stage` points to `SiftF2StageStats` (15 `pg_atomic_uint64` fields).
    let st = unsafe { &*stage.cast::<CStageStats>() };
    st.vals[idx].load(Ordering::Relaxed) as i64
}

fn set_unique_stats_locked(bs: &mut BuildStats, stage: *const c_void, failed: bool) {
    bs.unique_stats[0] = read_stage_stat(stage, 10);
    bs.unique_stats[1] = read_stage_stat(stage, 11);
    bs.unique_stats[2] = read_stage_stat(stage, 12);
    bs.unique_stats[3] = if failed {
        read_stage_stat(stage, 13)
    } else {
        0
    };
}

/* ---- C-ABI hooks for build_stats and compact_stats ---- */

/// # Safety
/// Single-backend test-only stats reset hook.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stats_reset() {
    *lock_build() = BuildStats::default();
    // SAFETY: single-threaded PG backend resets test-only C globals.
    unsafe {
        sift_f2_stage_in_validation = false;
        sift_f2_stage_stats_cur = ptr::null_mut();
        sift_test_derived_entity_batches = 0;
    }
}

/// # Safety
/// Test-only telemetry hook.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stats_monotonic() {
    lock_build().sample_monotonic = true;
}

/// # Safety
/// `stage` must be a valid `SiftF2StageStats` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_unique_stats_error(stage: *const c_void) {
    let mut bs = lock_build();
    set_unique_stats_locked(&mut bs, stage, true);
}

/// # Safety
/// Test-only telemetry hook.
pub unsafe fn sift_f2_build_set_derived_parts(partitions: i32, parts_written: i32) {
    let mut bs = lock_build();
    bs.partitions = partitions;
    bs.parts_written = parts_written;
}

/// # Safety
/// Test-only telemetry hook.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_add_derived_temp(bytes: u64) {
    let mut bs = lock_build();
    bs.ambuild_temp_bytes += bytes as i64;
    bs.ambuild_temp_files += 1;
}

/// # Safety
/// Test-only telemetry hook.
pub unsafe fn sift_f2_build_set_derived_workers(workers_launched: i32) {
    lock_build().workers_launched = workers_launched;
}

/// # Safety
/// `stage` must be a valid `SiftF2StageStats` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_set_stats(
    stage: *const c_void,
    partitions: i32,
    parts_written: i32,
    workers_launched: i32,
) {
    let mut bs = lock_build();
    set_unique_stats_locked(&mut bs, stage, false);
    bs.ambuild_temp_bytes = read_stage_stat(stage, 2);
    bs.ambuild_temp_files = read_stage_stat(stage, 3);
    bs.partitions = partitions;
    bs.parts_written = parts_written;
    bs.workers_launched = workers_launched;
    bs.peak_stage_bytes = read_stage_stat(stage, 1);
    bs.spilled_slices = read_stage_stat(stage, 4);
    bs.buf_file_seeks = read_stage_stat(stage, 5);
    bs.chunks_encoded = read_stage_stat(stage, 6);
    bs.chunks_decoded = read_stage_stat(stage, 7);
    bs.evictions = read_stage_stat(stage, 8);
    bs.reduce_passes = read_stage_stat(stage, 9);
    bs.first_claim = read_stage_stat(stage, 14) as i32;
}

/// # Safety
/// `res` must be non-null whenever `done` is true.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_note(
    res: *const CSiftCompactResult,
    join_only: bool,
    done: bool,
) {
    let mut t = lock_compact();
    if !done {
        t.deferred += 1;
        return;
    }
    if res.is_null() {
        return;
    }
    // SAFETY: caller guarantees `res` points to a valid `SiftCompactResult`.
    let r = unsafe { &*res };
    t.calls += 1;
    t.join_calls += i64::from(join_only);
    t.rewrite_calls += i64::from(!join_only);
    t.granules_copied += r.granules_copied as i64;
    t.granules_written += r.granules_written as i64;
    t.rows_in += r.rows_in as i64;
    t.rows_out += r.rows_out as i64;
    t.dead_dropped += r.dead_dropped as i64;
    t.frozen += r.frozen as i64;
    t.bytes_out += r.bytes_out as i64;
    t.dict_cols_remapped += r.dict_cols_remapped as i64;
}

/// # Safety
/// Test-only compaction pack telemetry hook.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_note_pack(parts: c_int, pages: c_int) {
    let mut t = lock_compact();
    t.pack_parts_packed += i64::from(parts);
    t.pack_pages_freed += i64::from(pages) - i64::from(parts > 0);
}

/* ---- SQL handlers ---- */

pub fn sql_build_unique_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let vals = lock_build().unique_stats;
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}

pub fn sql_build_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let s = *lock_build();
    let v = [
        d_i64(s.ambuild_temp_bytes),
        d_i64(s.ambuild_temp_files),
        d_i32(s.partitions),
        d_i32(s.parts_written),
        d_i32(s.workers_launched),
        d_i64(s.peak_stage_bytes),
        d_i64(s.spilled_slices),
        d_i64(s.buf_file_seeks),
        d_i64(s.chunks_encoded),
        d_i64(s.chunks_decoded),
        d_i64(s.evictions),
        d_i64(s.reduce_passes),
        d_bool(s.sample_monotonic),
        d_i32(s.first_claim),
    ];
    let nulls = [false; 14];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &nulls)?))
}

pub fn sql_compact_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let mut guard = lock_compact();
    let t = *guard;
    if reset {
        *guard = CompactTotals::default();
    }
    drop(guard);
    let vals = [
        t.calls,
        t.join_calls,
        t.rewrite_calls,
        t.deferred,
        t.granules_copied,
        t.granules_written - t.granules_copied,
        t.rows_in,
        t.rows_out,
        t.dead_dropped,
        t.frozen,
        t.bytes_out,
        t.dict_cols_remapped,
        t.pack_parts_packed,
        t.pack_pages_freed,
        t.granules_written,
    ];
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}

pub fn sql_partition_lock(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_col_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_NO)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let second = arg_i64(fcinfo, 2)? as u64;
    if second == 0 {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_rs_r3_part_lock_acquire` returns `SiftStatus`.
        let st = unsafe {
            sift_rs_r3_part_lock_acquire(
                rel.raw(),
                part_id as u32,
                SIFT_PART_CHANGE,
                LOCK_SHARE as c_int,
                false,
                ptr::null_mut(),
                &mut eb,
            )
        };
        check_st(st, &eb)?;
    } else {
        let mut c = F2tCall::default()
            .p(0, rel.raw())
            .with_i([4])
            .with_u([part_id, second])
            .with_b([true]);
        host_call(28, &mut c)?;
    }
    Ok(SqlRet::bool(true))
}

pub fn sql_partition_lock_tag(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let relid = arg_oid(fcinfo, 0)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let db_id = pg_xact_ctx(0)?.db_id;
    let mut c = F2tCall::default()
        .with_i([5, i64::from(SIFT_PART_CHANGE)])
        .with_u([u64::from(db_id), u64::from(relid), part_id]);
    host_call(28, &mut c)?;
    Ok(SqlRet::Void)
}

pub fn sql_l0_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    // SAFETY: single-threaded PG backend accesses test-only `sift_l0_events`.
    let vals = unsafe {
        let copy = sift_l0_events;
        if reset {
            sift_l0_events = [0; L0_NEVENTS];
        }
        copy
    };
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}

pub fn sql_l0_plan_probe(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let cx = pg_xact_ctx(0)?.cur_cx;
    let mut c = F2tCall::default().ptrs((rel.raw(), cx));
    host_call(113, &mut c)?;
    let mut plan = c.p[2];

    let mut hc = F2tCall::default().ptrs((rel.raw(), plan, cx));
    host_call(114, &mut hc)?;
    let before = hc.b[0];
    plan = hc.p[1];
    // SAFETY: `plan` is a valid `SiftPlanSnapshot` returned by `sift_plan_cache_get`.
    let version = unsafe { (*plan.cast::<CPlanSnapshotHead>()).manifest_version };

    let io0 = pg_usage()?;
    hc.p[1] = plan;
    host_call(114, &mut hc)?;
    plan = hc.p[1];
    let io1 = pg_usage()?;
    let blocks =
        (io1.shared_blks_hit - io0.shared_blks_hit) + (io1.shared_blks_read - io0.shared_blks_read);

    let lock_key = arg_i64(fcinfo, 1)?;
    if lock_key != 0 {
        let mut lc = F2tCall::default().with_i([0, lock_key]);
        host_call(28, &mut lc)?;
    }
    hc.p[1] = plan;
    host_call(114, &mut hc)?;
    let after = hc.b[0];
    plan = hc.p[1];
    // SAFETY: `plan` is a valid `SiftPlanSnapshot`.
    let version_after = unsafe { (*plan.cast::<CPlanSnapshotHead>()).manifest_version };
    SqlRet::text(&format!(
        "{}|{version}|{}|{version_after}|{blocks}",
        i32::from(before),
        i32::from(after)
    ))
}

pub fn sql_tail_snapshot(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let part = arg_i64(fcinfo, 1)? as u64;
    let (version, entries) = read_all_partitions(rel.raw())?;
    for e in &entries {
        if e.part_id == part && partentry_disk_tail_blk(e) != INVALID_BLOCK_NUMBER {
            let mut buf = Vec::with_capacity(size_of::<CSiftPartitionEntry>() + size_of::<u64>());
            // SAFETY: `CSiftPartitionEntry` is POD with no uninitialized padding read needed; copy raw struct bytes.
            let eb = unsafe {
                slice::from_raw_parts(
                    (&raw const *e).cast::<u8>(),
                    size_of::<CSiftPartitionEntry>(),
                )
            };
            buf.extend_from_slice(eb);
            buf.extend_from_slice(&version.to_ne_bytes());
            return SqlRet::bytea(&buf);
        }
    }
    Ok(SqlRet::Null)
}

pub fn sql_tail_read(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let raw = arg_bytes(fcinfo, 1)?;
    let at_ver = arg_bool(fcinfo, 2)?;
    let esz = size_of::<CSiftPartitionEntry>();
    if raw.len() != esz + size_of::<u64>() {
        return Err(err_msg("invalid test partition snapshot"));
    }
    // SAFETY: `CSiftPartitionEntry` is POD and `raw.len() >= esz`.
    let entry = unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CSiftPartitionEntry>()) };
    let mut vb = [0u8; 8];
    vb.copy_from_slice(&raw[esz..esz + 8]);
    let version = u64::from_ne_bytes(vb);
    let mut sc = F2tCall::default();
    host_call(85, &mut sc)?;
    let view = part_tail_read_rs(rel.raw(), &entry, at_ver.then_some(version))?;
    Ok(SqlRet::bool(view.pd_head != INVALID_BLOCK_NUMBER))
}

pub fn sql_rehome_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    // SAFETY: `sift_rehome_stats` is a process-local backend C stats struct.
    let (vals, reason) = unsafe {
        let s = &sift_rehome_stats;
        let r = if s.reason.is_null() {
            "idle".to_owned()
        } else {
            CStr::from_ptr(s.reason).to_string_lossy().into_owned()
        };
        (s.vals, r)
    };
    let mut v = [0u64; 28];
    for i in 0..13 {
        v[i] = d_i64(vals[i] as i64);
    }
    v[13] = datum_text(&reason)?;
    for i in 13..27 {
        v[i + 1] = d_i64(vals[i] as i64);
    }
    let nulls = [false; 28];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &nulls)?))
}

pub fn sql_hold_track_meta(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open(
        arg_oid(fcinfo, 0)?,
        LOCK_ACCESS_SHARE,
        REL_OPEN_PG_INDEX,
        REL_CLOSE_INDEX,
        LOCK_ACCESS_SHARE,
    )?;
    let _buf = BufPin::read(rel.raw(), 2, 0, BUF_LOCK_EXCL)?;
    let mut c = F2tCall::default().with_i([1, arg_i64(fcinfo, 1)?]);
    host_call(28, &mut c)?;
    Ok(SqlRet::Void)
}

fn track_read_us(index: *mut HostRel, heap: *mut HostRel) -> Result<i64, SiftError> {
    let snap = pg_xact_ctx(8)?.snap;
    let start = Instant::now();
    let ready = unsafe {
        crate::f2::storage::root::dml::track::track_readiness_ver(
            index,
            heap,
            snap,
            ptr::null_mut(),
            ptr::null_mut(),
        )?
    } == crate::f2::consts::SIFT_SCOPE_READY;
    let us = start.elapsed().as_micros() as i64;
    Ok(if ready { 1 } else { -1 } * (1 + us))
}

fn open_index_and_heap(
    fcinfo: *mut sift_abi::HostCallInfo,
    lock: i64,
    close_lock: i64,
) -> Result<(RelGuard, RelGuard), SiftError> {
    let index = RelGuard::open(
        arg_oid(fcinfo, 0)?,
        lock,
        REL_OPEN_PG_INDEX,
        REL_CLOSE_INDEX,
        close_lock,
    )?;
    let info = rel_info(index.raw(), false)?;
    let heap = RelGuard::open(
        info.indrelid,
        lock,
        REL_OPEN_PG_TABLE,
        REL_CLOSE_TABLE,
        close_lock,
    )?;
    Ok((index, heap))
}

pub fn sql_track_read(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let (index, heap) = open_index_and_heap(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let sample = arg_bool(fcinfo, 1)?;
    let mut us = track_read_us(index.raw(), heap.raw())?;
    if sample && us > 0 {
        let meta = col_meta_read(index.raw())?;
        let mut timings = [0i64; 9];
        for slot in &mut timings {
            let mut pc = F2tCall::default()
                .p(0, index.raw())
                .with_u([u64::from(meta.track_witness), u64::from(meta.track_xid)]);
            host_call(44, &mut pc)?;
            *slot = track_read_us(index.raw(), heap.raw())?;
        }
        timings.sort_unstable();
        us = if timings[0] < 0 {
            timings[0]
        } else {
            timings[timings.len() / 2]
        };
    }
    Ok(SqlRet::i64(us))
}

pub fn sql_pend_loop(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let (entry, _) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let pd_head = part_pd_head_rs(rel.raw(), &entry)?;
    if pd_head == INVALID_BLOCK_NUMBER {
        let pid = arg_i64(fcinfo, 1)?;
        return Err(err_msg(format!("partition {pid} has no pending deletes")));
    }
    let mut pages = 1i32;
    let mut last = pd_head;
    loop {
        let pin = BufPin::read(rel.raw(), 0, last, BUF_LOCK_SHARE)?;
        // SAFETY: `pin.data` points to `SiftPendDelPageData` on the locked buffer.
        let next = unsafe { (*pin.data.cast::<CPendDelPageHead>()).next_blk };
        drop(pin);
        if next == INVALID_BLOCK_NUMBER {
            break;
        }
        last = next;
        pages += 1;
    }
    let pin = BufPin::read(rel.raw(), 0, last, BUF_LOCK_EXCL)?;
    let mut xc = F2tCall::default()
        .p(0, rel.raw())
        .with_i([0, pin.into_buf()]);
    host_call(24, &mut xc)?;
    // SAFETY: `xc.p[3]` is the WAL-registered `SiftPendDelPageData` payload.
    unsafe { (*xc.p[3].cast::<CPendDelPageHead>()).next_blk = pd_head };
    xc.i[0] = 1;
    xc.b[0] = true;
    host_call(24, &mut xc)?;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_r3_cache_discard_all` returns `SiftStatus`.
    let st = unsafe { sift_rs_r3_cache_discard_all(&mut eb) };
    check_st(st, &eb)?;
    Ok(SqlRet::i32(pages))
}

pub fn sql_poke_sealed(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let blk = arg_i64(fcinfo, 1)? as u32;
    let off = arg_i32(fcinfo, 2)?;
    let value = arg_i64(fcinfo, 3)?;
    let width = arg_i32(fcinfo, 4)?;
    if off < 0 || !(1..=8).contains(&width) || off + width > STATS_BLOCK_BYTES {
        return Err(err_msg("invalid poke"));
    }
    let pin = BufPin::read(rel.raw(), 1, blk, BUF_LOCK_EXCL)?;
    let vb = value.to_ne_bytes();
    // SAFETY: `0 <= off` and `off + width <= BLCKSZ` on the locked page.
    unsafe {
        ptr::copy_nonoverlapping(
            vb.as_ptr(),
            pin.page.cast::<u8>().add(off as usize),
            width as usize,
        );
    }
    pin.finish(true, true, None, false)?;
    drop(rel);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_r3_cache_discard_all` returns `SiftStatus`.
    let st = unsafe { sift_rs_r3_cache_discard_all(&mut eb) };
    check_st(st, &eb)?;
    Ok(SqlRet::Void)
}

pub fn sql_unique_partial_insert(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let (index, heap) = open_index_and_heap(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut c = F2tCall::default()
        .ptrs((index.raw(), heap.raw()))
        .with_i([i64::from(arg_i32(fcinfo, 1)?)]);
    host_call(29, &mut c)?;
    let returned = c.b[0];
    // SAFETY: `sift_stage_rows` is non-throwing Rust reading backend stage count.
    let staged = unsafe { sift_stage_rows(index.raw()) };
    SqlRet::text(&format!(
        "{} {staged}",
        if returned { "true" } else { "false" }
    ))
}

pub fn sql_part_stream_abort_holdoff(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open(
        arg_oid(fcinfo, 0)?,
        LOCK_ROW_EXCL,
        REL_OPEN_PG_TABLE,
        REL_CLOSE_TABLE,
        LOCK_ROW_EXCL,
    )?;
    let caller = arg_i32(fcinfo, 1)? as u32;
    let info = rel_info(rel.raw(), false)?;
    let mut c = F2tCall::default()
        .p(0, rel.raw())
        .with_u([u64::from(info.nblocks), u64::from(caller)]);
    host_call(27, &mut c)?;
    SqlRet::text(&format!(
        "{} {}",
        if info.local_bufs { "local" } else { "shared" },
        c.u[0] as u32
    ))
}
