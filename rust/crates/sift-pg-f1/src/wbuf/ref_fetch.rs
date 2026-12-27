//! Live C-ABI cutover for `src/col/f1/wbuf/ref.c`.

use crate::wbuf::core_wbuf::corrupt_index;
use core::ffi::c_int;
use core::ptr;
use sift_pg_base::host_result;

use sift_host::SiftError;

use crate::abi::bm::sift_r3_si_init;
use crate::c_host::sift_host_stringinfo_reset;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::pg_realloc;
use crate::wbuf::arena::{
    wbuf_arena_read_impl, wbuf_arena_rebuild_enter_impl, wbuf_arena_rebuild_exit_impl,
};
use crate::wbuf::core_wbuf::{wbuf_cursor_set, wbuf_rec_at_impl};
use crate::wbuf::{
    ARENA_REBUILD_NO_SLOT, PageCursorC, RawRecC, RefRowC, SIFT_COLR_DELETED, SIFT_COLR_REF,
    SIFT_COLR_XMIN, SiftCWbufReaderC, ref_fetch_try, ref_rebuild_gate_try, tid_cmp,
};
use sift_pg_agg_exec::sift_host_current_mcxt;

fn ref_collect(r: &mut SiftCWbufReaderC, from: usize) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut c = PageCursorC {
            index: r.cur.index,
            page: ptr::null_mut(),
            hs: r.hs,
            pos: 0,
            used: 0,
        };
        wbuf_cursor_set(&mut c, r.page);
        c.pos = from;
        r.nref = 0;
        r.refnext = 0;
        while c.pos < c.used {
            let mut sz = 0usize;
            let h = &*wbuf_rec_at_impl(&c, &mut sz)?;
            if (h.flags & SIFT_COLR_REF) != 0 && (h.flags & SIFT_COLR_DELETED) == 0 {
                if (h.flags & SIFT_COLR_XMIN) == 0 || (h.len as usize) != size_of::<u32>() {
                    return Err(corrupt_index(format!(
                        "A reference record of segment {} has flags {:x} and {} payload bytes.",
                        r.entry.r#gen, h.flags, h.len
                    )));
                }
                if r.nref == r.refcap {
                    let grown = 64.max(2 * r.refcap);
                    let bytes = (grown as usize) * size_of::<RefRowC>();
                    r.ref_rows = if r.ref_rows.is_null() {
                        pg_alloc(r.mcxt, bytes, 8, true)?.cast()
                    } else {
                        pg_realloc(r.ref_rows.cast(), bytes)?.cast()
                    };
                    r.refcap = grown;
                }
                let xmin = ptr::read_unaligned((h as *const _ as *const u8).add(12) as *const u32);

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

                r.nref += 1;
            }
            c.pos += sz;
        }
        Ok(())
    }
}

fn ref_missing(r: &mut SiftCWbufReaderC) -> Vec<*mut RefRowC> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ord = Vec::<*mut RefRowC>::new();
        for i in 0..(r.nref as usize) {
            let row = r.ref_rows.add(i);
            let rr = &*row;
            if !rr.live && !rr.gone {
                ord.push(row);
            }
        }
        ord.sort_by(|&a, &b| tid_cmp((*a).tid, (*b).tid));
        ord
    }
}

fn ref_page(r: &mut SiftCWbufReaderC, from: usize) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if r.refpay.data.is_null() {
            let cx = if r.mcxt.is_null() {
                sift_host_current_mcxt()
            } else {
                r.mcxt
            };
            sift_r3_si_init(cx, (&raw mut r.refpay))?;
        }
        sift_host_stringinfo_reset((&raw mut r.refpay).cast());
        ref_collect(r, from)?;
        let index = r.cur.index;
        wbuf_arena_read_impl(index, r.entry.r#gen, r.ref_rows, r.nref, &mut r.refpay)?;
        let mut ord = ref_missing(r);
        if !ord.is_empty() {
            let mut slot: c_int = -1;
            let state = wbuf_arena_rebuild_enter_impl(index, r.entry.r#gen, &mut slot)?;
            let mut rebuilt: u64 = ord.len() as u64;
            let res = (|| -> Result<(), SiftError> {
                host_result!(ref_rebuild_gate_try())?;
                if state != ARENA_REBUILD_NO_SLOT {
                    wbuf_arena_read_impl(index, r.entry.r#gen, r.ref_rows, r.nref, &mut r.refpay)?;

                    ord = ref_missing(r);
                    rebuilt = ord.len() as u64;
                }
                if !ord.is_empty() {
                    host_result!(ref_fetch_try(r, ord.as_ptr(), ord.len() as c_int))?;
                }
                Ok(())
            })();
            wbuf_arena_rebuild_exit_impl(slot, rebuilt);
            res?;
        }
        r.refready = true;
        Ok(())
    }
}

pub(crate) fn wbuf_ref_values_impl(
    r: &mut SiftCWbufReaderC,
    pos: usize,
    rec: &mut RawRecC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !r.refready {
            ref_page(r, pos)?;
        }
        while r.refnext < r.nref {
            if (*r.ref_rows.add(r.refnext as usize)).pos < pos {
                r.refnext += 1;
            } else {
                break;
            }
        }
        let idx = r.refnext as usize;
        r.refnext += 1;
        let x = &*r.ref_rows.add(idx);
        rec.payload = (r.refpay.data as *const u8).add(x.off);
        rec.len = x.len;
        Ok(x.live)
    }
}
