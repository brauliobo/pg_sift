//! C-ABI FFI cutover for `src/col/f2/scan/ord_cursor.c` (`col/f2/scan/ord_int.h`):
//! Ordered scan cursor comparisons, progressive row-window state machine,
//! cursor init/head/unstep/restore/sort, and slab-sort orchestration.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin;
use crate::r3_f2as_ffi::pg_leaf::{CF2Batch, sift_f2as_pg_phase};
use crate::r3_f2as_ffi::scan_ord_exec::{
    ord_cur_load_impl, ord_sink_impl, ord_slab_restore_impl, ord_slab_seek_impl,
};
use crate::r3_f2as_ffi::{err_failed, err_status};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{OrdWin, ord_cur_granule_lookup, ord_req_keep, ord_row_cmp_keys};

const OFF_C_CDMAP_CX: usize = 600;

// Verified byte offsets in `SiftOrdStream` (`ord_int.h`).
const OFF_OS_NKEY: usize = 64;
const OFF_OS_NULLS_FIRST: usize = 80;
const OFF_OS_DESC: usize = 83;
const OFF_OS_STRIDE: usize = 640;
const OFF_OS_WINDOW_ROWS: usize = 648;
const OFF_OS_FWD: usize = 668;
const OFF_OS_PCX: usize = 672;

// Verified byte offsets in `OrdCursor` (`ord_int.h`).
const OFF_C_OS: usize = 0;
const OFF_C_PIN: usize = 8;
const OFF_C_E: usize = 272;
const OFF_C_D: usize = 280;
const OFF_C_PX: usize = 288;
const OFF_C_CACHED: usize = 316;
const OFF_C_SPANS: usize = 320;
const OFF_C_SPAN_ENDS: usize = 456;
const OFF_C_NSPANS: usize = 464;
const OFF_C_NGRAN: usize = 468;
const OFF_C_LOADED: usize = 472;
const OFF_C_WIN: usize = 476;
const OFF_C_NWIN: usize = 484;
const OFF_C_NROWS: usize = 496;
const OFF_C_POS: usize = 504;
const OFF_C_SLAB_SORT: usize = 512;
const OFF_C_SLAB_NROWS: usize = 536;
const OFF_C_SLAB_POS: usize = 544;
const OFF_C_SLAB_CURSOR: usize = 552;
const OFF_C_SLAB_FWD: usize = 560;
const OFF_C_SLAB_SLOT_VALID: usize = 562;
const ORD_CURSOR_SIZE: usize = 608;

/// C-ABI mirror of `OrdRow` header (`ord_int.h`, 48 bytes before flexible `ret[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COrdRow {
    pub tid: u64,
    pub key: [i64; 3],
    pub row_idx: u32,
    pub retnull: u32,
    pub knull: u8,
    pub maybe: u8,
}

/// C-ABI mirror of `OrdPos` (`ord_int.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COrdPos {
    pub loaded: bool,
    pub win: OrdWin,
    pub pos: c_int,
    pub slab_pos: i64,
    pub slab_cursor: i64,
    pub slab_marked: bool,
}

#[derive(Copy, Clone, Debug, Default)]
struct OrdReq {
    w: OrdWin,
    keep: c_int,
}

#[inline]
unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: caller guarantees `base` is valid and `off` matches C layout.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
unsafe fn wr<T>(base: *mut c_void, off: usize, v: T) {
    // SAFETY: caller guarantees `base` is valid and `off` matches C layout.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), v) };
}

/// Direct export of `ord_row_cmp` (`ord_cursor.c`).
///
/// # Safety
/// `os`, `a`, and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ord_row_cmp(
    os: *const c_void,
    a: *const COrdRow,
    b: *const COrdRow,
) -> c_int {
    // SAFETY: reads `os->nkey`, `os->desc`, `os->nulls_first`.
    let nkey = unsafe { rd::<c_int>(os, OFF_OS_NKEY) }.max(0) as usize;
    // SAFETY: reads `os->desc[0..3]` and `os->nulls_first[0..3]`.
    let desc = unsafe { rd::<[bool; 3]>(os, OFF_OS_DESC) };
    // SAFETY: reads `os->nulls_first[0..3]`.
    let nf = unsafe { rd::<[bool; 3]>(os, OFF_OS_NULLS_FIRST) };
    // SAFETY: `a` and `b` are valid `OrdRow *`.
    let ra = unsafe { &*a };
    // SAFETY: `b` is valid.
    let rb = unsafe { &*b };
    ord_row_cmp_keys(
        nkey,
        &desc[..nkey],
        &nf[..nkey],
        &ra.key[..nkey],
        ra.knull,
        ra.tid,
        &rb.key[..nkey],
        rb.knull,
        rb.tid,
    )
}

