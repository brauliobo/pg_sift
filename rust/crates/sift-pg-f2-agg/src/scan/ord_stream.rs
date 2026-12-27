use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{err_failed, err_status, finish_out, host_alloc_in, host_realloc_ptr};
use crate::leaf::pg::{
    sift_f2as_pg_err_raise, sift_f2as_pg_ord_check_interrupts,
    sift_f2as_pg_ord_native_order_matches, sift_f2as_pg_ord_sort_begin, sift_f2as_pg_phase,
    sift_f2as_pg_scan_errctx, sift_f2as_pg_tuplesort_op, sift_f2as_pg_work_mem_kb,
};
use crate::scan::am_exec::scan_amgettuple_impl;
use crate::scan::ord_cursor::{
    COrdPos, COrdRow, ord_cur_head_impl, ord_cur_restore_impl, ord_cur_sort_impl,
    ord_cur_unstep_impl, ord_row_cmp,
};
use crate::scan::ord_exec::{
    ord_begin_init_impl, ord_emit_row_impl, ord_end_slabs_impl, ord_part_cursors_impl,
    ord_sorted_gettuple_impl, scan_sort_put_impl,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostF2Scan, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{ord_fan_in_window, ord_heap_heapify, ord_heap_sift_down};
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
unsafe fn cursor_ptr(os: *mut c_void, idx: c_int) -> *mut c_void {
    let ordered = os.cast::<OrderedScan>();
    unsafe { (*ordered).cur.add(idx as usize).cast() }
}
#[inline]
unsafe fn ord_row_at(cursor: &OrderedCursor, stride: usize, idx: c_int) -> *const COrdRow {
    unsafe { cursor.rows.add(idx as usize * stride).cast() }
}
#[inline]
unsafe fn ord_plan_nparts(os: *const c_void, part_idx: c_int) -> c_int {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let plan = (*ordered).plan;
        let partlists = (*plan).partlists;
        (*partlists.add(part_idx as usize)).nparts
    }
}
#[inline]
unsafe fn ord_max_inputs(os: *const c_void) -> c_int {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let plo: c_int = (*ordered).plo;
        let phi: c_int = (*ordered).phi;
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
    let ordered = os.cast::<OrderedScan>();
    let (mut c, fwd) = unsafe {
        let base = (*ordered).cur;
        let ca = &*base.add(a as usize);
        let cb = &*base.add(b as usize);
        let stride = (*ordered).stride;
        let ra = ord_row_at(ca, stride, ca.head);
        let rb = ord_row_at(cb, stride, cb.head);
        let cmp = ord_row_cmp(os, ra, rb);
        let fwd: bool = (*ordered).fwd;
        (cmp, fwd)
    };
    if !fwd {
        c = -c;
    }
    c < 0 || (c == 0 && a < b)
}
unsafe fn heap_prime(os: *mut c_void, err: *mut SiftErrBuf) {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let ncur: c_int = (*ordered).ncur;
        let fwd: bool = (*ordered).fwd;
        let heap_ptr: *mut i32 = (*ordered).heap;
        let mut nheap = 0usize;
        for i in 0..ncur {
            let c = cursor_ptr(os, i);
            let cursor = c.cast::<OrderedCursor>();
            let h = ord_cur_head_impl(os, c, fwd, err);
            return_on_error!(err);
            (*cursor).head = h;
            if h >= 0 {
                *heap_ptr.add(nheap) = i;
                nheap += 1;
            }
        }
        (*ordered).nheap = nheap as c_int;
        if nheap >= 2 {
            let slice = slice::from_raw_parts_mut(heap_ptr, nheap);
            ord_heap_heapify(slice, |a, b| heap_before(os, a, b));
        }
    }
}
unsafe fn ord_fill(os: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        loop {
            let nheap: c_int = (*ordered).nheap;
            if nheap != 0 {
                return true;
            }
            sift_f2as_pg_ord_check_interrupts(err);
            return_on_error!(err, false);
            let fwd: bool = (*ordered).fwd;
            let part: c_int = (*ordered).part + if fwd { 1 } else { -1 };
            (*ordered).part = part;
            let plo: c_int = (*ordered).plo;
            let phi: c_int = (*ordered).phi;
            if part < plo || part > phi {
                (*ordered).ended = true;
                return false;
            }
            let nparts = ord_plan_nparts(os, part);
            ord_part_cursors_impl(os, part, 0, nparts, err);
            return_on_error!(err, false);
            heap_prime(os, err);
            return_on_error!(err, false);
        }
    }
}
unsafe fn ord_next(scan: *mut HostF2Scan, os: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let ended: bool = (*ordered).ended;
        if ended || !ord_fill(os, err) || err_failed(err) {
            return false;
        }
        let heap_ptr: *mut i32 = (*ordered).heap;
        let top = *heap_ptr;
        let c = cursor_ptr(os, top);
        let cursor = c.cast::<OrderedCursor>();
        let head: c_int = (*cursor).head;
        let header = ord_row_at(&*cursor, (*ordered).stride, head);
        let tid = (*header).tid;
        let maybe = (*header).maybe != 0;
        ord_emit_row_impl(scan, os, c, header.cast(), tid, maybe, err);
        return_on_error!(err, false);
        (*ordered).last = top;
        let fwd: bool = (*ordered).fwd;
        let slab_sort: *mut c_void = (*cursor).slab_sort;
        if !slab_sort.is_null() {
            let slab_fwd: bool = (*cursor).slab_fwd;
            let cur_pos: i64 = (*cursor).slab_pos;
            (*cursor).slab_pos = cur_pos + if fwd == slab_fwd { 1 } else { -1 };
        } else {
            let cur_pos: c_int = (*cursor).pos;
            (*cursor).pos = cur_pos + if fwd { 1 } else { -1 };
        }
        let next_head = ord_cur_head_impl(os, c, fwd, err);
        return_on_error!(err, false);
        (*cursor).head = next_head;
        let mut nheap: c_int = (*ordered).nheap;
        if next_head < 0 {
            nheap -= 1;
            *heap_ptr = *heap_ptr.add(nheap as usize);
            (*ordered).nheap = nheap;
        }
        if nheap > 0 {
            let slice = slice::from_raw_parts_mut(heap_ptr, nheap as usize);
            ord_heap_sift_down(slice, 0, |a, b| heap_before(os, a, b));
        }
        true
    }
}
unsafe fn ord_flip(os: *mut c_void, fwd: bool, err: *mut SiftErrBuf) {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        if (*ordered).ended {
            (*ordered).nheap = 0i32;
        } else {
            let last: c_int = (*ordered).last;
            if last >= 0 {
                let old_fwd: bool = (*ordered).fwd;
                let c = cursor_ptr(os, last);
                ord_cur_unstep_impl(os, c, old_fwd, err);
                return_on_error!(err);
            }
            (*ordered).fwd = fwd;
            heap_prime(os, err);
            return_on_error!(err);
        }
        (*ordered).ended = false;
        (*ordered).fwd = fwd;
        (*ordered).last = -1i32;
    }
}
unsafe fn order_inputs(os: *mut c_void, err: *mut SiftErrBuf) {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        sift_f2as_pg_phase(7);
        let work_mem_kb = sift_f2as_pg_work_mem_kb();
        let stride: usize = (*ordered).stride;
        let inputs = ord_max_inputs(os).max(1) as usize;
        let metadata = size_of::<OrderedCursor>() + size_of::<c_int>();
        if let Some(win) = ord_fan_in_window(work_mem_kb, metadata, stride, inputs) {
            (*ordered).window_rows = win as c_int;
            return;
        }
        let fwd: bool = (*ordered).fwd;
        let itup_ok: bool = (*ordered).itup_ok;
        let s: *mut c_void = (*ordered).s;
        let state = s.cast::<ScanState>();
        (*ordered).sort_forward = fwd;
        (*ordered).window_rows = i32::from(u16::MAX);
        if !itup_ok {
            let all_leaves = (&raw mut (*ordered).all_leaves).cast::<c_int>();
            let nall: c_int = (*ordered).nall_leaves;
            (*state).sink_leaves = all_leaves;
            (*state).nsink_leaves = nall;
        }
        sift_f2as_pg_ord_sort_begin(s, os, err);
        return_on_error!(err);
        let plo: c_int = (*ordered).plo;
        let phi: c_int = (*ordered).phi;
        for i in plo..=phi {
            let n = ord_plan_nparts(os, i);
            let np = n.max(1);
            for p in 0..np {
                sift_f2as_pg_ord_check_interrupts(err);
                return_on_error!(err);
                ord_part_cursors_impl(os, i, p, (p + 1).min(n), err);
                return_on_error!(err);
                let ncur: c_int = (*ordered).ncur;
                for k in 0..ncur {
                    let c = cursor_ptr(os, k);
                    ord_cur_sort_impl(os, c, err);
                    return_on_error!(err);
                }
            }
        }
        ord_end_slabs_impl(os, err);
        return_on_error!(err);
        (*ordered).mat_valid = false;
        let sort_ptr: *mut c_void = (*state).sort;
        sift_f2as_pg_tuplesort_op(sort_ptr, 0, err);
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_gettuple(
    scan: *mut HostF2Scan,
    s: *mut c_void,
    dir: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let state = s.cast::<ScanState>();
    unsafe {
        let _res: bool = 'body: {
            let mut os: *mut c_void = (*state).ord;
            let mut ord_off: bool = (*state).ord_off;
            if os.is_null() && !ord_off {
                let matches = sift_f2as_pg_ord_native_order_matches(scan, err);
                if err_failed(err) {
                    break 'body false;
                }
                ord_off = !matches;
                (*state).ord_off = ord_off;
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
                    (*state).ord = os;
                    if !(*os.cast::<OrderedScan>()).ended {
                        order_inputs(os, err);
                    }
                    if err_failed(err) {
                        false
                    } else if !(*state).sort.is_null() {
                        ord_sorted_gettuple_impl(scan, dir, err)
                    } else {
                        ord_next(scan, os, err)
                    }
                }
            } else if !(*state).sort.is_null() {
                ord_sorted_gettuple_impl(scan, dir, err)
            } else {
                let fwd: bool = (*os.cast::<OrderedScan>()).fwd;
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
        };
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_markpos(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let state = s.cast::<ScanState>();
    'body: {
        unsafe {
            let os: *mut c_void = (*state).ord;
            let ordered = os.cast::<OrderedScan>();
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
            let sort_ptr: *mut c_void = (*state).sort;
            if !sort_ptr.is_null() {
                sift_f2as_pg_tuplesort_op(sort_ptr, 2, err);
                break 'body;
            }
            let ncur: c_int = (*ordered).ncur;
            let need = (ncur.max(1) as usize) * size_of::<COrdPos>();
            let mark = &mut (*ordered).mark;
            let scx = (*state).cx;
            let pos_ptr = if mark.pos.is_null() {
                host_alloc_in(scx, need, 8, false).cast::<COrdPos>()
            } else {
                host_realloc_ptr(mark.pos.cast(), need).cast::<COrdPos>()
            };
            *mark = COrdMark {
                valid: true,
                fwd: (*ordered).fwd,
                ended: (*ordered).ended,
                part: (*ordered).part,
                last: (*ordered).last,
                ncur,
                pos: pos_ptr,
            };
            for i in 0..ncur {
                let c = cursor_ptr(os, i);
                let cursor = c.cast::<OrderedCursor>();
                let slab_sort: *mut c_void = (*cursor).slab_sort;
                let slab_cursor: i64 = (*cursor).slab_cursor;
                let marked = !slab_sort.is_null();
                if marked && slab_cursor >= 0 {
                    sift_f2as_pg_tuplesort_op(slab_sort, 2, err);
                    if err_failed(err) {
                        break 'body;
                    }
                }
                let slot = COrdPos {
                    loaded: (*cursor).loaded,
                    win: (*cursor).win,
                    pos: (*cursor).pos,
                    slab_pos: (*cursor).slab_pos,
                    slab_cursor,
                    slab_marked: marked,
                };
                ptr::write(pos_ptr.add(i as usize), slot);
            }
        }
    };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_restrpos(
    scan: *mut HostF2Scan,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let state = s.cast::<ScanState>();
    'body: {
        unsafe {
            let os: *mut c_void = (*state).ord;
            let ordered = os.cast::<OrderedScan>();
            let sort_ptr: *mut c_void = (*state).sort;
            if !os.is_null() && !sort_ptr.is_null() {
                sift_f2as_pg_tuplesort_op(sort_ptr, 3, err);
                break 'body;
            }
            let valid = !os.is_null() && (*ordered).mark.valid;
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
            let mark: COrdMark = (*ordered).mark;
            let plo: c_int = (*ordered).plo;
            let phi: c_int = (*ordered).phi;
            (*ordered).fwd = mark.fwd;
            (*ordered).ended = mark.ended;
            if mark.part < plo || mark.part > phi {
                (*ordered).part = mark.part;
                (*ordered).nheap = 0i32;
                (*ordered).last = -1i32;
                break 'body;
            }
            let mut errctx = [0u64; 32];
            sift_f2as_pg_scan_errctx(scan, errctx.as_mut_ptr().cast(), true);
            let cur_part: c_int = (*ordered).part;
            let cur_ncur: c_int = (*ordered).ncur;
            let same_part = cur_part == mark.part && cur_ncur > 0;
            if !same_part {
                let nparts = ord_plan_nparts(os, mark.part);
                ord_part_cursors_impl(os, mark.part, 0, nparts, err);
            }
            if !err_failed(err) {
                (*ordered).part = mark.part;
                let ncur: c_int = (*ordered).ncur;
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
                    (*ordered).last = mark.last;
                    heap_prime(os, err);
                }
            }
            sift_f2as_pg_scan_errctx(ptr::null_mut(), errctx.as_mut_ptr().cast(), false);
        }
    };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2_scan_sort_put(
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
use crate::proj::ord::sift_r3_pg_scan_col_keys;
pub unsafe extern "C" fn sift_r3_rs_f2_scan_col_keys(
    index: *mut HostRel,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_scan_col_keys(index, out, err) };
    err_status(err)
}
