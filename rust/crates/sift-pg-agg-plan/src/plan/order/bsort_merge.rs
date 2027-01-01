use super::bsort::{
    BSORT_PHASE_FINISH_RUN, BSORT_PHASE_HEAP_INIT_RUNS, BSORT_PHASE_MATERIALIZE_RANDOM, BSORT_PHASE_MERGE_GROUP,
    BSORT_PHASE_MERGE_RUNS, BSORT_PHASE_ROW_BUFFER, BSORT_PHASE_SPILL_CURRENT_RUN, BSORT_PHASE_WRITE_RUN_RECORD,
    BlockSort, BsMergeRun, BsRandHdr, BsRandPos, BsRun, BsTape,
};
use super::bsort_sort::bsort_sort_in_memory;
use super::host::phase_visit;
use core::mem::size_of;
use sift_abi::bytes::Record;
use sift_abi::heap::{try_heapify, try_sift_down};
use sift_host::SiftError;
use sift_pg_base::pg::{SpillFile, SpillPos, check_interrupts};
use sift_planner::sort_layout::{
    BSORT_INIT_ARENA, BSORT_K0_NULL_FLAG, BSORT_LEN_MASK, bsort_merge_plan, bsort_should_prune_bound, maxalign,
};

#[derive(Debug)]
pub(super) struct BsortRun {
    pub(super) run: BsRun,
    pub(super) buf: Vec<u8>,
    pub(super) buf_pos: usize,
    pub(super) buf_len: usize,
    pub(super) cur_k0: u64,
    pub(super) cur_len_flags: u32,
    pub(super) cur_row: Vec<u8>,
}

fn write_run_record(
    is_tuple: bool,
    tape: &BsTape,
    run: &mut BsRun,
    len_flags: u32,
    k0: u64,
    data: &[u8],
) -> Result<(), SiftError> {
    phase_visit(BSORT_PHASE_WRITE_RUN_RECORD);
    let len = (len_flags & BSORT_LEN_MASK) as usize;
    if !is_tuple && k0 == 0 && (len_flags & BSORT_K0_NULL_FLAG) == 0 && len < 128 {
        tape.data.write(&[len as u8])?;
        run.bytes += 1 + len as u64;
    } else {
        let mut hdr = [0u8; 13];
        let mut hlen = 0usize;
        if !is_tuple {
            hdr[hlen] = 0x80;
            hlen += 1;
        }
        hdr[hlen..hlen + 4].copy_from_slice(&len_flags.to_ne_bytes());
        hlen += 4;
        hdr[hlen..hlen + 8].copy_from_slice(&k0.to_ne_bytes());
        hlen += 8;
        tape.data.write(&hdr[..hlen])?;
        run.bytes += (hlen as u64) + len as u64;
    }
    if len > 0 {
        tape.data.write(&data[..len])?;
    }
    run.nrows += 1;
    Ok(())
}

pub(super) fn resize_row_buffer(buf: &mut Vec<u8>, len: usize) {
    phase_visit(BSORT_PHASE_ROW_BUFFER);
    if len > buf.capacity() {
        *buf = Vec::with_capacity(len.max(64));
    }
    buf.resize(len, 0);
}

impl BlockSort {
    fn create_tape(&mut self) -> Result<BsTape, SiftError> {
        let tape = BsTape { data: SpillFile::for_query()?, headers: SpillFile::for_query()?, nruns: 0 };
        self.open_files += 2;
        Ok(tape)
    }

    fn start_run(&mut self, tape: &BsTape) -> Result<(), SiftError> {
        let at = tape.data.position()?;
        self.output = BsRun { fileno: at.part, offset: at.at, nrows: 0, bytes: 0 };
        Ok(())
    }

