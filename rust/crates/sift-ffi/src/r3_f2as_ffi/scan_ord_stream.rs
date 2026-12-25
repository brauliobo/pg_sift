//! C-ABI FFI cutover for `src/col/f2/scan/ord_stream.c` and `scan_sort_put`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{ord_fan_in_window, ord_heap_heapify, ord_heap_sift_down};

use crate::f2e_f2agg_ffi::{host_alloc_in, host_realloc_ptr};
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftPlanPartList, sift_f2as_pg_err_raise, sift_f2as_pg_ord_check_interrupts,
    sift_f2as_pg_ord_native_order_matches, sift_f2as_pg_ord_sort_begin, sift_f2as_pg_phase,
    sift_f2as_pg_scan_errctx, sift_f2as_pg_tuplesort_op, sift_f2as_pg_work_mem_kb,
};
use crate::r3_f2as_ffi::scan_am_exec::scan_amgettuple_impl;
use crate::r3_f2as_ffi::scan_ord_cursor::{
    COrdPos, COrdRow, ord_cur_head_impl, ord_cur_restore_impl, ord_cur_sort_impl,
    ord_cur_unstep_impl, ord_row_cmp,
};
use crate::r3_f2as_ffi::scan_ord_exec::{
    ord_begin_init_impl, ord_emit_row_impl, ord_end_slabs_impl, ord_part_cursors_impl,
    ord_sorted_gettuple_impl, scan_sort_put_impl,
};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};

// Verified byte offsets for `SiftOrdStream` (sizeof == 952) and `OrdCursor` (sizeof == 608).
const ORD_CURSOR_SIZE: usize = 608;
const OFF_OS_S: usize = 0;
const OFF_OS_PLAN: usize = 24;
const OFF_OS_STRIDE: usize = 640;
const OFF_OS_WINDOW_ROWS: usize = 648;
const OFF_OS_SORT_FORWARD: usize = 652;
const OFF_OS_PLO: usize = 656;
const OFF_OS_PHI: usize = 660;
const OFF_OS_PART: usize = 664;
const OFF_OS_FWD: usize = 668;
const OFF_OS_ENDED: usize = 669;
const OFF_OS_MAT_VALID: usize = 708;
const OFF_OS_ALL_LEAVES: usize = 232;
const OFF_OS_NALL_LEAVES: usize = 372;
const OFF_OS_CUR: usize = 880;
const OFF_OS_NCUR: usize = 888;
const OFF_OS_HEAP: usize = 896;
const OFF_OS_NHEAP: usize = 904;
const OFF_OS_LAST: usize = 908;
const OFF_OS_ITUP_OK: usize = 912;
const OFF_OS_MARK: usize = 928;

const OFF_PLAN_PARTLISTS: usize = 96;

const OFF_C_LOADED: usize = 472;
const OFF_C_WIN: usize = 476;
const OFF_C_ROWS: usize = 488;
const OFF_C_POS: usize = 504;
const OFF_C_HEAD: usize = 508;
const OFF_C_SLAB_SORT: usize = 512;
const OFF_C_SLAB_POS: usize = 544;
const OFF_C_SLAB_CURSOR: usize = 552;
const OFF_C_SLAB_FWD: usize = 560;

// Verified offsets in `F2Scan` (`col/f2/scan/int.h`, sizeof == 5544).
const OFF_S_SINK_LEAVES: usize = 104;
const OFF_S_NSINK_LEAVES: usize = 112;
const OFF_S_CX: usize = 128;
const OFF_S_SORT: usize = 2352;
const OFF_S_ORD: usize = 5424;
const OFF_S_ORD_OFF: usize = 5432;

// Verified `OrdRow` offsets.
const OFF_ROW_TID: usize = 0;
const OFF_ROW_MAYBE: usize = 41;

/// C-ABI mirror of `OrdMark` (`col/f2/scan/ord_int.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COrdMark {
    pub valid: bool,
    pub fwd: bool,
    pub ended: bool,
    pub part: c_int,
    pub last: c_int,
    pub ncur: c_int,
    pub pos: *mut COrdPos,
}

