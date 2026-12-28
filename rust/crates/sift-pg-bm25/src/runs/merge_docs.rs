use super::io::{attr_cols, io_put_attrs_rs, io_put_rs, io_varint_rs};
use super::reader::reader_next_doc_rs;
use super::*;
use crate::host::{check_interrupts, pg_alloc, pg_mcxt_current, pg_mem_sample, pg_repalloc};
use crate::status::status_ok;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use std::collections::BinaryHeap;
/* ---- Batch & Merge (`runs/merge.c`) ---- */
pub(super) unsafe fn batch_flush_rs(
    bt: &mut CBatch,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if bt.n > 0 {
            let pos = if bt.haspos {
                bt.pos.cast_const()
            } else {
                ptr::null()
            };
            status_ok(crate::postw_api::postw_add_status(
                crate::postw_api::PostwAddStatusArgs {
                    w: bt.pw.cast(),
                    keys: bt.keys.as_ptr(),
                    tf: bt.tf.as_ptr(),
                    dl: bt.dl.as_ptr(),
                    n: bt.n,
                    pos,
                    poslen: bt.plen.as_ptr(),
                    eb: err,
                },
            ))?;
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
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let run = &mut *bt.run;
        let delta = key.wrapping_sub(bt.prev);
        io_varint_rs(run, (delta << 1) | u64::from(tf > 1), err)?;
        if tf > 1 {
            io_put_rs(run, &raw const tf, 1, err)?;
        }
        io_varint_rs(run, u64::from(dl), err)?;
        if bt.haspos {
            io_put_rs(run, rec, len as usize, err)?;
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
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if !bt.run.is_null() {
            return put_run_posting_rs(bt, key, tf, dl, rec, len, err);
        }
        let ulen = len as usize;
        if bt.haspos && bt.poslen + ulen > bt.pos_limit {
            batch_flush_rs(bt, err)?;
            if ulen > bt.pos_limit {
                let st = crate::postw_api::postw_add_status(crate::postw_api::PostwAddStatusArgs {
                    w: bt.pw.cast(),
                    keys: &raw const key,
                    tf: &raw const tf,
                    dl: &raw const dl,
                    n: 1,
                    pos: rec,
                    poslen: &raw const len,
                    eb: err,
                });
                return if st == SiftStatus::Ok {
                    Ok(())
                } else {
                    Err(st)
                };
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
                let mut nb = ptr::null_mut();
                status_ok(if bt.pos.is_null() {
                    pg_alloc(pg_mcxt_current(), bt.poscap, false, true, &raw mut nb, err)
                } else {
                    pg_repalloc(bt.pos.cast(), bt.poscap, true, &raw mut nb, err)
                })?;
                bt.pos = nb.cast();
            }
            if ulen > 0 {
                ptr::copy_nonoverlapping(rec, bt.pos.add(bt.poslen), ulen);
            }
            bt.plen[idx] = len;
            bt.poslen += ulen;
        }
        bt.n += 1;
        if bt.n as usize == BATCH {
            batch_flush_rs(bt, err)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_batch_flush(bt: *mut CBatch, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        match batch_flush_rs(&mut *bt, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_r3_batch_put(
    bt: *mut CBatch,
    key: u64,
    tf: u8,
    dl: u16,
    rec: *const u8,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match batch_put_rs(&mut *bt, key, tf, dl, rec, len, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
struct OutDocsRsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    mo: &'a0 mut CMergeOut,
    keys: &'a1 [u64],
    dl: &'a2 [u16],
    fdl: &'a3 [u16],
    nf: usize,
    attrs: *const i64,
    nulls: &'a4 [u8],
    layout: u16,
    n: usize,
    err: &'a5 mut SiftErrBuf,
}
unsafe fn out_docs_rs(
    OutDocsRsArgs {
        mo,
        keys,
        dl,
        fdl,
        nf,
        attrs,
        nulls,
        layout,
        n,
        err,
    }: OutDocsRsArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        if !mo.sw.is_null() {
            let fdl_ptr = if nf > 0 { fdl.as_ptr() } else { ptr::null() };
            let attr_ptr = if layout != 0 { attrs } else { ptr::null() };
            let st = crate::writer::sift_rs_r3_segw_add_docs_attrs(
                crate::writer::SiftRsR3SegwAddDocsAttrsArgs {
                    w: mo.sw.cast(),
                    keys: keys.as_ptr(),
                    dl: dl.as_ptr(),
                    fdl: fdl_ptr,
                    values: attr_ptr,
                    nulls: nulls.as_ptr(),
                    n: n as i32,
                    err,
                },
            );
            return if st == SiftStatus::Ok {
                Ok(())
            } else {
                Err(st)
            };
        }
        let na = attr_cols(layout);
        for i in 0..n {
            let k = keys[i];
            io_varint_rs(&mut mo.io, k.wrapping_sub(mo.prev), err)?;
            io_varint_rs(&mut mo.io, u64::from(dl[i]), err)?;
            for f in 0..nf {
                io_varint_rs(&mut mo.io, u64::from(fdl[i * nf + f]), err)?;
            }
            if layout != 0 {
                io_put_attrs_rs(&mut mo.io, layout, attrs.add(i * na), nulls[i], err)?;
            }
            mo.prev = k;
        }
    }
    Ok(())
}
unsafe fn report_merge_docs_rs(
    mo: &CMergeOut,
    done: u64,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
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
            status_ok(runs_report_progress(cb, at, home.merge_total, err))?;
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
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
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
            while next < nr {
                let top_key = heap.peek().map(|h| h.key);
                let next_rd = order[next];
                if let Some(tk) = top_key
                    && (*next_rd).klo > tk
                {
                    break;
                }
                next += 1;
                if reader_next_doc_rs(&mut *next_rd, err)? {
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
            if reader_next_doc_rs(top, err)? {
                heap.push(DocHeapItem {
                    key: top.dkey,
                    rd: item.rd,
                });
            }
            if n == BATCH {
                out_docs_rs(OutDocsRsArgs {
                    mo,
                    keys: &keys,
                    dl: &dl,
                    fdl: &fdl,
                    nf,
                    attrs: attrs_vec.as_ptr(),
                    nulls: &nulls,
                    layout,
                    n,
                    err,
                })?;
                done += n as u64;
                report_merge_docs_rs(mo, done, err)?;
                n = 0;
                check_interrupts(err)?;
            }
        }
        if n > 0 {
            out_docs_rs(OutDocsRsArgs {
                mo,
                keys: &keys,
                dl: &dl,
                fdl: &fdl,
                nf,
                attrs: attrs_vec.as_ptr(),
                nulls: &nulls,
                layout,
                n,
                err,
            })?;
            report_merge_docs_rs(mo, done + n as u64, err)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_runs_merge_docs(
    mo: &mut CMergeOut,
    rd: *mut CRunReader,
    nruns: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match runs_merge_docs_rs(&mut *mo, rd, nruns, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
