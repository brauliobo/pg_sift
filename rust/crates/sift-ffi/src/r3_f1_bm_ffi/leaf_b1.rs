//! Flat `sift_f1b1_op` / `sift_f1b1_q` PG leaf wrappers, `seg_rs_call`, and C callback
//! dispatchers for Format 1 Slice B Group 1 (keycols, order/seg_write, scope/conn, seg).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftColValueC};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::batch_copy::{sift_rs_cbatch_add_scoped_rows, sift_rs_cbatch_add_ver};
use crate::flip2_f1::rowpack::{sift_colrow_pack, sift_colrow_unpack};
use crate::flip2_f1::unit_read::sift_rs_cunit_row_keys;
use crate::flip2_f1::{SiftCUnitViewC, SiftColBatchC};
use crate::flip7_core_root::extent::SiftExtent;
use crate::r3_col_ffi::compress::{sift_colz_available, sift_colz_decompress};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_core_ffi::reader::{
    sift_rs_r3_sr_get, sift_rs_r3_sr_init, sift_rs_r3_sr_read_ranges, sift_sr_point,
    sift_sr_release, sift_sr_unlock,
};
use crate::r3_core_ffi::writer::{sift_rs_r3_sw_finish, sift_rs_r3_sw_write};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_COLK_GROUP, SIFT_PAGE_PAYLOAD, SiftColFillC, SiftColFirstUnitFn,
    SiftConnStampC, SiftMemTrackerC, SiftSegHeaderDataC,
};
use crate::r3_f1_bm_ffi::order::sort::SortKeysC;
use crate::r3_f1_bm_ffi::seg::seg_core::SiftSrRangeC;
use crate::r3_f1_bm_ffi::seg::{DictLookC, SiftColSegmentC, SiftLiveAuditC, SiftLiveUnitC};
use crate::r3_f1_ct_ffi::core_f1_live::{
    CSiftLiveBridge, live_byte_kept_rs, live_byte_rs, live_clear_rs, live_start,
    seg_read_header_used_rs,
};
use crate::r3_f1_ct_ffi::core_f1_store_abi::dir_read_segs_rs;
use crate::r3_f1_ct_ffi::core_f1_store_ops::{CSiftDirSnapshot, dir_read_rs};
use crate::r3_f1_ct_ffi::core_live_repair::{sift_rs_f1_live_audit, sift_rs_f1_live_repair};
use crate::r3_f2_pc_ffi::{CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push};
use sift_abi::col::{SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN};

pub(super) const SIFT_LIVE_HDR_BYTES: u64 = 8;

pub(super) use crate::r3_f2_pc_ffi::sift_pg_raise_status;
pub(super) use crate::tgv_host::sift_host_pg_mcxt_create_small;