const _: () = {
    assert!(size_of::<COrdPos>() == 40);
    assert!(size_of::<COrdMark>() == 24);
};

#[inline]
unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: caller guarantees `base` is valid and `off` matches C layout.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
unsafe fn wr<T>(base: *mut c_void, off: usize, val: T) {
    // SAFETY: caller guarantees `base` is valid and `off` matches C layout.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) }
}

#[inline]
unsafe fn cursor_ptr(os: *mut c_void, idx: c_int) -> *mut c_void {
    // SAFETY: `cur` points to `ncur` contiguous `OrdCursor`s; `idx` is within bounds.
    unsafe {
        let base: *mut u8 = rd(os, OFF_OS_CUR);
        base.add((idx as usize) * ORD_CURSOR_SIZE).cast::<c_void>()
    }
}

#[inline]
unsafe fn ord_row_at(os: *const c_void, c: *const c_void, idx: c_int) -> *const c_void {
    // SAFETY: `rows` holds `OrdRow` elements of byte stride `os->stride`.
    unsafe {
        let stride: usize = rd(os, OFF_OS_STRIDE);
        let rows: *const u8 = rd(c, OFF_C_ROWS);
        rows.add((idx as usize) * stride).cast::<c_void>()
    }
}

#[inline]
unsafe fn ord_plan_nparts(os: *const c_void, part_idx: c_int) -> c_int {
    // SAFETY: `os->plan->partlists[part_idx]` is valid for `plo..=phi`.
    unsafe {
        let plan: *const c_void = rd(os, OFF_OS_PLAN);
        let partlists: *const CSiftPlanPartList = rd(plan, OFF_PLAN_PARTLISTS);
        (*partlists.add(part_idx as usize)).nparts
    }
}

#[inline]
unsafe fn ord_max_inputs(os: *const c_void) -> c_int {
    // SAFETY: `os->plan->partlists` covers `plo..=phi`.
    unsafe {
        let plo: c_int = rd(os, OFF_OS_PLO);
        let phi: c_int = rd(os, OFF_OS_PHI);
        let mut best = 1i32;
        for i in plo..=phi {
            let n = ord_plan_nparts(os, i) + 1;
            if n > best {
                best = n;
            }
        }
        best
    }
}

#[inline]
unsafe fn heap_before(os: *const c_void, a: i32, b: i32) -> bool {
    // SAFETY: `os`, `cur[a]`, `cur[b]`, and their head rows are valid per caller contract.
    let (mut c, fwd) = unsafe {
        let base: *const u8 = rd(os, OFF_OS_CUR);
        let ca = base.add((a as usize) * ORD_CURSOR_SIZE).cast::<c_void>();
        let cb = base.add((b as usize) * ORD_CURSOR_SIZE).cast::<c_void>();
        let ha: c_int = rd(ca, OFF_C_HEAD);
        let hb: c_int = rd(cb, OFF_C_HEAD);
        let ra = ord_row_at(os, ca, ha);
        let rb = ord_row_at(os, cb, hb);
        let cmp = ord_row_cmp(os, ra.cast::<COrdRow>(), rb.cast::<COrdRow>());
        let fwd: bool = rd(os, OFF_OS_FWD);
        (cmp, fwd)
    };
    if !fwd {
        c = -c;
    }
    c < 0 || (c == 0 && a < b)
}