/// Direct export of `ord_cur_granule` (`ord_cursor.c`).
///
/// # Safety
/// `c` must be a valid `OrdCursor *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ord_cur_granule(c: *const c_void, gi: u32) -> u32 {
    // SAFETY: reads `c->spans.items`, `c->span_ends`, `c->nspans`.
    let items = unsafe { rd::<*const [u32; 2]>(c, OFF_C_SPANS) };
    // SAFETY: reads `c->nspans`.
    let nspans = unsafe { rd::<c_int>(c, OFF_C_NSPANS) }.max(0) as usize;
    // SAFETY: reads `c->span_ends`.
    let ends_ptr = unsafe { rd::<*const u32>(c, OFF_C_SPAN_ENDS) };
    // SAFETY: `items` has `nspans` entries.
    let spans = unsafe { slice::from_raw_parts(items, nspans) };
    let ends = if !ends_ptr.is_null() {
        // SAFETY: `ends_ptr` has `nspans` entries.
        Some(unsafe { slice::from_raw_parts(ends_ptr, nspans) })
    } else {
        None
    };
    ord_cur_granule_lookup(spans, ends, gi)
}

unsafe fn req_all(c: *const c_void, gi: u32) -> OrdReq {
    let g = unsafe { ord_cur_granule(c, gi) };
    let pin = unsafe { &*rd::<*const CSiftF2PartPin>(c, OFF_C_PIN) };
    let hi = unsafe { (*pin.gdir.add(g as usize)).nrows };
    OrdReq {
        w: OrdWin { gi, lo: 0, hi },
        keep: 0,
    }
}

unsafe fn req_keep(c: *const c_void, mut r: OrdReq) -> OrdReq {
    // SAFETY: reads `c->cached`, `c->nwin`, `c->os->window_rows`.
    let cached = unsafe { rd::<bool>(c, OFF_C_CACHED) };
    // SAFETY: reads `c->nwin`.
    let nwin = unsafe { rd::<c_int>(c, OFF_C_NWIN) };
    // SAFETY: reads `c->os`.
    let os = unsafe { rd::<*const c_void>(c, OFF_C_OS) };
    // SAFETY: reads `os->window_rows`.
    let win_rows = unsafe { rd::<c_int>(os, OFF_OS_WINDOW_ROWS) };
    r.keep = ord_req_keep(cached, nwin, win_rows);
    r
}

unsafe fn win_first(c: *const c_void, fwd: bool) -> OrdReq {
    // SAFETY: checks `c->pin`.
    if unsafe { rd::<*const c_void>(c, OFF_C_PIN) }.is_null() {
        return OrdReq::default();
    }
    // SAFETY: reads `c->ngran`.
    let ngran = unsafe { rd::<u32>(c, OFF_C_NGRAN) };
    let gi = if fwd { 0 } else { ngran - 1 };
    // SAFETY: computes full-granule request tightened by `req_keep`.
    unsafe { req_keep(c, req_all(c, gi)) }
}

unsafe fn win_next(c: *const c_void, fwd: bool) -> Option<OrdReq> {
    // SAFETY: checks `c->pin`.
    if unsafe { rd::<*const c_void>(c, OFF_C_PIN) }.is_null() {
        return None;
    }
    // SAFETY: reads `c->win` and `c->ngran`.
    let p = unsafe { rd::<OrdWin>(c, OFF_C_WIN) };
    // SAFETY: reads `c->ngran`.
    let ngran = unsafe { rd::<u32>(c, OFF_C_NGRAN) };
    // SAFETY: computes full-granule bounds for `p.gi`.
    let here = unsafe { req_all(c, p.gi) };
    let base = if if fwd { p.hi < here.w.hi } else { p.lo > 0 } {
        if fwd {
            OrdReq {
                w: OrdWin {
                    gi: p.gi,
                    lo: p.hi,
                    hi: here.w.hi,
                },
                keep: 0,
            }
        } else {
            OrdReq {
                w: OrdWin {
                    gi: p.gi,
                    lo: 0,
                    hi: p.lo,
                },
                keep: 0,
            }
        }
    } else if if fwd { p.gi + 1 < ngran } else { p.gi > 0 } {
        let next_gi = if fwd { p.gi + 1 } else { p.gi - 1 };
        // SAFETY: computes full-granule bounds for `next_gi`.
        unsafe { req_all(c, next_gi) }
    } else {
        return None;
    };
    // SAFETY: applies progressive window keep cap.
    Some(unsafe { req_keep(c, base) })
}

