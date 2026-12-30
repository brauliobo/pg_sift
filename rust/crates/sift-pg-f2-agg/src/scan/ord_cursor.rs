use super::layout::{OrderedCursor, OrderedScan};
use crate::common::result_to_status;
use crate::leaf::pg::{CF2Batch, sift_f2as_pg_phase};
use crate::scan::ord_exec::{
    ord_cur_load_impl, ord_sink_impl, ord_slab_restore_impl, ord_slab_seek_impl,
};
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
pub unsafe extern "C" fn ord_row_cmp(
    os: *const c_void,
    a: *const COrdRow,
    b: *const COrdRow,
) -> c_int {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let nkey = (*ordered).nkey.max(0) as usize;
        let desc = (*ordered).desc;
        let nf = (*ordered).nulls_first;
        let (ra, rb) = (&*a, &*b);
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
}
pub(crate) unsafe fn ord_cur_granule(cursor: &OrderedCursor, gi: u32) -> u32 {
    unsafe {
        let items = cursor.spans.items;
        let nspans = cursor.nspans.max(0) as usize;
        let (ends_ptr, spans) = (
            cursor.span_ends,
            sift_pg_base::guard::opt_slice(items, nspans),
        );
        let ends = if !ends_ptr.is_null() {
            Some(sift_pg_base::guard::opt_slice(ends_ptr, nspans))
        } else {
            None
        };
        ord_cur_granule_lookup(spans, ends, gi)
    }
}
unsafe fn req_all(cursor: &OrderedCursor, gi: u32) -> OrdReq {
    unsafe {
        let g = ord_cur_granule(cursor, gi);
        let pin = &*cursor.pin;
        let hi = (*pin.gdir.add(g as usize)).nrows;
        OrdReq {
            w: OrdWin { gi, lo: 0, hi },
            keep: 0,
        }
    }
}
unsafe fn req_keep(cursor: &OrderedCursor, mut r: OrdReq) -> OrdReq {
    unsafe {
        let (cached, nwin, os) = (cursor.cached, cursor.nwin, cursor.os);
        let ordered = os.cast::<OrderedScan>();
        let win_rows = (*ordered).window_rows;
        r.keep = ord_req_keep(cached, nwin, win_rows);
        r
    }
}
unsafe fn win_first(cursor: &OrderedCursor, fwd: bool) -> OrdReq {
    unsafe {
        if cursor.pin.is_null() {
            return OrdReq::default();
        }
        let ngran = cursor.ngran;
        let gi = if fwd { 0 } else { ngran - 1 };
        req_keep(cursor, req_all(cursor, gi))
    }
}
unsafe fn win_next(cursor: &OrderedCursor, fwd: bool) -> Option<OrdReq> {
    unsafe {
        if cursor.pin.is_null() {
            return None;
        }
        let (p, ngran) = (cursor.win, cursor.ngran);
        let here = req_all(cursor, p.gi);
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
            req_all(cursor, next_gi)
        } else {
            return None;
        };
        Some(req_keep(cursor, base))
    }
}
unsafe fn win_before(cursor: &OrderedCursor, fwd: bool) -> OrdReq {
    unsafe {
        let p = cursor.win;
        let here = req_all(cursor, p.gi);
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
            req_all(cursor, prev_gi)
        }
    }
}
pub(crate) unsafe fn ord_cur_init(
    ordered: *mut OrderedScan,
    cursor: *mut OrderedCursor,
    e: *const sift_pg_table::types::CSiftPartitionEntry,
    d: *const sift_pg_agg_exec::f2_proj::CSiftPartDesc,
    tv: *const sift_pg_f2_storage::storage::abi::structs::CSiftPartTailView,
    manifest_ver: u64,
    px: *const sift_abi::HostPendingIndex,
) {
    unsafe {
        cursor.write_bytes(0, 1);
        let cursor = &mut *cursor;
        cursor.os = ordered.cast();
        cursor.e = e;
        cursor.d = d;
        cursor.tv = tv;
        cursor.manifest_ver = manifest_ver;
        cursor.px = px;
        cursor.cdmap_cx = (*ordered).pcx;
        cursor.ngran = 1;
    }
}
pub(crate) unsafe fn ord_cur_sort_impl(os: *mut c_void, c: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        sift_f2as_pg_phase(6);
        let cursor = &*c.cast::<OrderedCursor>();
        let ngran = cursor.ngran;
        let has_pin = !cursor.pin.is_null();
        for i in 0..ngran {
            let q = if has_pin {
                req_all(&*c.cast::<OrderedCursor>(), i)
            } else {
                OrdReq::default()
            };
            ord_cur_load_impl(os, c, q.w.gi, q.w.lo, q.w.hi, q.keep, true)?;
        }
        Ok(())
    }
}
unsafe fn cur_enter(
    os: *mut c_void,
    c: *mut c_void,
    q: OrdReq,
    fwd: bool,
) -> Result<(), SiftError> {
    unsafe {
        ord_cur_load_impl(os, c, q.w.gi, q.w.lo, q.w.hi, q.keep, fwd)?;
        let cursor = &mut *c.cast::<OrderedCursor>();
        cursor.nwin += 1;
        cursor.pos = if fwd { 0 } else { cursor.nrows };
        Ok(())
    }
}
pub(crate) unsafe fn ord_cur_head_impl(
    os: *mut c_void,
    c: *mut c_void,
    fwd: bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let cursor = &*c.cast::<OrderedCursor>();
        if !cursor.loaded {
            if cursor.ngran == 0 {
                return Ok(-1);
            }
            let q = win_first(cursor, fwd);
            cur_enter(os, c, q, fwd)?;
        }
        let cursor = &*c.cast::<OrderedCursor>();
        if !cursor.slab_sort.is_null() {
            let want = if fwd == cursor.slab_fwd {
                cursor.slab_pos
            } else {
                cursor.slab_pos - 1
            };
            if want < 0 || want >= cursor.slab_nrows {
                return Ok(-1);
            }
            ord_slab_seek_impl(os, c, want)?;
            return Ok(0);
        }
        loop {
            let cursor = &*c.cast::<OrderedCursor>();
            if if fwd {
                cursor.pos < cursor.nrows
            } else {
                cursor.pos > 0
            } {
                return Ok(if fwd { cursor.pos } else { cursor.pos - 1 });
            }
            let Some(q) = win_next(cursor, fwd) else {
                return Ok(-1);
            };
            cur_enter(os, c, q, fwd)?;
        }
    }
}
pub(crate) unsafe fn ord_cur_unstep_impl(
    os: *mut c_void,
    c: *mut c_void,
    fwd: bool,
) -> Result<(), SiftError> {
    unsafe {
        let cursor = &mut *c.cast::<OrderedCursor>();
        if !cursor.slab_sort.is_null() {
            cursor.slab_pos += if fwd == cursor.slab_fwd { -1 } else { 1 };
            return Ok(());
        }
        loop {
            let cursor = &*c.cast::<OrderedCursor>();
            if !(if fwd {
                cursor.pos == 0
            } else {
                cursor.pos == cursor.nrows
            }) {
                break;
            }
            let q = req_keep(cursor, win_before(cursor, fwd));
            ord_cur_load_impl(os, c, q.w.gi, q.w.lo, q.w.hi, q.keep, !fwd)?;
            let cursor = &mut *c.cast::<OrderedCursor>();
            cursor.pos = if fwd { cursor.nrows } else { 0 };
        }
        let cursor = &mut *c.cast::<OrderedCursor>();
        cursor.pos += if fwd { -1 } else { 1 };
        Ok(())
    }
}
pub(crate) unsafe fn ord_cur_restore_impl(
    os: *mut c_void,
    c: *mut c_void,
    p_pos: *const COrdPos,
    same_part: bool,
) -> Result<(), SiftError> {
    unsafe {
        let ordered = &*os.cast::<OrderedScan>();
        let p = &*p_pos;
        if (*c.cast::<OrderedCursor>()).pin.is_null() {
            if p.loaded {
                if !(*c.cast::<OrderedCursor>()).loaded {
                    ord_cur_load_impl(os, c, 0, 0, 0, 0, ordered.fwd)?;
                }
                if !(*c.cast::<OrderedCursor>()).slab_sort.is_null() {
                    if same_part && p.slab_marked {
                        ord_slab_restore_impl(c, p.slab_cursor)?;
                        (*c.cast::<OrderedCursor>()).slab_slot_valid = false;
                    }
                    let cursor = &mut *c.cast::<OrderedCursor>();
                    cursor.slab_pos = p.slab_pos;
                    cursor.loaded = true;
                    return Ok(());
                }
            }
            let cursor = &mut *c.cast::<OrderedCursor>();
            cursor.loaded = p.loaded;
            cursor.pos = p.pos;
            return Ok(());
        }
        let cursor = &*c.cast::<OrderedCursor>();
        if p.loaded && !(cursor.loaded && cursor.win == p.win) {
            ord_cur_load_impl(os, c, p.win.gi, p.win.lo, p.win.hi, 0, true)?;
        }
        let cursor = &mut *c.cast::<OrderedCursor>();
        cursor.loaded = p.loaded;
        cursor.pos = p.pos;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_r3_rs_ord_sink(
    arg: *mut c_void,
    b: *const CF2Batch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { result_to_status(err, ord_sink_impl(arg, b)) }
}
