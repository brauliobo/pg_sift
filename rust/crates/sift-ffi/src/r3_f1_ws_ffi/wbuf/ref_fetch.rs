//! Live C-ABI cutover for `src/col/f1/wbuf/ref.c`.

use crate::guard::host_try;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::corrupt_index;
use core::ffi::c_int;
use core::ptr;

use sift_host::SiftError;

use crate::c_host::sift_host_stringinfo_reset;
use crate::flip5_agg_exec::sift_host_current_mcxt;
use crate::r3_f1_bm_ffi::abi::sift_r3_si_init;
use crate::r3_f1_ws_ffi::wbuf::arena::{
    wbuf_arena_read_impl, wbuf_arena_rebuild_enter_impl, wbuf_arena_rebuild_exit_impl,
};
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{wbuf_cursor_set, wbuf_rec_at_impl};
use crate::r3_f1_ws_ffi::wbuf::{
    ARENA_REBUILD_NO_SLOT, PageCursorC, RawRecC, RefRowC, SIFT_COLR_DELETED, SIFT_COLR_REF,
    SIFT_COLR_XMIN, SiftCWbufReaderC, r3_b_ref_fetch_try, r3_b_ref_rebuild_gate_try, tid_cmp,
};
use crate::r3_f1_ws_ffi::{pg_alloc, pg_realloc};

unsafe fn ref_collect(r: &mut SiftCWbufReaderC, from: usize) -> Result<(), SiftError> {
    let mut c = PageCursorC {
        index: r.cur.index,
        page: ptr::null_mut(),
        hs: r.hs,
        pos: 0,
        used: 0,
    };
    // SAFETY: `r.page` is valid.
    unsafe { wbuf_cursor_set(&mut c, r.page) };
    c.pos = from;
    r.nref = 0;
    r.refnext = 0;
    while c.pos < c.used {
        let mut sz = 0usize;
        // SAFETY: validates record header at `c.pos`.
        let h = unsafe { &*wbuf_rec_at_impl(&c, &mut sz)? };
        if (h.flags & SIFT_COLR_REF) != 0 && (h.flags & SIFT_COLR_DELETED) == 0 {
            if (h.flags & SIFT_COLR_XMIN) == 0 || (h.len as usize) != size_of::<u32>() {
                return Err(corrupt_index(format!(
                    "A reference record of segment {} has flags {:x} and {} payload bytes.",
                    r.entry.seg_gen, h.flags, h.len
                )));
            }
            if r.nref == r.refcap {
                let grown = 64.max(2 * r.refcap);
                let bytes = (grown as usize) * size_of::<RefRowC>();
                // SAFETY: allocates or regrows `r.ref_rows` in `r.mcxt`.
                r.ref_rows = if r.ref_rows.is_null() {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
                    unsafe { pg_alloc(r.mcxt, bytes, 8, true)? }.cast()
                } else {
                    // SAFETY: `r.ref_rows` is a valid PG allocation.
                    unsafe { pg_realloc(r.ref_rows.cast(), bytes)? }.cast()
                };
                r.refcap = grown;
            }
            // SAFETY: `h + 1` holds 4-byte `xmin`.
            let xmin =
                unsafe { ptr::read_unaligned((h as *const _ as *const u8).add(12) as *const u32) };
            // SAFETY: `r.nref < r.refcap`.
            unsafe {
                *r.ref_rows.add(r.nref as usize) = RefRowC {
                    pos: c.pos,
                    tid: h.tid,
                    xmin,
                    off: 0,
                    len: 0,
                    live: false,
                    gone: false,
                    got: false,
                };
            }
            r.nref += 1;
        }
        c.pos += sz;
    }
    Ok(())
}

