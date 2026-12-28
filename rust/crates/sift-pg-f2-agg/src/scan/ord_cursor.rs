use super::layout::{OrderedCursor, OrderedScan};
use crate::common::{err_failed, err_status};
use crate::leaf::pg::{CF2Batch, sift_f2as_pg_phase};
use crate::scan::ord_exec::{
    OrdCurLoadImplArgs, ord_cur_load_impl, ord_sink_impl, ord_slab_restore_impl, ord_slab_seek_impl,
};
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{
    OrdRowCmpKeysArgs, OrdWin, ord_cur_granule_lookup, ord_req_keep, ord_row_cmp_keys,
};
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
        ord_row_cmp_keys(OrdRowCmpKeysArgs {
            nkey,
            desc: &desc[..nkey],
            nulls_first: &nf[..nkey],
            a_keys: &ra.key[..nkey],
            a_knull: ra.knull,
            a_tid: ra.tid,
            b_keys: &rb.key[..nkey],
            b_knull: rb.knull,
            b_tid: rb.tid,
        })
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
            Some(slice::from_raw_parts(ends_ptr, nspans))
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
    d: *const c_void,
    px: *const sift_abi::HostPendingIndex,
) {
    unsafe {
        ptr::write_bytes(cursor, 0, 1);
        (*cursor).os = ordered.cast();
        (*cursor).e = e;
        (*cursor).d = d.cast();
        (*cursor).px = px;
        (*cursor).cdmap_cx = (*ordered).pcx;
        (*cursor).ngran = 1;
    }
}
pub(crate) unsafe fn ord_cur_sort_impl(os: *mut c_void, c: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        sift_f2as_pg_phase(6);
        let ngran = (*cursor).ngran;
        let has_pin = !(*cursor).pin.is_null();
        for i in 0..ngran {
            let q = if has_pin {
                req_all(&*cursor, i)
            } else {
                OrdReq::default()
            };
            ord_cur_load_impl(OrdCurLoadImplArgs {
                os,
                c,
                gi: q.w.gi,
                lo: q.w.lo,
                hi: q.w.hi,
                keep: q.keep,
                fwd: true,
                err: &mut *err,
            });
            return_on_error!(err);
        }
    }
}
unsafe fn cur_enter(os: *mut c_void, c: *mut c_void, q: OrdReq, fwd: bool, err: *mut SiftErrBuf) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        ord_cur_load_impl(OrdCurLoadImplArgs {
            os,
            c,
            gi: q.w.gi,
            lo: q.w.lo,
            hi: q.w.hi,
            keep: q.keep,
            fwd,
            err: &mut *err,
        });
        return_on_error!(err);
        {
            let nwin = (*cursor).nwin;
            (*cursor).nwin = nwin + 1;
            let nrows = (*cursor).nrows;
            (*cursor).pos = if fwd { 0 } else { nrows };
        }
    }
}
pub(crate) unsafe fn ord_cur_head_impl(
    os: *mut c_void,
    c: *mut c_void,
    fwd: bool,
    err: *mut SiftErrBuf,
) -> c_int {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        if !(*cursor).loaded {
            if (*cursor).ngran == 0 {
                return -1;
            }
            let q = win_first(&*cursor, fwd);
            cur_enter(os, c, q, fwd, err);
            return_on_error!(err, -1);
        }
        if !(*cursor).slab_sort.is_null() {
            let (slab_fwd, slab_pos, slab_nrows) =
                ((*cursor).slab_fwd, (*cursor).slab_pos, (*cursor).slab_nrows);
            let want = if fwd == slab_fwd {
                slab_pos
            } else {
                slab_pos - 1
            };
            if want < 0 || want >= slab_nrows {
                return -1;
            }
            ord_slab_seek_impl(os, c, want, &mut *err);
            return if err_failed(err) { -1 } else { 0 };
        }
        loop {
            let (pos, nrows) = ((*cursor).pos, (*cursor).nrows);
            if if fwd { pos < nrows } else { pos > 0 } {
                return if fwd { pos } else { pos - 1 };
            }
            let Some(q) = win_next(&*cursor, fwd) else {
                return -1;
            };
            cur_enter(os, c, q, fwd, err);
            return_on_error!(err, -1);
        }
    }
}
pub(crate) unsafe fn ord_cur_unstep_impl(
    os: *mut c_void,
    c: *mut c_void,
    fwd: bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        if !(*cursor).slab_sort.is_null() {
            {
                let sf = (*cursor).slab_fwd;
                let sp = (*cursor).slab_pos;
                (*cursor).slab_pos = sp + if fwd == sf { -1 } else { 1 };
            }
            return;
        }
        loop {
            let (pos, nrows) = ((*cursor).pos, (*cursor).nrows);
            if !(if fwd { pos == 0 } else { pos == nrows }) {
                break;
            }
            let q = req_keep(&*cursor, win_before(&*cursor, fwd));
            ord_cur_load_impl(OrdCurLoadImplArgs {
                os,
                c,
                gi: q.w.gi,
                lo: q.w.lo,
                hi: q.w.hi,
                keep: q.keep,
                fwd: !fwd,
                err: &mut *err,
            });
            return_on_error!(err);
            {
                let nr = (*cursor).nrows;
                (*cursor).pos = if fwd { nr } else { 0 };
            }
        }
        {
            let pos = (*cursor).pos;
            (*cursor).pos = pos + if fwd { -1 } else { 1 };
        }
    }
}
pub(crate) unsafe fn ord_cur_restore_impl(
    os: *mut c_void,
    c: *mut c_void,
    p_pos: *const COrdPos,
    same_part: bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        let ordered = os.cast::<OrderedScan>();
        let p = &*p_pos;
        if (*cursor).pin.is_null() {
            if p.loaded {
                if !(*cursor).loaded {
                    let os_fwd = (*ordered).fwd;
                    ord_cur_load_impl(OrdCurLoadImplArgs {
                        os,
                        c,
                        gi: 0,
                        lo: 0,
                        hi: 0,
                        keep: 0,
                        fwd: os_fwd,
                        err: &mut *err,
                    });
                    return_on_error!(err);
                }
                if !(*cursor).slab_sort.is_null() {
                    if same_part && p.slab_marked {
                        ord_slab_restore_impl(c, p.slab_cursor, &mut *err);
                        return_on_error!(err);
                        (*cursor).slab_slot_valid = false;
                    }
                    {
                        (*cursor).slab_pos = p.slab_pos;
                        (*cursor).loaded = true;
                    }
                    return;
                }
            }
            {
                (*cursor).loaded = p.loaded;
                (*cursor).pos = p.pos;
            }
            return;
        }
        let (loaded, cur_win) = ((*cursor).loaded, (*cursor).win);
        let same = loaded && cur_win == p.win;
        if p.loaded && !same {
            ord_cur_load_impl(OrdCurLoadImplArgs {
                os,
                c,
                gi: p.win.gi,
                lo: p.win.lo,
                hi: p.win.hi,
                keep: 0,
                fwd: true,
                err: &mut *err,
            });
            return_on_error!(err);
        }
        {
            (*cursor).loaded = p.loaded;
            (*cursor).pos = p.pos;
        }
    }
}
pub unsafe extern "C" fn sift_r3_rs_ord_sink(
    arg: *mut c_void,
    b: *const CF2Batch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ord_sink_impl(arg, b, err) };
    err_status(err)
}
