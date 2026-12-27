//! dispatchers for Format 1 Slice B Group 1 (keycols, order/seg_write, scope/conn, seg).

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;

use sift_abi::{HostBufFile, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::abi::bm::{
    SiftColFillC, SiftColFirstUnitFn, SiftConnStampC, SiftMemTrackerC, SiftSegHeaderDataC,
};
use crate::core::SiftColBatchC;
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::host::{sift_rs_r3_sw_finish, sift_rs_r3_sw_write};
use crate::seg::{DictLookC, SiftColSegmentC};
use crate::table::col::dict::SiftCDictC;
use crate::table::col::gorder::StringInfoDataC;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::frame::{CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push};
use sift_pg_core::sys::root::extent::SiftExtent;

pub(crate) const SIFT_LIVE_HDR_BYTES: u64 = 8;

pub(crate) use crate::pg::externs::sift_host_pg_mcxt_create_small;
pub(crate) use sift_pg_base::pg::externs::sift_pg_raise_status;

unsafe extern "C" {
    pub(crate) fn sift_f1b1_seg_corrupt_raise(
        rel: *mut HostRel,
        seg_gen: u64,
        msg: *const c_char,
    ) -> !;
    pub(crate) static work_mem: c_int;
    pub(crate) static maintenance_work_mem: c_int;
    pub(crate) fn appendStringInfoSpaces(str: *mut StringInfoDataC, count: c_int);
}

#[inline]
pub(crate) unsafe fn pg_prng_seed(state: *mut u64, seed: u64) {
    unsafe { pg::pg_prng_seed(state.cast(), seed) };
}

#[inline]
pub(crate) unsafe fn pg_prng_uint64_range(state: *mut u64, lo: u64, hi: u64) -> u64 {
    unsafe { pg::pg_prng_uint64_range(state.cast(), lo, hi) }
}

/// Calls a `SiftStatus`-returning FFI helper matching `SEG_GEN_RS_CALL` semantics.
///
/// # Safety
/// Must be called from a PG thread with zero live Rust `Drop` values on the stack.
pub(crate) unsafe fn seg_gen_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    rel: *mut HostRel,
    seg_gen: u64,
    f: F,
) {
    // SAFETY: stack `CSiftFfiFrame` zero-initialized via `MaybeUninit::zeroed`.
    let mut frame: CSiftFfiFrame = unsafe { core::mem::zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: pushes/pops stack `SiftFfiFrame` matching `SEG_GEN_RS_CALL`.
    unsafe { sift_ffi_frame_push(&mut frame, rel) };
    let st = f(&mut eb);
    unsafe { sift_ffi_frame_pop(&mut frame) };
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

/// Central void C->Rust callback trampoline for `f1_pg_segments.c`.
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
            // SAFETY: `hook_end` ends conn fill then scope fill.
            unsafe {
                crate::conn::pg_ops::sift_conn_fill_end(b.cast());
                sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
                    crate::scope::fill::sift_rs_scope_fill_end(a.cast())
                });
            }
        }
        1 => {
            // SAFETY: `conn_fill_batch_cb` dispatches to Rust conn fill batch.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::conn::pg_ops::conn_fill_batch_rs(a.cast(), b.cast(), eb)
                });
            }
        }
        2 => {
            // SAFETY: `conn_fill_end_cb` dispatches to Rust conn fill end.
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::conn::pg_ops::conn_fill_end_rs(a.cast(), eb)
                });
            }
        }
        3 => {
            // SAFETY: `unit_view_fill` calls `sift_rs_cseg_unit_fill`.
            unsafe {
                seg_rs_call(a.cast(), |eb| {
                    crate::seg::seg_core_exports::sift_rs_cseg_unit_fill(a.cast(), u0, u1, u2, eb)
                });
            }
        }
        _ => {
            // SAFETY: `probe_close` closes probe handle.
            unsafe {
                pg_result(ptr::null_mut(), || {
                    crate::seg::probe::sift_rs_probe_close(a)
                });
            }
        }
    }
}

