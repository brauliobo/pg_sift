//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::ffi::CString;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::f2d_storage_ffi::stor_pg::{SiftF2StorReq, st_op_res};
use crate::r3_f2_gp_ffi::bl_pg::{SiftF2BlReq, bl_fast, bl_op, bl_op_res, bl_phase_visit};
use crate::r3_f2_gp_ffi::build_ffi::par::{CParLeader, CParMember, CParWorker};
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::CF2Stage;
use crate::r3_f2_gp_ffi::build_ffi::validate::{
    CBuildSnapshot, CCandidateRows, CValidateIndexState, CValidationPlan,
};
use crate::r3_f2_gp_ffi::build_ffi::{CBuildRange, CBuildRangeOut};
use crate::r3_f2_gp_ffi::du_pg::unit_to_status;

const VALIDATE_BLOCKS_PER_WORD: u32 = 64;
const VALIDATE_QUEUE_BYTES: c_int = 16 * 1024;
const VALIDATE_STORE_KB: c_int = 256;
const SIFT_VALIDATION_VM_FLAG: u32 = 1 << 0; // VISIBILITYMAP_ALL_VISIBLE

use super::pg_par::sift_r3_par_pcxt_nworkers;
/* ---- `build_ffi/validate.rs` hooks ---- */

pub unsafe fn sift_r3_val_concurrent_scan_try(
    heap: *mut c_void,
    index: *mut c_void,
    scan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 0;
    r.p[0] = heap;
    r.p[1] = index;
    r.p[2] = scan;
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
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 1;
    r.p[0] = scan;
    r.p[1] = ctx;
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2].cast() };
    }
    st
}

pub unsafe fn sift_r3_val_heap_blocks(heap: *mut c_void) -> u64 {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    r.p[0] = heap;
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0]
}