unsafe fn win_before(c: *const c_void, fwd: bool) -> OrdReq {
    // SAFETY: reads `c->win`.
    let p = unsafe { rd::<OrdWin>(c, OFF_C_WIN) };
    // SAFETY: computes full-granule bounds for `p.gi`.
    let here = unsafe { req_all(c, p.gi) };
    if if fwd { p.lo > 0 } else { p.hi < here.w.hi } {
        if fwd {
            OrdReq {
                w: OrdWin {
                    gi: p.gi,
                    lo: 0,
                    hi: p.lo,
                },
                keep: 0,
            }
        } else {
            OrdReq {
                w: OrdWin {
                    gi: p.gi,
                    lo: p.hi,
                    hi: here.w.hi,
                },
                keep: 0,
            }
        }
    } else {
        let prev_gi = if fwd { p.gi - 1 } else { p.gi + 1 };
        // SAFETY: computes full-granule bounds for `prev_gi`.
        unsafe { req_all(c, prev_gi) }
    }
}

/// Direct export of `ord_cur_init` (`ord_cursor.c`).
///
/// # Safety
/// `os` and `c` must be valid pointers.
pub(crate) unsafe fn ord_cur_init(
    os: *mut c_void,
    c: *mut c_void,
    e: *const c_void,
    d: *const c_void,
    px: *const c_void,
) {
    unsafe {
        ptr::write_bytes(c.cast::<u8>(), 0, ORD_CURSOR_SIZE);
        wr(c, OFF_C_OS, os);
        wr(c, OFF_C_E, e);
        wr(c, OFF_C_D, d);
        wr(c, OFF_C_PX, px);
        let pcx = rd::<*mut c_void>(os, OFF_OS_PCX);
        wr(c, OFF_C_CDMAP_CX, pcx);
        wr(c, OFF_C_NGRAN, 1u32);
    }
}

/// Internal Rust helper replacing `ord_cur_sort` (`ord_cursor.c`).
///
/// # Safety
/// `os` and `c` must be valid pointers.
pub(crate) unsafe fn ord_cur_sort_impl(os: *mut c_void, c: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { sift_f2as_pg_phase(6) };
    let ngran = unsafe { rd::<u32>(c, OFF_C_NGRAN) };
    let has_pin = !unsafe { rd::<*const c_void>(c, OFF_C_PIN) }.is_null();
    for i in 0..ngran {
        let q = if has_pin {
            unsafe { req_all(c, i) }
        } else {
            OrdReq::default()
        };
        unsafe { ord_cur_load_impl(os, c, q.w.gi, q.w.lo, q.w.hi, q.keep, true, err) };
        if err_failed(err) {
            return;
        }
    }
}

unsafe fn cur_enter(os: *mut c_void, c: *mut c_void, q: OrdReq, fwd: bool, err: *mut SiftErrBuf) {
    unsafe { ord_cur_load_impl(os, c, q.w.gi, q.w.lo, q.w.hi, q.keep, fwd, err) };
    if err_failed(err) {
        return;
    }
    unsafe {
        let nwin = rd::<c_int>(c, OFF_C_NWIN);
        wr(c, OFF_C_NWIN, nwin + 1);
        let nrows = rd::<c_int>(c, OFF_C_NROWS);
        wr(c, OFF_C_POS, if fwd { 0 } else { nrows });
    }
}

/// Internal Rust helper replacing `ord_cur_head` (`ord_cursor.c`).
///
/// # Safety
/// `os` and `c` must be valid pointers.
pub(crate) unsafe fn ord_cur_head_impl(
    os: *mut c_void,
    c: *mut c_void,
    fwd: bool,
    err: *mut SiftErrBuf,
) -> c_int {
    if unsafe { !rd::<bool>(c, OFF_C_LOADED) } {
        if unsafe { rd::<u32>(c, OFF_C_NGRAN) } == 0 {
            return -1;
        }
        let q = unsafe { win_first(c, fwd) };
        unsafe { cur_enter(os, c, q, fwd, err) };
        if err_failed(err) {
            return -1;
        }
    }
    if !unsafe { rd::<*const c_void>(c, OFF_C_SLAB_SORT) }.is_null() {
        let slab_fwd = unsafe { rd::<bool>(c, OFF_C_SLAB_FWD) };
        let slab_pos = unsafe { rd::<i64>(c, OFF_C_SLAB_POS) };
        let slab_nrows = unsafe { rd::<i64>(c, OFF_C_SLAB_NROWS) };
        let want = if fwd == slab_fwd {
            slab_pos
        } else {
            slab_pos - 1
        };
        if want < 0 || want >= slab_nrows {
            return -1;
        }
        unsafe { ord_slab_seek_impl(os, c, want, err) };
        return if err_failed(err) { -1 } else { 0 };
    }
    loop {
        let pos = unsafe { rd::<c_int>(c, OFF_C_POS) };
        let nrows = unsafe { rd::<c_int>(c, OFF_C_NROWS) };
        if if fwd { pos < nrows } else { pos > 0 } {
            return if fwd { pos } else { pos - 1 };
        }
        let Some(q) = (unsafe { win_next(c, fwd) }) else {
            return -1;
        };
        unsafe { cur_enter(os, c, q, fwd, err) };
        if err_failed(err) {
            return -1;
        }
    }
}

