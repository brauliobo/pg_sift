use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{call_eb, err_status, host_alloc_in, host_realloc_ptr, result_to_status};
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
use core::ptr;
use sift_abi::{HostF2Scan, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{ord_fan_in_window, ord_heap_heapify, ord_heap_sift_down};
use sift_host::SiftError;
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
        let Some(plan) = crate::views::PlanView::from_raw((*ordered).plan.cast()) else {
            return 0;
        };
        plan.partlist(part_idx as usize).map_or(0, |pl| pl.nparts)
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
unsafe fn heap_prime(os: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let ordered = &mut *os.cast::<OrderedScan>();
        let (ncur, fwd, heap_ptr) = (ordered.ncur, ordered.fwd, ordered.heap);
        let mut nheap = 0usize;
        for i in 0..ncur {
            let c = cursor_ptr(os, i);
            let h = ord_cur_head_impl(os, c, fwd)?;
            (*c.cast::<OrderedCursor>()).head = h;
            if h >= 0 {
                *heap_ptr.add(nheap) = i;
                nheap += 1;
            }
        }
        ordered.nheap = nheap as i32;
        if nheap >= 2 {
            let slice = sift_pg_base::guard::opt_slice_mut(heap_ptr, nheap);
            ord_heap_heapify(slice, |a, b| heap_before(os, a, b));
        }
        Ok(())
    }
}
unsafe fn ord_fill(os: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let ordered = &mut *os.cast::<OrderedScan>();
        loop {
            if ordered.nheap != 0 {
                return Ok(true);
            }
            call_eb(|eb| sift_f2as_pg_ord_check_interrupts(&mut *eb))?;
            let part = ordered.part + if ordered.fwd { 1 } else { -1 };
            ordered.part = part;
            if part < ordered.plo || part > ordered.phi {
                ordered.ended = true;
                return Ok(false);
            }
            let nparts = ord_plan_nparts(os, part);
            ord_part_cursors_impl(os, part, 0, nparts)?;
            heap_prime(os)?;
        }
    }
}
unsafe fn ord_next(scan: *mut HostF2Scan, os: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let ordered = &mut *os.cast::<OrderedScan>();
        if ordered.ended || !ord_fill(os)? {
            return Ok(false);
        }
        let heap_ptr = ordered.heap;
        let top = *heap_ptr;
        let c = cursor_ptr(os, top);
        let cursor = &mut *c.cast::<OrderedCursor>();
        let header = ord_row_at(cursor, ordered.stride, cursor.head);
        ord_emit_row_impl(
            scan,
            os,
            c,
            header.cast(),
            (*header).tid,
            (*header).maybe != 0,
        )?;
        ordered.last = top;
        let fwd = ordered.fwd;
        if !cursor.slab_sort.is_null() {
            cursor.slab_pos += if fwd == cursor.slab_fwd { 1 } else { -1 };
        } else {
            cursor.pos += if fwd { 1 } else { -1 };
        }
        let next_head = ord_cur_head_impl(os, c, fwd)?;
        cursor.head = next_head;
        let mut nheap = ordered.nheap;
        if next_head < 0 {
            nheap -= 1;
            *heap_ptr = *heap_ptr.add(nheap as usize);
            ordered.nheap = nheap;
        }
        if nheap > 0 {
            let slice = sift_pg_base::guard::opt_slice_mut(heap_ptr, nheap as usize);
            ord_heap_sift_down(slice, 0, |a, b| heap_before(os, a, b));
        }
        Ok(true)
    }
}
unsafe fn ord_flip(os: *mut c_void, fwd: bool) -> Result<(), SiftError> {
    unsafe {
        let ordered = &mut *os.cast::<OrderedScan>();
        if ordered.ended {
            ordered.nheap = 0;
        } else {
            if ordered.last >= 0 {
                let c = cursor_ptr(os, ordered.last);
                ord_cur_unstep_impl(os, c, ordered.fwd)?;
            }
            ordered.fwd = fwd;
            heap_prime(os)?;
        }
        ordered.ended = false;
        ordered.fwd = fwd;
        ordered.last = -1;
        Ok(())
    }
}
unsafe fn order_inputs(os: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let ordered = &mut *os.cast::<OrderedScan>();
        sift_f2as_pg_phase(7);
        let work_mem_kb = sift_f2as_pg_work_mem_kb();
        let inputs = ord_max_inputs(os).max(1) as usize;
        let metadata = size_of::<OrderedCursor>() + size_of::<c_int>();
        if let Some(win) = ord_fan_in_window(work_mem_kb, metadata, ordered.stride, inputs) {
            ordered.window_rows = win as i32;
            return Ok(());
        }
        let s = ordered.s;
        let state = &mut *s.cast::<ScanState>();
        ordered.sort_forward = ordered.fwd;
        ordered.window_rows = i32::from(u16::MAX);
        if !ordered.itup_ok {
            state.sink_leaves = ordered.all_leaves.as_ptr();
            state.nsink_leaves = ordered.nall_leaves;
        }
        call_eb(|eb| sift_f2as_pg_ord_sort_begin(s, os, &mut *eb))?;
        for i in ordered.plo..=ordered.phi {
            let n = ord_plan_nparts(os, i);
            for p in 0..n.max(1) {
                call_eb(|eb| sift_f2as_pg_ord_check_interrupts(&mut *eb))?;
                ord_part_cursors_impl(os, i, p, (p + 1).min(n))?;
                for k in 0..ordered.ncur {
                    ord_cur_sort_impl(os, cursor_ptr(os, k))?;
                }
            }
        }
        ord_end_slabs_impl(os)?;
        ordered.mat_valid = false;
        call_eb(|eb| sift_f2as_pg_tuplesort_op(state.sort, 0, eb))
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_gettuple(
    scan: *mut HostF2Scan,
    s: *mut c_void,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let state = &mut *s.cast::<ScanState>();
        if state.ord.is_null() && !state.ord_off {
            match call_eb(|eb| sift_f2as_pg_ord_native_order_matches(scan.cast(), &mut *eb)) {
                Ok(matches) => state.ord_off = !matches,
                Err(e) => {
                    let _ = result_to_status(err, Err(e));
                    return false;
                }
            }
        }
        if state.ord_off || dir == 0 {
            return scan_amgettuple_impl(scan, dir, err);
        }
        let mut errctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.cast(), errctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<bool, SiftError> {
            if state.ord.is_null() {
                let os = ord_begin_init_impl(scan, dir > 0)?;
                state.ord = os;
                if !(*os.cast::<OrderedScan>()).ended {
                    order_inputs(os)?;
                }
                if !state.sort.is_null() {
                    ord_sorted_gettuple_impl(scan, dir)
                } else {
                    ord_next(scan, os)
                }
            } else if !state.sort.is_null() {
                ord_sorted_gettuple_impl(scan, dir)
            } else {
                let os = state.ord;
                let fwd = (*os.cast::<OrderedScan>()).fwd;
                if (dir > 0) != fwd {
                    ord_flip(os, !fwd)?;
                }
                ord_next(scan, os)
            }
        })();
        sift_f2as_pg_scan_errctx(ptr::null_mut(), errctx.as_mut_ptr().cast(), false);
        match res {
            Ok(v) => v,
            Err(e) => {
                let _ = result_to_status(err, Err(e));
                false
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_markpos(s: *mut c_void, err: &mut SiftErrBuf) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let state = &*s.cast::<ScanState>();
            let os = state.ord;
            if os.is_null() {
                return call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        0,
                        ptr::null_mut(),
                        0,
                        c"sift_col ordered scan cannot mark position before the first tuple"
                            .as_ptr(),
                        c"".as_ptr(),
                        eb,
                    );
                });
            }
            if !state.sort.is_null() {
                return call_eb(|eb| sift_f2as_pg_tuplesort_op(state.sort, 2, eb));
            }
            let ordered = &mut *os.cast::<OrderedScan>();
            let ncur = ordered.ncur;
            let need = (ncur.max(1) as usize) * size_of::<COrdPos>();
            let pos_ptr = if ordered.mark.pos.is_null() {
                host_alloc_in(state.cx, need, 8, false).cast::<COrdPos>()
            } else {
                host_realloc_ptr(ordered.mark.pos.cast(), need).cast::<COrdPos>()
            };
            ordered.mark = COrdMark {
                valid: true,
                fwd: ordered.fwd,
                ended: ordered.ended,
                part: ordered.part,
                last: ordered.last,
                ncur,
                pos: pos_ptr,
            };
            for i in 0..ncur {
                let cursor = &*cursor_ptr(os, i).cast::<OrderedCursor>();
                let marked = !cursor.slab_sort.is_null();
                if marked && cursor.slab_cursor >= 0 {
                    call_eb(|eb| sift_f2as_pg_tuplesort_op(cursor.slab_sort, 2, eb))?;
                }
                ptr::write(
                    pos_ptr.add(i as usize),
                    COrdPos {
                        loaded: cursor.loaded,
                        win: cursor.win,
                        pos: cursor.pos,
                        slab_pos: cursor.slab_pos,
                        slab_cursor: cursor.slab_cursor,
                        slab_marked: marked,
                    },
                );
            }
            Ok(())
        })();
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_restrpos(
    scan: *mut HostF2Scan,
    s: *mut c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let state = &*s.cast::<ScanState>();
        let os = state.ord;
        if !os.is_null() && !state.sort.is_null() {
            let _ = result_to_status(
                err,
                call_eb(|eb| sift_f2as_pg_tuplesort_op(state.sort, 3, eb)),
            );
            return;
        }
        if os.is_null() || !(*os.cast::<OrderedScan>()).mark.valid {
            sift_f2as_pg_err_raise(
                2,
                ptr::null_mut(),
                0,
                c"ordered scan restored without a mark".as_ptr(),
                ptr::null(),
                err,
            );
            return;
        }
        let ordered = &mut *os.cast::<OrderedScan>();
        let mark = ordered.mark;
        ordered.fwd = mark.fwd;
        ordered.ended = mark.ended;
        if mark.part < ordered.plo || mark.part > ordered.phi {
            ordered.part = mark.part;
            ordered.nheap = 0;
            ordered.last = -1;
            return;
        }
        let mut errctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.cast(), errctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<(), SiftError> {
            let same_part = ordered.part == mark.part && ordered.ncur > 0;
            if !same_part {
                let nparts = ord_plan_nparts(os, mark.part);
                ord_part_cursors_impl(os, mark.part, 0, nparts)?;
            }
            ordered.part = mark.part;
            if ordered.ncur != mark.ncur {
                return call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        2,
                        ptr::null_mut(),
                        0,
                        c"ordered scan mark cursor count changed".as_ptr(),
                        ptr::null(),
                        eb,
                    );
                });
            }
            for i in 0..ordered.ncur {
                ord_cur_restore_impl(os, cursor_ptr(os, i), mark.pos.add(i as usize), same_part)?;
            }
            ordered.last = mark.last;
            heap_prime(os)
        })();
        sift_f2as_pg_scan_errctx(ptr::null_mut(), errctx.as_mut_ptr().cast(), false);
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_scan_sort_put(
    s: *mut c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    r: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let _ = result_to_status(err, scan_sort_put_impl(s, schema, tid, maybe, views, r));
    }
}
use crate::proj::ord::sift_r3_pg_scan_col_keys;
pub unsafe fn sift_r3_rs_f2_scan_col_keys(
    index: *mut HostRel,
    out: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_scan_col_keys(index, out.cast(), err) };
    err_status(err)
}
