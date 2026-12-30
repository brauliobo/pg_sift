use super::io::{io_byte_rs, io_get_varint_rs, io_put_rs, io_seek_phys_rs};
use super::reader::{post_next_rs, reader_next_term_rs};
use super::{CRunIO, CRunReader, CSiftRun, CSiftTermCut, SIFT_MAX_TERM_BYTES};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{check_interrupts_err, spool_write};
use core::ffi::{c_int, c_void};
use sift_bm25::runs::{
    SampleHead, SampleStreamHost, compute_runs_cuts, encode_dump_docs, encode_dump_postings,
    encode_dump_term, plan_shrink_runs,
};
use sift_host::SiftError;
pub unsafe fn sift_rs_r3_runs_shrink(
    runs: &mut [*mut CSiftRun],
    nruns: c_int,
    target: c_int,
    fanin: c_int,
    mut merge_cb: impl FnMut(*mut *mut CSiftRun, c_int) -> Result<*mut CSiftRun, SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let n = nruns.max(0) as usize;
        let tgt = target.max(0) as usize;
        if n <= tgt || tgt == 0 {
            return Ok(());
        }
        let rslice = runs;
        let mut slots: Vec<*mut CSiftRun> = rslice.to_vec();
        let docs: Vec<u64> = slots.iter().map(|&p| (*p).ndocs).collect();
        let (steps, final_order) = plan_shrink_runs(&docs, tgt, fanin.max(2) as usize);
        let mut selected: Vec<*mut CSiftRun> = Vec::with_capacity(fanin.max(2) as usize);
        for step in steps {
            selected.clear();
            for idx in step.inputs {
                selected.push(slots[idx]);
            }
            slots[step.dst] = merge_cb(selected.as_mut_ptr(), selected.len() as i32)?;
        }
        for (i, idx) in final_order.into_iter().enumerate() {
            rslice[i] = slots[idx];
        }
        Ok(())
    }
}
struct RunSamplesAdapter<'a> {
    ios: &'a mut [CRunIO],
    left: Vec<u64>,
    offsets_spool: *mut c_void,
}
impl RunSamplesAdapter<'_> {
    fn read_one(&mut self, ri: usize) -> Result<Option<SampleHead>, SiftError> {
        if self.left[ri] == 0 {
            return Ok(None);
        }
        self.left[ri] -= 1;
        let io = &mut self.ios[ri];
        io.nsmp += 1;
        let tlen = io_get_varint_rs(io)? as usize;
        if tlen == 0 || tlen > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::invariant(
                "sift: invalid build run sample length",
            ));
        }
        let mut term = Vec::with_capacity(tlen);
        for _ in 0..tlen {
            term.push(io_byte_rs(io)?);
        }
        let physical = io_get_varint_rs(io)?;
        let logical = io_get_varint_rs(io)?;
        Ok(Some(SampleHead {
            term,
            physical,
            logical,
        }))
    }
}
impl SampleStreamHost for RunSamplesAdapter<'_> {
    fn init_run(&mut self, run_idx: usize) -> Result<(u64, u64, Option<SampleHead>), SiftError> {
        let io = &mut self.ios[run_idx];
        let (left, end) = (io_get_varint_rs(io)?, io_get_varint_rs(io)?);
        self.left[run_idx] = left;
        let first = self.read_one(run_idx)?;
        Ok((left, end, first))
    }
    fn next_sample(&mut self, run_idx: usize) -> Result<Option<SampleHead>, SiftError> {
        self.read_one(run_idx)
    }
    fn emit_starts(&mut self, starts: &[u64]) -> Result<(), SiftError> {
        unsafe {
            spool_write(
                self.offsets_spool,
                starts.as_ptr().cast(),
                core::mem::size_of_val(starts),
            )
        }
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_runs_cuts(
    ios: *mut CRunIO,
    nruns: c_int,
    min_bytes: u64,
    target: c_int,
    offsets_spool: *mut c_void,
    cuts_out: *mut CSiftTermCut,
    ncuts_out: &mut c_int,
    samples_out: &mut u64,
    comparisons_out: &mut u64,
    live_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let n = nruns.max(0) as usize;
        let tgt = target.max(0) as usize;
        let io_slice = opt_slice_mut(ios, n);
        let mut adapter = RunSamplesAdapter {
            ios: io_slice,
            left: vec![0u64; n],
            offsets_spool,
        };
        let res = compute_runs_cuts(&mut adapter, n, min_bytes, tgt)?;
        let dst = opt_slice_mut(cuts_out, res.cuts.len());
        for (slot, term) in dst.iter_mut().zip(&res.cuts) {
            let len = term.len().min(SIFT_MAX_TERM_BYTES);
            slot.len = len as i32;
            slot.term[..len].copy_from_slice(&term[..len]);
        }
        *ncuts_out = res.cuts.len() as i32;
        *samples_out = res.total_samples;
        *comparisons_out = res.comparisons;
        *live_out = res.live_cursors;
        Ok(())
    }
}
pub unsafe fn sift_rs_r3_runs_seek_range(
    rd: &mut [CRunReader],
    nruns: c_int,
    starts: &[u64],
    lo: *const CSiftTermCut,
) -> Result<(), SiftError> {
    unsafe {
        let n = nruns.max(0) as usize;
        let lo_term = lo
            .as_ref()
            .map(|c| &c.term[..(c.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES)]);
        for i in 0..n {
            if starts[i] == 0 {
                continue;
            }
            let r = &mut rd[i];
            io_seek_phys_rs(&mut r.io, starts[i])?;
            reader_next_term_rs(r)?;
            if let Some(lo_bytes) = lo_term {
                while r.len > 0 && &r.term[..(r.len as usize).min(SIFT_MAX_TERM_BYTES)] < lo_bytes {
                    r.pleft = r.df;
                    r.pkey = 0;
                    while post_next_rs(r)? {}
                    reader_next_term_rs(r)?;
                }
            }
        }
        Ok(())
    }
}
fn put_encoded_to_io(io: *mut CRunIO, bytes: &[u8]) -> Result<(), SiftError> {
    if bytes.is_empty() {
        return Ok(());
    }
    unsafe { io_put_rs(&mut *io, bytes.as_ptr(), bytes.len()) }
}
pub unsafe fn sift_rs_r3_dump_docs(
    io: *mut CRunIO,
    prev_io: *mut u64,
    keys: &[u64],
    dl: &[u16],
    fdl: &[u16],
    nf: c_int,
    n: c_int,
) -> Result<(), SiftError> {
    let count = n.max(0) as usize;
    let fields = nf.max(0) as usize;
    let prev = unsafe { &mut *prev_io };
    let mut buf = Vec::with_capacity(count * (12 + fields * 3));
    encode_dump_docs(prev, keys, dl, fdl, fields, &mut buf);
    put_encoded_to_io(io, &buf)
}
pub fn sift_rs_r3_dump_term(
    io: *mut CRunIO,
    term: &[u8],
    df: u64,
    haspos: bool,
) -> Result<(), SiftError> {
    let mut buf = Vec::with_capacity(term.len() + 24);
    encode_dump_term(term, df, haspos, &mut buf);
    put_encoded_to_io(io, &buf)
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_dump_postings(
    io: *mut CRunIO,
    prev_io: *mut u64,
    keys: &[u64],
    tf: &[u8],
    dl: &[u16],
    pos: *const u8,
    poslen: *const u32,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let count = n.max(0) as usize;
        let prev = &mut *prev_io;
        let (pos_opt, plens) = if !pos.is_null() {
            let pl = opt_slice(poslen, count);
            let total_pos: usize = pl.iter().map(|&x| x as usize).sum();
            let pb = opt_slice(pos, total_pos);
            (Some(pb), pl)
        } else {
            (None, &[][..])
        };
        let mut buf = Vec::with_capacity(count * 16 + pos_opt.map_or(0, <[u8]>::len));
        encode_dump_postings(prev, keys, tf, dl, pos_opt, plens, &mut buf);
        put_encoded_to_io(io, &buf)
    }
}