unsafe fn heap_prime(os: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: `os` and `err` are valid per caller contract; `heap` holds at least `ncur` entries.
    unsafe {
        let ncur: c_int = rd(os, OFF_OS_NCUR);
        let fwd: bool = rd(os, OFF_OS_FWD);
        let heap_ptr: *mut i32 = rd(os, OFF_OS_HEAP);
        let mut nheap = 0usize;
        for i in 0..ncur {
            let c = cursor_ptr(os, i);
            let h = ord_cur_head_impl(os, c, fwd, err);
            if err_failed(err) {
                return;
            }
            wr(c, OFF_C_HEAD, h);
            if h >= 0 {
                *heap_ptr.add(nheap) = i;
                nheap += 1;
            }
        }
        wr(os, OFF_OS_NHEAP, nheap as c_int);
        if nheap >= 2 {
            let slice = slice::from_raw_parts_mut(heap_ptr, nheap);
            ord_heap_heapify(slice, |a, b| heap_before(os, a, b));
        }
    }
}

unsafe fn ord_fill(os: *mut c_void, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `os` and `err` are valid per caller contract.
    unsafe {
        loop {
            let nheap: c_int = rd(os, OFF_OS_NHEAP);
            if nheap != 0 {
                return true;
            }
            sift_f2as_pg_ord_check_interrupts(err);
            if err_failed(err) {
                return false;
            }
            let fwd: bool = rd(os, OFF_OS_FWD);
            let part: c_int = rd::<c_int>(os, OFF_OS_PART) + if fwd { 1 } else { -1 };
            wr(os, OFF_OS_PART, part);
            let plo: c_int = rd(os, OFF_OS_PLO);
            let phi: c_int = rd(os, OFF_OS_PHI);
            if part < plo || part > phi {
                wr(os, OFF_OS_ENDED, true);
                return false;
            }
            let nparts = ord_plan_nparts(os, part);
            ord_part_cursors_impl(os, part, 0, nparts, err);
            if err_failed(err) {
                return false;
            }
            heap_prime(os, err);
            if err_failed(err) {
                return false;
            }
        }
    }
}

unsafe fn ord_next(scan: *mut c_void, os: *mut c_void, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `scan`, `os`, and `err` are valid per caller contract.
    unsafe {
        let ended: bool = rd(os, OFF_OS_ENDED);
        if ended || !ord_fill(os, err) || err_failed(err) {
            return false;
        }
        let heap_ptr: *mut i32 = rd(os, OFF_OS_HEAP);
        let top = *heap_ptr;
        let c = cursor_ptr(os, top);
        let head: c_int = rd(c, OFF_C_HEAD);
        let row = ord_row_at(os, c, head);
        let tid: u64 = rd(row, OFF_ROW_TID);
        let maybe: bool = rd(row, OFF_ROW_MAYBE);
        ord_emit_row_impl(scan, os, c, row, tid, maybe, err);
        if err_failed(err) {
            return false;
        }
        wr(os, OFF_OS_LAST, top);
        let fwd: bool = rd(os, OFF_OS_FWD);
        let slab_sort: *mut c_void = rd(c, OFF_C_SLAB_SORT);
        if !slab_sort.is_null() {
            let slab_fwd: bool = rd(c, OFF_C_SLAB_FWD);
            let cur_pos: i64 = rd(c, OFF_C_SLAB_POS);
            wr(
                c,
                OFF_C_SLAB_POS,
                cur_pos + if fwd == slab_fwd { 1 } else { -1 },
            );
        } else {
            let cur_pos: c_int = rd(c, OFF_C_POS);
            wr(c, OFF_C_POS, cur_pos + if fwd { 1 } else { -1 });
        }
        let next_head = ord_cur_head_impl(os, c, fwd, err);
        if err_failed(err) {
            return false;
        }
        wr(c, OFF_C_HEAD, next_head);
        let mut nheap: c_int = rd(os, OFF_OS_NHEAP);
        if next_head < 0 {
            nheap -= 1;
            *heap_ptr = *heap_ptr.add(nheap as usize);
            wr(os, OFF_OS_NHEAP, nheap);
        }
        if nheap > 0 {
            let slice = slice::from_raw_parts_mut(heap_ptr, nheap as usize);
            ord_heap_sift_down(slice, 0, |a, b| heap_before(os, a, b));
        }
        true
    }
}

