use super::io::{batch_pos_limit, io_put_rs, io_varint_rs};
use super::merge_docs::{batch_flush_rs, batch_put_rs, put_run_posting_rs, runs_merge_docs_rs};
use super::reader::{post_next_rs, post_read_rs, reader_next_term_rs, run_sample_rs};
use super::*;
use crate::host::{check_interrupts_err, pg_pfree};
use crate::views::RunReaderView;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use std::collections::BinaryHeap;
fn out_begin_term_rs(
    mo: &mut CMergeOut,
    bt: &mut CBatch,
    term: &[u8],
    df: u64,
) -> Result<(), SiftError> {
    bt.n = 0;
    bt.termpos = 0;
    unsafe {
        if !mo.sw.is_null() {
            bt.pw = runs_segw_begin_term(mo.sw, term.as_ptr(), term.len() as i32, df)?;
            return Ok(());
        }
        run_sample_rs(&mut mo.io, term.as_ptr(), term.len() as i32)?;
        io_varint_rs(&mut mo.io, term.len() as u64)?;
        io_put_rs(&mut mo.io, term.as_ptr(), term.len())?;
        io_varint_rs(&mut mo.io, df)?;
        io_varint_rs(&mut mo.io, u64::from(bt.haspos))?;
        bt.prev = 0;
    }
    Ok(())
}
unsafe fn act_down(act: &mut [*mut CRunReader], n: usize, mut i: usize) {
    unsafe {
        let x = act[i];
        let xk = (*x).pkey;
        loop {
            let mut c = 2 * i + 1;
            if c >= n {
                break;
            }
            if c + 1 < n && (*act[c + 1]).pkey < (*act[c]).pkey {
                c += 1;
            }
            if (*act[c]).pkey >= xk {
                break;
            }
            act[i] = act[c];
            i = c;
        }
        act[i] = x;
    }
}
unsafe fn act_up(act: &mut [*mut CRunReader], mut i: usize) {
    unsafe {
        let x = act[i];
        let xk = (*x).pkey;
        while i > 0 {
            let p = (i - 1) / 2;
            if (*act[p]).pkey <= xk {
                break;
            }
            act[i] = act[p];
            i = p;
        }
        act[i] = x;
    }
}
fn merge_posting_rs(bt: &mut CBatch, r: &mut CRunReader, buf: &mut [u8]) -> Result<(), SiftError> {
    unsafe {
        if !r.sc.is_null() || !bt.haspos {
            return batch_put_rs(bt, r.pkey, r.ptf, r.pdl, r.prec, r.prlen);
        }
        let n = post_read_rs(r, buf.as_mut_ptr(), buf.len())?;
        if r.pos_left == 0 {
            return batch_put_rs(bt, r.pkey, r.ptf, r.pdl, buf.as_ptr(), n as u32);
        }
        if !bt.run.is_null() {
            put_run_posting_rs(bt, r.pkey, r.ptf, r.pdl, buf.as_ptr(), n as u32)?;
            loop {
                let got = post_read_rs(r, buf.as_mut_ptr(), buf.len())?;
                if got == 0 {
                    break;
                }
                io_put_rs(&mut *bt.run, buf.as_ptr(), got)?;
                bt.termpos += got as u64;
                check_interrupts_err()?;
            }
        } else {
            batch_flush_rs(bt)?;
            runs_postw_add_source(bt.pw, r.pkey, r.ptf, r.pdl, buf.as_ptr(), n, r)?;
        }
    }
    Ok(())
}
unsafe fn merge_postings_rs(
    mo: &mut CMergeOut,
    bt: &mut CBatch,
    cur: &mut [*mut CRunReader],
    act: &mut [*mut CRunReader],
    term: &[u8],
    df: u64,
) -> Result<bool, SiftError> {
    let (mut wrote, mut live, mut next) = (false, 0usize, 0usize);
    let mut pos = [0u8; BLCKSZ];
    let n = cur.len();
    unsafe {
        sift_host::sort::sort_by_key(&mut cur[..], |&p| (*p).klo);
        loop {
            while let Some(&ptr_r) = cur.get(next) {
                if live > 0 && (*ptr_r).klo > (*act[0]).pkey {
                    break;
                }
                let r = &mut *ptr_r;
                next += 1;
                r.pleft = r.df;
                r.pkey = 0;
                if post_next_rs(r)? {
                    act[live] = r;
                    act_up(act, live);
                    live += 1;
                }
            }
            if live == 0 {
                return Ok(wrote);
            }
            if !wrote {
                out_begin_term_rs(mo, bt, term, df)?;
                wrote = true;
            }
            let r = &mut *act[0];
            let mut limit = if next < n { (*cur[next]).klo } else { u64::MAX };
            if live > 1 {
                let c1 = (*act[1]).pkey;
                let child_min = if live == 2 {
                    c1
                } else {
                    c1.min((*act[2]).pkey)
                };
                limit = limit.min(child_min);
            }
            loop {
                merge_posting_rs(bt, r, &mut pos)?;
                if !post_next_rs(r)? {
                    live -= 1;
                    act[0] = act[live];
                    break;
                }
                if r.pkey >= limit {
                    break;
                }
            }
            if live > 0 {
                act_down(act, live, 0);
            }
            check_interrupts_err()?;
        }
    }
}
#[derive(Copy, Clone)]
struct TermHeapItem {
    rd: *mut CRunReader,
}
impl TermHeapItem {
    fn term_bytes(&self) -> &[u8] {
        // SAFETY: `self.rd` points to a live `CRunReader` for the duration of the merge.
        unsafe { RunReaderView::from_ref(&*self.rd).term }
    }
    fn idx(&self) -> c_int {
        unsafe { (*self.rd).idx }
    }
}
impl PartialEq for TermHeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.term_bytes() == other.term_bytes() && self.idx() == other.idx()
    }
}
impl Eq for TermHeapItem {}
impl Ord for TermHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .term_bytes()
            .cmp(self.term_bytes())
            .then_with(|| other.idx().cmp(&self.idx()))
    }
}
impl PartialOrd for TermHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
unsafe fn runs_merge_terms_rs(
    rd: *mut CRunReader,
    nruns: c_int,
    positions: bool,
    mo: &mut CMergeOut,
    hi: *const CSiftTermCut,
) -> Result<(), SiftError> {
    let nr = nruns.max(0) as usize;
    unsafe {
        let mut cur: Vec<*mut CRunReader> = Vec::with_capacity(nr);
        let mut act: Vec<*mut CRunReader> = vec![ptr::null_mut(); nr];
        let mut heap: BinaryHeap<TermHeapItem> = BinaryHeap::with_capacity(nr);
        let mut bt = Box::new(<CBatch as FromZeros>::new_zeroed());
        let mut nterms = 0u32;
        bt.run = if mo.sw.is_null() {
            &raw mut mo.io
        } else {
            ptr::null_mut()
        };
        bt.pos_limit = batch_pos_limit(mo.budget);
        let hi_slice: Option<&[u8]> = if hi.is_null() {
            None
        } else {
            let h = &*hi;
            Some(&h.term[..(h.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES)])
        };
        for i in 0..nr {
            let r = rd.add(i);
            if (*r).len > 0 {
                heap.push(TermHeapItem { rd: r });
            }
        }
        let res: Result<(), SiftError> = (|| {
            while let Some(first) = heap.peek().copied() {
                let first_slice = first.term_bytes();
                let mut term_buf = [0u8; SIFT_MAX_TERM_BYTES];
                let tlen = first_slice.len();
                term_buf[..tlen].copy_from_slice(first_slice);
                let term = &term_buf[..tlen];
                if let Some(hi_bytes) = hi_slice
                    && term >= hi_bytes
                {
                    break;
                }
                cur.clear();
                while let Some(top) = heap.peek().copied() {
                    if top.term_bytes() != term {
                        break;
                    }
                    heap.pop();
                    cur.push(top.rd);
                }
                bt.haspos = positions;
                let mut df = 0u64;
                for &r in &cur {
                    bt.haspos &= (*r).thaspos;
                    df = df.wrapping_add((*r).df);
                }
                let wrote = merge_postings_rs(mo, &mut bt, &mut cur, &mut act, term, df)?;
                if wrote {
                    batch_flush_rs(&mut bt)?;
                    if !mo.sw.is_null() {
                        crate::writer::sift_rs_r3_segw_end_term(mo.sw.cast())?;
                    } else {
                        crate::runs::entry::runs_run_note_term(mo.run, tlen as i32, df, bt.termpos);
                    }
                }
                for &r in &cur {
                    reader_next_term_rs(&mut *r)?;
                    if (*r).len > 0 {
                        heap.push(TermHeapItem { rd: r });
                    }
                }
                nterms = nterms.wrapping_add(1);
                runs_test_merge_term(nterms, df)?;
                if nterms.is_multiple_of(1024) {
                    check_interrupts_err()?;
                }
            }
            Ok(())
        })();
        if !bt.pos.is_null() {
            pg_pfree(bt.pos);
        }
        let _ = sift_pg_base::guard::opt_slice(rd, nr);
        res
    }
}
pub unsafe fn sift_rs_r3_runs_merge_terms(
    rd: *mut CRunReader,
    nruns: c_int,
    positions: bool,
    mo: &mut CMergeOut,
    hi: *const CSiftTermCut,
) -> Result<(), SiftError> {
    unsafe { runs_merge_terms_rs(rd, nruns, positions, mo, hi) }
}
pub unsafe fn sift_rs_r3_runs_merge_readers(
    rd: *mut CRunReader,
    nruns: c_int,
    positions: bool,
    mo: &mut CMergeOut,
) -> Result<(), SiftError> {
    unsafe {
        runs_merge_docs_rs(mo, rd, nruns)?;
        for i in 0..(nruns.max(0) as usize) {
            reader_next_term_rs(&mut *rd.add(i))?;
        }
        runs_merge_terms_rs(rd, nruns, positions, mo, ptr::null())
    }
}
