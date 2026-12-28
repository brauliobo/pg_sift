use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::consts::{
    VALIDATE_BLOCKS_PER_WORD, VALIDATE_QUEUE_BYTES, VALIDATE_STORE_KB,
};
use crate::f2::storage::build::bl::{BuildIndex, BuildMetadata};
use crate::f2::storage::build::core::par::CParLeader;
use crate::f2::storage::build::core::validate::{
    CBuildSnapshot, CCandidateRows, CValidateIndexState, CValidationPlan,
};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::root::stor::ColumnProjection;
use crate::storage::build::core::pg::par::sift_r3_par_pcxt_nworkers;
use core::ffi::{c_int, c_void};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use std::ffi::CString;
/* ---- `build_ffi/validate.rs` hooks ---- */
pub unsafe fn sift_r3_val_concurrent_scan_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    scan: *mut sift_abi::HostIndexScan,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: index.cast(),
        info: scan.cast(),
        ..BuildIndex::new(0, 0, heap.cast())
    };
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.state };
    }
    st
}
pub unsafe fn sift_r3_val_capture_try(
    scan: *mut sift_abi::HostIndexScan,
    ctx: *mut c_void,
    out: *mut *mut CBuildSnapshot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: ctx.cast(),
        ..BuildIndex::new(0, 1, scan.cast())
    };
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.info.cast() };
    }
    st
}
pub unsafe fn sift_r3_val_heap_blocks(heap: *mut HostRel) -> u64 {
    let mut r = BuildMetadata::new(4, 0, heap.cast());
    unsafe { r.inspect() };
    r.value
}
pub unsafe fn sift_r3_val_cv_init(cv: *mut u8) {
    let mut r = BuildMetadata::new(2, 3, cv.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_cv_sleep_try(cv: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = BuildIndex::new(0, 3, cv.cast());
    unsafe { r.validate(err) }
}
pub unsafe fn sift_r3_val_cv_broadcast(cv: *mut u8) {
    let mut r = BuildMetadata::new(2, 4, cv.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_open_temp_try(out_fd: *mut c_int, err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = sift_pg_base::req!(BuildIndex; kind: 1);
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        unsafe { *out_fd = r.result_code };
    }
    st
}
pub unsafe fn sift_r3_val_file_write_try(
    fd: c_int,
    buf: *const u8,
    bytes: usize,
    off: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        result_code: fd,
        value: bytes as u64,
        position: off,
        ..BuildIndex::new(1, 1, buf.cast_mut().cast())
    };
    unsafe { r.validate(err) }
}
pub unsafe fn sift_r3_val_file_read_try(
    fd: c_int,
    buf: *mut u8,
    bytes: usize,
    off: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        result_code: fd,
        value: bytes as u64,
        position: off,
        ..BuildIndex::new(1, 2, buf.cast())
    };
    unsafe { r.validate(err) }
}
pub unsafe fn sift_r3_val_file_close(fd: c_int) {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 4, mode: 1, result_code: fd);
    unsafe { r.inspect() };
}
#[derive(Debug)]
pub struct SiftR3ValFillVmWindowTryArgs<'a0, 'a1, 'a2> {
    pub heap: *mut HostRel,
    pub vm_buf: &'a0 mut c_int,
    pub nblocks: u32,
    pub start: u32,
    pub count: u32,
    pub words: *mut u64,
    pub selected_add: &'a1 mut u32,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_r3_val_fill_vm_window_try(
    SiftR3ValFillVmWindowTryArgs {
        heap,
        vm_buf,
        nblocks,
        start,
        count,
        words,
        selected_add,
        err,
    }: SiftR3ValFillVmWindowTryArgs<'_, '_, '_>,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut vm = *vm_buf;
        let mut sel: u32 = 0;
        for i in 0..count {
            let base = (u64::from(start) + u64::from(i)) * u64::from(VALIDATE_BLOCKS_PER_WORD);
            let width = (nblocks as u64)
                .saturating_sub(base)
                .min(u64::from(VALIDATE_BLOCKS_PER_WORD)) as u32;
            let mut word: u64 = 0;
            for bit in 0..width {
                let mut vr = ColumnProjection {
                    oid: (base + u64::from(bit)) as u32,
                    ..ColumnProjection::new(2, vm, heap.cast())
                };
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
        *selected_add = sel;
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_val_release_vm_buf(vm_buf: c_int) {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 4, mode: 2, result_code: vm_buf);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_scan_ctx_begin_try(
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    slot_out: &mut *mut sift_abi::HostSlot,
    moves_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: snap.cast(),
        ..BuildIndex::new(2, 0, heap.cast())
    };
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        (*slot_out, *moves_out) = (r.info.cast(), r.state);
    }
    st
}
pub unsafe fn sift_r3_val_scan_ctx_end(
    slot: *mut sift_abi::HostSlot,
    moves: *mut c_void,
    scan: *mut sift_abi::HostIndexScan,
) {
    let mut r = BuildMetadata {
        info: moves.cast(),
        descriptor: scan.cast(),
        ..BuildMetadata::new(4, 3, slot.cast())
    };
    unsafe { r.inspect() };
}
#[derive(Debug)]
pub struct SiftR3ValScanTidrangeTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub moves: *mut c_void,
    pub scan_io: &'a0 mut *mut c_void,
    pub slot: *mut sift_abi::HostSlot,
    pub build_snap: *mut c_void,
    pub lo_blk: u32,
    pub hi_blk: u32,
    pub mode: c_int,
    pub arg: *mut c_void,
    pub scanned: &'a1 mut u64,
    pub cont_out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_r3_val_scan_tidrange_try(
    SiftR3ValScanTidrangeTryArgs {
        heap,
        index,
        snap,
        moves,
        scan_io,
        slot,
        build_snap,
        lo_blk,
        hi_blk,
        mode,
        arg,
        scanned,
        cont_out,
        err,
    }: SiftR3ValScanTidrangeTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    *cont_out = true;
    let res = (|| -> Result<(), SiftError> {
        let mut br = sift_pg_base::req!(BuildIndex; kind: 2, mode: 1, heap: heap.cast(), index: snap.cast(), info: (*scan_io).cast(), oid: lo_blk, block: hi_blk);
        unsafe { br.validate_result()? };
        let scan = br.info;
        *scan_io = scan.cast();
        let mut roots = [0u16; 292];
        let mut rblk = INVALID_BLOCK_NUMBER;
        loop {
            let mut nr = BuildIndex {
                index: slot.cast(),
                info: build_snap.cast(),
                state: (roots.as_mut_ptr()).cast(),
                oid: rblk,
                ..BuildIndex::new(2, 2, scan.cast())
            };
            unsafe { nr.validate_result()? };
            if nr.result_code == 0 {
                break;
            }
            rblk = nr.oid;
            let mut ieb = SiftErrBuf::zero();
            if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &ieb,
                ));
            }
            *scanned += 1;
            if nr.count == 0 {
                continue;
            }
            let root_tid = nr.value;
            let mut hr = BuildIndex {
                index: moves.cast(),
                value: root_tid,
                ..BuildIndex::new(2, 4, index.cast())
            };
            unsafe { hr.validate_result()? };
            if hr.result_code != 0 {
                continue;
            }
            if mode == 0 {
                let mut ir = BuildIndex {
                    index: nr.slot.cast(),
                    value: root_tid,
                    ..BuildIndex::new(2, 3, arg.cast())
                };
                unsafe { ir.validate_result()? };
            } else if mode == 1 {
                let mut sr = BuildIndex {
                    position: root_tid as i64,
                    ..BuildIndex::new(2, 5, arg.cast())
                };
                unsafe { sr.validate_result()? };
                if sr.result_code == 0 {
                    *cont_out = false;
                    break;
                }
            } else {
                let mut kr = BuildIndex {
                    position: root_tid as i64,
                    ..BuildIndex::new(2, 6, arg.cast())
                };
                unsafe { kr.validate_result()? };
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_val_progress_incr_blocks(progress: u32) {
    let mut r = sift_pg_base::req!(BuildMetadata; mode: 5, oid: progress);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_restore_snap_try(
    raw: *const u8,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex::new(0, 2, raw.cast_mut().cast());
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        *out = r.index.cast();
    }
    st
}
pub unsafe fn sift_r3_val_est_snap_space(snap: *mut sift_abi::HostSnap) -> usize {
    let mut r = BuildMetadata::new(4, 4, snap.cast());
    unsafe { r.inspect() };
    r.value as usize
}
pub unsafe fn sift_r3_val_workers_try(
    heap: *mut HostRel,
    selected: u32,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        oid: selected,
        ..BuildIndex::new(3, 0, heap.cast())
    };
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        let w = r.result_code;
        let res = if w == 0 || r.count != -1 {
            w
        } else if r.detail != 0 {
            w
        } else {
            0
        };
        *out = res;
    }
    st
}
pub unsafe fn sift_r3_val_debug_query_len() -> usize {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 4, mode: 5);
    unsafe { r.inspect() };
    r.value as usize
}
pub unsafe fn sift_r3_val_setup_par_try(
    ldr: *mut CParLeader,
    workers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut sift_abi::HostSnap,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: snap.cast(),
        ..BuildIndex::new(3, 1, ldr.cast())
    };
    r.result_code = workers;
    r.detail = 1;
    r.value = shared_sz as u64;
    r.size = parts_sz as u64;
    let st = unsafe { r.parallel(err) };
    if st == SiftStatus::Ok {
        *ok_out = r.count != 0;
    }
    st
}
pub unsafe fn sift_r3_val_mq_create_receivers_try(
    parts: *mut c_void,
    workers: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    for w in 0..workers {
        let mut r = BuildIndex {
            result_code: w,
            ..BuildIndex::new(3, 1, parts.cast())
        };
        let st = unsafe { r.validate(err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}
pub unsafe fn sift_r3_val_launch_workers_try(
    ldr: *mut CParLeader,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex::new(3, 5, ldr.cast());
    let st = unsafe { r.parallel(err) };
    if st == SiftStatus::Ok {
        *out = r.result_code;
    }
    st
}
pub unsafe fn sift_r3_val_worker_mq_attach_try(
    parts: *mut c_void,
    worker: c_int,
    seg: *mut c_void,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        result_code: worker,
        index: seg.cast(),
        ..BuildIndex::new(3, 2, parts.cast())
    };
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        *out = r.info.cast();
    }
    st
}
pub unsafe fn sift_r3_val_mq_detach(handle: *mut c_void) {
    let mut r = BuildMetadata::new(4, 6, handle.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_cands_begin_try(
    _cx: *mut sift_abi::HostMemCtx,
    payload_kb: c_int,
    desc_out: &mut *mut c_void,
    rows_out: &mut *mut sift_abi::handles::Tuplestorestate,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(BuildIndex; kind: 4, result_code: payload_kb);
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        *desc_out = r.index.cast();
        *rows_out = r.info.cast();
    }
    st
}
pub unsafe fn sift_r3_val_cands_collect_try(
    ldr: *mut CParLeader,
    c: &mut CCandidateRows,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let nw = unsafe { sift_r3_par_pcxt_nworkers((*ldr).pcxt) };
        for w in 0..nw {
            let mut ar = BuildIndex {
                result_code: w,
                ..BuildIndex::new(3, 3, ldr.cast())
            };
            unsafe { ar.validate_result()? };
            let h = ar.index;
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut rr = BuildIndex::new(3, 4, h.cast());
                    unsafe { rr.validate_result()? };
                    if rr.result_code == 0 {
                        break;
                    }
                    let mut kr = BuildIndex {
                        position: rr.position,
                        ..BuildIndex::new(2, 6, core::ptr::from_mut(c).cast())
                    };
                    unsafe { kr.validate_result()? };
                }
                Ok(())
            })();
            unsafe { sift_r3_val_mq_detach(h.cast()) };
            loop_res?;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_val_cands_insert_end_try(
    ins: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    c: *mut CCandidateRows,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut br = BuildIndex {
            index: c.cast(),
            ..BuildIndex::new(4, 1, ins.cast())
        };
        unsafe { br.validate_result()? };
        let sl = br.info;
        let hsl = br.state;
        let ft = br.slot;
        loop {
            let mut ieb = SiftErrBuf::zero();
            if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &ieb,
                ));
            }
            let mut sr = BuildIndex {
                index: snap.cast(),
                info: c.cast(),
                state: sl.cast(),
                slot: hsl.cast(),
                fetch: ft.cast(),
                ..BuildIndex::new(4, 2, ins.cast())
            };
            unsafe { sr.validate_result()? };
            if sr.result_code == 0 {
                break;
            }
        }
        let mut er = BuildIndex {
            index: sl.cast(),
            info: hsl.cast(),
            state: ft.cast(),
            ..BuildIndex::new(4, 3, c.cast())
        };
        unsafe { er.validate_result()? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_val_ins_begin_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    state: *mut CValidateIndexState,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: index.cast(),
        ..BuildIndex::new(4, 4, heap.cast())
    };
    r.info = info;
    r.state = state.cast();
    let st = unsafe { r.validate(err) };
    if st == SiftStatus::Ok {
        *out = r.slot.cast();
    }
    st
}
pub unsafe fn sift_r3_val_ins_end(ins: *mut c_void, info: *mut sift_abi::PgIndexInfo) {
    let mut r = BuildMetadata {
        info: info.cast(),
        ..BuildMetadata::new(4, 7, ins.cast())
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_progress_start_try(
    index: *mut HostRel,
    selected: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        oid: selected,
        ..BuildIndex::new(4, 5, index.cast())
    };
    unsafe { r.validate(err) }
}
pub unsafe fn sift_r3_val_progress_finish_try(completed: u32, err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = sift_pg_base::req!(BuildIndex; kind: 4, mode: 6, oid: completed);
    unsafe { r.validate(err) }
}
pub unsafe fn sift_r3_val_snapshot_usage(buf_out: *mut u8, wal_out: *mut u8) {
    let mut r = BuildMetadata {
        info: wal_out.cast(),
        ..BuildMetadata::new(4, 8, buf_out.cast())
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_val_log_done(
    heap: *mut HostRel,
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
) {
    let (plan, state) = unsafe { (&*plan_ptr, &*state_ptr) };
    let mut cur_buf = [0u8; 256];
    let mut cur_wal = [0u8; 64];
    unsafe { sift_r3_val_snapshot_usage(cur_buf.as_mut_ptr(), cur_wal.as_mut_ptr()) };
    let log_s = |s: String| {
        if let Ok(cs) = CString::new(s) {
            let mut r = BuildMetadata::new(4, 9, (cs.as_ptr().cast_mut()).cast());
            unsafe { r.inspect() };
        }
    };
    #[cfg(feature = "testing")]
    {
        let hb = unsafe { sift_r3_val_heap_blocks(heap) };
        log_s(format!(
            "sift validation candidates: main_fork_blks={} blocks_selected={}",
            worker_blocks.wrapping_add(hb).wrapping_sub(blocks_before),
            plan.selected
        ));
    }
    let _ = (heap, blocks_before, worker_blocks);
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
    ));
    let bi = |p: *const u8, idx: usize| unsafe { *p.cast::<i64>().add(idx) };
    let wal_bytes_off = 16usize; // pgWalUsage.wal_bytes (after wal_records u64, wal_fpi u64)
    let cur_w = unsafe { *cur_wal.as_ptr().add(wal_bytes_off).cast::<u64>() };
    let bef_w = unsafe { *wal_before.add(wal_bytes_off).cast::<u64>() };
    log_s(format!(
        "sift validation usage: hits={} reads={} dirty={} written={} wal={} plan_temp={}",
        bi(cur_buf.as_ptr(), 0) - bi(buf_before, 0),
        bi(cur_buf.as_ptr(), 1) - bi(buf_before, 1),
        bi(cur_buf.as_ptr(), 2) - bi(buf_before, 2),
        bi(cur_buf.as_ptr(), 3) - bi(buf_before, 3),
        cur_w.wrapping_sub(bef_w),
        if spill >= 0 {
            (plan.nwords as usize) * 8
        } else {
            0
        }
    ));
    log_s(format!(
        "sift concurrent validation: {} parallel workers, {:.0} heap tuples, {:.0} missing inserted",
        workers, state.htups, state.tups_inserted
    ));
}
