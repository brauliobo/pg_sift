//! Posting batch buffering and k-way sorted document merge.

use crate::r3_bm25_ffi::status::status_ok;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::BLCKSZ;
use std::collections::BinaryHeap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_current, r3_host_mem_sample, r3_host_repalloc,
};

use super::io::{attr_cols, io_put_attrs_rs, io_put_rs, io_varint_rs};
use super::reader::reader_next_doc_rs;
use super::*;

/* ---- Batch & Merge (`runs/merge.c`) ---- */

pub(super) unsafe fn batch_flush_rs(
    bt: &mut CBatch,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `bt.pw` is valid when `bt.n > 0`.
    unsafe {
        if bt.n > 0 {
            let pos = if bt.haspos {
                bt.pos.cast_const()
            } else {
                ptr::null()
            };
            status_ok(r3_runs_postw_add(
                bt.pw,
                bt.keys.as_ptr(),
                bt.tf.as_ptr(),
                bt.dl.as_ptr(),
                bt.n,
                pos,
                bt.plen.as_ptr(),
                err,
            ))?;
            if bt.poslen >= bt.pos_limit / 4 {
                r3_host_mem_sample();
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `bt.run` is non-null.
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller provides valid `bt` and `rec[0..len]` when `bt.haspos`.
    unsafe {
        if !bt.run.is_null() {
            return put_run_posting_rs(bt, key, tf, dl, rec, len, err);
        }
        let ulen = len as usize;
        if bt.haspos && bt.poslen + ulen > bt.pos_limit {
            batch_flush_rs(bt, err)?;
            if ulen > bt.pos_limit {
                let st = r3_runs_postw_add(
                    bt.pw,
                    &raw const key,
                    &raw const tf,
                    &raw const dl,
                    1,
                    rec,
                    &raw const len,
                    err,
                );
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
                let mut nb: *mut c_void = ptr::null_mut();
                status_ok(if bt.pos.is_null() {
                    r3_host_alloc(
                        r3_host_mcxt_current(),
                        bt.poscap,
                        false,
                        true,
                        &raw mut nb,
                        err,
                    )
                } else {
                    r3_host_repalloc(bt.pos.cast(), bt.poscap, true, &raw mut nb, err)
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

/// # Safety
/// `bt` must be valid.
pub unsafe extern "C" fn sift_rs_r3_batch_flush(
    bt: *mut CBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `bt`.
    unsafe {
        match batch_flush_rs(&mut *bt, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// # Safety
/// `bt` and `rec` (when `bt.haspos`) must be valid.
pub unsafe extern "C" fn sift_rs_r3_batch_put(
    bt: *mut CBatch,
    key: u64,
    tf: u8,
    dl: u16,
    rec: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `bt`.
    unsafe {
        match batch_put_rs(&mut *bt, key, tf, dl, rec, len, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: slices have length >= `n`, `attrs` has `n * attr_cols(layout)` elements when `layout != 0`.
    unsafe {
        if !mo.sw.is_null() {
            let fdl_ptr = if nf > 0 { fdl.as_ptr() } else { ptr::null() };
            let attr_ptr = if layout != 0 { attrs } else { ptr::null() };
            let st = r3_runs_segw_add_docs_attrs(
                mo.sw,
                keys.as_ptr(),
                dl.as_ptr(),
                fdl_ptr,
                attr_ptr,
                nulls.as_ptr(),
                n as c_int,
                err,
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if mo.home.is_null() {
        return Ok(());
    }
    // SAFETY: `mo.home` is valid.
    unsafe {
        let home = &*mo.home;
        if let Some(cb) = home.progress
            && home.merge_total > 0
        {
            let mut at = home.merge_done.saturating_add(done);
            if at >= home.merge_total {
                at = home.merge_total - 1;
            }
            status_ok(r3_runs_report_progress(cb, at, home.merge_total, err))?;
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let nr = nruns.max(0) as usize;
    // SAFETY: `rd` holds `nr` valid `CRunReader` structs.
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
        order.sort_by_key(|&p| (*p).klo);

        let mut heap: BinaryHeap<DocHeapItem> = BinaryHeap::with_capacity(nr);
        let mut next = 0usize;
        let mut n = 0usize;
        let mut done = 0u64;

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
                    err,
                )?;
                done += n as u64;
                report_merge_docs_rs(mo, done, err)?;
                n = 0;
                check_interrupts(err)?;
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
                err,
            )?;
            report_merge_docs_rs(mo, done + n as u64, err)?;
        }
    }
    Ok(())
}

/// # Safety
/// `mo` and `rd[0..nruns]` must be valid.
pub unsafe extern "C" fn sift_rs_r3_runs_merge_docs(
    mo: *mut CMergeOut,
    rd: *mut CRunReader,
    nruns: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match runs_merge_docs_rs(&mut *mo, rd, nruns, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