    fn finish_run(&mut self, tape: &mut BsTape) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_FINISH_RUN);
        let run = self.output;
        tape.headers.write_all(&[run])?;
        tape.nruns += 1;
        self.stats.written += BsRun::LEN as u64 + run.bytes;
        self.spilled_bytes += run.bytes;
        Ok(())
    }

    pub(super) fn spill_current_run(&mut self) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_SPILL_CURRENT_RUN);
        bsort_sort_in_memory(self)?;
        let emit_n = if self.bound > 0 { self.entries.len().min(self.bound as usize) } else { self.entries.len() };
        let mut tape = match self.tape.take() {
            Some(t) => t,
            None => self.create_tape()?,
        };
        let res = (|| -> Result<(), SiftError> {
            self.start_run(&tape)?;
            let mut out_run = self.output;
            for &e in &self.entries[..emit_n] {
                let (off, len) = (e.off as usize, (e.len_flags & BSORT_LEN_MASK) as usize);
                write_run_record(self.is_tuple(), &tape, &mut out_run, e.len_flags, e.k0, &self.arena[off..off + len])?;
            }
            self.output = out_run;
            self.finish_run(&mut tape)?;
            self.nruns = tape.nruns;
            Ok(())
        })();
        self.tape = Some(tape);
        res?;
        let _ = self.memory();
        self.entries.clear();
        self.arena.clear();
        Ok(())
    }

    pub(super) fn try_prune_bound(&mut self) -> Result<bool, SiftError> {
        if !bsort_should_prune_bound(self.bound, self.nruns(), self.entries.len() as u64) {
            return Ok(false);
        }
        bsort_sort_in_memory(self)?;
        let keep = self.bound as usize;
        let need: u64 = self.entries[..keep].iter().map(|e| maxalign(u64::from(e.len_flags & BSORT_LEN_MASK))).sum();
        let new_cap = need.max(BSORT_INIT_ARENA);
        if !self.fits(new_cap) {
            return Ok(false);
        }
        let mut new_arena = Vec::with_capacity(new_cap as usize);
        for e in &mut self.entries[..keep] {
            let (old_off, len) = (e.off as usize, (e.len_flags & BSORT_LEN_MASK) as usize);
            let new_off = new_arena.len();
            if len > 0 {
                new_arena.extend_from_slice(&self.arena[old_off..old_off + len]);
            }
            new_arena.resize(new_off + maxalign(len as u64) as usize, 0);
            e.off = new_off as u64;
        }
        self.arena = new_arena;
        self.entries.truncate(keep);
        let _ = self.memory();
        Ok(true)
    }

    fn mrun_fill(&mut self, idx: usize) -> Result<(), SiftError> {
        let tape = self.tape.as_ref().ok_or_else(|| SiftError::invariant("missing spill tape"))?;
        let r = &mut self.mruns[idx];
        let want = (r.buf.len() as u64).min(r.run.bytes) as usize;
        r.buf_pos = 0;
        if want == 0 {
            r.buf_len = 0;
            return Ok(());
        }
        tape.data.seek(SpillPos { part: r.run.fileno, at: r.run.offset })?;
        tape.data.read(&mut r.buf[..want])?;
        let next = tape.data.position()?;
        (r.run.fileno, r.run.offset) = (next.part, next.at);
        r.run.bytes -= want as u64;
        r.buf_len = want;
        self.stats.read += want as u64;
        Ok(())
    }

    fn mrun_read_bytes(&mut self, idx: usize, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let mut avail = self.mruns[idx].buf_len - self.mruns[idx].buf_pos;
            if avail == 0 {
                self.mrun_fill(idx)?;
                avail = self.mruns[idx].buf_len - self.mruns[idx].buf_pos;
                if avail == 0 {
                    return Err(SiftError::corrupt_data("unexpected EOF in external block sort run"));
                }
            }
            let take = dst.len().min(avail);
            let r = &mut self.mruns[idx];
            dst[..take].copy_from_slice(&r.buf[r.buf_pos..r.buf_pos + take]);
            r.buf_pos += take;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    fn mrun_advance(&mut self, idx: usize) -> Result<bool, SiftError> {
        if self.mruns[idx].run.nrows == 0 {
            return Ok(false);
        }
        self.mruns[idx].run.nrows -= 1;
        let (lf, k0) = if !self.is_tuple() {
            let mut tag = [0u8; 1];
            self.mrun_read_bytes(idx, &mut tag)?;
            if (tag[0] & 0x80) == 0 {
                (u32::from(tag[0]), 0u64)
            } else {
                let (mut lf_b, mut k0_b) = ([0u8; 4], [0u8; 8]);
                self.mrun_read_bytes(idx, &mut lf_b)?;
                self.mrun_read_bytes(idx, &mut k0_b)?;
                (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
            }
        } else {
            let (mut lf_b, mut k0_b) = ([0u8; 4], [0u8; 8]);
            self.mrun_read_bytes(idx, &mut lf_b)?;
            self.mrun_read_bytes(idx, &mut k0_b)?;
            (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
        };
        let len = (lf & BSORT_LEN_MASK) as usize;
        let mut cur_row = core::mem::take(&mut self.mruns[idx].cur_row);
        resize_row_buffer(&mut cur_row, len);
        let read_res = if len > 0 { self.mrun_read_bytes(idx, &mut cur_row[..len]) } else { Ok(()) };
        self.mruns[idx].cur_len_flags = lf;
        self.mruns[idx].cur_k0 = k0;
        self.mruns[idx].cur_row = cur_row;
        read_res?;
        Ok(true)
    }

    fn mrun_cmp(&mut self, ia: u32, ib: u32) -> Result<i32, SiftError> {
        let (a_idx, b_idx) = (ia as usize, ib as usize);
        let (alf, ak0) = (self.mruns[a_idx].cur_len_flags, self.mruns[a_idx].cur_k0);
        let (blf, bk0) = (self.mruns[b_idx].cur_len_flags, self.mruns[b_idx].cur_k0);
        let a_row = core::mem::take(&mut self.mruns[a_idx].cur_row);
        let b_row = if a_idx == b_idx { Vec::new() } else { core::mem::take(&mut self.mruns[b_idx].cur_row) };
        let b_slice = if a_idx == b_idx { a_row.as_slice() } else { b_row.as_slice() };
        let res = self.compare_rows(&a_row, alf, ak0, b_slice, blf, bk0);
        self.mruns[a_idx].cur_row = a_row;
        if a_idx != b_idx {
            self.mruns[b_idx].cur_row = b_row;
        }
        let c = res?;
        self.stats.merge_comparisons += 1;
        Ok(if c != 0 { c } else { ia.cmp(&ib) as i32 })
    }

    fn restore_heap_top(&mut self) -> Result<(), SiftError> {
        let mut heap = core::mem::take(&mut self.heap);
        let res = try_sift_down(&mut heap, 0, |&a, &b| Ok(self.mrun_cmp(a, b)? < 0));
        self.heap = heap;
        res
    }

    pub(super) fn heap_init_runs(&mut self, nruns: u32) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_HEAP_INIT_RUNS);
        let stride = self.stats.input_buffer as usize;
        self.stats.peak_headers = self.stats.peak_headers.max(u64::from(nruns) + 1);
        self.mruns = Vec::with_capacity(nruns as usize);
        self.heap = Vec::with_capacity(nruns as usize);
        self.heap_pop_pending = false;
        for i in 0..nruns {
            let tape = self.tape.as_ref().ok_or_else(|| SiftError::invariant("missing spill tape"))?;
            let run: BsRun = tape.headers.read_one()?;
            self.stats.read += BsRun::LEN as u64;
            self.mruns.push(BsortRun {
                run,
                buf: vec![0u8; stride],
                buf_pos: 0,
                buf_len: 0,
                cur_k0: 0,
                cur_len_flags: 0,
                cur_row: Vec::new(),
            });
            if self.mrun_advance(i as usize)? {
                self.heap.push(i);
            }
        }
        let mut heap = core::mem::take(&mut self.heap);
        let res = try_heapify(&mut heap, |&a, &b| Ok::<_, SiftError>(self.mrun_cmp(a, b)? < 0));
        self.heap = heap;
        res?;
        let _ = self.memory();
        Ok(())
    }

    pub(super) fn heap_free_runs(&mut self) {
        self.mruns = Vec::new();
        self.heap = Vec::new();
    }

    pub(super) fn heap_next_row(&mut self) -> Result<Option<(usize, u32, u64)>, SiftError> {
        if self.heap_pop_pending {
            let r = self.heap_top_run;
            self.heap_pop_pending = false;
            if self.mrun_advance(r as usize)? {
                self.restore_heap_top()?;
            } else if let Some(tail) = self.heap.pop()
                && !self.heap.is_empty()
            {
                self.heap[0] = tail;
                self.restore_heap_top()?;
            }
        }
        let Some(&top) = self.heap.first() else {
            return Ok(None);
        };
        self.stats.merge_rows += 1;
        self.heap_top_run = top;
        self.heap_pop_pending = true;
        let idx = top as usize;
        let r = &self.mruns[idx];
        Ok(Some((idx, r.cur_len_flags, r.cur_k0)))
    }

    fn merge_group(&mut self, dst: &mut BsTape, count: u32) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_MERGE_GROUP);
        self.start_run(dst)?;
        self.heap_init_runs(count)?;
        while self.bound < 0 || self.output.nrows < (self.bound as u64) {
            let Some((idx, lf, k0)) = self.heap_next_row()? else {
                break;
            };
            check_interrupts()?;
            let mut out_run = self.output;
            write_run_record(self.is_tuple(), dst, &mut out_run, lf, k0, &self.mruns[idx].cur_row)?;
            self.output = out_run;
        }
        self.finish_run(dst)?;
        self.heap_free_runs();
        Ok(())
    }

    fn materialize_random_file(&mut self) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_MATERIALIZE_RANDOM);
        let rf = SpillFile::for_query()?;
        self.open_files += 1;
        let (mut before, mut count) = (SpillPos::default(), 0u64);
        while let Some((idx, lf, _k0)) = self.heap_next_row()? {
            let len = lf & BSORT_LEN_MASK;
            if self.bound > 0 && count >= (self.bound as u64) {
                break;
            }
            check_interrupts()?;
            let at = rf.position()?;
            rf.write_all(&[BsRandHdr { prev_fileno: before.part, len, prev_offset: before.at }])?;
            if len > 0 {
                rf.write(&self.mruns[idx].cur_row[..len as usize])?;
            }
            self.stats.written += BsRandHdr::LEN as u64 + u64::from(len);
            before = at;
            count += 1;
        }
        let _ = self.memory();
        self.heap_free_runs();
        self.tape = None;
        self.open_files -= 2;
        self.rand_file = Some(rf);
        self.total_rows = count;
        self.rpos = BsRandPos::default();
        self.rmark = BsRandPos::default();
        Ok(())
    }

    pub(super) fn merge_runs(&mut self) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_MERGE_RUNS);
        let used = self.memory();
        let plan = bsort_merge_plan(self.budget, used, self.row_bytes, size_of::<BsMergeRun>() as u64);
        self.stats.input_buffer = u64::from(plan.input_buffer);
        self.stats.fan = u64::from(plan.fan);
        let fan = plan.fan;
        if let Some(tape) = self.tape.as_ref() {
            tape.headers.rewind()?;
        }
        while self.nruns > u64::from(fan) {
            let mut dst = self.create_tape()?;
            let mut left = self.nruns;
            while left > 0 {
                let count = left.min(u64::from(fan)) as u32;
                self.merge_group(&mut dst, count)?;
                left -= u64::from(count);
            }
            dst.headers.rewind()?;
            self.nruns = dst.nruns;
            self.tape = Some(dst);
            self.open_files -= 2;
        }
        self.heap_init_runs(self.nruns as u32)?;
        if self.random_access {
            self.materialize_random_file()?;
        }
        Ok(())
    }
}