unsafe fn ord_flip(os: *mut c_void, fwd: bool, err: *mut SiftErrBuf) {
    // SAFETY: `os` and `err` are valid per caller contract.
    unsafe {
        if rd::<bool>(os, OFF_OS_ENDED) {
            wr(os, OFF_OS_NHEAP, 0i32);
        } else {
            let last: c_int = rd(os, OFF_OS_LAST);
            if last >= 0 {
                let old_fwd: bool = rd(os, OFF_OS_FWD);
                let c = cursor_ptr(os, last);
                ord_cur_unstep_impl(os, c, old_fwd, err);
                if err_failed(err) {
                    return;
                }
            }
            wr(os, OFF_OS_FWD, fwd);
            heap_prime(os, err);
            if err_failed(err) {
                return;
            }
        }
        wr(os, OFF_OS_ENDED, false);
        wr(os, OFF_OS_FWD, fwd);
        wr(os, OFF_OS_LAST, -1i32);
    }
}

unsafe fn order_inputs(os: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: `os` and `err` are valid per caller contract.
    unsafe {
        sift_f2as_pg_phase(7);
        let work_mem_kb = sift_f2as_pg_work_mem_kb();
        let stride: usize = rd(os, OFF_OS_STRIDE);
        let inputs = ord_max_inputs(os).max(1) as usize;
        let metadata = ORD_CURSOR_SIZE + size_of::<c_int>();
        if let Some(win) = ord_fan_in_window(work_mem_kb, metadata, stride, inputs) {
            wr(os, OFF_OS_WINDOW_ROWS, win as c_int);
            return;
        }
        let fwd: bool = rd(os, OFF_OS_FWD);
        let itup_ok: bool = rd(os, OFF_OS_ITUP_OK);
        let s: *mut c_void = rd(os, OFF_OS_S);
        wr(os, OFF_OS_SORT_FORWARD, fwd);
        wr(os, OFF_OS_WINDOW_ROWS, i32::from(u16::MAX));
        if !itup_ok {
            let all_leaves = os.cast::<u8>().add(OFF_OS_ALL_LEAVES).cast::<c_int>();
            let nall: c_int = rd(os, OFF_OS_NALL_LEAVES);
            wr(s, OFF_S_SINK_LEAVES, all_leaves);
            wr(s, OFF_S_NSINK_LEAVES, nall);
        }
        sift_f2as_pg_ord_sort_begin(s, os, err);
        if err_failed(err) {
            return;
        }
        let plo: c_int = rd(os, OFF_OS_PLO);
        let phi: c_int = rd(os, OFF_OS_PHI);
        for i in plo..=phi {
            let n = ord_plan_nparts(os, i);
            let np = n.max(1);
            for p in 0..np {
                sift_f2as_pg_ord_check_interrupts(err);
                if err_failed(err) {
                    return;
                }
                ord_part_cursors_impl(os, i, p, (p + 1).min(n), err);
                if err_failed(err) {
                    return;
                }
                let ncur: c_int = rd(os, OFF_OS_NCUR);
                for k in 0..ncur {
                    let c = cursor_ptr(os, k);
                    ord_cur_sort_impl(os, c, err);
                    if err_failed(err) {
                        return;
                    }
                }
            }
        }
        ord_end_slabs_impl(os, err);
        if err_failed(err) {
            return;
        }
        wr(os, OFF_OS_MAT_VALID, false);
        let sort_ptr: *mut c_void = rd(s, OFF_S_SORT);
        sift_f2as_pg_tuplesort_op(sort_ptr, 0, err);
    }
}

