//! Unified PG leaf bridge for `src/host_pg/f2_del_uniq_pg.c` and shared
//! non-throwing Rust helpers for `delvec_ffi`, `del_ops_ffi`, and `uniq_ffi`.
use core::ffi::{c_int, c_void};
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::manifest::mf_rt_read::find_key_ver_inner;
use crate::f2::manifest::mf_rt_tail::part_tail_read_inner;

/// Unified request struct matching `SiftF2DuReq` in `src/host_pg/f2_del_uniq_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct SiftF2DuReq {
    pub u64s: [u64; 6],
    pub i64s: [i64; 2],
    pub p: [*mut c_void; 8],
    pub u32s: [u32; 8],
    pub i32s: [i32; 8],
}

crate::frame_fields!(
    SiftF2DuReq,
    with_u64s => u64s: u64,
    with_u32s => u32s: u32,
    with_i32s => i32s: i32,
);

unsafe extern "C" {
    pub(crate) fn sift_pg_f2_du_fast_pg(op: u32, r: *mut SiftF2DuReq);
    pub(crate) fn sift_pg_f2_du_fast_sift(op: u32, r: *mut SiftF2DuReq);
    pub(crate) fn sift_pg_f2_du_op_vis(r: *mut SiftF2DuReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_du_op_del1(r: *mut SiftF2DuReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_du_op_del2(r: *mut SiftF2DuReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_pg_f2_du_op_uniq(
        op: u32,
        r: *mut SiftF2DuReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline(always)]
pub(crate) unsafe fn du_fast(op: u32, r: &mut SiftF2DuReq) {
    let is_sift = match op {
        1 => matches!(r.i32s[0], 4 | 5),
        2 => true,
        4 => matches!(r.i32s[0], 3 | 4 | 5 | 7),
        _ => false,
    };
    if is_sift {
        unsafe { sift_pg_f2_du_fast_sift(op, r) };
    } else {
        unsafe { sift_pg_f2_du_fast_pg(op, r) };
    }
}

#[inline]
pub(crate) fn du_req(k: i32, s: i32, p0: *mut c_void, p1: *mut c_void) -> SiftF2DuReq {
    SiftF2DuReq::default().with_i32s([k, s]).ptrs((p0, p1))
}

#[inline(always)]
pub(crate) unsafe fn du_op(op: u32, r: &mut SiftF2DuReq, err: *mut SiftErrBuf) -> SiftStatus {
    match op {
        1 => match r.i32s[0] {
            0 | 1 | 5 | 6 | 13 => unsafe { sift_pg_f2_du_op_vis(r, err) },
            _ => unsafe { sift_pg_f2_du_op_del1(r, err) },
        },
        2 => unsafe { sift_pg_f2_du_op_del2(r, err) },
        _ => unsafe { sift_pg_f2_du_op_uniq(op, r, err) },
    }
}

#[inline(always)]
pub(crate) unsafe fn du_op_res(op: u32, r: &mut SiftF2DuReq) -> Result<(), SiftError> {
    // SAFETY: The host call catches PostgreSQL errors and writes to the supplied buffer.
    unsafe { host_result!(du_op(op, r)) }
}

#[inline]
pub(crate) unsafe fn res_to_status<T>(
    res: Result<T, SiftError>,
    err: *mut SiftErrBuf,
) -> (Option<T>, SiftStatus) {
    match res {
        Ok(v) => (Some(v), SiftStatus::Ok),
        Err(e) => {
            if let Some(eb) = unsafe { err.as_mut() } {
                e.write_to_buf(eb);
            }
            (None, e.status())
        }
    }
}

#[inline]
pub(crate) unsafe fn unit_to_status(
    res: Result<(), SiftError>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { res_to_status(res, err).1 }
}

/// Non-throwing Rust wrapper around `find_key_ver_inner` + `part_id` match.
pub(crate) unsafe fn mf_find_entry_inner(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> Result<(bool, u64, sift_f2_manifest::wire::SiftPartitionEntry), SiftError> {
    let key = if key_lo.is_null() {
        None
    } else {
        Some(unsafe { &*key_lo.cast::<[u8; 40]>() })
    };
    let (ver, entry) = find_key_ver_inner(rel, key, false)?;
    Ok((entry.part_id == part_id, ver, entry))
}

/// Non-throwing Rust wrapper around `part_tail_read_inner`.
pub(crate) unsafe fn mf_part_tail_read_res(
    rel: *mut HostRel,
    entry: *const u8,
    tv: *mut u8,
) -> Result<(), SiftError> {
    let ent = unsafe { &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>() };
    let view = unsafe { &mut *tv.cast::<crate::f2::manifest::common::CSiftPartTailView>() };
    part_tail_read_inner(rel, ent, view)
}

/// Non-throwing Rust wrapper around `sift_r3_l0_part_lock_acquire` (`SIFT_PART_CHANGE`, `ExclusiveLock`).
pub(crate) unsafe fn part_change_lock_res(
    rel: *mut HostRel,
    part_id: u64,
) -> Result<(), SiftError> {
    let mut ok = false;
    unsafe {
        sift_pg_base::host_result!(crate::host::sift_rs_r3_part_lock_acquire(
            rel,
            part_id as u32,
            20986,
            7,
            false,
            &mut ok
        ))
    }
}

/// Non-throwing Rust wrapper around `sift_part_lock_release` (`SIFT_PART_CHANGE`, `ExclusiveLock`).
pub(crate) unsafe fn part_change_unlock(rel: *mut HostRel, part_id: u64) {
    unsafe {
        crate::host::sift_part_lock_release(rel, part_id as u32, 20986, 7);
    }
}

/// Non-throwing Rust helper to check `sift_maint_step_can_write_est`.
pub(crate) unsafe fn maint_step_can_write_est(budget: u64, bytes: u64, force_one: bool) -> bool {
    let mut r = SiftF2DuReq::default()
        .with_i32s([4, i32::from(force_one)])
        .with_u64s([budget, bytes]);
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

/// Non-throwing Rust helper to allocate a PG `MemoryContext` via `AllocSetContextCreate(..., SMALL)`.
pub(crate) unsafe fn alloc_small_cx(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF2DuReq::default().with_i32s([13]).p(0, parent);
    r.p[2] = name.cast_mut().cast();
    unsafe { du_op_res(1, &mut r)? };
    Ok(r.p[1])
}

/// Resets a PG `MemoryContext` (`MemoryContextReset`).
pub(crate) unsafe fn reset_mcxt(cx: *mut sift_abi::HostMemCtx) {
    let mut r = SiftF2DuReq::default().with_i32s([0]).p(0, cx);
    unsafe { du_fast(4, &mut r) };
}

/// Calls `UnlockReleaseBuffer(buf)`.
pub(crate) unsafe fn unlock_release_buf(buf: c_int) {
    let mut r = SiftF2DuReq::default().with_i32s([1, buf]);
    unsafe { du_fast(4, &mut r) };
}

/// Returns `(BufferGetPage(buf), BufferGetBlockNumber(buf))`.
pub(crate) unsafe fn buf_page_and_blk(buf: c_int) -> (*mut u8, u32) {
    let mut r = SiftF2DuReq::default().with_i32s([2, buf]);
    unsafe { du_fast(4, &mut r) };
    (r.p[0].cast(), r.u32s[0])
}
