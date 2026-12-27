//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.

use core::ffi::{c_int, c_void};
use std::ffi::CString;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2::storage::build::bl_pg::{SiftF2BlReq, bl_fast, bl_op, bl_op_res};
use crate::f2::storage::build::core::par::CParLeader;
use crate::f2::storage::build::core::validate::{
    CBuildSnapshot, CCandidateRows, CValidateIndexState, CValidationPlan,
};
use crate::f2::storage::build::du_pg::unit_to_status;
use crate::f2::storage::root::stor_pg::{SiftF2StorReq, st_op_res};

use crate::f2::storage::abi::consts::{
    VALIDATE_BLOCKS_PER_WORD, VALIDATE_QUEUE_BYTES, VALIDATE_STORE_KB,
};

use super::pg_par::sift_r3_par_pcxt_nworkers;
/* ---- `build_ffi/validate.rs` hooks ---- */

pub unsafe fn sift_r3_val_concurrent_scan_try(
    heap: *mut c_void,
    index: *mut c_void,
    scan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 0])
        .with_ptrs([heap, index, scan]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[3] };
    }
    st
}

pub unsafe fn sift_r3_val_capture_try(
    scan: *mut c_void,
    ctx: *mut c_void,
    out: *mut *mut CBuildSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 1])
        .with_ptrs([scan, ctx]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2].cast() };
    }
    st
}

pub unsafe fn sift_r3_val_heap_blocks(heap: *mut c_void) -> u64 {
    let mut r = SiftF2BlReq::default().with_i32s([4, 0]).with_ptrs([heap]);
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0]
}

