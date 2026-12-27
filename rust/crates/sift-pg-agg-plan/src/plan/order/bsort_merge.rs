//! External run tapes, bounded-memory k-way min-heap merge, random-access
//! materialized file, and cursor operations for `SiftBlockSort`, replacing
//! `src/agg/order/bsort_merge.c` (655 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::sort_layout::{
    BSORT_INIT_ARENA, BSORT_K0_NULL_FLAG, BSORT_LEN_MASK, bsort_merge_plan,
    bsort_should_prune_bound, maxalign,
};

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write, sift_host_check_interrupts,
};

use super::bsort::{
    BSORT_PHASE_FINISH_RUN, BSORT_PHASE_HEAP_INIT_RUNS, BSORT_PHASE_MATERIALIZE_RANDOM,
    BSORT_PHASE_MERGE_GROUP, BSORT_PHASE_MERGE_RUNS, BSORT_PHASE_ROW_BUFFER,
    BSORT_PHASE_SPILL_CURRENT_RUN, BSORT_PHASE_WRITE_RUN_RECORD, BsMergeRun, BsRandHdr, BsRandPos,
    BsRun, BsTape, CSiftBlockSort, bsort_alloc_in_cx, bsort_compare_rows, bsort_fits, bsort_memory,
    sift_apc_bsort_buffile_create, sift_apc_bsort_buffile_tell, sift_apc_bsort_pfree,
    sift_apc_bsort_phase_visit,
};
use super::bsort_sort::bsort_sort_in_memory;
use crate::hooks::check_status;

use crate::plan::consts::SEEK_SET;

unsafe fn tape_create(cx: *mut c_void, err: *mut SiftErrBuf) -> Result<BsTape, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut data = ptr::null_mut();
        let mut headers = ptr::null_mut();
        check_status(sift_apc_bsort_buffile_create(cx, &mut data, err))?;
        let st2 = sift_apc_bsort_buffile_create(cx, &mut headers, err);
        if st2 != SiftStatus::Ok {
            sift_host_buffile_close(data);
            return Err(st2);
        }
        Ok(BsTape {
            data,
            headers,
            nruns: 0,
        })
    }
}

pub unsafe fn bsort_tape_close(tape: &mut BsTape) {
    if !tape.data.is_null() {
        // SAFETY: valid BufFile handle.
        unsafe { sift_host_buffile_close(tape.data) };
    }
    if !tape.headers.is_null() {
        // SAFETY: valid BufFile handle.
        unsafe { sift_host_buffile_close(tape.headers) };
    }
    tape.data = ptr::null_mut();
    tape.headers = ptr::null_mut();
}

pub unsafe fn tape_rewind(tape: &BsTape, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: rewinds header file via `SIFT_HOST_TRY`.
    check_status(unsafe { sift_host_buffile_seek(tape.headers, 0, 0, SEEK_SET, err) })?;
    Ok(())
}

fn start_run(s: &mut CSiftBlockSort, tape: &BsTape) {
    s.output = BsRun::default();
    // SAFETY: reads current tape data cursor.
    unsafe { sift_apc_bsort_buffile_tell(tape.data, &mut s.output.fileno, &mut s.output.offset) };
}

pub unsafe fn read_pod<T>(
    file: *mut sift_abi::HostBufFile,
    out: &mut T,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: reads `size_of::<T>()` bytes into `out`.
    let st = unsafe {
        sift_host_buffile_read_exact(
            file,
            ptr::addr_of_mut!(*out).cast::<u8>(),
            size_of::<T>(),
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(st)
    }
}

unsafe fn write_pod<T>(
    file: *mut sift_abi::HostBufFile,
    val: &T,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: writes `size_of::<T>()` bytes from `val`.
    let st = unsafe {
        sift_host_buffile_write(file, ptr::addr_of!(*val).cast::<u8>(), size_of::<T>(), err)
    };
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(st)
    }
}