/// Rust cutover for `sift_f2_ord_gettuple`.
///
/// # Safety
/// `scan`, `s`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_ord_gettuple(
    scan: *mut c_void,
    s: *mut c_void,
    dir: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        // SAFETY: `scan`, `s`, and `err` are valid per C-ABI contract.
        unsafe {
            let mut os: *mut c_void = rd(s, OFF_S_ORD);
            let mut ord_off: bool = rd(s, OFF_S_ORD_OFF);
            if os.is_null() && !ord_off {
                let matches = sift_f2as_pg_ord_native_order_matches(scan, err);
                if err_failed(err) {
                    break 'body false;
                }
                ord_off = !matches;
                wr(s, OFF_S_ORD_OFF, ord_off);
            }
            if ord_off || dir == 0 {
                break 'body scan_amgettuple_impl(scan, dir, err);
            }
            let mut errctx = [0u64; 32];
            sift_f2as_pg_scan_errctx(scan, errctx.as_mut_ptr().cast(), true);
            let found = if os.is_null() {
                os = ord_begin_init_impl(scan, dir > 0, err);
                if err_failed(err) {
                    false
                } else {
                    wr(s, OFF_S_ORD, os);
                    if !rd::<bool>(os, OFF_OS_ENDED) {
                        order_inputs(os, err);
                    }
                    if err_failed(err) {
                        false
                    } else if !rd::<*mut c_void>(s, OFF_S_SORT).is_null() {
                        ord_sorted_gettuple_impl(scan, dir, err)
                    } else {
                        ord_next(scan, os, err)
                    }
                }
            } else if !rd::<*mut c_void>(s, OFF_S_SORT).is_null() {
                ord_sorted_gettuple_impl(scan, dir, err)
            } else {
                let fwd: bool = rd(os, OFF_OS_FWD);
                if (dir > 0) != fwd {
                    ord_flip(os, !fwd, err);
                }
                if err_failed(err) {
                    false
                } else {
                    ord_next(scan, os, err)
                }
            };
            sift_f2as_pg_scan_errctx(ptr::null_mut(), errctx.as_mut_ptr().cast(), false);
            found
        }
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust cutover for `sift_f2_ord_markpos`.
///
/// # Safety
/// `s`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_ord_markpos(
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        // SAFETY: `s` and `err` are valid per C-ABI contract.
        unsafe {
            let os: *mut c_void = rd(s, OFF_S_ORD);
            if os.is_null() {
                sift_f2as_pg_err_raise(
                    0,
                    ptr::null_mut(),
                    0,
                    c"sift_col ordered scan cannot mark position before the first tuple".as_ptr(),
                    c"".as_ptr(),
                    err,
                );
                break 'body;
            }
            let sort_ptr: *mut c_void = rd(s, OFF_S_SORT);
            if !sort_ptr.is_null() {
                sift_f2as_pg_tuplesort_op(sort_ptr, 2, err);
                break 'body;
            }
            let ncur: c_int = rd(os, OFF_OS_NCUR);
            let need = (ncur.max(1) as usize) * size_of::<COrdPos>();
            let mark = &mut *os.cast::<u8>().add(OFF_OS_MARK).cast::<COrdMark>();
            let scx: *mut c_void = rd(s, OFF_S_CX);
            let pos_ptr = if mark.pos.is_null() {
                host_alloc_in(scx.cast::<HostMemCtx>(), need, 8, false).cast::<COrdPos>()
            } else {
                host_realloc_ptr(mark.pos.cast(), need).cast::<COrdPos>()
            };
            *mark = COrdMark {
                valid: true,
                fwd: rd(os, OFF_OS_FWD),
                ended: rd(os, OFF_OS_ENDED),
                part: rd(os, OFF_OS_PART),
                last: rd(os, OFF_OS_LAST),
                ncur,
                pos: pos_ptr,
            };
            for i in 0..ncur {
                let c = cursor_ptr(os, i);
                let slab_sort: *mut c_void = rd(c, OFF_C_SLAB_SORT);
                let slab_cursor: i64 = rd(c, OFF_C_SLAB_CURSOR);
                let marked = !slab_sort.is_null();
                if marked && slab_cursor >= 0 {
                    sift_f2as_pg_tuplesort_op(slab_sort, 2, err);
                    if err_failed(err) {
                        break 'body;
                    }
                }
                let slot = COrdPos {
                    loaded: rd(c, OFF_C_LOADED),
                    win: rd(c, OFF_C_WIN),
                    pos: rd(c, OFF_C_POS),
                    slab_pos: rd(c, OFF_C_SLAB_POS),
                    slab_cursor,
                    slab_marked: marked,
                };
                ptr::write(pos_ptr.add(i as usize), slot);
            }
        }
    };
    err_status(err)
}

