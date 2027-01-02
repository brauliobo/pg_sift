use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_rows;
use crate::f2::storage::root::pg_prims::SIFT_PART_CHANGE;
use crate::f2::storage::test_sql::common::{
    col_meta_read, find_parts_rs, open_idx_share_nolock, part_pd_head_rs, part_tail_read_rs, partentry_disk_tail_blk,
    read_all_partitions,
};
use crate::f2::storage::test_sql::host::{
    BUF_LOCK_EXCL, BUF_LOCK_SHARE, BufPin, LOCK_ACCESS_SHARE, LOCK_NO, LOCK_ROW_EXCL, REL_CLOSE_INDEX, REL_CLOSE_TABLE,
    REL_OPEN_PG_INDEX, REL_OPEN_PG_TABLE, RelGuard, SqlRet, arg_bool, arg_bytes, arg_i32, arg_i64, arg_oid, d_bool,
    d_i32, d_i64, datum_record, datum_record_i64s, datum_text, err_msg, pg_usage, pg_xact_ctx, rel_info,
};
use crate::f2::storage::test_sql::requests;
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_tier::test_sql_stats_records::{
    BuildStats, CPendDelPageHead, CPlanSnapshotHead, CompactTotals, L0_NEVENTS,
};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock};
use std::sync::Mutex;
use std::time::Instant;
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
unsafe extern "C" {
    static sift_rehome_stats: CRehomeStats;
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
fn read_stage_stat(stage: Option<&CStageStats>, idx: usize) -> i64 {
    let Some(st) = stage else { return 0 };
    st.vals[idx].load(Ordering::Relaxed) as i64
}
fn set_unique_stats_locked(bs: &mut BuildStats, stage: Option<&CStageStats>, failed: bool) {
    bs.unique_stats[0] = read_stage_stat(stage, 10);
    bs.unique_stats[1] = read_stage_stat(stage, 11);
    bs.unique_stats[2] = read_stage_stat(stage, 12);
    bs.unique_stats[3] = if failed { read_stage_stat(stage, 13) } else { 0 };
}
fn stage_ref(stage: Option<&sift_abi::handles::SiftF2StageStats>) -> Option<&CStageStats> {
    stage.map(|s| unsafe { &*ptr::from_ref(s).cast::<CStageStats>() })
}
/* ---- C-ABI hooks for build_stats and compact_stats ---- */
pub fn sift_f2_build_stats_reset() {
    *lock_build() = BuildStats::default();
    sift_pg_f2_storage::sift_f2_stage_stats_cur.store(ptr::null_mut(), Ordering::Relaxed);
    sift_pg_f2_storage::sift_test_derived_entity_batches.store(0, Ordering::Relaxed);
}
pub fn sift_f2_build_stats_monotonic() {
    lock_build().sample_monotonic = true;
}
pub fn sift_f2_build_unique_stats_error(stage: Option<&sift_abi::handles::SiftF2StageStats>) {
    let mut bs = lock_build();
    set_unique_stats_locked(&mut bs, stage_ref(stage), true);
}
pub fn sift_f2_build_set_derived_parts(partitions: i32, parts_written: i32) {
    let mut bs = lock_build();
    bs.partitions = partitions;
    bs.parts_written = parts_written;
}
pub extern "C" fn sift_f2_build_add_derived_temp(bytes: u64) {
    let mut bs = lock_build();
    bs.ambuild_temp_bytes += bytes as i64;
    bs.ambuild_temp_files += 1;
}
pub fn sift_f2_build_set_derived_workers(workers_launched: i32) {
    lock_build().workers_launched = workers_launched;
}
pub fn sift_f2_build_set_stats(
    stage: Option<&sift_abi::handles::SiftF2StageStats>,
    partitions: i32,
    parts_written: i32,
    workers_launched: i32,
) {
    let mut bs = lock_build();
    let stage = stage_ref(stage);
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_compact_note(res: Option<&CSiftCompactResult>, join_only: bool, done: bool) {
    let mut t = lock_compact();
    if !done {
        t.deferred += 1;
        return;
    }
    let Some(r) = res else { return };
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_compact_note_pack(parts: c_int, pages: c_int) {
    let mut t = lock_compact();
    t.pack_parts_packed += i64::from(parts);
    t.pack_pages_freed += i64::from(pages) - i64::from(parts > 0);
}
/* ---- SQL handlers ---- */
pub fn sql_build_unique_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let vals = lock_build().unique_stats;
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}
pub fn sql_build_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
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
pub fn sql_compact_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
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
pub fn sql_partition_lock(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_col_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_NO)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let second = arg_i64(fcinfo, 2)? as u64;
    if second == 0 {
        // SAFETY: `rel` keeps the index open.
        PartLock::Change.of(rel.host(), part_id).acquire(LockMode::SHARE)?;
    } else {
        requests::Lock {
            relation: rel.host().as_ptr().cast(),
            action: 4,
            database: part_id,
            oid: second,
            held: true,
            ..Default::default()
        }
        .run()?;
    }
    Ok(SqlRet::bool(true))
}
pub fn sql_partition_lock_tag(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let relid = arg_oid(fcinfo, 0)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let db_id = pg_xact_ctx(0)?.db_id;
    requests::Lock {
        action: 5,
        key: i64::from(SIFT_PART_CHANGE),
        database: u64::from(db_id),
        oid: u64::from(relid),
        block: part_id,
        ..Default::default()
    }
    .run()?;
    Ok(SqlRet::Void)
}
pub fn sql_l0_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let vals: [i64; L0_NEVENTS] = core::array::from_fn(|i| {
        if reset {
            sift_pg_f2_storage::sift_l0_events[i].swap(0, Ordering::Relaxed)
        } else {
            sift_pg_f2_storage::sift_l0_events[i].load(Ordering::Relaxed)
        }
    });
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}
pub fn sql_l0_plan_probe(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let cx = pg_xact_ctx(0)?.cur_cx;
    let c = requests::PlanCache { relation: rel.host().as_ptr().cast(), context: (cx).cast(), ..Default::default() }
        .run()?;
    let mut plan = c.plan;
    let mut hc = requests::HasLevelZero {
        relation: rel.host().as_ptr().cast(),
        plan: (plan).cast(),
        context: (cx).cast(),
        ..Default::default()
    };
    let plan_ver = |p: *mut u8| unsafe { (*p.cast::<CPlanSnapshotHead>()).manifest_version };
    hc.call()?;
    let before = hc.found;
    plan = hc.plan;
    let version = plan_ver(plan);
    let io0 = pg_usage()?;
    hc.plan = plan;
    hc.call()?;
    plan = hc.plan;
    let io1 = pg_usage()?;
    let blocks = (io1.shared_blks_hit - io0.shared_blks_hit) + (io1.shared_blks_read - io0.shared_blks_read);
    let lock_key = arg_i64(fcinfo, 1)?;
    if lock_key != 0 {
        requests::Lock { action: 0, key: lock_key, ..Default::default() }.run()?;
    }
    hc.plan = plan;
    hc.call()?;
    let after = hc.found;
    plan = hc.plan;
    let version_after = plan_ver(plan);
    SqlRet::text(&format!("{}|{version}|{}|{version_after}|{blocks}", i32::from(before), i32::from(after)))
}
pub fn sql_tail_snapshot(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_index(fcinfo)?;
    let part = arg_i64(fcinfo, 1)? as u64;
    let (version, entries) = read_all_partitions(rel.host())?;
    for e in &entries {
        if e.part_id == part && partentry_disk_tail_blk(e) != INVALID_BLOCK_NUMBER {
            let mut buf = Vec::with_capacity(size_of::<CSiftPartitionEntry>() + size_of::<u64>());
            let eb = unsafe {
                sift_pg_base::guard::opt_slice((&raw const *e).cast::<u8>(), size_of::<CSiftPartitionEntry>())
            };
            buf.extend_from_slice(eb);
            buf.extend_from_slice(&version.to_ne_bytes());
            return SqlRet::bytea(&buf);
        }
    }
    Ok(SqlRet::Null)
}
pub fn sql_tail_read(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_index(fcinfo)?;
    let raw = arg_bytes(fcinfo, 1)?;
    let at_ver = arg_bool(fcinfo, 2)?;
    let esz = size_of::<CSiftPartitionEntry>();
    if raw.len() != esz + size_of::<u64>() {
        return Err(err_msg("invalid test partition snapshot"));
    }
    let entry = unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CSiftPartitionEntry>()) };
    let mut vb = [0u8; 8];
    vb.copy_from_slice(&raw[esz..esz + 8]);
    let version = u64::from_ne_bytes(vb);
    let sc = requests::AttachStandby;
    sc.call()?;
    let view = part_tail_read_rs(rel.host(), &entry, at_ver.then_some(version))?;
    Ok(SqlRet::bool(view.pd_head != INVALID_BLOCK_NUMBER))
}
pub fn sql_rehome_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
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
pub fn sql_hold_track_meta(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel =
        RelGuard::open(arg_oid(fcinfo, 0)?, LOCK_ACCESS_SHARE, REL_OPEN_PG_INDEX, REL_CLOSE_INDEX, LOCK_ACCESS_SHARE)?;
    let _buf = BufPin::read(rel.host(), 2, 0, BUF_LOCK_EXCL)?;
    requests::Lock { action: 1, key: arg_i64(fcinfo, 1)?, ..Default::default() }.run()?;
    Ok(SqlRet::Void)
}
fn track_read_us(index: &HostRel, heap: &HostRel) -> Result<i64, SiftError> {
    let snap = pg_xact_ctx(8)?.snap;
    let start = Instant::now();
    let (readiness, _) = unsafe { crate::f2::storage::root::dml::track::track_readiness(index, heap, snap.as_ref())? };
    let ready = readiness == crate::f2::consts::SIFT_SCOPE_READY;
    let us = start.elapsed().as_micros() as i64;
    Ok(if ready { 1 } else { -1 } * (1 + us))
}
fn open_index_and_heap(
    fcinfo: &sift_abi::HostCallInfo,
    lock: i64,
    close_lock: i64,
) -> Result<(RelGuard, RelGuard), SiftError> {
    let index = RelGuard::open(arg_oid(fcinfo, 0)?, lock, REL_OPEN_PG_INDEX, REL_CLOSE_INDEX, close_lock)?;
    let info = rel_info(index.host(), false)?;
    let heap = RelGuard::open(info.indrelid, lock, REL_OPEN_PG_TABLE, REL_CLOSE_TABLE, close_lock)?;
    Ok((index, heap))
}
pub fn sql_track_read(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let (index, heap) = open_index_and_heap(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let sample = arg_bool(fcinfo, 1)?;
    let mut us = track_read_us(index.host(), heap.host())?;
    if sample && us > 0 {
        let meta = col_meta_read(index.host())?;
        let mut timings = [0i64; 9];
        for slot in &mut timings {
            requests::SetProbed {
                relation: index.host().as_ptr().cast(),
                generation: u64::from(meta.track_witness),
                xid: u64::from(meta.track_xid),
            }
            .run()?;
            *slot = track_read_us(index.host(), heap.host())?;
        }
        timings.sort_unstable();
        us = if timings[0] < 0 { timings[0] } else { timings[timings.len() / 2] };
    }
    Ok(SqlRet::i64(us))
}
pub fn sql_pend_loop(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let (entry, _) = find_parts_rs(rel.host(), fcinfo, 1, 2)?;
    let pd_head = part_pd_head_rs(rel.host(), &entry)?;
    if pd_head == INVALID_BLOCK_NUMBER {
        let pid = arg_i64(fcinfo, 1)?;
        return Err(err_msg(format!("partition {pid} has no pending deletes")));
    }
    let mut pages = 1i32;
    let mut last = pd_head;
    unsafe {
        loop {
            let pin = BufPin::read(rel.host(), 0, last, BUF_LOCK_SHARE)?;
            let next = (*pin.data.cast::<CPendDelPageHead>()).next_blk;
            drop(pin);
            if next == INVALID_BLOCK_NUMBER {
                break;
            }
            last = next;
            pages += 1;
        }
        let pin = BufPin::read(rel.host(), 0, last, BUF_LOCK_EXCL)?;
        let mut xc = requests::PageUpdate {
            relation: rel.host().as_ptr().cast(),
            mode: 0,
            buffer: pin.into_buf(),
            ..Default::default()
        };
        xc.call()?;
        (*xc.data.cast::<CPendDelPageHead>()).next_blk = pd_head;
        xc.mode = 1;
        xc.seal = true;
        xc.call()?;
        crate::guard::call_host(|eb| (crate::host::bindings().crt.sift_rs_r3_cache_discard_all)(eb))?;
    }
    Ok(SqlRet::i32(pages))
}
pub fn sql_poke_sealed(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::write_raw(fcinfo)?;
        let blk = arg_i64(fcinfo, 1)? as u32;
        let off = arg_i32(fcinfo, 2)?;
        let value = arg_i64(fcinfo, 3)?;
        let width = arg_i32(fcinfo, 4)?;
        if off < 0 || !(1..=8).contains(&width) || off + width > STATS_BLOCK_BYTES {
            return Err(err_msg("invalid poke"));
        }
        let pin = BufPin::read(rel.host(), 1, blk, BUF_LOCK_EXCL)?;
        let vb = value.to_ne_bytes();
        sift_pg_base::guard::copy_opt(vb.as_ptr(), pin.page.cast::<u8>().add(off as usize), width.max(0) as usize);
        pin.finish(true, true, None, false)?;
        drop(rel);
        crate::guard::call_host(|eb| (crate::host::bindings().crt.sift_rs_r3_cache_discard_all)(eb))?;
        Ok(SqlRet::Void)
    }
}
pub fn sql_unique_partial_insert(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let (index, heap) = open_index_and_heap(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let c = requests::Insert {
        index: index.host().as_ptr().cast(),
        heap: heap.host().as_ptr().cast(),
        value: i64::from(arg_i32(fcinfo, 1)?),
        ..Default::default()
    }
    .run()?;
    let returned = c.unique;
    let staged = unsafe { sift_stage_rows(index.host().as_ptr()) };
    SqlRet::text(&format!("{} {staged}", if returned { "true" } else { "false" }))
}
pub fn sql_part_stream_abort_holdoff(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open(arg_oid(fcinfo, 0)?, LOCK_ROW_EXCL, REL_OPEN_PG_TABLE, REL_CLOSE_TABLE, LOCK_ROW_EXCL)?;
    let caller = arg_i32(fcinfo, 1)? as u32;
    let info = rel_info(rel.host(), false)?;
    let c = requests::AbortStream {
        relation: rel.host().as_ptr().cast(),
        block: u64::from(info.nblocks),
        holdoff: u64::from(caller),
    }
    .run()?;
    SqlRet::text(&format!("{} {}", if info.local_bufs { "local" } else { "shared" }, c.block as u32))
}
