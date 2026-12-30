use super::bsort::{
    BSORT_PHASE_FINISH_RUN, BSORT_PHASE_HEAP_INIT_RUNS, BSORT_PHASE_MATERIALIZE_RANDOM,
    BSORT_PHASE_MERGE_GROUP, BSORT_PHASE_MERGE_RUNS, BSORT_PHASE_ROW_BUFFER,
    BSORT_PHASE_SPILL_CURRENT_RUN, BSORT_PHASE_WRITE_RUN_RECORD, BsMergeRun, BsRandHdr, BsRandPos,
    BsRun, BsTape, CSiftBlockSort, bsort_alloc_in_cx, bsort_compare_rows, bsort_fits, bsort_memory,
    sift_apc_bsort_buffile_create, sift_apc_bsort_buffile_tell, sift_apc_bsort_pfree,
    sift_apc_bsort_phase_visit,
};
use super::bsort_sort::bsort_sort_in_memory;
use crate::c::{
    sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write,
};
use crate::plan::consts::SEEK_SET;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::check_interrupts;
use sift_planner::sort_layout::{
    BSORT_INIT_ARENA, BSORT_K0_NULL_FLAG, BSORT_LEN_MASK, bsort_merge_plan,
    bsort_should_prune_bound, maxalign,
};
unsafe fn tape_create(cx: *mut sift_abi::HostMemCtx) -> Result<BsTape, SiftError> {
    unsafe {
        let (mut data, mut headers) = (ptr::null_mut(), ptr::null_mut());
        host_result!(sift_apc_bsort_buffile_create(cx, &mut data))?;
        if let Err(e) = host_result!(sift_apc_bsort_buffile_create(cx, &mut headers)) {
            sift_host_buffile_close(data);
            return Err(e);
        }
        Ok(BsTape {
            data,
            headers,
            nruns: 0,
        })
    }
}
pub unsafe fn bsort_tape_close(tape: &mut BsTape) {
    unsafe {
        if !tape.data.is_null() {
            sift_host_buffile_close(tape.data);
        }
        if !tape.headers.is_null() {
            sift_host_buffile_close(tape.headers);
        }
        tape.data = ptr::null_mut();
        tape.headers = ptr::null_mut();
    }
}
pub unsafe fn tape_rewind(tape: &BsTape) -> Result<(), SiftError> {
    unsafe { host_result!(sift_host_buffile_seek(tape.headers, 0, 0, SEEK_SET)) }
}
fn start_run(s: &mut CSiftBlockSort, tape: &BsTape) {
    s.output = BsRun::default();
    unsafe { sift_apc_bsort_buffile_tell(tape.data, &mut s.output.fileno, &mut s.output.offset) };
}
pub unsafe fn read_pod<T>(file: *mut sift_abi::HostBufFile, out: &mut T) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_host_buffile_read_exact(
            file,
            ptr::from_mut(out).cast::<u8>(),
            size_of::<T>(),
        ))
    }
}
unsafe fn write_pod<T>(file: *mut sift_abi::HostBufFile, val: &T) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_host_buffile_write(
            file,
            ptr::from_ref(val).cast::<u8>(),
            size_of::<T>(),
        ))
    }
}
unsafe fn finish_run(s: &mut CSiftBlockSort, tape: &mut BsTape) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_FINISH_RUN);
        let run = s.output;
        write_pod(tape.headers, &run)?;
        tape.nruns += 1;
        s.stats.written += (size_of::<BsRun>() as u64) + run.bytes;
        s.spilled_bytes += run.bytes;
        Ok(())
    }
}
unsafe fn write_run_record(
    is_tuple: bool,
    tape: &mut BsTape,
    run: &mut BsRun,
    len_flags: u32,
    k0: u64,
    data: *const u8,
) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_WRITE_RUN_RECORD);
        let len = len_flags & BSORT_LEN_MASK;
        if !is_tuple && k0 == 0 && (len_flags & BSORT_K0_NULL_FLAG) == 0 && len < 128 {
            let tag = len as u8;
            host_result!(sift_host_buffile_write(tape.data, &tag, 1))?;
            run.bytes += 1 + u64::from(len);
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
            host_result!(sift_host_buffile_write(tape.data, hdr.as_ptr(), hlen))?;
            run.bytes += (hlen as u64) + u64::from(len);
        }
        if len > 0 {
            host_result!(sift_host_buffile_write(tape.data, data, len as usize))?;
        }
        run.nrows += 1;
        Ok(())
    }
}
pub unsafe fn bsort_spill_current_run(s: &mut CSiftBlockSort) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_SPILL_CURRENT_RUN);
        bsort_sort_in_memory(s)?;
        let emit_n = if s.bound > 0 {
            s.nrows.min(s.bound as u64)
        } else {
            s.nrows
        };
        if s.tape.data.is_null() {
            s.tape = tape_create(s.cx)?;
        }
        let mut tape = s.tape;
        start_run(s, &tape);
        let mut out_run = s.output;
        for &e in opt_slice(s.entries, emit_n.max(0) as usize) {
            write_run_record(
                s.is_tuple,
                &mut tape,
                &mut out_run,
                e.len_flags,
                e.k0,
                s.arena.add(e.off as usize),
            )?;
        }
        s.output = out_run;
        finish_run(s, &mut tape)?;
        s.tape = tape;
        let _ = bsort_memory(s);
        s.nrows = 0;
        s.arena_used = 0;
        Ok(())
    }
}
pub unsafe fn bsort_try_prune_bound(s: &mut CSiftBlockSort) -> Result<bool, SiftError> {
    unsafe {
        if !bsort_should_prune_bound(s.bound, s.tape.nruns, s.nrows) {
            return Ok(false);
        }
        bsort_sort_in_memory(s)?;
        let (keep, mut need) = (s.bound as u64, 0u64);
        for &e in opt_slice(s.entries, keep.max(0) as usize) {
            need += maxalign(u64::from(e.len_flags & BSORT_LEN_MASK));
        }
        let new_cap = need.max(BSORT_INIT_ARENA);
        if !bsort_fits(s, new_cap) {
            return Ok(false);
        }
        let new_arena = bsort_alloc_in_cx(s, new_cap as usize, false)?;
        let mut off = 0u64;
        for e in opt_slice_mut(s.entries, keep as usize) {
            let len = e.len_flags & BSORT_LEN_MASK;
            if len > 0 {
                sift_pg_base::guard::copy_opt(
                    s.arena.add(e.off as usize),
                    new_arena.add(off as usize),
                    len as usize,
                );
            }
            e.off = off;
            off += maxalign(u64::from(len));
        }
        sift_apc_bsort_pfree(s.arena.cast());
        s.arena = new_arena;
        s.arena_cap = new_cap;
        s.arena_used = off;
        s.nrows = keep;
        Ok(true)
    }
}
unsafe fn mrun_fill(s: &mut CSiftBlockSort, idx: usize) -> Result<(), SiftError> {
    unsafe {
        let r = &mut opt_slice_mut(s.mruns, s.nmruns as usize)[idx];
        let want = u64::from(r.buf_cap).min(r.run.bytes) as u32;
        r.buf_pos = 0;
        if want == 0 {
            r.buf_len = 0;
            return Ok(());
        }
        host_result!(sift_host_buffile_seek(
            s.tape.data,
            r.run.fileno,
            r.run.offset,
            SEEK_SET,
        ))?;
        host_result!(sift_host_buffile_read_exact(
            s.tape.data,
            r.buf,
            want as usize,
        ))?;
        sift_apc_bsort_buffile_tell(s.tape.data, &mut r.run.fileno, &mut r.run.offset);
        r.run.bytes -= u64::from(want);
        s.stats.read += u64::from(want);
        r.buf_len = want;
        Ok(())
    }
}
unsafe fn mrun_read_bytes(
    s: &mut CSiftBlockSort,
    idx: usize,
    mut dst: *mut u8,
    mut n: u32,
) -> Result<(), SiftError> {
    unsafe {
        while n > 0 {
            let avail = {
                let r = &opt_slice(s.mruns, s.nmruns as usize)[idx];
                r.buf_len - r.buf_pos
            };
            let avail = if avail == 0 {
                mrun_fill(s, idx)?;
                let a2 = {
                    let r = &opt_slice(s.mruns, s.nmruns as usize)[idx];
                    r.buf_len - r.buf_pos
                };
                if a2 == 0 {
                    return Err(SiftError::corrupt_data(
                        "unexpected EOF in external block sort run",
                    ));
                }
                a2
            } else {
                avail
            };
            let take = n.min(avail);
            {
                let r = &mut opt_slice_mut(s.mruns, s.nmruns as usize)[idx];
                sift_pg_base::guard::copy_opt(r.buf.add(r.buf_pos as usize), dst, take as usize);
                r.buf_pos += take;
                dst = dst.add(take as usize);
            }
            n -= take;
        }
        Ok(())
    }
}
pub unsafe fn row_buffer(
    s: &mut CSiftBlockSort,
    buf: *mut u8,
    cap: &mut u32,
    len: u32,
) -> Result<*mut u8, SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_ROW_BUFFER);
        if len > *cap {
            let next = bsort_alloc_in_cx(s, len as usize, false)?;
            if !buf.is_null() {
                sift_apc_bsort_pfree(buf.cast());
            }
            *cap = len;
            return Ok(next);
        }
        Ok(buf)
    }
}
unsafe fn mrun_advance(s: &mut CSiftBlockSort, idx: usize) -> Result<bool, SiftError> {
    unsafe {
        let has_row = {
            let r = &mut opt_slice_mut(s.mruns, s.nmruns as usize)[idx];
            if r.run.nrows == 0 {
                false
            } else {
                r.run.nrows -= 1;
                true
            }
        };
        if !has_row {
            return Ok(false);
        }
        let (lf, k0) = if !s.is_tuple {
            let mut tag = 0u8;
            mrun_read_bytes(s, idx, &mut tag, 1)?;
            if (tag & 0x80) == 0 {
                (u32::from(tag), 0u64)
            } else {
                let mut lf_b = [0u8; 4];
                let mut k0_b = [0u8; 8];
                mrun_read_bytes(s, idx, lf_b.as_mut_ptr(), 4)?;
                mrun_read_bytes(s, idx, k0_b.as_mut_ptr(), 8)?;
                (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
            }
        } else {
            let mut lf_b = [0u8; 4];
            let mut k0_b = [0u8; 8];
            mrun_read_bytes(s, idx, lf_b.as_mut_ptr(), 4)?;
            mrun_read_bytes(s, idx, k0_b.as_mut_ptr(), 8)?;
            (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
        };
        let len = lf & BSORT_LEN_MASK;
        let (old_buf, mut cur_cap) = {
            let r = &opt_slice(s.mruns, s.nmruns as usize)[idx];
            (r.cur_row, r.cur_cap)
        };
        let cur_row = row_buffer(s, old_buf, &mut cur_cap, len)?;
        {
            let r = &mut opt_slice_mut(s.mruns, s.nmruns as usize)[idx];
            r.cur_len_flags = lf;
            r.cur_k0 = k0;
            r.cur_row = cur_row;
            r.cur_cap = cur_cap;
        }
        if len > 0 {
            mrun_read_bytes(s, idx, cur_row, len)?;
        }
        Ok(true)
    }
}
unsafe fn mrun_cmp(s: &mut CSiftBlockSort, ia: u32, ib: u32) -> Result<i32, SiftError> {
    unsafe {
        let (ar, alf, ak0, br, blf, bk0) = {
            let a = &opt_slice(s.mruns, s.nmruns as usize)[ia as usize];
            let b = &opt_slice(s.mruns, s.nmruns as usize)[ib as usize];
            (
                a.cur_row as *const u8,
                a.cur_len_flags,
                a.cur_k0,
                b.cur_row as *const u8,
                b.cur_len_flags,
                b.cur_k0,
            )
        };
        let c = bsort_compare_rows(s, ar, alf, ak0, br, blf, bk0)?;
        s.stats.merge_comparisons += 1;
        if c != 0 {
            return Ok(c);
        }
        Ok(if ia < ib {
            -1
        } else if ia > ib {
            1
        } else {
            0
        })
    }
}
unsafe fn heap_sift_down(s: &mut CSiftBlockSort, mut i: u32) -> Result<(), SiftError> {
    unsafe {
        let heap = opt_slice_mut(s.heap, s.heap_n as usize);
        while 2 * i + 1 < s.heap_n {
            let l = 2 * i + 1;
            let (r, mut best) = (l + 1, l);
            if r < s.heap_n {
                let (hr, hl) = (heap[r as usize], heap[l as usize]);
                if mrun_cmp(s, hr, hl)? < 0 {
                    best = r;
                }
            }
            let (hi_val, hb_val) = (heap[i as usize], heap[best as usize]);
            if mrun_cmp(s, hi_val, hb_val)? <= 0 {
                break;
            }
            heap.swap(i as usize, best as usize);
            i = best;
        }
        Ok(())
    }
}
pub unsafe fn heap_init_runs(s: &mut CSiftBlockSort, nruns: u32) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_HEAP_INIT_RUNS);
        let stride = s.stats.input_buffer as usize;
        let total =
            (nruns as usize).saturating_mul(size_of::<BsMergeRun>() + stride + size_of::<u32>());
        let raw = bsort_alloc_in_cx(s, total, true)?;
        s.mruns = raw.cast::<BsMergeRun>();
        s.nmruns = nruns;
        let hdr_peak = u64::from(nruns) + 1;
        if hdr_peak > s.stats.peak_headers {
            s.stats.peak_headers = hdr_peak;
        }
        let buf_base = s.mruns.add(nruns as usize).cast::<u8>();
        s.heap = buf_base.add((nruns as usize) * stride).cast::<u32>();
        s.heap_n = 0;
        s.heap_pop_pending = false;
        for i in 0..nruns {
            let mut run = BsRun::default();
            read_pod(s.tape.headers, &mut run)?;
            s.stats.read += size_of::<BsRun>() as u64;
            let r = &mut opt_slice_mut(s.mruns, s.nmruns as usize)[i as usize];
            r.run = run;
            r.buf_cap = s.stats.input_buffer as u32;
            r.buf = buf_base.add((i as usize) * stride);
            if mrun_advance(s, i as usize)? {
                opt_slice_mut(s.heap, nruns as usize)[s.heap_n as usize] = i;
                s.heap_n += 1;
            }
        }
        let mut i = s.heap_n / 2;
        while i > 0 {
            heap_sift_down(s, i - 1)?;
            i -= 1;
        }
        let _ = bsort_memory(s);
        Ok(())
    }
}
pub unsafe fn bsort_heap_free_runs(s: &mut CSiftBlockSort) {
    unsafe {
        for run in opt_slice(s.mruns, s.nmruns as usize) {
            let cur = run.cur_row;
            if !cur.is_null() {
                sift_apc_bsort_pfree(cur.cast());
            }
        }
        if !s.mruns.is_null() {
            sift_apc_bsort_pfree(s.mruns.cast());
        }
        s.mruns = ptr::null_mut();
        s.nmruns = 0;
    }
}
pub unsafe fn heap_next_row(
    s: &mut CSiftBlockSort,
) -> Result<Option<(*const u8, u32, u64)>, SiftError> {
    unsafe {
        if s.heap_pop_pending {
            let r = s.heap_top_run;
            s.heap_pop_pending = false;
            if mrun_advance(s, r as usize)? {
                heap_sift_down(s, 0)?;
            } else {
                s.heap_n -= 1;
                if s.heap_n > 0 {
                    let heap = opt_slice_mut(s.heap, s.nmruns as usize);
                    heap[0] = heap[s.heap_n as usize];
                    heap_sift_down(s, 0)?;
                }
            }
        }
        if s.heap_n == 0 {
            return Ok(None);
        }
        s.stats.merge_rows += 1;
        s.heap_top_run = *s.heap;
        s.heap_pop_pending = true;
        let r = &opt_slice(s.mruns, s.nmruns as usize)[s.heap_top_run as usize];
        Ok(Some((r.cur_row as *const u8, r.cur_len_flags, r.cur_k0)))
    }
}
unsafe fn merge_group(
    s: &mut CSiftBlockSort,
    dst: &mut BsTape,
    count: u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_MERGE_GROUP);
        start_run(s, dst);
        heap_init_runs(s, count)?;
        while s.bound < 0 || s.output.nrows < (s.bound as u64) {
            let Some((row, lf, k0)) = heap_next_row(s)? else {
                break;
            };
            check_interrupts()?;
            let mut out_run = s.output;
            write_run_record(s.is_tuple, dst, &mut out_run, lf, k0, row)?;
            s.output = out_run;
        }
        finish_run(s, dst)?;
        bsort_heap_free_runs(s);
        Ok(())
    }
}
unsafe fn bsort_materialize_random_file(s: &mut CSiftBlockSort) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_MATERIALIZE_RANDOM);
        let mut rf = ptr::null_mut();
        host_result!(sift_apc_bsort_buffile_create(s.cx, &mut rf))?;
        let mut prev_fn: c_int = 0;
        let (mut prev_off, mut count) = (0i64, 0u64);
        let res = (|| -> Result<(), SiftError> {
            while let Some((row, lf, _k0)) = heap_next_row(s)? {
                let len = lf & BSORT_LEN_MASK;
                if s.bound > 0 && count >= (s.bound as u64) {
                    break;
                }
                check_interrupts()?;
                let mut cur_fn: c_int = 0;
                let mut cur_off = 0i64;
                sift_apc_bsort_buffile_tell(rf, &mut cur_fn, &mut cur_off);
                let hdr = BsRandHdr {
                    prev_fileno: prev_fn,
                    len,
                    prev_offset: prev_off,
                };
                write_pod(rf, &hdr)?;
                if len > 0 {
                    host_result!(sift_host_buffile_write(rf, row, len as usize))?;
                }
                s.stats.written += (size_of::<BsRandHdr>() as u64) + u64::from(len);
                prev_fn = cur_fn;
                prev_off = cur_off;
                count += 1;
            }
            Ok(())
        })();
        if let Err(e) = res {
            sift_host_buffile_close(rf);
            return Err(e);
        }
        let _ = bsort_memory(s);
        bsort_heap_free_runs(s);
        bsort_tape_close(&mut s.tape);
        s.rand_file = rf;
        s.total_rows = count;
        s.rpos = BsRandPos::default();
        s.rmark = BsRandPos::default();
        Ok(())
    }
}
pub unsafe fn bsort_merge_runs(s: &mut CSiftBlockSort) -> Result<(), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_MERGE_RUNS);
        let used = bsort_memory(s);
        let plan = bsort_merge_plan(s.budget, used, s.row_bytes, size_of::<BsMergeRun>() as u64);
        s.stats.input_buffer = u64::from(plan.input_buffer);
        s.stats.fan = u64::from(plan.fan);
        let fan = plan.fan;
        tape_rewind(&s.tape)?;
        while s.tape.nruns > u64::from(fan) {
            let mut dst = tape_create(s.cx)?;
            let mut left = s.tape.nruns;
            while left > 0 {
                let count = left.min(u64::from(fan)) as u32;
                if let Err(e) = merge_group(s, &mut dst, count) {
                    bsort_tape_close(&mut dst);
                    return Err(e);
                }
                left -= u64::from(count);
            }
            tape_rewind(&dst)?;
            bsort_tape_close(&mut s.tape);
            s.tape = dst;
        }
        heap_init_runs(s, s.tape.nruns as u32)?;
        if s.random_access {
            bsort_materialize_random_file(s)?;
        }
        Ok(())
    }
}
