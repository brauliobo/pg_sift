use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{check_interrupts, pg_spool_write};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::runs::{
    SampleHead, SampleStreamHost, compute_runs_cuts, encode_dump_docs, encode_dump_postings,
    encode_dump_term, plan_shrink_runs,
};
use sift_host::SiftError;
#[inline]
fn try_cb(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = f(&mut eb);
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(())
}
use super::io::{io_byte_rs, io_get_varint_rs, io_put_rs, io_seek_phys_rs};
use super::reader::{post_next_rs, reader_next_term_rs};
use super::{CRunIO, CRunReader, CSiftRun, CSiftTermCut, SIFT_MAX_TERM_BYTES};
pub unsafe fn sift_rs_r3_runs_shrink(
    runs: &mut [*mut CSiftRun],
    nruns: c_int,
    target: c_int,
    fanin: c_int,
    ctx: *mut c_void,
    merge_cb: unsafe fn(
        *mut c_void,
        *mut *mut CSiftRun,
        c_int,
        *mut *mut CSiftRun,
        *mut SiftErrBuf,
    ) -> SiftStatus,
) -> Result<(), sift_host::SiftError> {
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
            let mut merged = core::ptr::null_mut();
            try_cb(|eb| {
                merge_cb(
                    ctx,
                    selected.as_mut_ptr(),
                    selected.len() as i32,
                    &mut merged,
                    eb,
                )
            })?;
            slots[step.dst] = merged;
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
        unsafe {
            if self.left[ri] == 0 {
                return Ok(None);
            }
            self.left[ri] -= 1;
            let io = &mut self.ios[ri];
            io.nsmp += 1;
            let mut eb = SiftErrBuf::default();
            let tlen = io_get_varint_rs(io, &mut eb)
                .map_err(|st| SiftError::from_err_buf(st, &eb))? as usize;
            if tlen == 0 || tlen > SIFT_MAX_TERM_BYTES {
                return Err(SiftError::invariant(
                    "sift: invalid build run sample length",
                ));
            }
            let mut term = Vec::with_capacity(tlen);
            for _ in 0..tlen {
                let b = io_byte_rs(io, &mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))?;
                term.push(b);
            }
            let physical =
                io_get_varint_rs(io, &mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))?;
            let logical =
                io_get_varint_rs(io, &mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))?;
            Ok(Some(SampleHead {
                term,
                physical,
                logical,
            }))
        }
    }
}
impl SampleStreamHost for RunSamplesAdapter<'_> {
    fn init_run(&mut self, run_idx: usize) -> Result<(u64, u64, Option<SampleHead>), SiftError> {
        let mut eb = SiftErrBuf::default();
        let left = unsafe { io_get_varint_rs(&mut self.ios[run_idx], &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let end = unsafe { io_get_varint_rs(&mut self.ios[run_idx], &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        self.left[run_idx] = left;
        let first = self.read_one(run_idx)?;
        Ok((left, end, first))
    }
    fn next_sample(&mut self, run_idx: usize) -> Result<Option<SampleHead>, SiftError> {
        self.read_one(run_idx)
    }
    fn emit_starts(&mut self, starts: &[u64]) -> Result<(), SiftError> {
        try_cb(|eb| unsafe {
            pg_spool_write(
                self.offsets_spool,
                starts.as_ptr().cast(),
                core::mem::size_of_val(starts),
                eb,
            )
        })
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        check_interrupts(&mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))
    }
}
#[derive(Debug)]
pub struct SiftRsR3RunsCutsArgs<'a0, 'a1, 'a2, 'a3> {
    pub ios: *mut CRunIO,
    pub nruns: c_int,
    pub min_bytes: u64,
    pub target: c_int,
    pub offsets_spool: *mut c_void,
    pub cuts_out: *mut CSiftTermCut,
    pub ncuts_out: &'a0 mut c_int,
    pub samples_out: &'a1 mut u64,
    pub comparisons_out: &'a2 mut u64,
    pub live_out: &'a3 mut c_int,
}
pub unsafe fn sift_rs_r3_runs_cuts(
    SiftRsR3RunsCutsArgs {
        ios,
        nruns,
        min_bytes,
        target,
        offsets_spool,
        cuts_out,
        ncuts_out,
        samples_out,
        comparisons_out,
        live_out,
    }: SiftRsR3RunsCutsArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = nruns.max(0) as usize;
        let (readers, st_slice) = (rd, starts);
        let lo_term = lo
            .as_ref()
            .map(|c| &c.term[..(c.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES)]);
        let mut eb = SiftErrBuf::default();
        for i in 0..n {
            if st_slice[i] == 0 {
                continue;
            }
            let r = &mut readers[i];
            io_seek_phys_rs(&mut r.io, st_slice[i], &mut eb)
                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
            reader_next_term_rs(r, &mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))?;
            if let Some(lo_bytes) = lo_term {
                while r.len > 0 && &r.term[..(r.len as usize).min(SIFT_MAX_TERM_BYTES)] < lo_bytes {
                    r.pleft = r.df;
                    r.pkey = 0;
                    loop {
                        let more = post_next_rs(r, &mut eb)
                            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
                        if !more {
                            break;
                        }
                    }
                    reader_next_term_rs(r, &mut eb)
                        .map_err(|st| SiftError::from_err_buf(st, &eb))?;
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
    let mut eb = SiftErrBuf::default();
    unsafe { io_put_rs(&mut *io, bytes.as_ptr(), bytes.len(), &mut eb) }
        .map_err(|st| SiftError::from_err_buf(st, &eb))
}
pub unsafe fn sift_rs_r3_dump_docs(
    io: *mut CRunIO,
    prev_io: *mut u64,
    keys: &[u64],
    dl: &[u16],
    fdl: &[u16],
    nf: c_int,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    let count = n.max(0) as usize;
    let fields = nf.max(0) as usize;
    let (ks, dls, fdls, prev) = unsafe { (keys, dl, fdl, &mut *prev_io) };
    let mut buf = Vec::with_capacity(count * (12 + fields * 3));
    encode_dump_docs(prev, ks, dls, fdls, fields, &mut buf);
    put_encoded_to_io(io, &buf)
}
pub fn sift_rs_r3_dump_term(
    io: *mut CRunIO,
    term: &[u8],

    df: u64,
    haspos: bool,
) -> Result<(), sift_host::SiftError> {
    let t = term;
    let mut buf = Vec::with_capacity(t.len() + 24);
    encode_dump_term(t, df, haspos, &mut buf);
    put_encoded_to_io(io, &buf)
}
#[derive(Debug)]
pub struct SiftRsR3DumpPostingsArgs<'a0, 'a1, 'a2> {
    pub io: *mut CRunIO,
    pub prev_io: *mut u64,
    pub keys: &'a0 [u64],
    pub tf: &'a1 [u8],
    pub dl: &'a2 [u16],
    pub pos: *const u8,
    pub poslen: *const u32,
    pub n: c_int,
}
pub unsafe fn sift_rs_r3_dump_postings(
    SiftRsR3DumpPostingsArgs {
        io,
        prev_io,
        keys,
        tf,
        dl,
        pos,
        poslen,
        n,
    }: SiftRsR3DumpPostingsArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let count = n.max(0) as usize;
        let (prev, ks, tfs, dls) = (&mut *prev_io, keys, tf, dl);
        let (pos_opt, plens) = if !pos.is_null() {
            let pl = opt_slice(poslen, count);
            let total_pos: usize = pl.iter().map(|&x| x as usize).sum();
            let pb = opt_slice(pos, total_pos);
            (Some(pb), pl)
        } else {
            (None, &[][..])
        };
        let mut buf = Vec::with_capacity(count * 16 + pos_opt.map_or(0, <[u8]>::len));
        encode_dump_postings(prev, ks, tfs, dls, pos_opt, plens, &mut buf);
        put_encoded_to_io(io, &buf)
    }
}
