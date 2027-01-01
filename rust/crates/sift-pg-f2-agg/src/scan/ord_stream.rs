use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{call_eb, err_status, result_to_status};
use crate::leaf::pg::{
    sift_f2as_pg_err_raise, sift_f2as_pg_ord_check_interrupts, sift_f2as_pg_ord_native_order_matches,
    sift_f2as_pg_ord_sort_begin, sift_f2as_pg_phase, sift_f2as_pg_scan_errctx, sift_f2as_pg_tuplesort_op,
    sift_f2as_pg_work_mem_kb,
};
use crate::scan::am_exec::scan_amgettuple_impl;
use crate::scan::ord_cursor::{
    COrdPos, COrdRow, ord_cur_head_impl, ord_cur_restore_impl, ord_cur_sort_impl, ord_cur_unstep_impl, ord_row_cmp_ref,
};
use crate::scan::ord_exec::{
    ord_begin_init_impl, ord_emit_row_impl, ord_end_slabs_impl, ord_part_cursors_impl, ord_sorted_gettuple_impl,
    scan_sort_put_impl,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::heap::{heapify, sift_down};
use sift_abi::{HostF2Scan, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::ord_fan_in_window;
use sift_host::SiftError;
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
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
unsafe fn ord_row_at(cursor: &OrderedCursor, stride: usize, idx: c_int) -> *const COrdRow {
    unsafe { cursor.rows.add(idx as usize * stride).cast() }
}
#[inline]
unsafe fn heap_before(ordered: &OrderedScan, a: i32, b: i32) -> bool {
    let cursors = ordered.cursors();
    let (ca, cb) = (&cursors[a as usize], &cursors[b as usize]);
    let mut c = unsafe {
        let ra = &*ord_row_at(ca, ordered.stride, ca.head);
        let rb = &*ord_row_at(cb, ordered.stride, cb.head);
        ord_row_cmp_ref(ordered, ra, rb)
    };
    if !ordered.fwd {
        c = -c;
    }
    c < 0 || (c == 0 && a < b)
}
unsafe fn heap_prime(ordered: &mut OrderedScan) -> Result<(), SiftError> {
    unsafe {
        let (ncur, fwd, heap_ptr) = (ordered.ncur, ordered.fwd, ordered.heap);
        let mut nheap = 0usize;
        for i in 0..ncur as usize {
            let h = ord_cur_head_impl(ordered, i, fwd)?;
            ordered.cursors_mut()[i].head = h;
            if h >= 0 {
                *heap_ptr.add(nheap) = i as i32;
                nheap += 1;
            }
        }
        ordered.nheap = nheap as i32;
        heapify(sift_pg_base::guard::opt_slice_mut(heap_ptr, nheap), |&a, &b| heap_before(ordered, a, b));
        Ok(())
    }
}
unsafe fn ord_fill(ordered: &mut OrderedScan) -> Result<bool, SiftError> {
    unsafe {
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
            let nparts = ordered.plan_nparts(part);
            ord_part_cursors_impl(ordered, part, 0, nparts)?;
            heap_prime(ordered)?;
        }
    }
}
unsafe fn ord_next(scan: *mut HostF2Scan, ordered: &mut OrderedScan) -> Result<bool, SiftError> {
    unsafe {
        if ordered.ended || !ord_fill(ordered)? {
            return Ok(false);
        }
        let heap_ptr = ordered.heap;
        let top = *heap_ptr;
        let top_u = top as usize;
        let (header_ptr, tid, maybe) = {
            let cursor = &ordered.cursors()[top_u];
            let header = ord_row_at(cursor, ordered.stride, cursor.head);
            (header, (*header).tid, (*header).maybe != 0)
        };
        ord_emit_row_impl(scan, ordered, top_u, header_ptr.cast(), tid, maybe)?;
        ordered.last = top;
        let fwd = ordered.fwd;
        {
            let cursor = &mut ordered.cursors_mut()[top_u];
            if !cursor.slab_sort.is_null() {
                cursor.slab_pos += if fwd == cursor.slab_fwd { 1 } else { -1 };
            } else {
                cursor.pos += if fwd { 1 } else { -1 };
            }
        }
        let next_head = ord_cur_head_impl(ordered, top_u, fwd)?;
        ordered.cursors_mut()[top_u].head = next_head;
        let mut nheap = ordered.nheap;
        if next_head < 0 {
            nheap -= 1;
            *heap_ptr = *heap_ptr.add(nheap as usize);
            ordered.nheap = nheap;
        }
        let heap = sift_pg_base::guard::opt_slice_mut(heap_ptr, nheap as usize);
        sift_down(heap, 0, |&a, &b| heap_before(ordered, a, b));
        Ok(true)
    }
}
unsafe fn ord_flip(ordered: &mut OrderedScan, fwd: bool) -> Result<(), SiftError> {
    unsafe {
        if ordered.ended {
            ordered.nheap = 0;
        } else {
            if ordered.last >= 0 {
                let last = ordered.last as usize;
                let cur_fwd = ordered.fwd;
                ord_cur_unstep_impl(ordered, last, cur_fwd)?;
            }
            ordered.fwd = fwd;
            heap_prime(ordered)?;
        }
        ordered.ended = false;
        ordered.fwd = fwd;
        ordered.last = -1;
        Ok(())
    }
}
unsafe fn order_inputs(ordered: &mut OrderedScan) -> Result<(), SiftError> {
    unsafe {
        sift_f2as_pg_phase(7);
        let work_mem_kb = sift_f2as_pg_work_mem_kb();
        let inputs = ordered.max_inputs().max(1) as usize;
        let metadata = size_of::<OrderedCursor>() + size_of::<c_int>();
        if let Some(win) = ord_fan_in_window(work_mem_kb, metadata, ordered.stride, inputs) {
            ordered.window_rows = win as i32;
            return Ok(());
        }
        let s = ordered.s;
        let state = ScanState::of(s);
        ordered.sort_forward = ordered.fwd;
        ordered.window_rows = i32::from(u16::MAX);
        if !ordered.itup_ok {
            state.sink_leaves.set(ordered.all_leaves.as_ptr());
            state.nsink_leaves.set(ordered.nall_leaves);
        }
        call_eb(|eb| sift_f2as_pg_ord_sort_begin(s, ptr::from_mut(ordered).cast(), &mut *eb))?;
        for i in ordered.plo..=ordered.phi {
            let n = ordered.plan_nparts(i);
            for p in 0..n.max(1) {
                call_eb(|eb| sift_f2as_pg_ord_check_interrupts(&mut *eb))?;
                ord_part_cursors_impl(ordered, i, p, (p + 1).min(n))?;
                for k in 0..ordered.ncur as usize {
                    ord_cur_sort_impl(ordered, k)?;
                }
            }
        }
        ord_end_slabs_impl(ordered)?;
        ordered.mat_valid = false;
        call_eb(|eb| sift_f2as_pg_tuplesort_op(state.sort.get(), 0, eb))
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_gettuple(
    scan: *mut HostF2Scan,
    state: &ScanState,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if state.ord.get().is_null() && !state.ord_off.get() {
            match call_eb(|eb| sift_f2as_pg_ord_native_order_matches(scan.cast(), &mut *eb)) {
                Ok(matches) => state.ord_off.set(!matches),
                Err(e) => {
                    let _ = result_to_status(err, Err(e));
                    return false;
                }
            }
        }
        if state.ord_off.get() || dir == 0 {
            return scan_amgettuple_impl(scan, dir, err);
        }
        let mut errctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.cast(), errctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<bool, SiftError> {
            if state.ord.get().is_null() {
                let os = ord_begin_init_impl(scan, dir > 0)?;
                state.ord.set(os);
                let ordered = &mut *os.cast::<OrderedScan>();
                if !ordered.ended {
                    order_inputs(ordered)?;
                }
                if !state.sort.get().is_null() { ord_sorted_gettuple_impl(scan, dir) } else { ord_next(scan, ordered) }
            } else if !state.sort.get().is_null() {
                ord_sorted_gettuple_impl(scan, dir)
            } else {
                let ordered = &mut *state.ord.get().cast::<OrderedScan>();
                let fwd = ordered.fwd;
                if (dir > 0) != fwd {
                    ord_flip(ordered, !fwd)?;
                }
                ord_next(scan, ordered)
            }
        })();
        sift_f2as_pg_scan_errctx(ptr::null_mut(), errctx.as_mut_ptr().cast(), false);
        crate::common::or_err(err, res, false)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2_ord_markpos(state: &ScanState, err: &mut SiftErrBuf) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let os = state.ord.get();
            if os.is_null() {
                return call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        0,
                        ptr::null_mut(),
                        0,
                        c"sift_col ordered scan cannot mark position before the first tuple".as_ptr(),
                        c"".as_ptr(),
                        eb,
                    );
                });
            }
            if !state.sort.get().is_null() {
                return call_eb(|eb| sift_f2as_pg_tuplesort_op(state.sort.get(), 2, eb));
            }
            let ordered = &mut *os.cast::<OrderedScan>();
            let ncur = ordered.ncur;
            let need = (ncur.max(1) as usize) * size_of::<COrdPos>();
            let pos_ptr = if ordered.mark.pos.is_null() {
                palloc_aligned_in_checked(state.cx.get(), need, 8, false)?.cast::<COrdPos>()
            } else {
                repalloc_checked(ordered.mark.pos.cast(), need)?.cast::<COrdPos>()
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
            for (i, cursor) in ordered.cursors().iter().enumerate() {
                let marked = !cursor.slab_sort.is_null();
                if marked && cursor.slab_cursor >= 0 {
                    call_eb(|eb| sift_f2as_pg_tuplesort_op(cursor.slab_sort, 2, eb))?;
                }
                ptr::write(
                    pos_ptr.add(i),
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
pub(crate) unsafe fn sift_r3_rs_f2_ord_restrpos(scan: *mut HostF2Scan, state: &ScanState, err: &mut SiftErrBuf) {
    unsafe {
        let os = state.ord.get();
        if !os.is_null() && !state.sort.get().is_null() {
            let _ = result_to_status(err, call_eb(|eb| sift_f2as_pg_tuplesort_op(state.sort.get(), 3, eb)));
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
                let nparts = ordered.plan_nparts(mark.part);
                ord_part_cursors_impl(ordered, mark.part, 0, nparts)?;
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
            for i in 0..ordered.ncur as usize {
                ord_cur_restore_impl(ordered, i, &*mark.pos.add(i), same_part)?;
            }
            ordered.last = mark.last;
            heap_prime(ordered)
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
        let _ = result_to_status(err, scan_sort_put_impl(ScanState::of(s), schema, tid, maybe, views, r));
    }
}
use crate::proj::ord::sift_r3_pg_scan_col_keys;
pub unsafe fn sift_r3_rs_f2_scan_col_keys(index: *mut HostRel, out: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_pg_scan_col_keys(index, out.cast(), err) };
    err_status(err)
}
