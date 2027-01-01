use super::layout::{OrderedCursor, OrderedScan};
use crate::common::result_to_status;
use crate::leaf::pg::{CF2Batch, sift_f2as_pg_phase};
use crate::scan::ord_exec::{ord_cur_load_impl, ord_sink_impl, ord_slab_restore_impl, ord_slab_seek_impl};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{OrdWin, ord_cur_granule_lookup, ord_req_keep, ord_row_cmp_keys};
use sift_host::SiftError;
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
pub(crate) fn ord_row_cmp_ref(ordered: &OrderedScan, ra: &COrdRow, rb: &COrdRow) -> c_int {
    let nkey = ordered.nkey.max(0) as usize;
    ord_row_cmp_keys(
        nkey,
        &ordered.desc[..nkey],
        &ordered.nulls_first[..nkey],
        &ra.key[..nkey],
        ra.knull,
        ra.tid,
        &rb.key[..nkey],
        rb.knull,
        rb.tid,
    )
}
pub unsafe extern "C" fn ord_row_cmp(os: *const c_void, a: *const COrdRow, b: *const COrdRow) -> c_int {
    // SAFETY: called by `qsort_r` with valid `OrderedScan` and `COrdRow` pointers.
    unsafe { ord_row_cmp_ref(&*os.cast::<OrderedScan>(), &*a, &*b) }
}
pub(crate) unsafe fn ord_cur_granule(cursor: &OrderedCursor, gi: u32) -> u32 {
    unsafe {
        let items = cursor.spans.items;
        let nspans = cursor.nspans.max(0) as usize;
        let (ends_ptr, spans) = (cursor.span_ends, sift_pg_base::guard::opt_slice(items, nspans));
        let ends = if !ends_ptr.is_null() { Some(sift_pg_base::guard::opt_slice(ends_ptr, nspans)) } else { None };
        ord_cur_granule_lookup(spans, ends, gi)
    }
}
unsafe fn req_all(cursor: &OrderedCursor, gi: u32) -> OrdReq {
    unsafe {
        let g = ord_cur_granule(cursor, gi);
        let pin = &*cursor.pin;
        let hi = pin.granules()[g as usize].nrows;
        OrdReq { w: OrdWin { gi, lo: 0, hi }, keep: 0 }
    }
}
fn req_keep(ordered: &OrderedScan, cursor: &OrderedCursor, mut r: OrdReq) -> OrdReq {
    r.keep = ord_req_keep(cursor.cached, cursor.nwin, ordered.window_rows);
    r
}
unsafe fn win_first(ordered: &OrderedScan, cursor: &OrderedCursor, fwd: bool) -> OrdReq {
    unsafe {
        if cursor.pin.is_null() {
            return OrdReq::default();
        }
        let ngran = cursor.ngran;
        let gi = if fwd { 0 } else { ngran - 1 };
        req_keep(ordered, cursor, req_all(cursor, gi))
    }
}
unsafe fn win_next(ordered: &OrderedScan, cursor: &OrderedCursor, fwd: bool) -> Option<OrdReq> {
    unsafe {
        if cursor.pin.is_null() {
            return None;
        }
        let (p, ngran) = (cursor.win, cursor.ngran);
        let here = req_all(cursor, p.gi);
        let base = if if fwd { p.hi < here.w.hi } else { p.lo > 0 } {
            if fwd {
                OrdReq { w: OrdWin { gi: p.gi, lo: p.hi, hi: here.w.hi }, keep: 0 }
            } else {
                OrdReq { w: OrdWin { gi: p.gi, lo: 0, hi: p.lo }, keep: 0 }
            }
        } else if if fwd { p.gi + 1 < ngran } else { p.gi > 0 } {
            let next_gi = if fwd { p.gi + 1 } else { p.gi - 1 };
            req_all(cursor, next_gi)
        } else {
            return None;
        };
        Some(req_keep(ordered, cursor, base))
    }
}
unsafe fn win_before(cursor: &OrderedCursor, fwd: bool) -> OrdReq {
    unsafe {
        let p = cursor.win;
        let here = req_all(cursor, p.gi);
        if if fwd { p.lo > 0 } else { p.hi < here.w.hi } {
            if fwd {
                OrdReq { w: OrdWin { gi: p.gi, lo: 0, hi: p.lo }, keep: 0 }
            } else {
                OrdReq { w: OrdWin { gi: p.gi, lo: p.hi, hi: here.w.hi }, keep: 0 }
            }
        } else {
            let prev_gi = if fwd { p.gi - 1 } else { p.gi + 1 };
            req_all(cursor, prev_gi)
        }
    }
}
pub(crate) unsafe fn ord_cur_init(
    ordered: &mut OrderedScan,
    cursor: *mut OrderedCursor,
    e: *const sift_pg_table::types::CSiftPartitionEntry,
    d: *const sift_pg_agg_exec::f2_proj::CSiftPartDesc,
    tv: *const sift_pg_f2_storage::storage::abi::structs::CSiftPartTailView,
    manifest_ver: u64,
    px: Option<&sift_abi::HostPendingIndex>,
) {
    unsafe {
        cursor.write_bytes(0, 1);
        let cursor = &mut *cursor;
        cursor.os = core::ptr::from_mut(ordered).cast();
        cursor.e = e;
        cursor.d = d;
        cursor.tv = tv;
        cursor.manifest_ver = manifest_ver;
        cursor.px = px.map_or(core::ptr::null_mut(), |h| h.as_ptr());
        cursor.cdmap_cx = ordered.pcx;
        cursor.ngran = 1;
    }
}
pub(crate) unsafe fn ord_cur_sort_impl(ordered: &mut OrderedScan, idx: usize) -> Result<(), SiftError> {
    unsafe {
        sift_f2as_pg_phase(6);
        let (ngran, has_pin) = {
            let cursor = &ordered.cursors()[idx];
            (cursor.ngran, !cursor.pin.is_null())
        };
        for i in 0..ngran {
            let q = if has_pin { req_all(&ordered.cursors()[idx], i) } else { OrdReq::default() };
            ord_cur_load_impl(ordered, idx, q.w.gi, q.w.lo, q.w.hi, q.keep, true)?;
        }
        Ok(())
    }
}
unsafe fn cur_enter(ordered: &mut OrderedScan, idx: usize, q: OrdReq, fwd: bool) -> Result<(), SiftError> {
    unsafe {
        ord_cur_load_impl(ordered, idx, q.w.gi, q.w.lo, q.w.hi, q.keep, fwd)?;
        let cursor = &mut ordered.cursors_mut()[idx];
        cursor.nwin += 1;
        cursor.pos = if fwd { 0 } else { cursor.nrows };
        Ok(())
    }
}
pub(crate) unsafe fn ord_cur_head_impl(ordered: &mut OrderedScan, idx: usize, fwd: bool) -> Result<c_int, SiftError> {
    unsafe {
        if !ordered.cursors()[idx].loaded {
            if ordered.cursors()[idx].ngran == 0 {
                return Ok(-1);
            }
            let q = win_first(ordered, &ordered.cursors()[idx], fwd);
            cur_enter(ordered, idx, q, fwd)?;
        }
        if !ordered.cursors()[idx].slab_sort.is_null() {
            let (want, slab_nrows) = {
                let cursor = &ordered.cursors()[idx];
                (if fwd == cursor.slab_fwd { cursor.slab_pos } else { cursor.slab_pos - 1 }, cursor.slab_nrows)
            };
            if want < 0 || want >= slab_nrows {
                return Ok(-1);
            }
            ord_slab_seek_impl(ordered, idx, want)?;
            return Ok(0);
        }
        loop {
            {
                let cursor = &ordered.cursors()[idx];
                if if fwd { cursor.pos < cursor.nrows } else { cursor.pos > 0 } {
                    return Ok(if fwd { cursor.pos } else { cursor.pos - 1 });
                }
            }
            let Some(q) = win_next(ordered, &ordered.cursors()[idx], fwd) else {
                return Ok(-1);
            };
            cur_enter(ordered, idx, q, fwd)?;
        }
    }
}
pub(crate) unsafe fn ord_cur_unstep_impl(ordered: &mut OrderedScan, idx: usize, fwd: bool) -> Result<(), SiftError> {
    unsafe {
        if !ordered.cursors()[idx].slab_sort.is_null() {
            let cursor = &mut ordered.cursors_mut()[idx];
            cursor.slab_pos += if fwd == cursor.slab_fwd { -1 } else { 1 };
            return Ok(());
        }
        loop {
            let at_edge = {
                let cursor = &ordered.cursors()[idx];
                if fwd { cursor.pos == 0 } else { cursor.pos == cursor.nrows }
            };
            if !at_edge {
                break;
            }
            let q = req_keep(ordered, &ordered.cursors()[idx], win_before(&ordered.cursors()[idx], fwd));
            ord_cur_load_impl(ordered, idx, q.w.gi, q.w.lo, q.w.hi, q.keep, !fwd)?;
            let cursor = &mut ordered.cursors_mut()[idx];
            cursor.pos = if fwd { cursor.nrows } else { 0 };
        }
        let cursor = &mut ordered.cursors_mut()[idx];
        cursor.pos += if fwd { -1 } else { 1 };
        Ok(())
    }
}
pub(crate) unsafe fn ord_cur_restore_impl(
    ordered: &mut OrderedScan,
    idx: usize,
    p: &COrdPos,
    same_part: bool,
) -> Result<(), SiftError> {
    unsafe {
        if ordered.cursors()[idx].pin.is_null() {
            if p.loaded {
                if !ordered.cursors()[idx].loaded {
                    let fwd = ordered.fwd;
                    ord_cur_load_impl(ordered, idx, 0, 0, 0, 0, fwd)?;
                }
                if !ordered.cursors()[idx].slab_sort.is_null() {
                    if same_part && p.slab_marked {
                        ord_slab_restore_impl(&mut ordered.cursors_mut()[idx], p.slab_cursor)?;
                        ordered.cursors_mut()[idx].slab_slot_valid = false;
                    }
                    let cursor = &mut ordered.cursors_mut()[idx];
                    cursor.slab_pos = p.slab_pos;
                    cursor.loaded = true;
                    return Ok(());
                }
            }
            let cursor = &mut ordered.cursors_mut()[idx];
            cursor.loaded = p.loaded;
            cursor.pos = p.pos;
            return Ok(());
        }
        let need_load = {
            let cursor = &ordered.cursors()[idx];
            p.loaded && !(cursor.loaded && cursor.win == p.win)
        };
        if need_load {
            ord_cur_load_impl(ordered, idx, p.win.gi, p.win.lo, p.win.hi, 0, true)?;
        }
        let cursor = &mut ordered.cursors_mut()[idx];
        cursor.loaded = p.loaded;
        cursor.pos = p.pos;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_r3_rs_ord_sink(arg: *mut c_void, b: *const CF2Batch, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { result_to_status(err, ord_sink_impl(arg, &*b)) }
}