unsafe extern "C" {
    pub(crate) fn sift_f1b1_op(op: u32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_f1b1_q(op: u32, c: *mut CpgCall) -> u64;
    pub(super) fn sift_f1b1_seg_corrupt_raise(
        rel: *mut c_void,
        seg_gen: u64,
        msg: *const c_char,
    ) -> !;
    pub(crate) static work_mem: c_int;
    pub(crate) static maintenance_work_mem: c_int;
    pub(super) fn appendStringInfoSpaces(str: *mut StringInfoDataC, count: c_int);
}

#[inline]
pub(crate) unsafe fn pg_prng_seed(state: *mut u64, seed: u64) {
    let mut q = CpgCall::default();
    q.p[0] = state.cast();
    q.u[0] = seed;
    unsafe { b1_q(33, &mut q) };
}

#[inline]
pub(crate) unsafe fn pg_prng_uint64_range(state: *mut u64, lo: u64, hi: u64) -> u64 {
    let mut q = CpgCall::default();
    q.p[0] = state.cast();
    q.u[0] = lo;
    q.u[1] = hi;
    unsafe { b1_q(34, &mut q) }
}

#[inline]
pub(crate) unsafe fn b1_op(op: u32, c: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f1b1_op` guards all PG throwing calls inside `SIFT_HOST_TRY`.
    unsafe { sift_f1b1_op(op, c, eb) }
}

#[inline]
pub(crate) unsafe fn b1_q(op: u32, c: &mut CpgCall) -> u64 {
    // SAFETY: `sift_f1b1_q` only executes non-throwing PG accessors.
    unsafe { sift_f1b1_q(op, c) }
}

/// Calls a `SiftStatus`-returning FFI helper matching `SEG_GEN_RS_CALL` semantics.
///
/// # Safety
/// Must be called from a PG thread with zero live Rust `Drop` values on the stack.
pub(crate) unsafe fn seg_gen_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    rel: *mut c_void,
    seg_gen: u64,
    f: F,
) {
    let mut frame = CSiftFfiFrame {
        prev: ptr::null_mut(),
        caller_cx: ptr::null_mut(),
        saved_err: ptr::null_mut(),
        rel: ptr::null_mut(),
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: pushes/pops stack `SiftFfiFrame` matching `SEG_GEN_RS_CALL`.
    let st = unsafe {
        sift_ffi_frame_push(&mut frame, rel);
        let st = f(&mut eb);
        sift_ffi_frame_pop(&mut frame);
        st
    };
    if st != SiftStatus::Ok {
        if st == SiftStatus::ErrCorruptIndex && frame.saved_err.is_null() && !rel.is_null() {
            // SAFETY: raises `SIFT_DAMAGE_INDEX` matching `SEG_GEN_RS_CALL` with no live Drops.
            unsafe { sift_f1b1_seg_corrupt_raise(rel, seg_gen, eb.msg.as_ptr().cast()) };
        }
        // SAFETY: raises saved or status error with no live Rust Drops on stack.
        unsafe { sift_pg_raise_status((&raw mut frame).cast(), st, &eb) };
    }
}

/// Calls a `SiftStatus`-returning helper matching `SEG_RS_CALL(seg, ...)`.
///
/// # Safety
/// `seg` must be a valid `SiftColSegmentC`; zero live Rust `Drop` locals on stack.
#[inline]
pub(crate) unsafe fn seg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    seg: *const SiftColSegmentC,
    f: F,
) {
    // SAFETY: caller guarantees valid `seg`.
    let (rel, seg_gen) = unsafe { ((*seg).index, (*seg).entry.seg_gen) };
    // SAFETY: delegates to `seg_gen_rs_call` with zero live Drops.
    unsafe { seg_gen_rs_call(rel, seg_gen, f) };
}

/// Calls `seg_rs_call` and returns an out-parameter value.
///
/// # Safety
/// `seg` must be a valid `SiftColSegmentC`; zero live Rust `Drop` locals on stack.
#[inline]
pub(crate) unsafe fn seg_rs_call_out<T, F: FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus>(
    seg: *const SiftColSegmentC,
    mut out: T,
    f: F,
) -> T {
    // SAFETY: delegates to `seg_rs_call`.
    unsafe { seg_rs_call(seg, |eb| f(&mut out, eb)) };
    out
}

/// Central void C->Rust callback trampoline for `f1_leaf_b1.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b1_cb_void(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    u0: u32,
    u1: u32,
    u2: u32,
) {
    match id {
        0 => {
            // SAFETY: `r3_hook_end` ends conn fill then scope fill.
            unsafe {
                crate::r3_f1_bm_ffi::conn::pg_ops::sift_conn_fill_end(b.cast());
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_end(a.cast(), eb)
                });
            }
        }
        1 => {
            // SAFETY: `r3_conn_fill_batch_cb` dispatches to Rust conn fill batch.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::r3_f1_bm_ffi::conn::pg_ops::conn_fill_batch_rs(a.cast(), b.cast(), eb)
                });
            }
        }
        2 => {
            // SAFETY: `r3_conn_fill_end_cb` dispatches to Rust conn fill end.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::r3_f1_bm_ffi::conn::pg_ops::conn_fill_end_rs(a.cast(), eb)
                });
            }
        }
        3 => {
            // SAFETY: `r3_unit_view_fill` calls `sift_rs_cseg_unit_fill`.
            unsafe {
                seg_rs_call(a.cast(), |eb| {
                    crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_fill(
                        a.cast(),
                        u0,
                        u1,
                        u2,
                        eb,
                    )
                });
            }
        }
        _ => {
            // SAFETY: `r3_probe_close` closes probe handle.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::r3_f1_bm_ffi::seg::probe::sift_rs_probe_close(a, eb)
                });
            }
        }
    }
}

