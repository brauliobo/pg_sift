//! Shared thin C-leaf bridge for `src/host_pg/f2_build_l0_pg.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::l0::ops::{
    CXlL0Append, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_PT_L0_SLAB,
    SIZEOF_L0_SLAB_HDR,
};
use crate::f2::storage::part::base::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_init_part,
    sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftF2BlReq {
    pub u64s: [u64; 6],
    pub i64s: [i64; 2],
    pub f64s: [f64; 2],
    pub p: [*mut c_void; 10],
    pub u32s: [u32; 8],
    pub i32s: [i32; 8],
}

crate::frame_fields!(
    SiftF2BlReq,
    with_u64s => u64s: u64,
    with_i64s => i64s: i64,
    with_u32s => u32s: u32,
    with_i32s => i32s: i32,
);

unsafe extern "C" {
    pub fn sift_pg_f2_bl_fast1(r: *mut SiftF2BlReq);
    pub fn sift_pg_f2_bl_fast2(r: *mut SiftF2BlReq);
    pub fn sift_pg_f2_bl_op1(r: *mut SiftF2BlReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2_bl_op2(r: *mut SiftF2BlReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2_bl_op3(r: *mut SiftF2BlReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2_bl_op4(r: *mut SiftF2BlReq, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2_bl_op5(r: *mut SiftF2BlReq, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline(always)]
pub unsafe fn bl_fast(op: u32, r: &mut SiftF2BlReq) {
    if op == 1 {
        unsafe { sift_pg_f2_bl_fast1(r) };
    } else {
        unsafe { sift_pg_f2_bl_fast2(r) };
    }
}

#[inline(always)]
pub unsafe fn bl_op(op: u32, r: &mut SiftF2BlReq, err: *mut SiftErrBuf) -> SiftStatus {
    match op {
        1 => unsafe { sift_pg_f2_bl_op1(r, err) },
        2 => unsafe { sift_pg_f2_bl_op2(r, err) },
        3 => unsafe { sift_pg_f2_bl_op3(r, err) },
        4 => unsafe { sift_pg_f2_bl_op4(r, err) },
        _ => unsafe { sift_pg_f2_bl_op5(r, err) },
    }
}

#[inline(always)]
pub unsafe fn bl_op_res(op: u32, r: &mut SiftF2BlReq) -> Result<(), SiftError> {
    // SAFETY: The host call catches PostgreSQL errors and writes to the supplied buffer.
    unsafe { sift_pg_base::host_result!(bl_op(op, r)) }
}

#[inline]
pub unsafe fn bl_dsm_fail(tag: &CStr) -> bool {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 14])
        .p(0, tag.as_ptr().cast_mut());
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}

#[inline]
pub unsafe fn bl_phase_visit(group: i32, which: c_int) {
    let mut r = SiftF2BlReq::default().with_i32s([3, group, which]);
    unsafe { bl_fast(1, &mut r) };
}

#[inline]
pub fn bl_req(k: i32, s: i32, p0: *mut c_void, p1: *mut c_void) -> SiftF2BlReq {
    SiftF2BlReq::default().with_i32s([k, s]).ptrs((p0, p1))
}

#[inline]
pub unsafe fn bl_op_call(
    op: u32,
    k: i32,
    s: i32,
    i2: i32,
    p0: *mut c_void,
    p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = bl_req(k, s, p0, p1);
    r.i32s[2] = i2;
    unsafe { bl_op(op, &mut r, err) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn bl_op_bool(
    op: u32,
    k: i32,
    s: i32,
    i2: i32,
    p0: *mut c_void,
    p1: *mut c_void,
    out_idx: usize,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = bl_req(k, s, p0, p1);
    r.i32s[2] = i2;
    let st = unsafe { bl_op(op, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[out_idx] != 0 };
    }
    st
}

#[inline]
pub unsafe fn bl_op_i32(
    op: u32,
    k: i32,
    s: i32,
    p0: *mut c_void,
    out_idx: usize,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = bl_req(k, s, p0, ptr::null_mut());
    let st = unsafe { bl_op(op, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[out_idx] };
    }
    st
}

#[inline]
pub unsafe fn bl_guard_cmd(guard: *mut u8, rel: *mut HostRel, sub: i32, pub_flag: bool) {
    let mut r = bl_req(2, 9, guard.cast(), rel.cast());
    r.i32s[2] = sub;
    r.i32s[3] = i32::from(pub_flag);
    unsafe { bl_fast(2, &mut r) };
}

#[inline]
pub unsafe fn bl_xlog_cmd(
    rel: *mut HostRel,
    x: *mut u8,
    sub: i32,
    buf: c_int,
    full: bool,
) -> Result<*mut c_char, SiftError> {
    let mut r = bl_req(1, 3, rel.cast(), x.cast());
    r.i32s[2] = sub;
    r.i32s[3] = buf;
    r.i32s[4] = i32::from(full);
    unsafe { bl_op_res(5, &mut r)? };
    Ok(r.p[2].cast())
}

#[inline]
pub unsafe fn bl_blk_open(
    rel: *mut HostRel,
    blk: u32,
    mode: i32,
    expect: bool,
    pid: u32,
    ptype: u16,
) -> Result<(c_int, *mut c_char), SiftError> {
    let mut r = bl_req(1, 2, rel.cast(), ptr::null_mut());
    r.i32s[2] = mode;
    r.i32s[3] = i32::from(expect);
    r.u32s[0] = blk;
    r.u32s[1] = pid;
    r.u32s[2] = u32::from(ptype);
    unsafe { bl_op_res(5, &mut r)? };
    Ok((r.i32s[4], r.p[1].cast()))
}

pub(crate) unsafe fn l0_batch_rows(batch: *const c_char) -> u16 {
    unsafe { batch.cast::<u16>().read_unaligned() }
}

/// Shared L0 slab page batch writer used by both `sift_rs_l0_apply_page` and `slab_place_batch`.
pub unsafe fn l0_write_batch_to_page(
    page: *mut c_char,
    batch: *const c_char,
    batch_bytes: u32,
    fxid: u64,
    chain_rows: u32,
    seal: bool,
) {
    let b_nrows = unsafe { l0_batch_rows(batch) };
    let used = unsafe { sift_r3_pf_page_get_used(page) };
    assert!(
        (used as usize) + (batch_bytes as usize) <= SIFT_PAGE_PAYLOAD,
        "L0 slab batch {batch_bytes} does not fit page (used {used})"
    );
    unsafe {
        let data = sift_r3_pf_page_data(page).cast::<u8>();
        ptr::copy_nonoverlapping(
            batch.cast::<u8>(),
            data.add(used as usize),
            batch_bytes as usize,
        );
        let nb = data.add(6).cast::<u16>();
        *nb = (*nb).wrapping_add(1);
        let pr = data.add(16).cast::<u16>();
        *pr = (*pr).wrapping_add(b_nrows);
        let min_x = data.add(24).cast::<u64>();
        let max_x = data.add(32).cast::<u64>();
        if *min_x == 0 || fxid < *min_x {
            *min_x = fxid;
        }
        if *max_x == 0 || fxid > *max_x {
            *max_x = fxid;
        }
        let flags = data.add(4).cast::<u16>();
        if (*flags & SIFT_L0_SLAB_REV) != 0 {
            *data.add(20).cast::<u32>() = chain_rows;
        }
        if seal {
            *flags |= SIFT_L0_SLAB_SEALED;
        }
        sift_r3_pf_page_set_used(page, used + batch_bytes);
        sift_r3_pf_page_seal(page);
    }
}

/// Pure-Rust L0 slab page batch applicator invoked from C `START_CRIT_SECTION`
/// in `sift_pg_f2_bl_op(4, k=0, s=0)` and from Rust `sift_r3_l0_xlog_redo_try`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_l0_apply_page(
    page: *mut c_char,
    rec_raw: *const c_void,
    batch: *const c_char,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rec = &*rec_raw.cast::<CXlL0Append>();
        if rec.is_new != 0 {
            sift_r3_pf_page_init_part(page, SIFT_PT_L0_SLAB, rec.part_gen, rec.part_id);
            let sl = sift_r3_pf_page_data(page).cast::<u8>();
            *sl.cast::<u32>() = SIFT_L0_SLAB_MAGIC;
            *sl.add(4).cast::<u16>() = rec.page_flags;
            *sl.add(12).cast::<u32>() = rec.prev_blk;
            *sl.add(18).cast::<u16>() = rec.chain_pages;
            *sl.add(24).cast::<u64>() = 0;
            *sl.add(32).cast::<u64>() = 0;
            sift_r3_pf_page_set_used(page, SIZEOF_L0_SLAB_HDR);
        }

        l0_write_batch_to_page(
            page,
            batch,
            u32::from(rec.batch_bytes),
            rec.fxid,
            rec.chain_rows,
            rec.seal != 0,
        );
    }
}