pub unsafe fn sift_r3_val_cv_init(cv: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 3])
        .with_ptrs([cv.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_cv_sleep_try(cv: *mut u8, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 3])
        .with_ptrs([cv.cast()]);
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_cv_broadcast(cv: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 4])
        .with_ptrs([cv.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_open_temp_try(out_fd: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([1, 0]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_fd = r.i32s[2] };
    }
    st
}

pub unsafe fn sift_r3_val_file_write_try(
    fd: c_int,
    buf: *const c_void,
    bytes: usize,
    off: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 1, fd])
        .with_ptrs([buf.cast_mut()])
        .with_u64s([bytes as u64])
        .with_i64s([off]);
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_file_read_try(
    fd: c_int,
    buf: *mut c_void,
    bytes: usize,
    off: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 2, fd])
        .with_ptrs([buf])
        .with_u64s([bytes as u64])
        .with_i64s([off]);
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_file_close(fd: c_int) {
    let mut r = SiftF2BlReq::default().with_i32s([4, 1, fd]);
    unsafe { bl_fast(1, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_val_fill_vm_window_try(
    heap: *mut c_void,
    vm_buf: *mut c_int,
    nblocks: u32,
    start: u32,
    count: u32,
    words: *mut u64,
    selected_add: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut vm = unsafe { *vm_buf };
        let mut sel: u32 = 0;
        for i in 0..count {
            let base = (u64::from(start) + u64::from(i)) * u64::from(VALIDATE_BLOCKS_PER_WORD);
            let width = (nblocks as u64)
                .saturating_sub(base)
                .min(u64::from(VALIDATE_BLOCKS_PER_WORD)) as u32;
            let mut word: u64 = 0;
            for bit in 0..width {
                let mut vr = SiftF2StorReq::default()
                    .with_i32s([2, vm])
                    .with_u32s([(base + u64::from(bit)) as u32])
                    .with_ptrs([heap]);
                unsafe { st_op_res(6, &mut vr)? };
                vm = vr.i32s[1];
                if (vr.u32s[1] & sift_pg_sys::pg_layout().sift_validation_vm_flag) == 0 {
                    word |= 1u64 << bit;
                }
            }
            unsafe { *words.add(i as usize) = word };
            sel += word.count_ones();
        }
        unsafe {
            *vm_buf = vm;
            *selected_add = sel;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_val_release_vm_buf(vm_buf: c_int) {
    let mut r = SiftF2BlReq::default().with_i32s([4, 2, vm_buf]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_scan_ctx_begin_try(
    heap: *mut c_void,
    snap: *mut c_void,
    slot_out: *mut *mut c_void,
    moves_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl_pg::bl_req(2, 0, heap, snap);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*slot_out, *moves_out) = (r.p[2], r.p[3]);
        }
    }
    st
}

pub unsafe fn sift_r3_val_scan_ctx_end(slot: *mut c_void, moves: *mut c_void, scan: *mut c_void) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 3])
        .with_ptrs([slot, moves, scan]);
    unsafe { bl_fast(1, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_val_scan_tidrange_try(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    moves: *mut c_void,
    scan_io: *mut *mut c_void,
    slot: *mut c_void,
    build_snap: *mut c_void,
    lo_blk: u32,
    hi_blk: u32,
    mode: c_int,
    arg: *mut c_void,
    scanned: *mut u64,
    cont_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *cont_out = true };
    let res = (|| -> Result<(), SiftError> {
        let mut br = SiftF2BlReq::default()
            .with_i32s([2, 1])
            .with_ptrs([heap, snap, unsafe { *scan_io }])
            .with_u32s([lo_blk, hi_blk]);
        unsafe { bl_op_res(3, &mut br)? };
        let scan = br.p[2];
        unsafe { *scan_io = scan };
        let mut roots = [0u16; 292];
        let mut rblk = INVALID_BLOCK_NUMBER;
        loop {
            let mut nr = SiftF2BlReq::default()
                .with_i32s([2, 2])
                .with_ptrs([scan, slot, build_snap, roots.as_mut_ptr().cast()])
                .with_u32s([rblk]);
            unsafe { bl_op_res(3, &mut nr)? };
            if nr.i32s[2] == 0 {
                break;
            }
            rblk = nr.u32s[0];
            let mut ieb = SiftErrBuf::zeroed();
            if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &ieb,
                ));
            }
            unsafe { *scanned += 1 };
            if nr.i32s[3] == 0 {
                continue;
            }
            let root_tid = nr.u64s[0];
            let mut hr = SiftF2BlReq::default()
                .with_i32s([2, 4])
                .with_ptrs([index, moves])
                .with_u64s([root_tid]);
            unsafe { bl_op_res(3, &mut hr)? };
            if hr.i32s[2] != 0 {
                continue;
            }
            if mode == 0 {
                let mut ir = SiftF2BlReq::default()
                    .with_i32s([2, 3])
                    .with_ptrs([arg, nr.p[4]])
                    .with_u64s([root_tid]);
                unsafe { bl_op_res(3, &mut ir)? };
            } else if mode == 1 {
                let mut sr = SiftF2BlReq::default()
                    .with_i32s([2, 5])
                    .with_ptrs([arg])
                    .with_i64s([root_tid as i64]);
                unsafe { bl_op_res(3, &mut sr)? };
                if sr.i32s[2] == 0 {
                    unsafe { *cont_out = false };
                    break;
                }
            } else {
                let mut kr = SiftF2BlReq::default()
                    .with_i32s([2, 6])
                    .with_ptrs([arg])
                    .with_i64s([root_tid as i64]);
                unsafe { bl_op_res(3, &mut kr)? };
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_val_progress_incr_blocks(progress: u32) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 5])
        .with_u32s([progress]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_restore_snap_try(
    raw: *const u8,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 2])
        .with_ptrs([raw.cast_mut().cast()]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

pub unsafe fn sift_r3_val_est_snap_space(snap: *mut c_void) -> usize {
    let mut r = SiftF2BlReq::default().with_i32s([4, 4]).with_ptrs([snap]);
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

pub unsafe fn sift_r3_val_workers_try(
    heap: *mut c_void,
    selected: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([3, 0])
        .with_ptrs([heap])
        .with_u32s([selected]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        let w = r.i32s[2];
        let res = if w == 0 || r.i32s[3] != -1 {
            w
        } else if r.i32s[4] != 0 {
            w
        } else {
            0
        };
        unsafe { *out = res };
    }
    st
}

pub unsafe fn sift_r3_val_debug_query_len() -> usize {
    let mut r = SiftF2BlReq::default().with_i32s([4, 5]);
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_val_setup_par_try(
    ldr: *mut CParLeader,
    workers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl_pg::bl_req(3, 1, ldr.cast(), snap);
    r.i32s[2] = workers;
    r.i32s[4] = 1;
    r.u64s[0] = shared_sz as u64;
    r.u64s[1] = parts_sz as u64;
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = r.i32s[3] != 0 };
    }
    st
}

pub unsafe fn sift_r3_val_mq_create_receivers_try(
    parts: *mut c_void,
    workers: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for w in 0..workers {
        let mut r = SiftF2BlReq::default()
            .with_i32s([3, 1, w])
            .with_ptrs([parts]);
        let st = unsafe { bl_op(3, &mut r, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_val_launch_workers_try(
    ldr: *mut CParLeader,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([3, 5])
        .with_ptrs([ldr.cast()]);
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[2] };
    }
    st
}

pub unsafe fn sift_r3_val_worker_mq_attach_try(
    parts: *mut c_void,
    worker: c_int,
    seg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([3, 2, worker])
        .with_ptrs([parts, seg]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2] };
    }
    st
}

pub unsafe fn sift_r3_val_mq_detach(handle: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([4, 6]).with_ptrs([handle]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_cands_begin_try(
    _cx: *mut c_void,
    payload_kb: c_int,
    desc_out: *mut *mut c_void,
    rows_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([4, 0, payload_kb]);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *desc_out = r.p[1];
            *rows_out = r.p[2];
        }
    }
    st
}

pub unsafe fn sift_r3_val_cands_collect_try(
    ldr: *mut CParLeader,
    c: *mut CCandidateRows,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let nw = unsafe { sift_r3_par_pcxt_nworkers((*ldr).pcxt) };
        for w in 0..nw {
            let mut ar = SiftF2BlReq::default()
                .with_i32s([3, 3, w])
                .with_ptrs([ldr.cast()]);
            unsafe { bl_op_res(3, &mut ar)? };
            let h = ar.p[1];
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut rr = SiftF2BlReq::default().with_i32s([3, 4]).with_ptrs([h]);
                    unsafe { bl_op_res(3, &mut rr)? };
                    if rr.i32s[2] == 0 {
                        break;
                    }
                    let mut kr = SiftF2BlReq::default()
                        .with_i32s([2, 6])
                        .with_ptrs([c.cast()])
                        .with_i64s([rr.i64s[0]]);
                    unsafe { bl_op_res(3, &mut kr)? };
                }
                Ok(())
            })();
            unsafe { sift_r3_val_mq_detach(h) };
            loop_res?;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_val_cands_insert_end_try(
    ins: *mut c_void,
    snap: *mut c_void,
    c: *mut CCandidateRows,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut br = SiftF2BlReq::default()
            .with_i32s([4, 1])
            .with_ptrs([ins, c.cast()]);
        unsafe { bl_op_res(3, &mut br)? };
        let sl = br.p[2];
        let hsl = br.p[3];
        let ft = br.p[4];
        loop {
            let mut ieb = SiftErrBuf::zeroed();
            if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &ieb,
                ));
            }
            let mut sr = SiftF2BlReq::default().with_i32s([4, 2]).with_ptrs([
                ins,
                snap,
                c.cast(),
                sl,
                hsl,
                ft,
            ]);
            unsafe { bl_op_res(3, &mut sr)? };
            if sr.i32s[2] == 0 {
                break;
            }
        }
        let mut er = SiftF2BlReq::default()
            .with_i32s([4, 3])
            .with_ptrs([c.cast(), sl, hsl, ft]);
        unsafe { bl_op_res(3, &mut er)? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_val_ins_begin_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    state: *mut CValidateIndexState,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl_pg::bl_req(4, 4, heap, index);
    r.p[2] = info;
    r.p[3] = state.cast();
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[4] };
    }
    st
}

pub unsafe fn sift_r3_val_ins_end(ins: *mut c_void, info: *mut c_void) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 7])
        .with_ptrs([ins, info]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_progress_start_try(
    index: *mut c_void,
    selected: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 5])
        .with_ptrs([index])
        .with_u32s([selected]);
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_progress_finish_try(completed: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 6])
        .with_u32s([completed]);
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_snapshot_usage(buf_out: *mut u8, wal_out: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 8])
        .with_ptrs([buf_out.cast(), wal_out.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_val_log_done(
    heap: *mut c_void,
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
    let plan = unsafe { &*plan_ptr };
    let state = unsafe { &*state_ptr };
    let mut cur_buf = [0u8; 256];
    let mut cur_wal = [0u8; 64];
    unsafe { sift_r3_val_snapshot_usage(cur_buf.as_mut_ptr(), cur_wal.as_mut_ptr()) };
    let log_s = |s: String| {
        if let Ok(cs) = CString::new(s) {
            let mut r = SiftF2BlReq::default()
                .with_i32s([4, 9])
                .with_ptrs([cs.as_ptr().cast_mut().cast()]);
            unsafe { bl_fast(1, &mut r) };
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