pub unsafe fn sift_r3_val_cv_init(cv: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 3;
    r.p[0] = cv.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_cv_sleep_try(cv: *mut u8, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 3;
    r.p[0] = cv.cast();
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_cv_broadcast(cv: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 4;
    r.p[0] = cv.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_open_temp_try(out_fd: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 0;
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
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 1;
    r.i32s[2] = fd;
    r.p[0] = buf.cast_mut();
    r.u64s[0] = bytes as u64;
    r.i64s[0] = off;
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_file_read_try(
    fd: c_int,
    buf: *mut c_void,
    bytes: usize,
    off: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 2;
    r.i32s[2] = fd;
    r.p[0] = buf;
    r.u64s[0] = bytes as u64;
    r.i64s[0] = off;
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_file_close(fd: c_int) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    r.i32s[2] = fd;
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
                let mut vr = SiftF2StorReq::default();
                vr.i32s[0] = 2;
                vr.i32s[1] = vm;
                vr.u32s[0] = (base + u64::from(bit)) as u32;
                vr.p[0] = heap;
                unsafe { st_op_res(6, &mut vr)? };
                vm = vr.i32s[1];
                if (vr.u32s[1] & SIFT_VALIDATION_VM_FLAG) == 0 {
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
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 2;
    r.i32s[2] = vm_buf;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_scan_ctx_begin_try(
    heap: *mut c_void,
    snap: *mut c_void,
    slot_out: *mut *mut c_void,
    moves_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 0, heap, snap);
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*slot_out, *moves_out) = (r.p[2], r.p[3]);
        }
    }
    st
}

pub unsafe fn sift_r3_val_scan_ctx_end(slot: *mut c_void, moves: *mut c_void, scan: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 3;
    r.p[0] = slot;
    r.p[1] = moves;
    r.p[2] = scan;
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
        let mut br = SiftF2BlReq::default();
        br.i32s[0] = 2;
        br.i32s[1] = 1;
        br.p[0] = heap;
        br.p[1] = snap;
        br.p[2] = unsafe { *scan_io };
        br.u32s[0] = lo_blk;
        br.u32s[1] = hi_blk;
        unsafe { bl_op_res(3, &mut br)? };
        let scan = br.p[2];
        unsafe { *scan_io = scan };
        let mut roots = [0u16; 292];
        let mut rblk = INVALID_BLOCK_NUMBER;
        loop {
            let mut nr = SiftF2BlReq::default();
            nr.i32s[0] = 2;
            nr.i32s[1] = 2;
            nr.p[0] = scan;
            nr.p[1] = slot;
            nr.p[2] = build_snap;
            nr.p[3] = roots.as_mut_ptr().cast();
            nr.u32s[0] = rblk;
            unsafe { bl_op_res(3, &mut nr)? };
            if nr.i32s[2] == 0 {
                break;
            }
            rblk = nr.u32s[0];
            let mut ieb = SiftErrBuf::zeroed();
            if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(crate::r3_f2_gp_ffi::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &ieb,
                ));
            }
            unsafe { *scanned += 1 };
            if nr.i32s[3] == 0 {
                continue;
            }
            let root_tid = nr.u64s[0];
            let mut hr = SiftF2BlReq::default();
            hr.i32s[0] = 2;
            hr.i32s[1] = 4;
            hr.p[0] = index;
            hr.p[1] = moves;
            hr.u64s[0] = root_tid;
            unsafe { bl_op_res(3, &mut hr)? };
            if hr.i32s[2] != 0 {
                continue;
            }
            if mode == 0 {
                let mut ir = SiftF2BlReq::default();
                ir.i32s[0] = 2;
                ir.i32s[1] = 3;
                ir.p[0] = arg;
                ir.p[1] = nr.p[4];
                ir.u64s[0] = root_tid;
                unsafe { bl_op_res(3, &mut ir)? };
            } else if mode == 1 {
                let mut sr = SiftF2BlReq::default();
                sr.i32s[0] = 2;
                sr.i32s[1] = 5;
                sr.p[0] = arg;
                sr.i64s[0] = root_tid as i64;
                unsafe { bl_op_res(3, &mut sr)? };
                if sr.i32s[2] == 0 {
                    unsafe { *cont_out = false };
                    break;
                }
            } else {
                let mut kr = SiftF2BlReq::default();
                kr.i32s[0] = 2;
                kr.i32s[1] = 6;
                kr.p[0] = arg;
                kr.i64s[0] = root_tid as i64;
                unsafe { bl_op_res(3, &mut kr)? };
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_val_progress_incr_blocks(progress: u32) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 5;
    r.u32s[0] = progress;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_restore_snap_try(
    raw: *const u8,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 2;
    r.p[0] = raw.cast_mut().cast();
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

pub unsafe fn sift_r3_val_est_snap_space(snap: *mut c_void) -> usize {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 4;
    r.p[0] = snap;
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

pub unsafe fn sift_r3_val_workers_try(
    heap: *mut c_void,
    selected: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 0;
    r.p[0] = heap;
    r.u32s[0] = selected;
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
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 5;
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
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(3, 1, ldr.cast(), snap);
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
        let mut r = SiftF2BlReq::default();
        r.i32s[0] = 3;
        r.i32s[1] = 1;
        r.i32s[2] = w;
        r.p[0] = parts;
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
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 5;
    r.p[0] = ldr.cast();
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
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 2;
    r.i32s[2] = worker;
    r.p[0] = parts;
    r.p[1] = seg;
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2] };
    }
    st
}

pub unsafe fn sift_r3_val_mq_detach(handle: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 6;
    r.p[0] = handle;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_cands_begin_try(
    _cx: *mut c_void,
    payload_kb: c_int,
    desc_out: *mut *mut c_void,
    rows_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    r.i32s[2] = payload_kb;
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
            let mut ar = SiftF2BlReq::default();
            ar.i32s[0] = 3;
            ar.i32s[1] = 3;
            ar.i32s[2] = w;
            ar.p[0] = ldr.cast();
            unsafe { bl_op_res(3, &mut ar)? };
            let h = ar.p[1];
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut rr = SiftF2BlReq::default();
                    rr.i32s[0] = 3;
                    rr.i32s[1] = 4;
                    rr.p[0] = h;
                    unsafe { bl_op_res(3, &mut rr)? };
                    if rr.i32s[2] == 0 {
                        break;
                    }
                    let mut kr = SiftF2BlReq::default();
                    kr.i32s[0] = 2;
                    kr.i32s[1] = 6;
                    kr.p[0] = c.cast();
                    kr.i64s[0] = rr.i64s[0];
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
        let mut br = SiftF2BlReq::default();
        br.i32s[0] = 4;
        br.i32s[1] = 1;
        br.p[0] = ins;
        br.p[1] = c.cast();
        unsafe { bl_op_res(3, &mut br)? };
        let sl = br.p[2];
        let hsl = br.p[3];
        let ft = br.p[4];
        loop {
            let mut ieb = SiftErrBuf::zeroed();
            if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(crate::r3_f2_gp_ffi::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &ieb,
                ));
            }
            let mut sr = SiftF2BlReq::default();
            sr.i32s[0] = 4;
            sr.i32s[1] = 2;
            sr.p[0] = ins;
            sr.p[1] = snap;
            sr.p[2] = c.cast();
            sr.p[3] = sl;
            sr.p[4] = hsl;
            sr.p[5] = ft;
            unsafe { bl_op_res(3, &mut sr)? };
            if sr.i32s[2] == 0 {
                break;
            }
        }
        let mut er = SiftF2BlReq::default();
        er.i32s[0] = 4;
        er.i32s[1] = 3;
        er.p[0] = c.cast();
        er.p[1] = sl;
        er.p[2] = hsl;
        er.p[3] = ft;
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
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(4, 4, heap, index);
    r.p[2] = info;
    r.p[3] = state.cast();
    let st = unsafe { bl_op(3, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[4] };
    }
    st
}

pub unsafe fn sift_r3_val_ins_end(ins: *mut c_void, info: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 7;
    r.p[0] = ins;
    r.p[1] = info;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_val_progress_start_try(
    index: *mut c_void,
    selected: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 5;
    r.p[0] = index;
    r.u32s[0] = selected;
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_progress_finish_try(completed: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 6;
    r.u32s[0] = completed;
    unsafe { bl_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_val_snapshot_usage(buf_out: *mut u8, wal_out: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 8;
    r.p[0] = buf_out.cast();
    r.p[1] = wal_out.cast();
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
            let mut r = SiftF2BlReq::default();
            r.i32s[0] = 4;
            r.i32s[1] = 9;
            r.p[0] = cs.as_ptr().cast_mut().cast();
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
        workers * VALIDATE_QUEUE_BYTES,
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