/// Central u64-returning C->Rust callback trampoline for `f1_leaf_b1.c`.
///
/// # Safety
/// Invoked from C callbacks with valid handles for each `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b1_cb_u64(
    id: u32,
    a: *const c_void,
    b: *const c_void,
    i0: i64,
    u0: u64,
    c: *mut c_void,
) -> u64 {
    match id {
        0 => {
            let mut o: *mut SiftCDictC = ptr::null_mut();
            // SAFETY: `r3_dict_load`.
            unsafe {
                seg_rs_call(a.cast(), |eb| {
                    crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_dict_load(
                        a.cast_mut().cast(),
                        i0 as c_int,
                        b.cast_mut().cast(),
                        &mut o,
                        eb,
                    )
                });
            }
            o as usize as u64
        }
        1 => {
            // SAFETY: `r3_look_find`.
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o = -1i64;
            // SAFETY: zero live Drops across `pg_rs_call`.
            unsafe {
                pg_rs_call(rel, |eb| {
                    crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_look_find(
                        a.cast(),
                        b.cast(),
                        u0 as u32,
                        &mut o,
                        eb,
                    )
                });
            }
            o as u64
        }
        2 => {
            // SAFETY: `r3_look_match`.
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o = 0u32;
            // SAFETY: zero live Drops across `pg_rs_call`.
            unsafe {
                pg_rs_call(rel, |eb| {
                    crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_look_match(
                        a.cast(),
                        i0 as c_int,
                        b.cast(),
                        u0 as c_int,
                        c.cast(),
                        &mut o,
                        eb,
                    )
                });
            }
            u64::from(o)
        }
        3 => {
            // SAFETY: `r3_look_match_blocks`.
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o = 0u32;
            // SAFETY: zero live Drops across `pg_rs_call`.
            unsafe {
                pg_rs_call(rel, |eb| {
                    crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_look_match_blocks(
                        a.cast(),
                        i0 as c_int,
                        b.cast(),
                        u0 as c_int,
                        c.cast(),
                        &mut o,
                        eb,
                    )
                });
            }
            u64::from(o)
        }
        4 => {
            // SAFETY: `r3_look_str`.
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o: *const c_char = ptr::null();
            // SAFETY: zero live Drops across `pg_rs_call`.
            unsafe {
                pg_rs_call(rel, |eb| {
                    crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_look_str(
                        a.cast(),
                        u0 as u32,
                        c.cast(),
                        &mut o,
                        eb,
                    )
                });
            }
            o as usize as u64
        }
        5 => {
            // SAFETY: `r3_lazy_get`.
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o: *const c_char = ptr::null();
            // SAFETY: zero live Drops across `pg_rs_call`.
            unsafe {
                pg_rs_call(rel, |eb| {
                    crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_lazy_get(
                        a,
                        u0 as u32,
                        c.cast(),
                        b.cast_mut().cast(),
                        &mut o,
                        eb,
                    )
                });
            }
            o as usize as u64
        }
        6 => {
            let mut o = false;
            // SAFETY: `r3_probe_ok`.
            unsafe {
                seg_rs_call(a.cast(), |eb| {
                    crate::r3_f1_bm_ffi::seg::probe::sift_rs_probe_ok(
                        a.cast_mut().cast(),
                        b.cast_mut().cast(),
                        i0 as c_int,
                        &mut o,
                        eb,
                    )
                });
            }
            u64::from(o)
        }
        7 => {
            let mut o: *mut c_void = ptr::null_mut();
            // SAFETY: `r3_probe_open`.
            unsafe {
                seg_rs_call(a.cast(), |eb| {
                    crate::r3_f1_bm_ffi::seg::probe::sift_rs_probe_open(
                        a.cast_mut().cast(),
                        b.cast_mut().cast(),
                        i0 as c_int,
                        &mut o,
                        eb,
                    )
                });
            }
            o as usize as u64
        }
        _ => {
            let mut o = false;
            // SAFETY: `r3_probe_key`.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::r3_f1_bm_ffi::seg::probe::sift_rs_probe_key(
                        a.cast_mut(),
                        u0,
                        c.cast(),
                        &mut o,
                        eb,
                    )
                });
            }
            u64::from(o)
        }
    }
}