unsafe fn ref_missing(r: &mut SiftCWbufReaderC) -> Vec<*mut RefRowC> {
    let mut ord = Vec::<*mut RefRowC>::new();
    for i in 0..(r.nref as usize) {
        // SAFETY: `i < r.nref`.
        let row = unsafe { r.ref_rows.add(i) };
        // SAFETY: `row` is valid.
        let rr = unsafe { &*row };
        if !rr.live && !rr.gone {
            ord.push(row);
        }
    }
    ord.sort_by(|&a, &b| {
        // SAFETY: `a` and `b` point to `r.ref_rows` entries.
        unsafe { tid_cmp((*a).tid, (*b).tid) }
    });
    ord
}

unsafe fn ref_page(r: &mut SiftCWbufReaderC, from: usize) -> Result<(), SiftError> {
    if r.refpay.data.is_null() {
        let cx = if r.mcxt.is_null() {
            // SAFETY: reads CurrentMemoryContext.
            unsafe { sift_host_current_mcxt() }
        } else {
            r.mcxt
        };
        // SAFETY: `cx` and `&mut r.refpay` are valid PG handles.
        host_try(|eb| unsafe { sift_r3_si_init(cx, (&raw mut r.refpay).cast(), eb) })?;
    }
    // SAFETY: resets `r.refpay`.
    unsafe { sift_host_stringinfo_reset((&raw mut r.refpay).cast()) };
    // SAFETY: collects REF records on current page.
    unsafe { ref_collect(r, from)? };
    let index = r.cur.index;
    // SAFETY: reads cached payloads from shared arena.
    unsafe { wbuf_arena_read_impl(index, r.entry.seg_gen, r.ref_rows, r.nref, &mut r.refpay)? };
    // SAFETY: gathers missing rows sorted by TID.
    let mut ord = unsafe { ref_missing(r) };
    if !ord.is_empty() {
        let mut slot: c_int = -1;
        // SAFETY: enters rebuild serialization on shared arena slot.
        let state = unsafe { wbuf_arena_rebuild_enter_impl(index, r.entry.seg_gen, &mut slot)? };
        let mut rebuilt: u64 = ord.len() as u64;
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: optional test gate via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { r3_b_ref_rebuild_gate_try(eb) })?;
            if state != ARENA_REBUILD_NO_SLOT {
                // SAFETY: re-reads arena in case another backend rebuilt while we waited.
                unsafe {
                    wbuf_arena_read_impl(
                        index,
                        r.entry.seg_gen,
                        r.ref_rows,
                        r.nref,
                        &mut r.refpay,
                    )?;
                }
                // SAFETY: recomputes missing rows.
                ord = unsafe { ref_missing(r) };
                rebuilt = ord.len() as u64;
            }
            if !ord.is_empty() {
                // SAFETY: fetches remaining tuples from heap via `SIFT_HOST_TRY`.
                host_try(|eb| unsafe {
                    r3_b_ref_fetch_try(r, ord.as_ptr(), ord.len() as c_int, eb)
                })?;
            }
            Ok(())
        })();
        // SAFETY: always releases rebuild ownership on both Ok and Err.
        unsafe { wbuf_arena_rebuild_exit_impl(slot, rebuilt) };
        res?;
    }
    r.refready = true;
    Ok(())
}

pub(crate) unsafe fn wbuf_ref_values_impl(
    r: &mut SiftCWbufReaderC,
    pos: usize,
    rec: &mut RawRecC,
) -> Result<bool, SiftError> {
    if !r.refready {
        // SAFETY: populates `r.ref_rows` and `r.refpay` for current page.
        unsafe { ref_page(r, pos)? };
    }
    while r.refnext < r.nref {
        // SAFETY: `r.refnext < r.nref`.
        if unsafe { (*r.ref_rows.add(r.refnext as usize)).pos } < pos {
            r.refnext += 1;
        } else {
            break;
        }
    }
    let idx = r.refnext as usize;
    r.refnext += 1;
    // SAFETY: `idx < r.nref`.
    let x = unsafe { &*r.ref_rows.add(idx) };
    // SAFETY: `r.refpay.data` holds `x.off + x.len` bytes.
    rec.payload = unsafe { (r.refpay.data as *const u8).add(x.off) };
    rec.len = x.len;
    Ok(x.live)
}
