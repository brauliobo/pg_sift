use crate::f2::storage::abi::consts::{VALIDATE_BLOCKS_PER_WORD, VALIDATE_QUEUE_BYTES, VALIDATE_STORE_KB};
use crate::f2::storage::build::bl::{
    BuildIndex, sift_bl_debug_query_len, sift_bl_file_close, sift_bl_log_debug1, sift_bl_table_endscan,
    sift_bl_val_heap_blocks, sift_bl_val_ins_end,
};
use crate::f2::storage::build::core::par::CParLeader;
use crate::f2::storage::build::core::validate::{CBuildSnapshot, CCandidateRows, CValidateIndexState, CValidationPlan};
use crate::f2::storage::root::stor::ColumnProjection;
use crate::storage::build::core::pg::par::sift_r3_par_pcxt_nworkers;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

/* ---- `build_ffi/validate.rs` hooks ---- */
pub unsafe fn sift_r3_val_concurrent_scan_try(
    heap: &HostRel,
    index: &HostRel,
    scan: Option<&sift_abi::HostIndexScan>,
) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex {
        index: index.as_ptr().cast(),
        info: scan.map_or(ptr::null_mut(), sift_abi::HostIndexScan::as_ptr).cast(),
        ..BuildIndex::new(0, 0, heap.as_ptr())
    };
    unsafe { r.validate_result()? };
    Ok(r.state)
}
pub unsafe fn sift_r3_val_capture_try(
    scan: &sift_abi::HostIndexScan,
    ctx: *mut c_void,
) -> Result<*mut CBuildSnapshot, SiftError> {
    let mut r = BuildIndex { index: ctx.cast(), ..BuildIndex::new(0, 1, scan.as_ptr()) };
    unsafe { r.validate_result()? };
    Ok(r.info.cast())
}
pub unsafe fn sift_r3_val_heap_blocks(heap: *mut HostRel) -> Result<u64, SiftError> {
    let mut blocks = 0;
    crate::guard::call_host(|err| unsafe { sift_bl_val_heap_blocks(heap, &mut blocks, err) })?;
    Ok(blocks)
}
pub unsafe fn sift_r3_val_cv_init(cv: *mut u8) {
    unsafe { sift_pg_sys::pg::ConditionVariableInit(cv.cast()) };
}
pub unsafe fn sift_r3_val_cv_sleep_try(cv: *mut u8) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(0, 3, cv).validate_result() }
}
pub unsafe fn sift_r3_val_cv_broadcast(cv: *mut u8) {
    unsafe { sift_pg_sys::pg::ConditionVariableBroadcast(cv.cast()) };
}
pub unsafe fn sift_r3_val_open_temp_try() -> Result<c_int, SiftError> {
    let mut r = BuildIndex::op(1, 0);
    unsafe { r.validate_result()? };
    Ok(r.result_code)
}
pub unsafe fn sift_r3_val_file_write_try(fd: c_int, buf: *const u8, bytes: usize, off: i64) -> Result<(), SiftError> {
    let mut r = BuildIndex { result_code: fd, value: bytes as u64, position: off, ..BuildIndex::new(1, 1, buf) };
    unsafe { r.validate_result() }
}
pub unsafe fn sift_r3_val_file_read_try(fd: c_int, buf: *mut u8, bytes: usize, off: i64) -> Result<(), SiftError> {
    let mut r = BuildIndex { result_code: fd, value: bytes as u64, position: off, ..BuildIndex::new(1, 2, buf) };
    unsafe { r.validate_result() }
}
pub unsafe fn sift_r3_val_file_close(fd: c_int) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_file_close(fd, err) })
}
pub unsafe fn sift_r3_val_fill_vm_window_try(
    heap: &HostRel,
    vm_buf: &mut c_int,
    nblocks: u32,
    start: u32,
    count: u32,
    words: *mut u64,
) -> Result<u32, SiftError> {
    let mut vm = *vm_buf;
    let mut sel: u32 = 0;
    for i in 0..count {
        let base = (u64::from(start) + u64::from(i)) * u64::from(VALIDATE_BLOCKS_PER_WORD);
        let width = (nblocks as u64).saturating_sub(base).min(u64::from(VALIDATE_BLOCKS_PER_WORD)) as u32;
        let mut word: u64 = 0;
        for bit in 0..width {
            let mut vr =
                ColumnProjection { oid: (base + u64::from(bit)) as u32, ..ColumnProjection::new(2, vm, heap.as_ptr()) };
            unsafe { vr.buffer_result()? };
            vm = vr.mode;
            if (vr.block & sift_pg_sys::pg_layout().sift_validation_vm_flag) == 0 {
                word |= 1u64 << bit;
            }
        }
        unsafe { *words.add(i as usize) = word };
        sel += word.count_ones();
    }
    *vm_buf = vm;
    Ok(sel)
}
pub unsafe fn sift_r3_val_release_vm_buf(vm_buf: c_int) {
    if vm_buf != sift_abi::pg::INVALID_BUFFER {
        unsafe { sift_pg_sys::pg::ReleaseBuffer(vm_buf) };
    }
}
pub unsafe fn sift_r3_val_scan_ctx_begin_try(
    heap: &HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<(*mut sift_abi::HostSlot, *mut c_void), SiftError> {
    let mut r = BuildIndex { index: snap.cast(), ..BuildIndex::new(2, 0, heap.as_ptr()) };
    unsafe { r.validate_result()? };
    Ok((r.info.cast(), r.state))
}
pub unsafe fn sift_r3_val_scan_ctx_end(
    slot: &sift_abi::HostSlot,
    moves: *mut c_void,
    scan: Option<&sift_abi::HostIndexScan>,
) -> Result<(), SiftError> {
    unsafe {
        if !moves.is_null() {
            crate::f2::storage::col_delta::validate::sift_cdi_validation_end(moves.cast());
        }
        sift_pg_sys::pg::ExecDropSingleTupleTableSlot(slot.as_ptr().cast());
        if let Some(scan) = scan {
            crate::guard::call_host(|err| sift_bl_table_endscan(scan.as_ptr().cast(), err))?;
        }
    }
    Ok(())
}
pub unsafe fn sift_r3_val_scan_tidrange_try(
    heap: &HostRel,
    index: &HostRel,
    snap: *mut sift_abi::HostSnap,
    moves: *mut c_void,
    scan_io: &mut *mut c_void,
    slot: &sift_abi::HostSlot,
    build_snap: *mut c_void,
    lo_blk: u32,
    hi_blk: u32,
    mode: c_int,
    arg: *mut c_void,
    scanned: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut br = BuildIndex {
            index: snap.cast(),
            info: (*scan_io).cast(),
            oid: lo_blk,
            block: hi_blk,
            ..BuildIndex::new(2, 1, heap.as_ptr())
        };
        br.validate_result()?;
        let scan = br.info;
        *scan_io = scan.cast();
        let mut roots = [0u16; 292];
        let mut rblk = INVALID_BLOCK_NUMBER;
        loop {
            let mut nr = BuildIndex {
                index: slot.as_ptr().cast(),
                info: build_snap.cast(),
                state: (roots.as_mut_ptr()).cast(),
                oid: rblk,
                ..BuildIndex::new(2, 2, scan)
            };
            nr.validate_result()?;
            if nr.result_code == 0 {
                break;
            }
            rblk = nr.oid;
            sift_pg_base::pg::check_interrupts()?;
            *scanned += 1;
            if nr.count == 0 {
                continue;
            }
            let root_tid = nr.value;
            let mut hr = BuildIndex { index: moves.cast(), value: root_tid, ..BuildIndex::new(2, 4, index.as_ptr()) };
            hr.validate_result()?;
            if hr.result_code != 0 {
                continue;
            }
            if mode == 0 {
                let mut ir = BuildIndex { index: nr.slot.cast(), value: root_tid, ..BuildIndex::new(2, 3, arg) };
                ir.validate_result()?;
            } else if mode == 1 {
                let mut sr = BuildIndex { position: root_tid as i64, ..BuildIndex::new(2, 5, arg) };
                sr.validate_result()?;
                if sr.result_code == 0 {
                    return Ok(false);
                }
            } else {
                let mut kr = BuildIndex { position: root_tid as i64, ..BuildIndex::new(2, 6, arg) };
                kr.validate_result()?;
            }
        }
        Ok(true)
    }
}
pub unsafe fn sift_r3_val_progress_incr_blocks(progress: u32) {
    unsafe {
        sift_pg_sys::pg::pgstat_progress_parallel_incr_param(
            sift_pg_sys::pg::PROGRESS_SCAN_BLOCKS_DONE,
            i64::from(progress),
        );
    }
}
pub unsafe fn sift_r3_val_restore_snap_try(raw: *const u8) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex::new(0, 2, raw);
    unsafe { r.validate_result()? };
    Ok(r.index.cast())
}
pub unsafe fn sift_r3_val_est_snap_space(snap: *mut sift_abi::HostSnap) -> usize {
    unsafe { sift_pg_sys::pg::EstimateSnapshotSpace(snap.cast()) }
}
pub unsafe fn sift_r3_val_workers_try(heap: &HostRel, selected: u32) -> Result<c_int, SiftError> {
    let mut r = BuildIndex { oid: selected, ..BuildIndex::new(3, 0, heap.as_ptr()) };
    unsafe { r.validate_result()? };
    let w = r.result_code;
    Ok(if w == 0 || r.count != -1 || r.detail != 0 { w } else { 0 })
}
pub unsafe fn sift_r3_val_debug_query_len() -> usize {
    unsafe { sift_bl_debug_query_len() }
}
pub unsafe fn sift_r3_val_setup_par_try(
    ldr: *mut CParLeader,
    workers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    let mut r = BuildIndex {
        index: snap.cast(),
        result_code: workers,
        detail: 1,
        value: shared_sz as u64,
        size: parts_sz as u64,
        ..BuildIndex::new(3, 1, ldr)
    };
    unsafe { r.parallel_result()? };
    Ok(r.count != 0)
}
pub unsafe fn sift_r3_val_mq_create_receivers_try(parts: *mut c_void, workers: c_int) -> Result<(), SiftError> {
    for w in 0..workers {
        let mut r = BuildIndex { result_code: w, ..BuildIndex::new(3, 1, parts) };
        unsafe { r.validate_result()? };
    }
    Ok(())
}
pub unsafe fn sift_r3_val_launch_workers_try(ldr: *mut CParLeader) -> Result<c_int, SiftError> {
    let mut r = BuildIndex::new(3, 5, ldr);
    unsafe { r.parallel_result()? };
    Ok(r.result_code)
}
pub unsafe fn sift_r3_val_worker_mq_attach_try(
    parts: *mut c_void,
    worker: c_int,
    seg: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut r = BuildIndex { result_code: worker, index: seg.cast(), ..BuildIndex::new(3, 2, parts) };
    unsafe { r.validate_result()? };
    Ok(r.info.cast())
}
pub unsafe fn sift_r3_val_mq_detach(handle: *mut c_void) {
    unsafe { sift_pg_sys::pg::shm_mq_detach(handle.cast()) };
}
pub unsafe fn sift_r3_val_cands_begin_try(
    _cx: *mut sift_abi::HostMemCtx,
    payload_kb: c_int,
) -> Result<(*mut c_void, *mut sift_pg_sys::pg::Tuplestorestate), SiftError> {
    let mut r = BuildIndex { kind: 4, result_code: payload_kb, ..Default::default() };
    unsafe { r.validate_result()? };
    Ok((r.index.cast(), r.info.cast()))
}
pub unsafe fn sift_r3_val_cands_collect_try(ldr: *mut CParLeader, c: &mut CCandidateRows) -> Result<(), SiftError> {
    unsafe {
        let nw = sift_r3_par_pcxt_nworkers((*ldr).pcxt);
        for w in 0..nw {
            let mut ar = BuildIndex { result_code: w, ..BuildIndex::new(3, 3, ldr) };
            ar.validate_result()?;
            let h = ar.index;
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut rr = BuildIndex::new(3, 4, h);
                    rr.validate_result()?;
                    if rr.result_code == 0 {
                        break;
                    }
                    let mut kr = BuildIndex { position: rr.position, ..BuildIndex::new(2, 6, core::ptr::from_mut(c)) };
                    kr.validate_result()?;
                }
                Ok(())
            })();
            sift_r3_val_mq_detach(h.cast());
            loop_res?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_val_cands_insert_end_try(
    ins: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    c: *mut CCandidateRows,
) -> Result<(), SiftError> {
    unsafe {
        let mut br = BuildIndex { index: c.cast(), ..BuildIndex::new(4, 1, ins) };
        br.validate_result()?;
        let (sl, hsl, ft) = (br.info, br.state, br.slot);
        loop {
            sift_pg_base::pg::check_interrupts()?;
            let mut sr = BuildIndex {
                index: snap.cast(),
                info: c.cast(),
                state: sl.cast(),
                slot: hsl.cast(),
                fetch: ft.cast(),
                ..BuildIndex::new(4, 2, ins)
            };
            sr.validate_result()?;
            if sr.result_code == 0 {
                break;
            }
        }
        let mut er = BuildIndex { index: sl.cast(), info: hsl.cast(), state: ft.cast(), ..BuildIndex::new(4, 3, c) };
        er.validate_result()
    }
}
pub unsafe fn sift_r3_val_ins_begin_try(
    heap: &HostRel,
    index: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    state: *mut CValidateIndexState,
) -> Result<*mut c_void, SiftError> {
    let mut r =
        BuildIndex { index: index.as_ptr().cast(), info, state: state.cast(), ..BuildIndex::new(4, 4, heap.as_ptr()) };
    unsafe { r.validate_result()? };
    Ok(r.slot.cast())
}
pub unsafe fn sift_r3_val_ins_end(ins: *mut c_void, info: *mut sift_abi::PgIndexInfo) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_val_ins_end(ins, info, err) })
}
pub unsafe fn sift_r3_val_progress_start_try(index: &HostRel, selected: u32) -> Result<(), SiftError> {
    let mut r = BuildIndex { oid: selected, ..BuildIndex::new(4, 5, index.as_ptr()) };
    unsafe { r.validate_result() }
}
pub unsafe fn sift_r3_val_progress_finish_try(completed: u32) -> Result<(), SiftError> {
    let mut r = BuildIndex { kind: 4, mode: 6, oid: completed, ..Default::default() };
    unsafe { r.validate_result() }
}
pub unsafe fn sift_r3_val_snapshot_usage(buf_out: *mut u8, wal_out: *mut u8) {
    unsafe {
        buf_out.cast::<sift_pg_sys::pg::BufferUsage>().write(sift_pg_sys::pg::pgBufferUsage);
        wal_out.cast::<sift_pg_sys::pg::WalUsage>().write(sift_pg_sys::pg::pgWalUsage);
    }
}
pub unsafe fn sift_r3_val_log_done(
    heap: &HostRel,
    blocks_before: u64,
    worker_blocks: u64,
    plan_ptr: *const CValidationPlan,
    workers: c_int,
    reserved: usize,
    budget: usize,
    buf_before: *const u8,
    wal_before: *const u8,
    spill: c_int,
    state_ptr: *const CValidateIndexState,
) -> Result<(), SiftError> {
    unsafe {
        let (plan, state) = (&*plan_ptr, &*state_ptr);
        let mut cur_buf = [0u8; 256];
        let mut cur_wal = [0u8; 64];
        sift_r3_val_snapshot_usage(cur_buf.as_mut_ptr(), cur_wal.as_mut_ptr());
        let log_s = |s: String| {
            let line = sift_pg_base::cstr::cstring_lossy(s);
            crate::guard::call_host(|err| sift_bl_log_debug1(line.as_ptr(), err))
        };
        #[cfg(feature = "testing")]
        {
            let hb = sift_r3_val_heap_blocks(heap.as_ptr())?;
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
        let bi = |p: *const u8, idx: usize| p.cast::<i64>().add(idx).read_unaligned();
        let wal_bytes_off = 16usize; // pgWalUsage.wal_bytes (after wal_records u64, wal_fpi u64)
        let cur_w = cur_wal.as_ptr().add(wal_bytes_off).cast::<u64>().read_unaligned();
        let bef_w = wal_before.add(wal_bytes_off).cast::<u64>().read_unaligned();
        log_s(format!(
            "sift validation usage: hits={} reads={} dirty={} written={} wal={} plan_temp={}",
            bi(cur_buf.as_ptr(), 0) - bi(buf_before, 0),
            bi(cur_buf.as_ptr(), 1) - bi(buf_before, 1),
            bi(cur_buf.as_ptr(), 2) - bi(buf_before, 2),
            bi(cur_buf.as_ptr(), 3) - bi(buf_before, 3),
            cur_w.wrapping_sub(bef_w),
            if spill >= 0 { (plan.nwords as usize) * 8 } else { 0 }
        ))?;
        log_s(format!(
            "sift concurrent validation: {} parallel workers, {:.0} heap tuples, {:.0} missing inserted",
            workers, state.htups, state.tups_inserted
        ))?;
    }
    Ok(())
}