/// Central u64-returning C->Rust callback trampoline for `f1_pg_segments.c`.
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
            // SAFETY: `dict_load`.
            unsafe {
                crate::leaf::segment_callbacks::seg_result(a.cast(), || {
                    crate::seg::dict_exports::sift_rs_dict_load(
                        a.cast_mut().cast(),
                        i0 as c_int,
                        b.cast_mut().cast(),
                        &mut o,
                    )
                });
            }
            o as usize as u64
        }
        1 => {
            // SAFETY: `look_find`.
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o = -1i64;
            // SAFETY: zero live Drops across `pg_rs_call`.
            unsafe {
                pg_result(rel, || {
                    crate::seg::dict_search_exports::sift_rs_look_find(
                        a.cast(),
                        b.cast(),
                        u0 as u32,
                        &mut o,
                    )
                });
            }
            o as u64
        }
        2 | 3 => {
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o = 0u32;
            unsafe {
                pg_rs_call(rel, |eb| {
                    if id == 2 {
                        sift_pg_base::guard::run_ffi(eb, || {
                            crate::seg::dict_search_exports::sift_rs_look_match(
                                a.cast(),
                                i0 as c_int,
                                b.cast(),
                                u0 as c_int,
                                c.cast(),
                                &mut o,
                            )
                        })
                    } else {
                        sift_pg_base::guard::run_ffi(eb, || {
                            crate::seg::dict_search_exports::sift_rs_look_match_blocks(
                                a.cast(),
                                i0 as c_int,
                                b.cast(),
                                u0 as c_int,
                                c.cast(),
                                &mut o,
                            )
                        })
                    }
                });
            }
            u64::from(o)
        }
        4 | 5 => {
            let rel = unsafe { (*(*a.cast::<DictLookC>()).seg).index };
            let mut o: *const c_char = ptr::null();
            unsafe {
                pg_rs_call(rel, |eb| {
                    if id == 4 {
                        sift_pg_base::guard::run_ffi(eb, || {
                            crate::seg::dict_search_exports::sift_rs_look_str(
                                a.cast(),
                                u0 as u32,
                                c.cast(),
                                &mut o,
                            )
                        })
                    } else {
                        sift_pg_base::guard::run_ffi(eb, || {
                            crate::seg::dict_exports::sift_rs_lazy_get(
                                a,
                                u0 as u32,
                                c.cast(),
                                b.cast_mut().cast(),
                                &mut o,
                            )
                        })
                    }
                });
            }
            o as usize as u64
        }
        6 | 7 => {
            let mut o_u64 = 0u64;
            unsafe {
                seg_rs_call(a.cast(), |eb| {
                    if id == 6 {
                        let mut b_out = false;
                        let s = sift_pg_base::guard::run_ffi(eb, || {
                            crate::seg::probe::sift_rs_probe_ok(
                                a.cast_mut().cast(),
                                b.cast_mut().cast(),
                                i0 as c_int,
                                &mut b_out,
                            )
                        });
                        o_u64 = u64::from(b_out);
                        s
                    } else {
                        let mut p_out: *mut c_void = ptr::null_mut();
                        let s = sift_pg_base::guard::run_ffi(eb, || {
                            crate::seg::probe::sift_rs_probe_open(
                                a.cast_mut().cast(),
                                b.cast_mut().cast(),
                                i0 as c_int,
                                &mut p_out,
                            )
                        });
                        o_u64 = p_out as usize as u64;
                        s
                    }
                });
            }
            o_u64
        }
        _ => {
            let mut o = false;
            // SAFETY: `probe_key`.
            unsafe {
                pg_result(ptr::null_mut(), || {
                    crate::seg::probe::sift_rs_probe_key(a.cast_mut(), u0, c.cast(), &mut o)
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
    let call = unsafe { pg::raw::mem_allocset_create(parent.cast(), name.cast_mut().cast(), err) };
    unsafe { cpg_out(call, out, |c| c as usize as *mut HostMemCtx) }
}

pub(crate) unsafe fn sift_r3_own(
    cx: *mut HostMemCtx,
    ptr_v: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::rs_own(cx.cast(), ptr_v, drop_fn as *mut c_void, err) }.0
}

pub(crate) unsafe fn sift_r3_si_init(
    cx: *mut HostMemCtx,
    si: *mut StringInfoDataC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::memory_context_switch_to(cx.cast(), si.cast()) }
}

pub(crate) unsafe fn sift_r3_mem_init_sub(
    t: *mut SiftMemTrackerC,
    name: *const c_char,
    cx: *mut HostMemCtx,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::mem_init_sub(
            t.cast(),
            name.cast_mut().cast(),
            cx.cast(),
            budget as u64,
            err,
        )
    }
    .0
}

pub(crate) unsafe fn sift_r3_mem_rebase(
    t: *mut SiftMemTrackerC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::mem_rebase(t.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_r3_mem_pressure(t: *mut SiftMemTrackerC, exact: bool) -> c_int {
    // SAFETY: non-throwing Rust `sift_mem_pressure`.
    unsafe { crate::host::sift_mem_pressure(t.cast(), exact) }
}

pub(crate) unsafe fn mem_assert_within(
    t: *mut SiftMemTrackerC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::host_try(|err| unsafe { sift_r3_mem_assert_within(t, err) })
}

pub(crate) unsafe fn sift_r3_mem_assert_within(
    t: *mut SiftMemTrackerC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::mem_assert_within(t.cast(), err) }.0
}

pub(crate) unsafe fn sift_r3_sw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::sw_begin(wt, seg_gen, err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c as usize as *mut c_void) }
}

#[inline]
pub(crate) unsafe fn sift_r3_sw_write(
    sw: *mut c_void,
    data: *const c_void,
    len: usize,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|err| unsafe { sift_rs_r3_sw_write(sw.cast(), data, len, err) })
}

pub(crate) unsafe fn sift_r3_sw_write_file(
    sw: *mut c_void,
    file: *mut HostBufFile,
    len: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::sw_write_file(sw, file.cast(), len, err) }.0
}

