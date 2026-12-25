//! Unified PG leaf bridge for `src/host_pg/f2_del_uniq_pg.c` and shared
//! non-throwing Rust helpers for `delvec_ffi`, `del_ops_ffi`, and `uniq_ffi`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::mf_rt_read::find_key_ver_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::guard::host_try;

/// Unified request struct matching `SiftF2DuReq` in `src/host_pg/f2_del_uniq_pg.c`.
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct SiftF2DuReq {
    pub u64s: [u64; 6],
    pub i64s: [i64; 2],
    pub p: [*mut c_void; 8],
    pub u32s: [u32; 8],
    pub i32s: [i32; 8],
}

impl Default for SiftF2DuReq {
    #[inline]
    fn default() -> Self {
        Self {
            u64s: [0; 6],
            i64s: [0; 2],
            p: [ptr::null_mut(); 8],
            u32s: [0; 8],
            i32s: [0; 8],
        }
    }
}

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
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = k;
    r.i32s[1] = s;
    r.p[0] = p0;
    r.p[1] = p1;
    r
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
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { du_op(op, r, &mut eb) };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(crate::r3_f2_gp_ffi::err_from_buf(st, &eb))
    }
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
    rel: *mut c_void,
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
    rel: *mut c_void,
    entry: *const u8,
    tv: *mut u8,
) -> Result<(), SiftError> {
    let ent = unsafe { &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>() };
    let view = unsafe { &mut *tv.cast::<crate::f2_fsm_manifest_ffi::CSiftPartTailView>() };
    part_tail_read_inner(rel, ent, view)
}

/// Non-throwing Rust wrapper around `sift_r3_l0_part_lock_acquire` (`SIFT_PART_CHANGE`, `ExclusiveLock`).
pub(crate) unsafe fn part_change_lock_res(rel: *mut c_void, part_id: u64) -> Result<(), SiftError> {
    let mut ok = false;
    host_try(|eb| unsafe {
        crate::r3_core_ffi::part_lock::sift_rs_r3_part_lock_acquire(
            rel,
            part_id as u32,
            20986,
            7,
            false,
            &mut ok,
            eb,
        )
    })
}

/// Non-throwing Rust wrapper around `sift_part_lock_release` (`SIFT_PART_CHANGE`, `ExclusiveLock`).
pub(crate) unsafe fn part_change_unlock(rel: *mut c_void, part_id: u64) {
    unsafe {
        crate::r3_core_ffi::part_lock::sift_part_lock_release(rel, part_id as u32, 20986, 7);
    }
}

/// Non-throwing Rust helper to check `sift_maint_step_can_write_est`.
pub(crate) unsafe fn maint_step_can_write_est(budget: u64, bytes: u64, force_one: bool) -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = i32::from(force_one);
    r.u64s[0] = budget;
    r.u64s[1] = bytes;
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

/// Non-throwing Rust helper to allocate a PG `MemoryContext` via `AllocSetContextCreate(..., SMALL)`.
pub(crate) unsafe fn alloc_small_cx(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 13;
    r.p[0] = parent;
    r.p[2] = name.cast_mut().cast();
    unsafe { du_op_res(1, &mut r)? };
    Ok(r.p[1])
}

/// Resets a PG `MemoryContext` (`MemoryContextReset`).
pub(crate) unsafe fn reset_mcxt(cx: *mut c_void) {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 0;
    r.p[0] = cx;
    unsafe { du_fast(4, &mut r) };
}

/// Calls `UnlockReleaseBuffer(buf)`.
pub(crate) unsafe fn unlock_release_buf(buf: c_int) {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = buf;
    unsafe { du_fast(4, &mut r) };
}

/// Returns `(BufferGetPage(buf), BufferGetBlockNumber(buf))`.
pub(crate) unsafe fn buf_page_and_blk(buf: c_int) -> (*mut u8, u32) {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = buf;
    unsafe { du_fast(4, &mut r) };
    (r.p[0].cast(), r.u32s[0])
}