unsafe fn finish_run(
    s: &mut CSiftBlockSort,
    tape: &mut BsTape,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_FINISH_RUN) };
    let run = s.output;
    // SAFETY: writes `BsRun` header bytes to tape headers file.
    unsafe { write_pod(tape.headers, &run, err) }?;
    tape.nruns += 1;
    s.stats.written += (size_of::<BsRun>() as u64) + run.bytes;
    s.spilled_bytes += run.bytes;
    Ok(())
}

unsafe fn write_run_record(
    is_tuple: bool,
    tape: &mut BsTape,
    run: &mut BsRun,
    len_flags: u32,
    k0: u64,
    data: *const u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_WRITE_RUN_RECORD);
        let len = len_flags & BSORT_LEN_MASK;
        if !is_tuple && k0 == 0 && (len_flags & BSORT_K0_NULL_FLAG) == 0 && len < 128 {
            let tag = len as u8;
            check_status(sift_host_buffile_write(tape.data, &tag, 1, err))?;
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
            check_status(sift_host_buffile_write(tape.data, hdr.as_ptr(), hlen, err))?;
            run.bytes += (hlen as u64) + u64::from(len);
        }
        if len > 0 {
            check_status(sift_host_buffile_write(tape.data, data, len as usize, err))?;
        }
        run.nrows += 1;
        Ok(())
    }
}

pub unsafe fn bsort_spill_current_run(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_SPILL_CURRENT_RUN);
        bsort_sort_in_memory(s, err)?;
        let emit_n = if s.bound > 0 {
            s.nrows.min(s.bound as u64)
        } else {
            s.nrows
        };
        if s.tape.data.is_null() {
            s.tape = tape_create(s.cx, err)?;
        }
        let mut tape = s.tape;
        start_run(s, &tape);
        let mut out_run = s.output;
        for &e in sift_pg_base::guard::opt_slice(s.entries, emit_n.max(0) as usize) {
            write_run_record(
                s.is_tuple,
                &mut tape,
                &mut out_run,
                e.len_flags,
                e.k0,
                s.arena.add(e.off as usize),
                err,
            )?;
        }
        s.output = out_run;
        finish_run(s, &mut tape, err)?;
        s.tape = tape;
        let _ = bsort_memory(s);
        s.nrows = 0;
        s.arena_used = 0;
        Ok(())
    }
}

pub unsafe fn bsort_try_prune_bound(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !bsort_should_prune_bound(s.bound, s.tape.nruns, s.nrows) {
            return Ok(false);
        }
        bsort_sort_in_memory(s, err)?;
        let keep = s.bound as u64;
        let mut need = 0u64;
        for &e in sift_pg_base::guard::opt_slice(s.entries, keep.max(0) as usize) {
            need += maxalign(u64::from(e.len_flags & BSORT_LEN_MASK));
        }
        let new_cap = need.max(BSORT_INIT_ARENA);
        if !bsort_fits(s, new_cap) {
            return Ok(false);
        }
        let new_arena = bsort_alloc_in_cx(s, new_cap as usize, false, err)?;
        let mut off = 0u64;
        for i in 0..keep {
            let e = &mut *s.entries.add(i as usize);
            let len = e.len_flags & BSORT_LEN_MASK;
            if len > 0 {
                ptr::copy_nonoverlapping(
                    s.arena.add(e.off as usize),
                    new_arena.add(off as usize),
                    len as usize,
                );
            }
            e.off = off;
            off += maxalign(u64::from(len));
        }
        sift_apc_bsort_pfree(s.arena.cast::<c_void>());
        s.arena = new_arena;
        s.arena_cap = new_cap;
        s.arena_used = off;
        s.nrows = keep;
        Ok(true)
    }
}