// =========================================================================
// Order & SegWrite drop-in wrappers (replacing `f1_pg_order_write.c`)
// =========================================================================

pub(crate) unsafe fn sift_r3_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    small: bool,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if small {
        // SAFETY: `sift_host_pg_mcxt_create_small` wraps PG alloc in `SIFT_HOST_TRY`.
        return unsafe { sift_host_pg_mcxt_create_small(parent, name, out, err) };
    }
    let mut c = CpgCall::default();
    c.p[0] = parent.cast();
    c.p[1] = name.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(35, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

pub(crate) unsafe fn sift_r3_own(
    cx: *mut HostMemCtx,
    ptr_v: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cx.cast();
    c.p[1] = ptr_v;
    c.p[2] = drop_fn as *mut c_void;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(36, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_si_init(
    cx: *mut HostMemCtx,
    si: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cx.cast();
    c.p[1] = si.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(37, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_mem_init_sub(
    t: *mut SiftMemTrackerC,
    name: *const c_char,
    cx: *mut HostMemCtx,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = t.cast();
    c.p[1] = name.cast_mut().cast();
    c.p[2] = cx.cast();
    c.u[0] = budget as u64;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(38, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_mem_rebase(
    t: *mut SiftMemTrackerC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = t.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(38, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_mem_pressure(t: *mut SiftMemTrackerC, exact: bool) -> c_int {
    // SAFETY: non-throwing Rust `sift_mem_pressure`.
    unsafe { crate::r3_core_ffi::memtrack::sift_mem_pressure(t.cast(), exact) }
}

pub(crate) unsafe fn sift_r3_mem_assert_within(
    t: *mut SiftMemTrackerC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = t.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(38, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_sw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = wt;
    c.u[0] = seg_gen;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(39, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_sw_write(
    sw: *mut c_void,
    data: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_r3_sw_write`.
    unsafe { sift_rs_r3_sw_write(sw.cast(), data, len, err) }
}

pub(crate) unsafe fn sift_r3_sw_write_file(
    sw: *mut c_void,
    file: *mut HostBufFile,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = sw;
    c.p[1] = file.cast();
    c.u[0] = len;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(39, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_sw_finish(
    sw: *mut c_void,
    n_out: *mut c_int,
    ext_out: *mut *mut SiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_r3_sw_finish`.
    unsafe { sift_rs_r3_sw_finish(sw.cast(), n_out, ext_out.cast(), err) }
}

pub(crate) unsafe fn sift_r3_live_write(
    wt: *mut c_void,
    seg_gen: u64,
    nsb_span: u32,
    rows: u64,
    first_out: *mut u32,
    npages_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = wt;
    c.u[0] = seg_gen;
    c.u[1] = u64::from(nsb_span);
    c.u[2] = rows;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(40, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *first_out = c.u[0] as u32;
            *npages_out = c.u[1] as u32;
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_wt_write_seghdr(
    wt: *mut c_void,
    hdr: *const SiftSegHeaderDataC,
    ext: *const SiftExtent,
    n: u32,
    extra: *const c_void,
    extralen: u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = wt;
    c.p[1] = hdr.cast_mut().cast();
    c.p[2] = ext.cast_mut().cast();
    c.p[3] = extra.cast_mut().cast();
    c.u[0] = u64::from(n);
    c.u[1] = u64::from(extralen);
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(40, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *blk_out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_r3_fill_batch(
    fill: *mut SiftColFillC,
    batch: *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = fill.cast();
    c.p[1] = batch.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(41, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_fill_stamp(
    fill: *const SiftColFillC,
    idx: c_int,
    out: *mut SiftConnStampC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.i[1] = i64::from(idx);
    c.p[0] = fill.cast_mut().cast();
    c.p[1] = out.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(41, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_fill_scope_journals(
    fill: *const SiftColFillC,
    scope: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.i[1] = i64::from(scope);
    c.p[0] = fill.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(41, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_fill_scope_stamp(
    fill: *const SiftColFillC,
    scope: c_int,
    journal: c_int,
    out: *mut SiftConnStampC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.i[1] = i64::from(scope);
    c.i[2] = i64::from(journal);
    c.p[0] = fill.cast_mut().cast();
    c.p[1] = out.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(41, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_first_unit_cb(
    fn_ptr: SiftColFirstUnitFn,
    arg: *mut c_void,
    batch: *const SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = fn_ptr else {
        return SiftStatus::Ok;
    };
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = f as *mut c_void;
    c.p[1] = arg;
    c.p[2] = batch.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(41, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_ord_add_scoped_rows(
    dst: *mut SiftColBatchC,
    refs: *const crate::r3_f1_bm_ffi::order::RowRefC,
    stride: usize,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_cbatch_add_scoped_rows`.
    unsafe { sift_rs_cbatch_add_scoped_rows(dst, refs.cast(), stride, n, -1, 0, ptr::null(), err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_ord_colw_add(
    w: *mut crate::r3_f1_bm_ffi::seg_write::ColSegWriter,
    b: *const SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_colw_add`.
    unsafe { crate::r3_f1_bm_ffi::seg_write::sift_rs_colw_add(w, b, err) }
}

pub(crate) unsafe fn sift_r3_ord_batch_add_from(
    dst: *mut SiftColBatchC,
    src: *const SiftColBatchC,
    r: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = dst.cast();
    c.p[1] = src.cast_mut().cast();
    c.u[0] = u64::from(r);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(30, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_ord_first_unit(
    ctx: *const crate::r3_f1_bm_ffi::order::OrderCtxC,
    seg: *mut SiftColSegmentC,
    lo: *const crate::r3_f1_bm_ffi::order::BoundKeyC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = ctx.cast_mut().cast();
    c.p[1] = seg.cast();
    c.p[2] = lo.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(31, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_r3_ord_unit_head(
    ctx: *const crate::r3_f1_bm_ffi::order::OrderCtxC,
    seg: *mut SiftColSegmentC,
    u: u32,
    bk: *mut crate::r3_f1_bm_ffi::order::BoundKeyC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = ctx.cast_mut().cast();
    c.p[1] = seg.cast();
    c.p[2] = bk.cast();
    c.u[0] = u64::from(u);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(31, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_ord_slice_bounds(
    ctx: *const crate::r3_f1_bm_ffi::order::OrderCtxC,
    seg: *const *mut SiftColSegmentC,
    nseg: c_int,
    n_out: *mut u64,
    out: *mut *mut crate::r3_f1_bm_ffi::order::BoundKeyC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.i[1] = i64::from(nseg);
    c.p[0] = ctx.cast_mut().cast();
    c.p[1] = seg.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(31, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *out = c.u[0] as usize as *mut crate::r3_f1_bm_ffi::order::BoundKeyC;
            *n_out = c.u[1];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_ord_index_cut(
    index: *mut c_void,
    cut_out: *mut c_int,
    ncut_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = cut_out.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(32, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *ncut_out = c.u[0] as c_int };
    }
    st
}

pub(crate) use super::leaf_b1_seg::*;
pub(crate) use super::leaf_b1_sort::*;