#[inline]
pub(crate) unsafe fn sift_r3_sw_finish(
    sw: *mut c_void,
    n_out: &mut c_int,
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
    first_out: &mut u32,
    npages_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::live_write(wt, seg_gen, u64::from(nsb_span), rows, err) };
    if st == SiftStatus::Ok {
        *first_out = c.0 as u32;
        *npages_out = c.1 as u32;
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
    let call = unsafe {
        pg::raw::wt_write_seghdr(
            wt,
            hdr.cast_mut().cast(),
            ext.cast_mut().cast(),
            u64::from(n),
            extra.cast_mut(),
            u64::from(extralen),
            err,
        )
    };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, blk_out, |c| c as u32) }
}

pub(crate) unsafe fn sift_r3_fill_batch(
    fill: *mut SiftColFillC,
    batch: *mut SiftColBatchC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::batch(fill.cast(), batch.cast()) }
}

pub(crate) unsafe fn sift_r3_fill_stamp(
    fill: *const SiftColFillC,
    idx: c_int,
    out: *mut SiftConnStampC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::stamp(out.cast(), fill.cast_mut().cast(), i64::from(idx)) }.map(|_| ())
}

pub(crate) unsafe fn sift_r3_fill_scope_journals(
    fill: *const SiftColFillC,
    scope: c_int,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::scope_journals(fill.cast_mut().cast(), i64::from(scope)) }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn sift_r3_fill_scope_stamp(
    fill: *const SiftColFillC,
    scope: c_int,
    journal: c_int,
    out: *mut SiftConnStampC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::scope_stamp(
            out.cast(),
            fill.cast_mut().cast(),
            i64::from(scope),
            i64::from(journal),
        )
    }
    .map(|_| ())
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
    unsafe { pg::raw::first_unit_cb(f as *mut c_void, arg, batch.cast_mut().cast(), err) }.0
}

#[inline]
pub(crate) unsafe fn sift_r3_ord_add_scoped_rows(
    dst: *mut SiftColBatchC,
    refs: *const crate::order::RowRefC,
    stride: usize,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_cbatch_add_scoped_rows`.
    unsafe { sift_rs_cbatch_add_scoped_rows(dst, refs.cast(), stride, n, -1, 0, ptr::null(), err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_ord_colw_add(
    w: *mut crate::seg_write::ColSegWriter,
    b: *const SiftColBatchC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: direct Rust `sift_rs_colw_add`.
    unsafe { crate::seg_write::sift_rs_colw_add(w, b) }
}

pub(crate) unsafe fn sift_r3_ord_batch_add_from(
    dst: *mut SiftColBatchC,
    src: *const SiftColBatchC,
    r: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::cbatch_add_from(dst.cast(), src.cast_mut().cast(), u64::from(r)) }
}

pub(crate) unsafe fn sift_r3_ord_first_unit(
    ctx: *const crate::order::OrderCtxC,
    seg: *mut SiftColSegmentC,
    lo: *const crate::order::BoundKeyC,
) -> Result<u32, sift_host::SiftError> {
    let c =
        unsafe { pg::colk_first_unit(ctx.cast_mut().cast(), seg.cast(), lo.cast_mut().cast()) }?;
    Ok(c as u32)
}

pub(crate) unsafe fn sift_r3_ord_unit_head(
    ctx: *const crate::order::OrderCtxC,
    seg: *mut SiftColSegmentC,
    u: u32,
    bk: *mut crate::order::BoundKeyC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::colk_unit_head(ctx.cast_mut().cast(), seg.cast(), u64::from(u), bk.cast()) }
}

pub(crate) unsafe fn sift_r3_ord_slice_bounds(
    ctx: *const crate::order::OrderCtxC,
    seg: *const *mut SiftColSegmentC,
    nseg: c_int,
    n_out: &mut u64,
    out: *mut *mut crate::order::BoundKeyC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        pg::raw::colk_slice_bounds(
            ctx.cast_mut().cast(),
            seg.cast_mut().cast(),
            i64::from(nseg),
            err,
        )
    };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *out = c.0 as *mut crate::order::BoundKeyC;
            *n_out = c.1;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_ord_index_cut(
    index: *mut HostRel,
    cut_out: *mut c_int,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::col_rel(index.cast(), cut_out.cast()) }?;
    Ok(c as c_int)
}

pub(crate) use crate::leaf::segment_hooks::*;
pub(crate) use crate::leaf::sort_hooks::*;

pub(crate) unsafe fn seg_result(
    seg: *const SiftColSegmentC,
    f: impl FnOnce() -> Result<(), sift_host::SiftError>,
) {
    unsafe { seg_rs_call(seg, |eb| crate::guard::run_ffi(eb, f)) }
}

pub(crate) unsafe fn seg_result_out<T>(
    seg: *const SiftColSegmentC,
    mut out: T,
    f: impl FnOnce(&mut T) -> Result<(), sift_host::SiftError>,
) -> T {
    unsafe { seg_result(seg, || f(&mut out)) };
    out
}