unsafe fn mrun_fill(
    s: &mut CSiftBlockSort,
    idx: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `idx < s.nmruns`.
    let r = unsafe { &mut *s.mruns.add(idx) };
    let want = u64::from(r.buf_cap).min(r.run.bytes) as u32;
    r.buf_pos = 0;
    if want == 0 {
        r.buf_len = 0;
        return Ok(());
    }
    // SAFETY: seeks to run's current offset.
    check_status(unsafe {
        sift_host_buffile_seek(s.tape.data, r.run.fileno, r.run.offset, SEEK_SET, err)
    })?;
    // SAFETY: reads `want` bytes into `r.buf`.
    check_status(unsafe { sift_host_buffile_read_exact(s.tape.data, r.buf, want as usize, err) })?;
    // SAFETY: updates run cursor.
    unsafe { sift_apc_bsort_buffile_tell(s.tape.data, &mut r.run.fileno, &mut r.run.offset) };
    r.run.bytes -= u64::from(want);
    s.stats.read += u64::from(want);
    r.buf_len = want;
    Ok(())
}

unsafe fn mrun_read_bytes(
    s: &mut CSiftBlockSort,
    idx: usize,
    mut dst: *mut u8,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        while n > 0 {
            let avail = {
                let r = &*s.mruns.add(idx);
                r.buf_len - r.buf_pos
            };
            let avail = if avail == 0 {
                mrun_fill(s, idx, err)?;
                let a2 = {
                    let r = &*s.mruns.add(idx);
                    r.buf_len - r.buf_pos
                };
                if a2 == 0 {
                    if let Some(eb) = err.as_mut() {
                        eb.set(
                            SiftStatus::ErrCorruptData,
                            "unexpected EOF in external block sort run",
                            "",
                            "",
                        );
                    }
                    return Err(SiftStatus::ErrCorruptData);
                }
                a2
            } else {
                avail
            };
            let take = n.min(avail);
            {
                let r = &mut *s.mruns.add(idx);
                ptr::copy_nonoverlapping(r.buf.add(r.buf_pos as usize), dst, take as usize);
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
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_ROW_BUFFER);
        if len > *cap {
            let next = bsort_alloc_in_cx(s, len as usize, false, err)?;
            if !buf.is_null() {
                sift_apc_bsort_pfree(buf.cast::<c_void>());
            }
            *cap = len;
            return Ok(next);
        }
        Ok(buf)
    }
}