/// Internal Rust helper replacing `ord_cur_unstep` (`ord_cursor.c`).
///
/// # Safety
/// `os` and `c` must be valid pointers.
pub(crate) unsafe fn ord_cur_unstep_impl(
    os: *mut c_void,
    c: *mut c_void,
    fwd: bool,
    err: *mut SiftErrBuf,
) {
    if !unsafe { rd::<*const c_void>(c, OFF_C_SLAB_SORT) }.is_null() {
        unsafe {
            let sf = rd::<bool>(c, OFF_C_SLAB_FWD);
            let sp = rd::<i64>(c, OFF_C_SLAB_POS);
            wr(c, OFF_C_SLAB_POS, sp + if fwd == sf { -1 } else { 1 });
        }
        return;
    }
    loop {
        let pos = unsafe { rd::<c_int>(c, OFF_C_POS) };
        let nrows = unsafe { rd::<c_int>(c, OFF_C_NROWS) };
        if !(if fwd { pos == 0 } else { pos == nrows }) {
            break;
        }
        let q = unsafe { req_keep(c, win_before(c, fwd)) };
        unsafe { ord_cur_load_impl(os, c, q.w.gi, q.w.lo, q.w.hi, q.keep, !fwd, err) };
        if err_failed(err) {
            return;
        }
        unsafe {
            let nr = rd::<c_int>(c, OFF_C_NROWS);
            wr(c, OFF_C_POS, if fwd { nr } else { 0 });
        }
    }
    unsafe {
        let pos = rd::<c_int>(c, OFF_C_POS);
        wr(c, OFF_C_POS, pos + if fwd { -1 } else { 1 });
    }
}

/// Internal Rust helper replacing `ord_cur_restore` (`ord_cursor.c`).
///
/// # Safety
/// `os`, `c`, and `p_pos` must be valid pointers.
pub(crate) unsafe fn ord_cur_restore_impl(
    os: *mut c_void,
    c: *mut c_void,
    p_pos: *const COrdPos,
    same_part: bool,
    err: *mut SiftErrBuf,
) {
    let p = unsafe { &*p_pos };
    if unsafe { rd::<*const c_void>(c, OFF_C_PIN) }.is_null() {
        if p.loaded {
            if unsafe { !rd::<bool>(c, OFF_C_LOADED) } {
                let os_fwd = unsafe { rd::<bool>(os, OFF_OS_FWD) };
                unsafe { ord_cur_load_impl(os, c, 0, 0, 0, 0, os_fwd, err) };
                if err_failed(err) {
                    return;
                }
            }
            if !unsafe { rd::<*const c_void>(c, OFF_C_SLAB_SORT) }.is_null() {
                if same_part && p.slab_marked {
                    unsafe { ord_slab_restore_impl(c, p.slab_cursor, err) };
                    if err_failed(err) {
                        return;
                    }
                    unsafe { wr(c, OFF_C_SLAB_SLOT_VALID, false) };
                }
                unsafe {
                    wr(c, OFF_C_SLAB_POS, p.slab_pos);
                    wr(c, OFF_C_LOADED, true);
                }
                return;
            }
        }
        unsafe {
            wr(c, OFF_C_LOADED, p.loaded);
            wr(c, OFF_C_POS, p.pos);
        }
        return;
    }
    let loaded = unsafe { rd::<bool>(c, OFF_C_LOADED) };
    let cur_win = unsafe { rd::<OrdWin>(c, OFF_C_WIN) };
    let same = loaded && cur_win == p.win;
    if p.loaded && !same {
        unsafe { ord_cur_load_impl(os, c, p.win.gi, p.win.lo, p.win.hi, 0, true, err) };
        if err_failed(err) {
            return;
        }
    }
    unsafe {
        wr(c, OFF_C_LOADED, p.loaded);
        wr(c, OFF_C_POS, p.pos);
    }
    let _ = (OFF_OS_STRIDE, OFF_C_SLAB_CURSOR);
}

/// Rust worker behind `f2as_ord_sink_cb` (`ord_cursor.c`).
///
/// # Safety
/// `arg` and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_ord_sink(
    arg: *mut c_void,
    b: *const CF2Batch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ord_sink_impl(arg, b, err) };
    err_status(err)
}
