//! Flat `sift_f2cv_pg_op` C-leaf wrappers for Compact, Xform, and Vacuum,
//! collapsing ~58 individual C functions in `f2_store_tier_pg_b.c` into one
//! flat `SIFT_HOST_TRY`-guarded dispatcher.

#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::compact::exec::CSiftCompactResult;

pub(crate) use super::f2cv_vac_op::*;

#[cfg(feature = "testing")]
thread_local! {
    pub(crate) static CLAIM_ROUTE_VISITS: Cell<u64> = const { Cell::new(u64::MAX) };
}

/// Unified parameter block for `sift_f2cv_pg_op` (`f2_store_tier_pg_b.c`).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CF2CvOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub i0: i64,
    pub i1: i64,
    pub d0: f64,
    pub n0: c_int,
    pub n1: c_int,
    pub n2: c_int,
    pub n3: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub _pad: u8,
}

impl Default for CF2CvOp {
    fn default() -> Self {
        // SAFETY: all-zero POD.
        unsafe { zeroed() }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_f2cv_pg_op(op: c_int, a: *mut CF2CvOp, err: *mut SiftErrBuf) -> SiftStatus;
    fn LockPage(rel: *mut c_void, blkno: u32, lockmode: c_int);

    fn WaitForParallelWorkersToAttach(pcxt: *mut c_void);
}

#[allow(non_snake_case)]
#[inline]
unsafe fn ConditionalLockPage(rel: *mut c_void, blkno: u32, lockmode: c_int) -> bool {
    unsafe { crate::pg::externs::ConditionalLockPage(rel, blkno, lockmode) }
}

#[allow(non_snake_case)]
#[inline]
unsafe fn UnlockPage(rel: *mut c_void, blkno: u32, lockmode: c_int) {
    unsafe { crate::pg::externs::UnlockPage(rel, blkno, lockmode) };
}

#[inline]
pub(super) unsafe fn cv_op(op: c_int, a: &mut CF2CvOp) -> SiftStatus {
    // SAFETY: throwing ops run inside an enclosing `pg_try` (`sift_f2c_call_try`);
    // passing `null` preserves PG error propagation to that `SIFT_HOST_TRY` frame.
    unsafe { sift_f2cv_pg_op(op, a, ptr::null_mut()) }
}

pub(crate) unsafe fn sift_f2c_page_lock(rel: *mut c_void, blkno: u32, nowait: bool) -> bool {
    use crate::f2::consts::EXCLUSIVE_LOCK;
    if nowait {
        unsafe { ConditionalLockPage(rel, blkno, EXCLUSIVE_LOCK) }
    } else {
        unsafe { LockPage(rel, blkno, EXCLUSIVE_LOCK) };
        true
    }
}

pub(crate) unsafe fn sift_f2c_page_unlock(rel: *mut c_void, blkno: u32) {
    use crate::f2::consts::EXCLUSIVE_LOCK;
    unsafe { UnlockPage(rel, blkno, EXCLUSIVE_LOCK) };
}

#[inline]
unsafe fn scalar_i64(which: c_int) -> i64 {
    let mut a = CF2CvOp {
        n0: which,
        ..Default::default()
    };
    unsafe { cv_op(2, &mut a) };
    a.i0
}

pub(crate) unsafe fn sift_f2c_holdoff_count() -> u32 {
    unsafe { scalar_i64(0) as u32 }
}

pub(crate) unsafe fn sift_r3_temp_file_limit() -> c_int {
    unsafe { scalar_i64(1) as c_int }
}

pub(crate) unsafe fn sift_f2c_adopt_limit() -> c_int {
    unsafe { scalar_i64(2) as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_limit_eff(which: c_int) -> i64 {
    if (0..=3).contains(&which) {
        unsafe { scalar_i64(3 + which) }
    } else {
        -1
    }
}

pub(crate) unsafe fn sift_f2c_rowbuf_caps(rows_out: *mut c_int, elems_out: *mut u32) {
    let mut a = CF2CvOp {
        n0: 7,
        ..Default::default()
    };
    unsafe {
        cv_op(2, &mut a);
        *rows_out = a.n1;
        *elems_out = a.u0 as u32;
    }
}

pub(crate) unsafe fn sift_f2v_now_us() -> i64 {
    unsafe { scalar_i64(8) }
}

pub(crate) unsafe fn sift_f2v_naptime_ms() -> c_int {
    unsafe { scalar_i64(9) as c_int }
}

pub(crate) unsafe fn sift_f2v_top_xid() -> u32 {
    unsafe { scalar_i64(10) as u32 }
}

pub(crate) unsafe fn sift_f2v_is_autovac() -> bool {
    unsafe { scalar_i64(11) != 0 }
}

pub(crate) unsafe fn sift_f2c_err_is_space() -> bool {
    unsafe { scalar_i64(12) != 0 }
}

pub(crate) unsafe fn sift_f2v_l0_max_limit() -> u32 {
    unsafe { scalar_i64(5) as u32 }
}

pub(crate) unsafe fn sift_f2c_interrupts_hold(hold: bool) {
    let mut a = CF2CvOp {
        b0: hold,
        ..Default::default()
    };
    unsafe { cv_op(3, &mut a) };
}

pub(crate) unsafe fn sift_f2c_gate(which: c_int, rel: *mut c_void, flag: bool) {
    let mut a = CF2CvOp {
        p0: rel,
        n0: which,
        b0: flag,
        ..Default::default()
    };
    unsafe { cv_op(4, &mut a) };
}

pub(crate) unsafe fn sift_f2c_bridge_slot_push(list: *mut c_void, slot: c_int) -> *mut c_void {
    let mut a = CF2CvOp {
        p0: list,
        n0: slot,
        n1: 0,
        ..Default::default()
    };
    unsafe { cv_op(5, &mut a) };
    a.p0
}

pub(crate) unsafe fn sift_f2c_bridge_slots_finish(list: *mut c_void, committed: bool) {
    let mut a = CF2CvOp {
        p0: list,
        n1: 1,
        b0: committed,
        ..Default::default()
    };
    unsafe { cv_op(5, &mut a) };
}

pub(crate) unsafe fn sift_f2c_compact_note(
    res: *const CSiftCompactResult,
    is_join: bool,
    done: bool,
) {
    let mut a = CF2CvOp {
        p0: res.cast_mut().cast(),
        b0: is_join,
        b1: done,
        ..Default::default()
    };
    unsafe { cv_op(6, &mut a) };
}

#[inline]
unsafe fn rel_info_op(rel: *mut c_void) -> CF2CvOp {
    let mut a = CF2CvOp {
        p0: rel,
        n0: 0,
        ..Default::default()
    };
    unsafe { cv_op(7, &mut a) };
    a
}

pub(crate) unsafe fn sift_f2c_rel_is_table(rel: *mut c_void) -> bool {
    unsafe { rel_info_op(rel).b0 }
}

pub(crate) unsafe fn sift_f2c_mem_cx_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize {
    let mut a = CF2CvOp {
        p0: cx.cast(),
        n0: 1,
        b0: recurse,
        ..Default::default()
    };
    unsafe { cv_op(7, &mut a) };
    a.u0 as usize
}

pub(crate) unsafe fn sift_f2c_mem_budget(mem: *const c_void) -> usize {
    let mut a = CF2CvOp {
        p0: mem.cast_mut(),
        n0: 2,
        ..Default::default()
    };
    unsafe { cv_op(7, &mut a) };
    a.u0 as usize
}

pub(crate) unsafe fn sift_xform_pg_rel_id(rel: *mut c_void) -> u32 {
    unsafe { rel_info_op(rel).u0 as u32 }
}

pub(crate) unsafe fn sift_f2v_rel_id(rel: *mut c_void) -> u32 {
    unsafe { sift_xform_pg_rel_id(rel) }
}

pub(crate) unsafe fn sift_f2v_rel_is_index(rel: *mut c_void) -> bool {
    !unsafe { sift_f2c_rel_is_table(rel) }
}

pub(crate) unsafe fn sift_f2v_rel_indisvalid(rel: *mut c_void) -> bool {
    unsafe { rel_info_op(rel).b1 }
}

pub(crate) unsafe fn sift_f2v_drop_vm_note_eligible(rel: *mut c_void) -> bool {
    unsafe { rel_info_op(rel).b2 }
}

pub(crate) unsafe fn sift_f2v_keeps_dead(rel: *mut c_void) -> bool {
    let a = unsafe { rel_info_op(rel) };
    a.b0 && a.n1 != 0
}

pub(crate) unsafe fn sift_f2v_tail_tier(rel: *mut c_void) -> c_int {
    let mut a = CF2CvOp {
        p0: rel,
        n0: 7,
        ..Default::default()
    };
    unsafe { cv_op(7, &mut a) };
    a.n1
}

pub(crate) unsafe fn sift_f2v_my_db_rel(rel: *mut c_void, db_out: *mut u32, rel_out: *mut u32) {
    let a = unsafe { rel_info_op(rel) };
    unsafe {
        *db_out = a.u1 as u32;
        *rel_out = a.u0 as u32;
    }
}

#[inline]
unsafe fn par_env_raw(rel: *mut c_void) -> CF2CvOp {
    let mut a = CF2CvOp {
        p0: rel,
        ..Default::default()
    };
    unsafe { cv_op(8, &mut a) };
    a
}

pub(crate) unsafe fn sift_f2c_par_env(
    rel: *mut c_void,
    w: *mut c_int,
    mm: *mut c_int,
    mp: *mut c_int,
    blk: *mut bool,
    rid: *mut u32,
) {
    let a = unsafe { par_env_raw(rel) };
    unsafe {
        *w = a.n0;
        *mm = a.n2;
        *mp = a.n3;
        *blk = a.b0 || a.b1 || a.b2;
        *rid = a.u0 as u32;
    }
}

pub(crate) unsafe fn sift_f2v_par_env(
    rel: *mut c_void,
    mm: *mut c_int,
    mp: *mut c_int,
    blk: *mut bool,
    is_idx: *mut bool,
    rid: *mut u32,
) {
    let a = unsafe { par_env_raw(rel) };
    unsafe {
        *mm = a.n2;
        *mp = a.n3;
        *blk = a.b1 || a.b2;
        *is_idx = (a.i0 & 2) != 0;
        *rid = a.u0 as u32;
    }
}

pub(crate) unsafe fn sift_f2v_sweep_env(
    rel: *mut c_void,
    pw: *mut bool,
    ip: *mut bool,
    lb: *mut bool,
    vw: *mut c_int,
    pwk: *mut c_int,
    mw: *mut c_int,
) {
    let a = unsafe { par_env_raw(rel) };
    unsafe {
        *pw = (a.i0 & 1) != 0;
        *ip = a.b1;
        *lb = a.b2;
        *vw = a.n1;
        *pwk = a.n3;
        *mw = a.n2;
    }
}

pub(crate) unsafe fn sift_f2c_par_fileset_init(fs: *mut c_void, pcxt: *mut c_void) {
    let mut a = CF2CvOp {
        p0: fs,
        p1: pcxt,
        n0: 0,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
}

pub(crate) unsafe fn sift_f2c_par_wait_attach(pcxt: *mut c_void) {
    unsafe { WaitForParallelWorkersToAttach(pcxt) };
}

pub(crate) unsafe fn sift_f2c_par_finish_workers(pcxt: *mut c_void, cx: *mut HostMemCtx) -> bool {
    let mut a = CF2CvOp {
        p0: pcxt,
        p1: cx.cast(),
        n0: 2,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
    a.b0
}

pub(crate) unsafe fn sift_f2c_par_write_wide(
    fs: *mut c_void,
    share: u32,
    ext: *const CExtent,
    n: c_int,
) {
    let mut a = CF2CvOp {
        p0: fs,
        p1: ext.cast_mut().cast(),
        u0: u64::from(share),
        n0: 3,
        n1: n,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
}

pub(crate) unsafe fn sift_f2c_par_read_wide(
    fs: *mut c_void,
    share: u32,
    n: u32,
    dst: *mut CExtent,
) {
    let mut a = CF2CvOp {
        p0: fs,
        p1: dst.cast(),
        u0: u64::from(share),
        u1: u64::from(n),
        n0: 4,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
}

pub(crate) unsafe fn sift_f2c_par_dsm_fail(tag: *const c_char) {
    let mut a = CF2CvOp {
        p0: tag.cast_mut().cast(),
        n0: 5,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
}

pub(crate) unsafe fn sift_f2v_par_leader_ptrs(
    ldr: *mut c_void,
    sh: *mut *mut c_void,
    pt: *mut *mut c_void,
) {
    let mut a = CF2CvOp {
        p0: ldr,
        n0: 6,
        ..Default::default()
    };
    unsafe {
        cv_op(9, &mut a);
        *sh = a.p1;
        *pt = a.p2;
    }
}

pub(crate) unsafe fn sift_f2v_par_queue_init<Q>(
    q: *mut Q,
    is_index: bool,
    relid: u32,
    slice_kb: c_int,
) {
    let mut a = CF2CvOp {
        p0: q.cast(),
        b0: is_index,
        u0: u64::from(relid),
        n0: 7,
        n1: slice_kb,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
}

pub(crate) unsafe fn sift_f2v_par_drain_begin<Q>(
    rel: *mut c_void,
    mode: c_int,
    q: *mut Q,
    prev: *mut *mut c_void,
) {
    let mut a = CF2CvOp {
        p0: rel,
        p1: q.cast(),
        n0: 8,
        n1: mode,
        ..Default::default()
    };
    unsafe {
        cv_op(9, &mut a);
        *prev = a.p2;
    }
}

pub(crate) unsafe fn sift_f2v_par_drain_end(rel: *mut c_void, mode: c_int, prev: *mut c_void) {
    let mut a = CF2CvOp {
        p0: rel,
        p1: prev,
        n0: 9,
        n1: mode,
        ..Default::default()
    };
    unsafe { cv_op(9, &mut a) };
}

pub(crate) unsafe fn sift_f2c_derived_part_preagg_off<T>(part: *const T) -> u64 {
    let mut a = CF2CvOp {
        p0: part.cast_mut().cast(),
        n0: 0,
        ..Default::default()
    };
    unsafe { cv_op(10, &mut a) };
    a.u0
}

pub(crate) unsafe fn sift_f2c_derived_view_nout(view: *const c_void) -> u16 {
    let mut a = CF2CvOp {
        p0: view.cast_mut(),
        n0: 1,
        ..Default::default()
    };
    unsafe { cv_op(10, &mut a) };
    a.u0 as u16
}

pub(crate) unsafe fn sift_f2c_derived_cubes_fields(
    cubes: *const c_void,
    c: *mut *const c_void,
    sk: *mut *const c_void,
    nc: *mut c_int,
) {
    let mut a = CF2CvOp {
        p0: cubes.cast_mut(),
        n0: 2,
        ..Default::default()
    };
    unsafe {
        cv_op(10, &mut a);
        *c = a.p1;
        *sk = a.p2;
        *nc = a.n1;
    }
}

pub(crate) unsafe fn sift_f2c_hyb_derived_preagg(part: *const c_void) -> *mut c_void {
    let mut a = CF2CvOp {
        p0: part.cast_mut(),
        n0: 3,
        ..Default::default()
    };
    unsafe { cv_op(10, &mut a) };
    a.p1
}