unsafe fn mrun_advance(
    s: &mut CSiftBlockSort,
    idx: usize,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let has_row = {
            let r = &mut *s.mruns.add(idx);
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
            mrun_read_bytes(s, idx, &mut tag, 1, err)?;
            if (tag & 0x80) == 0 {
                (u32::from(tag), 0u64)
            } else {
                let mut lf_b = [0u8; 4];
                let mut k0_b = [0u8; 8];
                mrun_read_bytes(s, idx, lf_b.as_mut_ptr(), 4, err)?;
                mrun_read_bytes(s, idx, k0_b.as_mut_ptr(), 8, err)?;
                (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
            }
        } else {
            let mut lf_b = [0u8; 4];
            let mut k0_b = [0u8; 8];
            mrun_read_bytes(s, idx, lf_b.as_mut_ptr(), 4, err)?;
            mrun_read_bytes(s, idx, k0_b.as_mut_ptr(), 8, err)?;
            (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
        };
        let len = lf & BSORT_LEN_MASK;
        let (old_buf, mut cur_cap) = {
            let r = &*s.mruns.add(idx);
            (r.cur_row, r.cur_cap)
        };
        let cur_row = row_buffer(s, old_buf, &mut cur_cap, len, err)?;
        {
            let r = &mut *s.mruns.add(idx);
            r.cur_len_flags = lf;
            r.cur_k0 = k0;
            r.cur_row = cur_row;
            r.cur_cap = cur_cap;
        }
        if len > 0 {
            mrun_read_bytes(s, idx, cur_row, len, err)?;
        }
        Ok(true)
    }
}

unsafe fn mrun_cmp(
    s: &mut CSiftBlockSort,
    ia: u32,
    ib: u32,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    // SAFETY: `ia` and `ib` are valid merge run indices.
    let (ar, alf, ak0, br, blf, bk0) = unsafe {
        let a = &*s.mruns.add(ia as usize);
        let b = &*s.mruns.add(ib as usize);
        (
            a.cur_row as *const u8,
            a.cur_len_flags,
            a.cur_k0,
            b.cur_row as *const u8,
            b.cur_len_flags,
            b.cur_k0,
        )
    };
    // SAFETY: compares active head rows of runs `ia` and `ib`.
    let c = unsafe { bsort_compare_rows(s, ar, alf, ak0, br, blf, bk0, err) }?;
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

unsafe fn heap_sift_down(
    s: &mut CSiftBlockSort,
    mut i: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        while 2 * i + 1 < s.heap_n {
            let l = 2 * i + 1;
            let r = l + 1;
            let mut best = l;
            if r < s.heap_n {
                let (hr, hl) = (*s.heap.add(r as usize), *s.heap.add(l as usize));
                if mrun_cmp(s, hr, hl, err)? < 0 {
                    best = r;
                }
            }
            let (hi_val, hb_val) = (*s.heap.add(i as usize), *s.heap.add(best as usize));
            if mrun_cmp(s, hi_val, hb_val, err)? <= 0 {
                break;
            }

            *s.heap.add(i as usize) = hb_val;
            *s.heap.add(best as usize) = hi_val;

            i = best;
        }
        Ok(())
    }
}

pub unsafe fn heap_init_runs(
    s: &mut CSiftBlockSort,
    nruns: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_HEAP_INIT_RUNS);
        let stride = s.stats.input_buffer as usize;
        let total =
            (nruns as usize).saturating_mul(size_of::<BsMergeRun>() + stride + size_of::<u32>());
        let raw = bsort_alloc_in_cx(s, total, true, err)?;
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
            check_status(sift_host_buffile_read_exact(
                s.tape.headers,
                ptr::addr_of_mut!(run).cast::<u8>(),
                size_of::<BsRun>(),
                err,
            ))?;
            s.stats.read += size_of::<BsRun>() as u64;

            let r = &mut *s.mruns.add(i as usize);
            r.run = run;
            r.buf_cap = s.stats.input_buffer as u32;
            r.buf = buf_base.add((i as usize) * stride);

            if mrun_advance(s, i as usize, err)? {
                *s.heap.add(s.heap_n as usize) = i;
                s.heap_n += 1;
            }
        }
        let mut i = s.heap_n / 2;
        while i > 0 {
            heap_sift_down(s, i - 1, err)?;
            i -= 1;
        }
        let _ = bsort_memory(s);
        Ok(())
    }
}

pub unsafe fn bsort_heap_free_runs(s: &mut CSiftBlockSort) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        for i in 0..s.nmruns {
            let cur = (*s.mruns.add(i as usize)).cur_row;
            if !cur.is_null() {
                sift_apc_bsort_pfree(cur.cast::<c_void>());
            }
        }
        if !s.mruns.is_null() {
            sift_apc_bsort_pfree(s.mruns.cast::<c_void>());
        }
        s.mruns = ptr::null_mut();
        s.nmruns = 0;
    }
}

pub unsafe fn heap_next_row(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<Option<(*const u8, u32, u64)>, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.heap_pop_pending {
            let r = s.heap_top_run;
            s.heap_pop_pending = false;
            if mrun_advance(s, r as usize, err)? {
                heap_sift_down(s, 0, err)?;
            } else {
                s.heap_n -= 1;
                if s.heap_n > 0 {
                    *s.heap = *s.heap.add(s.heap_n as usize);
                    heap_sift_down(s, 0, err)?;
                }
            }
        }
        if s.heap_n == 0 {
            return Ok(None);
        }
        s.stats.merge_rows += 1;
        s.heap_top_run = *s.heap;
        s.heap_pop_pending = true;
        let r = &*s.mruns.add(s.heap_top_run as usize);
        Ok(Some((r.cur_row as *const u8, r.cur_len_flags, r.cur_k0)))
    }
}

