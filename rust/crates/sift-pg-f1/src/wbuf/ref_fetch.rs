use crate::abi::bm::sift_r3_si_init;
use crate::wbuf::arena::{wbuf_arena_read_impl, wbuf_arena_rebuild_enter_impl, wbuf_arena_rebuild_exit_impl};
use crate::wbuf::core_wbuf::corrupt_index;
use crate::wbuf::{
    ARENA_REBUILD_NO_SLOT, PageCursor, RefRowC, SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN, SiftCWbufReaderC,
    ref_fetch_try, ref_rebuild_gate_try, tid_cmp,
};
use core::ops::Range;
use sift_host::SiftError;
use sift_pg_agg_exec::sift_host_current_mcxt;
use sift_pg_base::string_info;
fn ref_collect(r: &mut SiftCWbufReaderC, from: usize) -> Result<(), SiftError> {
    let mut c = PageCursor::new(&r.page, r.hs);
    c.pos = from;
    r.ref_rows.clear();
    r.refnext = 0;
    while c.pos < c.used() {
        let (h, pay, at) = c.next_rec()?;
        if (h.flags & SIFT_COLR_REF) != 0 && (h.flags & SIFT_COLR_DELETED) == 0 {
            if (h.flags & SIFT_COLR_XMIN) == 0 || pay.len() != size_of::<u32>() {
                return Err(corrupt_index(format!(
                    "A reference record of segment {} has flags {:x} and {} payload bytes.",
                    r.entry.r#gen, h.flags, h.len
                )));
            }
            let xmin = u32::from_ne_bytes(pay[..4].try_into().unwrap_or([0; 4]));
            r.ref_rows.push(RefRowC {
                pos: at,
                tid: h.tid,
                xmin,
                off: 0,
                len: 0,
                live: false,
                gone: false,
                got: false,
            });
        }
    }
    Ok(())
}
fn ref_missing(rows: &[RefRowC]) -> Vec<usize> {
    let mut ord: Vec<usize> =
        rows.iter().enumerate().filter_map(|(i, rr)| (!rr.live && !rr.gone).then_some(i)).collect();
    sift_host::sort::sort_by(&mut ord[..], &mut |&a, &b| tid_cmp(rows[a].tid, rows[b].tid));
    ord
}
fn ref_page(r: &mut SiftCWbufReaderC, from: usize) -> Result<(), SiftError> {
    unsafe {
        if r.refpay.data.is_null() {
            let cx = if r.mcxt.is_null() { sift_host_current_mcxt() } else { r.mcxt };
            sift_r3_si_init(sift_pg_base::pg::context(cx), &raw mut r.refpay)?;
        }
        string_info::reset((&raw mut r.refpay).cast());
    }
    ref_collect(r, from)?;
    let idx_ptr = r.index;
    let index = unsafe { idx_ptr.as_ref() };
    let seg_gen = r.entry.r#gen;
    wbuf_arena_read_impl(index, seg_gen, &mut r.ref_rows, &mut r.refpay)?;
    let mut ord = ref_missing(&r.ref_rows);
    if !ord.is_empty() {
        let (state, slot) = wbuf_arena_rebuild_enter_impl(index, seg_gen)?;
        let mut rebuilt = ord.len() as u64;
        let res = (|| -> Result<(), SiftError> {
            unsafe { ref_rebuild_gate_try()? };
            if state != ARENA_REBUILD_NO_SLOT {
                wbuf_arena_read_impl(index, seg_gen, &mut r.ref_rows, &mut r.refpay)?;
                ord = ref_missing(&r.ref_rows);
                rebuilt = ord.len() as u64;
            }
            if !ord.is_empty() {
                ref_fetch_try(index, seg_gen, &mut r.ref_rows, &ord, &mut r.refpay)?;
            }
            Ok(())
        })();
        wbuf_arena_rebuild_exit_impl(slot, rebuilt);
        res?;
    }
    r.refready = true;
    Ok(())
}
pub(crate) fn wbuf_ref_values_impl(r: &mut SiftCWbufReaderC, pos: usize) -> Result<Option<Range<usize>>, SiftError> {
    if !r.refready {
        ref_page(r, pos)?;
    }
    while r.refnext < r.ref_rows.len() && r.ref_rows[r.refnext].pos < pos {
        r.refnext += 1;
    }
    let x = r.ref_rows[r.refnext];
    r.refnext += 1;
    Ok(x.live.then_some(x.off..x.off + x.len))
}
