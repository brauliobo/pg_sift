use super::io::{io_byte_rs, io_get_varint_rs, io_seek_phys_rs};
use super::reader::{post_next_rs, reader_next_term_rs};
use super::{CRunReader, CSiftRun, CSiftTermCut, InputIo, RunSpool, SIFT_MAX_TERM_BYTES};
use crate::host::check_interrupts_err;
use sift_bm25::runs::{SampleHead, SampleStreamHost, compute_runs_cuts, plan_shrink_runs};
use sift_host::SiftError;
pub(crate) fn shrink_runs<'cx>(
    runs: Vec<&'cx mut CSiftRun>,
    target: usize,
    fanin: usize,
    mut merge: impl FnMut(Vec<&'cx mut CSiftRun>) -> Result<&'cx mut CSiftRun, SiftError>,
) -> Result<Vec<&'cx mut CSiftRun>, SiftError> {
    if runs.len() <= target || target == 0 {
        return Ok(runs);
    }
    let docs: Vec<_> = runs.iter().map(|run| run.ndocs).collect();
    let (steps, order) = plan_shrink_runs(&docs, target, fanin);
    let mut slots: Vec<_> = runs.into_iter().map(Some).collect();
    let merged_twice = || SiftError::invariant("sift: build run merged twice");
    for step in steps {
        let inputs =
            step.inputs.into_iter().map(|i| slots[i].take().ok_or_else(merged_twice)).collect::<Result<_, _>>()?;
        slots[step.dst] = Some(merge(inputs)?);
    }
    order.into_iter().map(|i| slots[i].take().ok_or_else(merged_twice)).collect()
}
struct RunSamplesAdapter<'a, 's> {
    ios: &'a mut [InputIo<'s>],
    left: Vec<u64>,
    offsets_spool: &'a RunSpool,
}
impl RunSamplesAdapter<'_, '_> {
    fn read_one(&mut self, ri: usize) -> Result<Option<SampleHead>, SiftError> {
        if self.left[ri] == 0 {
            return Ok(None);
        }
        self.left[ri] -= 1;
        let io = &mut self.ios[ri];
        io.nsmp += 1;
        let tlen = io_get_varint_rs(io)? as usize;
        if tlen == 0 || tlen > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::invariant("sift: invalid build run sample length"));
        }
        let mut term = Vec::with_capacity(tlen);
        for _ in 0..tlen {
            term.push(io_byte_rs(io)?);
        }
        let physical = io_get_varint_rs(io)?;
        let logical = io_get_varint_rs(io)?;
        Ok(Some(SampleHead { term, physical, logical }))
    }
}
impl SampleStreamHost for RunSamplesAdapter<'_, '_> {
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
        self.offsets_spool
            .write(unsafe { crate::guard::opt_slice(starts.as_ptr().cast(), core::mem::size_of_val(starts)) })
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }
}
pub(crate) fn run_cuts(
    ios: &mut [InputIo<'_>],
    min_bytes: u64,
    target: usize,
    offsets_spool: &RunSpool,
) -> Result<sift_bm25::runs::CutsPlanResult, SiftError> {
    let n = ios.len();
    let mut adapter = RunSamplesAdapter { ios, left: vec![0; n], offsets_spool };
    compute_runs_cuts(&mut adapter, n, min_bytes, target)
}
pub(crate) fn seek_range(
    readers: &mut [CRunReader<'_>],
    starts: &[u64],
    lo: Option<&CSiftTermCut>,
) -> Result<(), SiftError> {
    let lo_term = lo.map(CSiftTermCut::bytes);
    for (r, &start) in readers.iter_mut().zip(starts) {
        if start == 0 {
            continue;
        }
        io_seek_phys_rs(&mut r.io, start)?;
        reader_next_term_rs(r)?;
        if let Some(lo_bytes) = lo_term {
            while r.len > 0 && r.term_bytes() < lo_bytes {
                r.pleft = r.df;
                r.pkey = 0;
                while post_next_rs(r)? {}
                reader_next_term_rs(r)?;
            }
        }
    }
    Ok(())
}