unsafe fn merge_group(
    s: &mut CSiftBlockSort,
    dst: &mut BsTape,
    count: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_MERGE_GROUP);
        start_run(s, dst);
        heap_init_runs(s, count, err)?;
        while s.bound < 0 || s.output.nrows < (s.bound as u64) {
            let Some((row, lf, k0)) = heap_next_row(s, err)? else {
                break;
            };
            check_status(sift_host_check_interrupts(err))?;
            let mut out_run = s.output;
            write_run_record(s.is_tuple, dst, &mut out_run, lf, k0, row, err)?;
            s.output = out_run;
        }
        finish_run(s, dst, err)?;
        bsort_heap_free_runs(s);
        Ok(())
    }
}

unsafe fn bsort_materialize_random_file(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_MATERIALIZE_RANDOM);
        let mut rf = ptr::null_mut();
        check_status(sift_apc_bsort_buffile_create(s.cx, &mut rf, err))?;
        let mut prev_fn: c_int = 0;
        let mut prev_off: i64 = 0;
        let mut count = 0u64;
        while let Some((row, lf, _k0)) = heap_next_row(s, err)? {
            let len = lf & BSORT_LEN_MASK;
            if s.bound > 0 && count >= (s.bound as u64) {
                break;
            }
            let ist = sift_host_check_interrupts(err);
            if ist != SiftStatus::Ok {
                sift_host_buffile_close(rf);
                return Err(ist);
            }
            let mut cur_fn: c_int = 0;
            let mut cur_off: i64 = 0;
            sift_apc_bsort_buffile_tell(rf, &mut cur_fn, &mut cur_off);
            let hdr = BsRandHdr {
                prev_fileno: prev_fn,
                len,
                prev_offset: prev_off,
            };
            let w1 = sift_host_buffile_write(
                rf,
                ptr::addr_of!(hdr).cast::<u8>(),
                size_of::<BsRandHdr>(),
                err,
            );
            if w1 != SiftStatus::Ok {
                sift_host_buffile_close(rf);
                return Err(w1);
            }
            if len > 0 {
                let w2 = sift_host_buffile_write(rf, row, len as usize, err);
                if w2 != SiftStatus::Ok {
                    sift_host_buffile_close(rf);
                    return Err(w2);
                }
            }
            s.stats.written += (size_of::<BsRandHdr>() as u64) + u64::from(len);
            prev_fn = cur_fn;
            prev_off = cur_off;
            count += 1;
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

pub unsafe fn bsort_merge_runs(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_MERGE_RUNS);
        let used = bsort_memory(s);
        let plan = bsort_merge_plan(s.budget, used, s.row_bytes, size_of::<BsMergeRun>() as u64);
        s.stats.input_buffer = u64::from(plan.input_buffer);
        s.stats.fan = u64::from(plan.fan);
        let fan = plan.fan;
        tape_rewind(&s.tape, err)?;
        while s.tape.nruns > u64::from(fan) {
            let mut dst = tape_create(s.cx, err)?;
            let mut left = s.tape.nruns;
            while left > 0 {
                let count = left.min(u64::from(fan)) as u32;
                if let Err(st) = merge_group(s, &mut dst, count, err) {
                    bsort_tape_close(&mut dst);
                    return Err(st);
                }
                left -= u64::from(count);
            }
            tape_rewind(&dst, err)?;
            bsort_tape_close(&mut s.tape);
            s.tape = dst;
        }
        heap_init_runs(s, s.tape.nruns as u32, err)?;
        if s.random_access {
            bsort_materialize_random_file(s, err)?;
        }
        Ok(())
    }
}