/// Rust cutover for `sift_f2_ord_restrpos`.
///
/// # Safety
/// `scan`, `s`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_ord_restrpos(
    scan: *mut c_void,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        // SAFETY: `scan`, `s`, and `err` are valid per C-ABI contract.
        unsafe {
            let os: *mut c_void = rd(s, OFF_S_ORD);
            let sort_ptr: *mut c_void = rd(s, OFF_S_SORT);
            if !os.is_null() && !sort_ptr.is_null() {
                sift_f2as_pg_tuplesort_op(sort_ptr, 3, err);
                break 'body;
            }
            let valid =
                !os.is_null() && (*os.cast::<u8>().add(OFF_OS_MARK).cast::<COrdMark>()).valid;
            if !valid {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"ordered scan restored without a mark".as_ptr(),
                    ptr::null(),
                    err,
                );
                break 'body;
            }
            let mark: COrdMark = rd(os, OFF_OS_MARK);
            let plo: c_int = rd(os, OFF_OS_PLO);
            let phi: c_int = rd(os, OFF_OS_PHI);
            wr(os, OFF_OS_FWD, mark.fwd);
            wr(os, OFF_OS_ENDED, mark.ended);
            if mark.part < plo || mark.part > phi {
                wr(os, OFF_OS_PART, mark.part);
                wr(os, OFF_OS_NHEAP, 0i32);
                wr(os, OFF_OS_LAST, -1i32);
                break 'body;
            }
            let mut errctx = [0u64; 32];
            sift_f2as_pg_scan_errctx(scan, errctx.as_mut_ptr().cast(), true);
            let cur_part: c_int = rd(os, OFF_OS_PART);
            let cur_ncur: c_int = rd(os, OFF_OS_NCUR);
            let same_part = cur_part == mark.part && cur_ncur > 0;
            if !same_part {
                let nparts = ord_plan_nparts(os, mark.part);
                ord_part_cursors_impl(os, mark.part, 0, nparts, err);
            }
            if !err_failed(err) {
                wr(os, OFF_OS_PART, mark.part);
                let ncur: c_int = rd(os, OFF_OS_NCUR);
                if ncur != mark.ncur {
                    sift_f2as_pg_err_raise(
                        2,
                        ptr::null_mut(),
                        0,
                        c"ordered scan mark cursor count changed".as_ptr(),
                        ptr::null(),
                        err,
                    );
                } else {
                    for i in 0..ncur {
                        let c = cursor_ptr(os, i);
                        let p = mark.pos.add(i as usize).cast_const();
                        ord_cur_restore_impl(os, c, p, same_part, err);
                        if err_failed(err) {
                            break;
                        }
                    }
                }
                if !err_failed(err) {
                    wr(os, OFF_OS_LAST, mark.last);
                    heap_prime(os, err);
                }
            }
            sift_f2as_pg_scan_errctx(ptr::null_mut(), errctx.as_mut_ptr().cast(), false);
        }
    };
    err_status(err)
}

/// Rust cutover for `sift_f2_scan_sort_put`.
///
/// # Safety
/// `s`, `schema`, `views`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_scan_sort_put(
    s: *mut c_void,
    schema: *const c_void,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    r: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { scan_sort_put_impl(s, schema, tid, maybe, views, r, err) };
    err_status(err)
}

use super::migrated_ord_ops::sift_r3_pg_scan_col_keys;

pub unsafe extern "C" fn sift_r3_rs_f2_scan_col_keys(
    index: *mut c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_scan_col_keys(index, out, err) };
    err_status(err)
}
