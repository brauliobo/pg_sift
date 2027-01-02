use crate::f2::storage::abi::consts::VALIDATE_QUEUE_BYTES;
use crate::f2::storage::abi::consts::{VALIDATE_BLOCKS_PER_WORD, VALIDATE_STORE_KB};
use crate::f2::storage::build::bl::{sift_bl_debug_query_len, sift_bl_log_debug1, sift_bl_val_heap_blocks};
use crate::f2::storage::build::core::par::CParLeader;
use crate::f2::storage::build::core::pg::build::test_gate;
use crate::f2::storage::build::core::validate::{CBuildSnapshot, CValidateIndexState, CValidationPlan};
use crate::f2::storage::root::stor::ColumnProjection;
pub use crate::storage::build::core::pg::val_rows::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::{PgError, SqlState, guard};
use sift_pg_sys::pg;
use sift_pg_table::am::utility::sift_concurrent_validation_remember;

/// The steps of a validation where a test can hold the process, with the numbers of `include/core/span.h`.
const SIFT_F2_GATE_VALIDATE_PLAN: c_int = 82;
const SIFT_F2_GATE_VALIDATE_DONE: c_int = 83;

/* ---- `build_ffi/validate.rs` hooks ---- */

pub fn sift_r3_val_concurrent_scan_try(
    heap: &HostRel,
    index: &HostRel,
    scan: Option<&sift_abi::HostIndexScan>,
) -> Result<*mut c_void, SiftError> {
    let (relation, index): (pg::Relation, _) = (heap.as_ptr().cast(), index.as_ptr());
    let given: pg::TableScanDesc = scan.map_or(ptr::null_mut(), sift_abi::HostIndexScan::as_ptr).cast();
    Ok(guard(|| unsafe {
        let mut scan = given;
        if scan.is_null() {
            let snapshot = pg::RegisterSnapshot(pg::GetTransactionSnapshot());
            scan = pg::table_beginscan(relation, snapshot, 0, ptr::null_mut());
            (*scan).rs_flags |= pg::ScanOptions::SO_TEMP_SNAPSHOT.0;
        }
        sift_concurrent_validation_remember(relation.cast(), index, scan.cast());
        scan.cast()
    })?)
}
pub fn sift_r3_val_capture_try(
    scan: &sift_abi::HostIndexScan,
    ctx: &sift_abi::HostMemCtx,
) -> Result<*mut CBuildSnapshot, SiftError> {
    let scan: pg::TableScanDesc = scan.as_ptr().cast();
    Ok(guard(|| unsafe {
        let snapshot = (*scan).rs_snapshot;
        let bytes = pg::EstimateSnapshotSpace(snapshot);
        let total = size_of::<CBuildSnapshot>() + bytes;
        let copy = pg::MemoryContextAlloc(ctx.as_ptr().cast(), total).cast::<CBuildSnapshot>();
        copy.write(CBuildSnapshot { bytes });
        let raw = sift_pg_base::guard::opt_slice_mut(copy.cast::<u8>(), total);
        pg::SerializeSnapshot(snapshot, raw[size_of::<CBuildSnapshot>()..].as_mut_ptr().cast());
        copy
    })?)
}
pub fn sift_r3_val_heap_blocks(heap: &HostRel) -> Result<u64, SiftError> {
    let mut blocks = 0;
    crate::guard::call_host(|err| unsafe { sift_bl_val_heap_blocks(heap.as_ptr(), &mut blocks, err) })?;
    Ok(blocks)
}
pub fn sift_r3_val_open_temp_try() -> Result<c_int, SiftError> {
    Ok(guard(|| unsafe {
        pg::PrepareTempTablespaces();
        pg::OpenTemporaryFile(false)
    })?)
}
pub fn sift_r3_val_file_write_try(fd: c_int, words: &[u64], off: i64) -> Result<(), SiftError> {
    let bytes = size_of_val(words);
    let buf = words.as_ptr();
    let done = guard(|| unsafe { pg::FileWrite(fd, buf.cast(), bytes, off, pg::WAIT_EVENT_BUFFILE_WRITE as u32) })?;
    plan_file_done(done, bytes, "write")
}
pub fn sift_r3_val_file_read_try(fd: c_int, words: &mut [u64], off: i64) -> Result<(), SiftError> {
    let bytes = size_of_val(words);
    let buf = words.as_mut_ptr();
    let done = guard(|| unsafe { pg::FileRead(fd, buf.cast(), bytes, off, pg::WAIT_EVENT_BUFFILE_READ as u32) })?;
    plan_file_done(done, bytes, "read")
}
/// An error when a transfer of the validation plan came up short.
fn plan_file_done(done: isize, bytes: usize, what: &str) -> Result<(), SiftError> {
    if usize::try_from(done) == Ok(bytes) {
        return Ok(());
    }
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    // SAFETY: PostgreSQL gives the text of any number as a C string.
    let reason = unsafe { sift_pg_base::cstr::cstr_lossy(pg::pg_strerror(errno)) };
    Err(PgError::new(SqlState::new(b"58030"), format!("could not {what} validation plan: {reason}")).into())
}
pub fn sift_r3_val_file_close(fd: c_int) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { pg::FileClose(fd) })?)
}
pub fn sift_r3_val_fill_vm_window_try(
    heap: &HostRel,
    vm_buf: &mut c_int,
    nblocks: u32,
    start: u32,
    words: &mut [u64],
) -> Result<u32, SiftError> {
    let mut vm = *vm_buf;
    let mut sel: u32 = 0;
    for (i, slot) in words.iter_mut().enumerate() {
        let base = (u64::from(start) + i as u64) * u64::from(VALIDATE_BLOCKS_PER_WORD);
        let width = (nblocks as u64).saturating_sub(base).min(u64::from(VALIDATE_BLOCKS_PER_WORD)) as u32;
        let mut word: u64 = 0;
        for bit in 0..width {
            let mut vr = ColumnProjection {
                oid: (base + u64::from(bit)) as u32,
                kind: 2,
                mode: vm,
                relation: heap.as_ptr().cast(),
                ..Default::default()
            };
            vr.buffer_result()?;
            vm = vr.mode;
            if (vr.block & sift_pg_sys::pg_layout().sift_validation_vm_flag) == 0 {
                word |= 1u64 << bit;
            }
        }
        *slot = word;
        sel += word.count_ones();
    }
    *vm_buf = vm;
    Ok(sel)
}
pub fn sift_r3_val_release_vm_buf(vm_buf: c_int) {
    if vm_buf != sift_abi::pg::INVALID_BUFFER {
        unsafe { pg::ReleaseBuffer(vm_buf) };
    }
}
pub fn sift_r3_val_progress_incr_blocks(progress: u32) {
    unsafe {
        pg::pgstat_progress_parallel_incr_param(pg::PROGRESS_SCAN_BLOCKS_DONE, i64::from(progress));
    }
}
pub fn sift_r3_val_restore_snap_try(raw: &[u8]) -> Result<*mut c_void, SiftError> {
    Ok(guard(|| unsafe { pg::RestoreSnapshot(raw.as_ptr().cast_mut().cast()) })?.cast())
}
pub fn sift_r3_val_est_snap_space(snap: &sift_abi::HostSnap) -> usize {
    unsafe { pg::EstimateSnapshotSpace(snap.as_ptr().cast()) }
}
pub fn sift_r3_val_workers_try(heap: &HostRel, selected: u32) -> Result<c_int, SiftError> {
    let relation: pg::Relation = heap.as_ptr().cast();
    Ok(guard(|| unsafe {
        let planned = pg::MemoryContextAllocZero(pg::CurrentMemoryContext, size_of::<pg::RelOptInfo>());
        let planned = planned.cast::<pg::RelOptInfo>();
        (*planned).type_ = pg::NodeTag::T_RelOptInfo;
        (*planned).reloptkind = pg::RelOptKind::RELOPT_BASEREL;
        (*planned).rel_parallel_workers = pg::RelationGetParallelWorkers(relation, -1);
        let wanted = 2.min(pg::max_parallel_maintenance_workers);
        let mut workers = pg::compute_parallel_worker(planned, f64::from(selected), -1.0, wanted);
        let requested = (*planned).rel_parallel_workers;
        pg::pfree(planned.cast());
        if workers > 0 && requested == -1 {
            let (mut pages, mut tuples, mut visible) = (0, 0.0, 0.0);
            pg::estimate_rel_size(relation, ptr::null_mut(), &mut pages, &mut tuples, &mut visible);
            let density = if pages > 0 { tuples / f64::from(pages) } else { 0.0 };
            let shared = 1.0 - 1.0 / (crate::host::bindings().crt.sift_par_divisor)(workers);
            let saved = density * f64::from(selected) * pg::cpu_tuple_cost * shared;
            if saved <= pg::parallel_setup_cost {
                workers = 0;
            }
        }
        workers
    })?)
}
pub fn sift_r3_val_debug_query_len() -> usize {
    sift_bl_debug_query_len()
}
pub fn sift_r3_val_setup_par_try(
    ldr: &mut CParLeader,
    workers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    let snap = snap.map_or(core::ptr::null_mut(), |s| core::ptr::from_ref(s).cast_mut());
    Ok(sift_pg_base::pg::guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_setup)(
            core::ptr::from_mut(ldr).cast(),
            c"sift_f2_validate_worker".as_ptr(),
            workers,
            shared_sz,
            parts_sz,
            snap,
        )
    })?)
}
pub fn sift_r3_val_mq_create_receivers_try(parts: &mut [u8]) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        for chunk in parts.chunks_exact_mut(VALIDATE_QUEUE_BYTES) {
            pg::shm_mq_set_receiver(pg::shm_mq_create(chunk.as_mut_ptr().cast(), VALIDATE_QUEUE_BYTES), pg::MyProc);
        }
    })?)
}
pub fn sift_r3_val_launch_workers_try(ldr: &mut CParLeader) -> Result<c_int, SiftError> {
    Ok(sift_pg_base::pg::guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_launch_workers)(ptr::from_mut(ldr).cast())
    })?)
}
pub fn sift_r3_val_worker_mq_attach_try(
    parts: &mut [u8],
    worker: usize,
    seg: &mut pg::dsm_segment,
) -> Result<*mut c_void, SiftError> {
    Ok(guard(|| unsafe {
        let queue = parts[worker * VALIDATE_QUEUE_BYTES..].as_mut_ptr().cast::<pg::shm_mq>();
        pg::shm_mq_set_sender(queue, pg::MyProc);
        pg::shm_mq_attach(queue, ptr::from_mut(seg), ptr::null_mut()).cast()
    })?)
}
pub fn sift_r3_val_progress_start_try(index: &HostRel, selected: u32) -> Result<(), SiftError> {
    let rel = index.as_ptr();
    guard(|| unsafe {
        (crate::host::bindings().crt.sift_progress_build)(rel, rel, c"validate".as_ptr());
        (crate::host::bindings().crt.sift_progress_build_count)(0, u64::from(selected));
        let total = pg::PROGRESS_SCAN_BLOCKS_TOTAL;
        pg::pgstat_progress_update_param(total as c_int, i64::from(selected));
        pg::pgstat_progress_update_param(pg::PROGRESS_SCAN_BLOCKS_DONE as c_int, 0);
    })?;
    test_gate(SIFT_F2_GATE_VALIDATE_PLAN)
}
pub fn sift_r3_val_progress_finish_try(completed: u32) -> Result<(), SiftError> {
    guard(|| unsafe {
        pg::pgstat_progress_update_param(pg::PROGRESS_SCAN_BLOCKS_DONE as c_int, i64::from(completed));
    })?;
    test_gate(SIFT_F2_GATE_VALIDATE_DONE)
}
pub fn sift_r3_val_snapshot_usage() -> (pg::BufferUsage, pg::WalUsage) {
    unsafe { (pg::pgBufferUsage, pg::pgWalUsage) }
}
pub fn sift_r3_val_log_done(
    heap: &HostRel,
    blocks_before: u64,
    worker_blocks: u64,
    plan: &CValidationPlan,
    workers: c_int,
    reserved: usize,
    budget: usize,
    before: (pg::BufferUsage, pg::WalUsage),
    spill: c_int,
    state: &CValidateIndexState,
) -> Result<(), SiftError> {
    unsafe {
        let (cur_buf, cur_wal) = sift_r3_val_snapshot_usage();
        let (buf_before, wal_before) = before;
        let log_s = |s: String| {
            let line = sift_pg_base::cstr::cstring_lossy(s);
            crate::guard::call_host(|err| sift_bl_log_debug1(line.as_ptr(), err))
        };
        #[cfg(feature = "testing")]
        {
            let hb = sift_r3_val_heap_blocks(heap)?;
            log_s(format!(
                "sift validation candidates: main_fork_blks={} blocks_selected={}",
                worker_blocks.wrapping_add(hb).wrapping_sub(blocks_before),
                plan.selected
            ))?;
        }
        let _ = (heap.as_ptr(), blocks_before, worker_blocks);
        log_s(format!(
            "sift validation plan: windows={} words={} capacity={} queues={} store_kb={} claimed={} completed={} selected={} reserved={} budget={}",
            plan.windows,
            plan.nwords,
            plan.capacity,
            workers * VALIDATE_QUEUE_BYTES as i32,
            if workers != 0 { VALIDATE_STORE_KB } else { 0 },
            plan.next,
            plan.completed,
            plan.selected,
            reserved,
            budget
        ))?;
        log_s(format!(
            "sift validation usage: hits={} reads={} dirty={} written={} wal={} plan_temp={}",
            cur_buf.shared_blks_hit - buf_before.shared_blks_hit,
            cur_buf.shared_blks_read - buf_before.shared_blks_read,
            cur_buf.shared_blks_dirtied - buf_before.shared_blks_dirtied,
            cur_buf.shared_blks_written - buf_before.shared_blks_written,
            cur_wal.wal_bytes.wrapping_sub(wal_before.wal_bytes),
            if spill >= 0 { (plan.nwords as usize) * 8 } else { 0 }
        ))?;
        log_s(format!(
            "sift concurrent validation: {} parallel workers, {:.0} heap tuples, {:.0} missing inserted",
            workers, state.htups, state.tups_inserted
        ))?;
    }
    Ok(())
}
