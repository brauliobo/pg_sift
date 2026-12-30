use super::io::{attr_cols, io_put_attrs_rs, io_put_rs, io_varint_rs};
use super::reader::reader_next_doc_rs;
use super::*;
use crate::host::{
    check_interrupts_err, pg_alloc_res, pg_mcxt_current, pg_mem_sample, repalloc_res,
};
use crate::views::BatchView;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use std::collections::BinaryHeap;
/* ---- Batch & Merge (`runs/merge.c`) ---- */
pub(super) fn batch_flush_rs(bt: &mut CBatch) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `bt.pw` and `bt.pos` (when `bt.haspos`) are valid.
    unsafe {
        let bv = BatchView::from_ref(bt);
        if !bv.keys.is_empty() {
            let pos = if bt.haspos {
                bv.pos.as_ptr()
            } else {
                ptr::null()
            };
            crate::postw_api::postw_add(
                bt.pw.cast(),
                bv.keys.as_ptr(),
                bv.tf.as_ptr(),
                bv.dl.as_ptr(),
                bv.keys.len() as c_int,
                pos,
                bv.plen.as_ptr(),
            )?;
            if bt.poslen >= bt.pos_limit / 4 {
                pg_mem_sample();
            }
        }
    }
    bt.n = 0;
    bt.poslen = 0;
    Ok(())
}
pub(super) unsafe fn put_run_posting_rs(
    bt: &mut CBatch,
    key: u64,
    tf: u8,
    dl: u16,
    rec: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    unsafe {
        let run = &mut *bt.run;
        let delta = key.wrapping_sub(bt.prev);
        io_varint_rs(run, (delta << 1) | u64::from(tf > 1))?;
        if tf > 1 {
            io_put_rs(run, &raw const tf, 1)?;
        }
        io_varint_rs(run, u64::from(dl))?;
        if bt.haspos {
            io_put_rs(run, rec, len as usize)?;
            bt.termpos += u64::from(len);
        }
        bt.prev = key;
    }
    Ok(())
}
pub(super) unsafe fn batch_put_rs(
    bt: &mut CBatch,
    key: u64,
    tf: u8,
    dl: u16,
    rec: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    unsafe {
        if !bt.run.is_null() {
            return put_run_posting_rs(bt, key, tf, dl, rec, len);
        }
        let ulen = len as usize;
        if bt.haspos && bt.poslen + ulen > bt.pos_limit {
            batch_flush_rs(bt)?;
            if ulen > bt.pos_limit {
                return crate::postw_api::postw_add(
                    bt.pw.cast(),
                    &raw const key,
                    &raw const tf,
                    &raw const dl,
                    1,
                    rec,
                    &raw const len,
                );
            }
        }
        let idx = bt.n as usize;
        bt.keys[idx] = key;
        bt.tf[idx] = tf;
        bt.dl[idx] = dl;
        if bt.haspos {
            if bt.poslen + ulen > bt.poscap {
                let want = (bt.poslen + ulen).max(BLCKSZ.max(bt.poscap.saturating_mul(2)));
                bt.poscap = bt.pos_limit.min(want);
                bt.pos = if bt.pos.is_null() {
                    pg_alloc_res(pg_mcxt_current(), bt.poscap, false, true)?
                } else {
                    repalloc_res(bt.pos, bt.poscap, true)?
                };
            }
            if ulen > 0 {
                sift_pg_base::guard::copy_opt(rec, bt.pos.add(bt.poslen), ulen);
            }
            bt.plen[idx] = len;
            bt.poslen += ulen;
        }
        bt.n += 1;
        if bt.n as usize == BATCH {
            batch_flush_rs(bt)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_batch_flush(bt: *mut CBatch) -> Result<(), SiftError> {
    unsafe { batch_flush_rs(&mut *bt) }
}
pub unsafe fn sift_rs_r3_batch_put(
    bt: *mut CBatch,
    key: u64,
    tf: u8,
    dl: u16,
    rec: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    unsafe { batch_put_rs(&mut *bt, key, tf, dl, rec, len) }
}
#[allow(clippy::too_many_arguments)]
unsafe fn out_docs_rs(
    mo: &mut CMergeOut,
    keys: &[u64],
    dl: &[u16],
    fdl: &[u16],
    nf: usize,
    attrs: *const i64,
    nulls: &[u8],
    layout: u16,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        if !mo.sw.is_null() {
            let fdl_ptr = if nf > 0 { fdl.as_ptr() } else { ptr::null() };
            let attr_ptr = if layout != 0 { attrs } else { ptr::null() };
            return crate::writer::sift_rs_r3_segw_add_docs_attrs(
                mo.sw.cast(),
                keys.as_ptr(),
                dl.as_ptr(),
                fdl_ptr,
                attr_ptr,
                nulls.as_ptr(),
                n as i32,
            );
        }
        let na = attr_cols(layout);
        for i in 0..n {
            let k = keys[i];
            io_varint_rs(&mut mo.io, k.wrapping_sub(mo.prev))?;
            io_varint_rs(&mut mo.io, u64::from(dl[i]))?;
            for f in 0..nf {
                io_varint_rs(&mut mo.io, u64::from(fdl[i * nf + f]))?;
            }
            if layout != 0 {
                io_put_attrs_rs(&mut mo.io, layout, attrs.add(i * na), nulls[i])?;
            }
            mo.prev = k;
        }
    }
    Ok(())
}
fn report_merge_docs_rs(mo: &CMergeOut, done: u64) -> Result<(), SiftError> {
    if mo.home.is_null() {
        return Ok(());
    }
    unsafe {
        let home = &*mo.home;
        if let Some(cb) = home.progress
            && home.merge_total > 0
        {
            let mut at = home.merge_done.saturating_add(done);
            if at >= home.merge_total {
                at = home.merge_total - 1;
            }
            runs_report_progress(cb, at, home.merge_total)?;
        }
    }
    Ok(())
}
#[derive(Copy, Clone, Eq, PartialEq)]
struct DocHeapItem {
    key: u64,
    rd: *mut CRunReader,
}
impl Ord for DocHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other.key.cmp(&self.key)
    }
}
impl PartialOrd for DocHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
pub(super) unsafe fn runs_merge_docs_rs(
    mo: &mut CMergeOut,
    rd: *mut CRunReader,
    nruns: c_int,
) -> Result<(), SiftError> {
    let nr = nruns.max(0) as usize;
    unsafe {
        let (layout, nf) = if nr > 0 {
            let r0 = &*rd;
            (r0.attr_layout, r0.nf.max(0) as usize)
        } else {
            (0, 0)
        };
        let na = attr_cols(layout);
        let mut attrs_vec: Vec<i64> = if na > 0 {
            vec![0i64; BATCH * na]
        } else {
            Vec::new()
        };
        let mut keys = [0u64; BATCH];
        let mut dl = [0u16; BATCH];
        let mut fdl = [0u16; BATCH * SIFT_MAX_FIELDS];
        let mut nulls = [0u8; BATCH];
        let mut order: Vec<*mut CRunReader> = (0..nr).map(|i| rd.add(i)).collect();
        sift_host::sort::sort_by_key(&mut order[..], |&p| (*p).klo);
        let mut heap: BinaryHeap<DocHeapItem> = BinaryHeap::with_capacity(nr);
        let (mut next, mut n, mut done) = (0usize, 0usize, 0u64);
        loop {
            while let Some(&next_rd) = order.get(next) {
                if let Some(tk) = heap.peek().map(|h| h.key)
                    && (*next_rd).klo > tk
                {
                    break;
                }
                next += 1;
                if reader_next_doc_rs(&mut *next_rd)? {
                    heap.push(DocHeapItem {
                        key: (*next_rd).dkey,
                        rd: next_rd,
                    });
                }
            }
            let Some(item) = heap.pop() else {
                break;
            };
            let top = &mut *item.rd;
            keys[n] = top.dkey;
            if nf > 0 {
                fdl[n * nf..(n + 1) * nf].copy_from_slice(&top.dfdl[..nf]);
            }
            if na > 0 {
                attrs_vec[n * na..(n + 1) * na].copy_from_slice(&top.attrs[..na]);
                nulls[n] = top.nulls;
            }
            dl[n] = top.ddl;
            n += 1;
            if reader_next_doc_rs(top)? {
                heap.push(DocHeapItem {
                    key: top.dkey,
                    rd: item.rd,
                });
            }
            if n == BATCH {
                out_docs_rs(
                    mo,
                    &keys,
                    &dl,
                    &fdl,
                    nf,
                    attrs_vec.as_ptr(),
                    &nulls,
                    layout,
                    n,
                )?;
                done += n as u64;
                report_merge_docs_rs(mo, done)?;
                n = 0;
                check_interrupts_err()?;
            }
        }
        if n > 0 {
            out_docs_rs(
                mo,
                &keys,
                &dl,
                &fdl,
                nf,
                attrs_vec.as_ptr(),
                &nulls,
                layout,
                n,
            )?;
            report_merge_docs_rs(mo, done + n as u64)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_runs_merge_docs(
    mo: &mut CMergeOut,
    rd: *mut CRunReader,
    nruns: c_int,
) -> Result<(), SiftError> {
    unsafe { runs_merge_docs_rs(mo, rd, nruns) }
}
