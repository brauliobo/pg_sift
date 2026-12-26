//! External run tapes, bounded-memory k-way min-heap merge, random-access
//! materialized file, and cursor operations for `SiftBlockSort`, replacing
//! `src/agg/order/bsort_merge.c` (655 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_planner::r3_order::{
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
use crate::r3_f1_ws_ffi::scan::check_status;

use crate::agg::plan::consts::SEEK_SET;

unsafe fn tape_create(cx: *mut c_void, err: *mut SiftErrBuf) -> Result<BsTape, SiftStatus> {
    let mut data: *mut HostBufFile = ptr::null_mut();
    let mut headers: *mut HostBufFile = ptr::null_mut();
    // SAFETY: creates temp BufFile in `cx` via `SIFT_HOST_TRY`.
    check_status(unsafe { sift_apc_bsort_buffile_create(cx, &mut data, err) })?;
    // SAFETY: creates temp BufFile in `cx` via `SIFT_HOST_TRY`.
    let st2 = unsafe { sift_apc_bsort_buffile_create(cx, &mut headers, err) };
    if st2 != SiftStatus::Ok {
        // SAFETY: closes data file on error.
        unsafe { sift_host_buffile_close(data) };
        return Err(st2);
    }
    Ok(BsTape {
        data,
        headers,
        nruns: 0,
    })
}

pub(crate) unsafe fn bsort_tape_close(tape: &mut BsTape) {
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

pub(crate) unsafe fn tape_rewind(tape: &BsTape, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: rewinds header file via `SIFT_HOST_TRY`.
    check_status(unsafe { sift_host_buffile_seek(tape.headers, 0, 0, SEEK_SET, err) })?;
    Ok(())
}

unsafe fn start_run(s: &mut CSiftBlockSort, tape: &BsTape) {
    s.output = BsRun::default();
    // SAFETY: reads current tape data cursor.
    unsafe { sift_apc_bsort_buffile_tell(tape.data, &mut s.output.fileno, &mut s.output.offset) };
}

pub(crate) unsafe fn read_pod<T>(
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
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_WRITE_RUN_RECORD) };
    let len = len_flags & BSORT_LEN_MASK;
    if !is_tuple && k0 == 0 && (len_flags & BSORT_K0_NULL_FLAG) == 0 && len < 128 {
        let tag = len as u8;
        // SAFETY: writes 1-byte compact tag.
        check_status(unsafe { sift_host_buffile_write(tape.data, &tag, 1, err) })?;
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
        // SAFETY: writes record header.
        check_status(unsafe { sift_host_buffile_write(tape.data, hdr.as_ptr(), hlen, err) })?;
        run.bytes += (hlen as u64) + u64::from(len);
    }
    if len > 0 {
        // SAFETY: writes record payload bytes.
        check_status(unsafe { sift_host_buffile_write(tape.data, data, len as usize, err) })?;
    }
    run.nrows += 1;
    Ok(())
}

pub(crate) unsafe fn bsort_spill_current_run(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_SPILL_CURRENT_RUN) };
    // SAFETY: sorts current in-memory run before writing.
    unsafe { bsort_sort_in_memory(s, err) }?;
    let emit_n = if s.bound > 0 {
        s.nrows.min(s.bound as u64)
    } else {
        s.nrows
    };
    if s.tape.data.is_null() {
        // SAFETY: creates primary spill tape in `s.cx`.
        s.tape = unsafe { tape_create(s.cx, err) }?;
    }
    let mut tape = s.tape;
    // SAFETY: initializes output run position.
    unsafe { start_run(s, &tape) };
    let mut out_run = s.output;
    for i in 0..emit_n {
        // SAFETY: `i < emit_n <= s.nrows`.
        let e = unsafe { *s.entries.add(i as usize) };
        // SAFETY: writes sorted row to spill tape.
        unsafe {
            write_run_record(
                s.is_tuple,
                &mut tape,
                &mut out_run,
                e.len_flags,
                e.k0,
                s.arena.add(e.off as usize),
                err,
            )
        }?;
    }
    s.output = out_run;
    // SAFETY: writes run header to tape directory.
    unsafe { finish_run(s, &mut tape, err) }?;
    s.tape = tape;
    // SAFETY: updates peak memory.
    let _ = unsafe { bsort_memory(s) };
    s.nrows = 0;
    s.arena_used = 0;
    Ok(())
}

pub(crate) unsafe fn bsort_try_prune_bound(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !bsort_should_prune_bound(s.bound, s.tape.nruns, s.nrows) {
        return Ok(false);
    }
    // SAFETY: sorts in memory to identify top `bound` rows.
    unsafe { bsort_sort_in_memory(s, err) }?;
    let keep = s.bound as u64;
    let mut need = 0u64;
    for i in 0..keep {
        // SAFETY: `i < keep < s.nrows`.
        let e = unsafe { *s.entries.add(i as usize) };
        need += maxalign(u64::from(e.len_flags & BSORT_LEN_MASK));
    }
    let new_cap = need.max(BSORT_INIT_ARENA);
    // SAFETY: checks whether compacted arena fits alongside old arena.
    if !unsafe { bsort_fits(s, new_cap) } {
        return Ok(false);
    }
    // SAFETY: allocates compacted arena in `s.cx`.
    let new_arena = unsafe { bsort_alloc_in_cx(s, new_cap as usize, false, err) }?;
    let mut off = 0u64;
    for i in 0..keep {
        // SAFETY: `i < keep`.
        let e = unsafe { &mut *s.entries.add(i as usize) };
        let len = e.len_flags & BSORT_LEN_MASK;
        if len > 0 {
            // SAFETY: copies surviving row payload into compacted arena.
            unsafe {
                ptr::copy_nonoverlapping(
                    s.arena.add(e.off as usize),
                    new_arena.add(off as usize),
                    len as usize,
                );
            }
        }
        e.off = off;
        off += maxalign(u64::from(len));
    }
    // SAFETY: frees old arena.
    unsafe { sift_apc_bsort_pfree(s.arena.cast::<c_void>()) };
    s.arena = new_arena;
    s.arena_cap = new_cap;
    s.arena_used = off;
    s.nrows = keep;
    Ok(true)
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
    while n > 0 {
        // SAFETY: `idx < s.nmruns`.
        let avail = unsafe {
            let r = &*s.mruns.add(idx);
            r.buf_len - r.buf_pos
        };
        let avail = if avail == 0 {
            // SAFETY: refills buffer from tape.
            unsafe { mrun_fill(s, idx, err) }?;
            // SAFETY: `idx < s.nmruns`.
            let a2 = unsafe {
                let r = &*s.mruns.add(idx);
                r.buf_len - r.buf_pos
            };
            if a2 == 0 {
                // SAFETY: `err` is valid or null.
                if let Some(eb) = unsafe { err.as_mut() } {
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
        // SAFETY: copies `take` bytes from buffered run.
        unsafe {
            let r = &mut *s.mruns.add(idx);
            ptr::copy_nonoverlapping(r.buf.add(r.buf_pos as usize), dst, take as usize);
            r.buf_pos += take;
            dst = dst.add(take as usize);
        }
        n -= take;
    }
    Ok(())
}

pub(crate) unsafe fn row_buffer(
    s: &mut CSiftBlockSort,
    buf: *mut u8,
    cap: &mut u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_ROW_BUFFER) };
    if len > *cap {
        // SAFETY: allocates larger row buffer in `s.cx`.
        let next = unsafe { bsort_alloc_in_cx(s, len as usize, false, err) }?;
        if !buf.is_null() {
            // SAFETY: frees old row buffer.
            unsafe { sift_apc_bsort_pfree(buf.cast::<c_void>()) };
        }
        *cap = len;
        return Ok(next);
    }
    Ok(buf)
}

unsafe fn mrun_advance(
    s: &mut CSiftBlockSort,
    idx: usize,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `idx < s.nmruns`.
    let has_row = unsafe {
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
        // SAFETY: reads 1-byte tag.
        unsafe { mrun_read_bytes(s, idx, &mut tag, 1, err) }?;
        if (tag & 0x80) == 0 {
            (u32::from(tag), 0u64)
        } else {
            let mut lf_b = [0u8; 4];
            let mut k0_b = [0u8; 8];
            // SAFETY: reads len_flags and k0.
            unsafe { mrun_read_bytes(s, idx, lf_b.as_mut_ptr(), 4, err) }?;
            // SAFETY: reads k0.
            unsafe { mrun_read_bytes(s, idx, k0_b.as_mut_ptr(), 8, err) }?;
            (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
        }
    } else {
        let mut lf_b = [0u8; 4];
        let mut k0_b = [0u8; 8];
        // SAFETY: reads len_flags.
        unsafe { mrun_read_bytes(s, idx, lf_b.as_mut_ptr(), 4, err) }?;
        // SAFETY: reads k0.
        unsafe { mrun_read_bytes(s, idx, k0_b.as_mut_ptr(), 8, err) }?;
        (u32::from_ne_bytes(lf_b), u64::from_ne_bytes(k0_b))
    };
    let len = lf & BSORT_LEN_MASK;
    // SAFETY: reads current row buffer metadata.
    let (old_buf, mut cur_cap) = unsafe {
        let r = &*s.mruns.add(idx);
        (r.cur_row, r.cur_cap)
    };
    // SAFETY: ensures row buffer holds `len` bytes.
    let cur_row = unsafe { row_buffer(s, old_buf, &mut cur_cap, len, err) }?;
    // SAFETY: updates run's current record fields.
    unsafe {
        let r = &mut *s.mruns.add(idx);
        r.cur_len_flags = lf;
        r.cur_k0 = k0;
        r.cur_row = cur_row;
        r.cur_cap = cur_cap;
    }
    if len > 0 {
        // SAFETY: reads payload bytes into `cur_row`.
        unsafe { mrun_read_bytes(s, idx, cur_row, len, err) }?;
    }
    Ok(true)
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
    while 2 * i + 1 < s.heap_n {
        let l = 2 * i + 1;
        let r = l + 1;
        let mut best = l;
        if r < s.heap_n {
            // SAFETY: `r < s.heap_n` and `l < s.heap_n`.
            let hr = unsafe { *s.heap.add(r as usize) };
            // SAFETY: reads left child.
            let hl = unsafe { *s.heap.add(l as usize) };
            // SAFETY: compares children.
            if unsafe { mrun_cmp(s, hr, hl, err) }? < 0 {
                best = r;
            }
        }
        // SAFETY: reads parent and best child.
        let hi_val = unsafe { *s.heap.add(i as usize) };
        // SAFETY: reads best child.
        let hb_val = unsafe { *s.heap.add(best as usize) };
        // SAFETY: compares parent against best child.
        if unsafe { mrun_cmp(s, hi_val, hb_val, err) }? <= 0 {
            break;
        }
        // SAFETY: swaps heap entries.
        unsafe {
            *s.heap.add(i as usize) = hb_val;
            *s.heap.add(best as usize) = hi_val;
        }
        i = best;
    }
    Ok(())
}

pub(crate) unsafe fn heap_init_runs(
    s: &mut CSiftBlockSort,
    nruns: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_HEAP_INIT_RUNS) };
    let stride = s.stats.input_buffer as usize;
    let total =
        (nruns as usize).saturating_mul(size_of::<BsMergeRun>() + stride + size_of::<u32>());
    // SAFETY: allocates contiguous merge-run + read-buffer + heap block.
    let raw = unsafe { bsort_alloc_in_cx(s, total, true, err) }?;
    s.mruns = raw.cast::<BsMergeRun>();
    s.nmruns = nruns;
    let hdr_peak = u64::from(nruns) + 1;
    if hdr_peak > s.stats.peak_headers {
        s.stats.peak_headers = hdr_peak;
    }
    // SAFETY: slices buffer and heap regions inside `raw`.
    let buf_base = unsafe { s.mruns.add(nruns as usize).cast::<u8>() };
    // SAFETY: heap starts after `nruns * stride` bytes.
    s.heap = unsafe { buf_base.add((nruns as usize) * stride).cast::<u32>() };
    s.heap_n = 0;
    s.heap_pop_pending = false;
    for i in 0..nruns {
        let mut run = BsRun::default();
        // SAFETY: reads `BsRun` from headers BufFile.
        check_status(unsafe {
            sift_host_buffile_read_exact(
                s.tape.headers,
                ptr::addr_of_mut!(run).cast::<u8>(),
                size_of::<BsRun>(),
                err,
            )
        })?;
        s.stats.read += size_of::<BsRun>() as u64;
        // SAFETY: initializes `mruns[i]`.
        unsafe {
            let r = &mut *s.mruns.add(i as usize);
            r.run = run;
            r.buf_cap = s.stats.input_buffer as u32;
            r.buf = buf_base.add((i as usize) * stride);
        }
        // SAFETY: primes run's first record.
        if unsafe { mrun_advance(s, i as usize, err) }? {
            // SAFETY: pushes active run index to heap.
            unsafe { *s.heap.add(s.heap_n as usize) = i };
            s.heap_n += 1;
        }
    }
    let mut i = s.heap_n / 2;
    while i > 0 {
        // SAFETY: heapifies active runs.
        unsafe { heap_sift_down(s, i - 1, err) }?;
        i -= 1;
    }
    // SAFETY: updates peak memory.
    let _ = unsafe { bsort_memory(s) };
    Ok(())
}

pub(crate) unsafe fn bsort_heap_free_runs(s: &mut CSiftBlockSort) {
    for i in 0..s.nmruns {
        // SAFETY: `i < s.nmruns`.
        let cur = unsafe { (*s.mruns.add(i as usize)).cur_row };
        if !cur.is_null() {
            // SAFETY: frees per-run row buffer.
            unsafe { sift_apc_bsort_pfree(cur.cast::<c_void>()) };
        }
    }
    if !s.mruns.is_null() {
        // SAFETY: frees contiguous merge block.
        unsafe { sift_apc_bsort_pfree(s.mruns.cast::<c_void>()) };
    }
    s.mruns = ptr::null_mut();
    s.nmruns = 0;
}

pub(crate) unsafe fn heap_next_row(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<Option<(*const u8, u32, u64)>, SiftStatus> {
    if s.heap_pop_pending {
        let r = s.heap_top_run;
        s.heap_pop_pending = false;
        // SAFETY: advances previous winner run.
        if unsafe { mrun_advance(s, r as usize, err) }? {
            // SAFETY: restores heap from root.
            unsafe { heap_sift_down(s, 0, err) }?;
        } else {
            s.heap_n -= 1;
            if s.heap_n > 0 {
                // SAFETY: moves last leaf to root and sifts down.
                unsafe { *s.heap = *s.heap.add(s.heap_n as usize) };
                // SAFETY: restores heap.
                unsafe { heap_sift_down(s, 0, err) }?;
            }
        }
    }
    if s.heap_n == 0 {
        return Ok(None);
    }
    s.stats.merge_rows += 1;
    // SAFETY: `s.heap_n > 0`.
    s.heap_top_run = unsafe { *s.heap };
    s.heap_pop_pending = true;
    // SAFETY: `s.heap_top_run < s.nmruns`.
    let r = unsafe { &*s.mruns.add(s.heap_top_run as usize) };
    Ok(Some((r.cur_row as *const u8, r.cur_len_flags, r.cur_k0)))
}

unsafe fn merge_group(
    s: &mut CSiftBlockSort,
    dst: &mut BsTape,
    count: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_MERGE_GROUP) };
    // SAFETY: starts output run on `dst`.
    unsafe { start_run(s, dst) };
    // SAFETY: loads `count` runs into min-heap.
    unsafe { heap_init_runs(s, count, err) }?;
    while s.bound < 0 || s.output.nrows < (s.bound as u64) {
        // SAFETY: pulls next merged row.
        let Some((row, lf, k0)) = unsafe { heap_next_row(s, err) }? else {
            break;
        };
        // SAFETY: checks interrupts.
        check_status(unsafe { sift_host_check_interrupts(err) })?;
        let mut out_run = s.output;
        // SAFETY: writes merged row to `dst`.
        unsafe { write_run_record(s.is_tuple, dst, &mut out_run, lf, k0, row, err) }?;
        s.output = out_run;
    }
    // SAFETY: finishes run header on `dst`.
    unsafe { finish_run(s, dst, err) }?;
    // SAFETY: frees heap structures.
    unsafe { bsort_heap_free_runs(s) };
    Ok(())
}

unsafe fn bsort_materialize_random_file(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_MATERIALIZE_RANDOM) };
    let mut rf: *mut HostBufFile = ptr::null_mut();
    // SAFETY: creates random-access temp BufFile.
    check_status(unsafe { sift_apc_bsort_buffile_create(s.cx, &mut rf, err) })?;
    let mut prev_fn: c_int = 0;
    let mut prev_off: i64 = 0;
    let mut count = 0u64;
    while let Some((row, lf, _k0)) =
        // SAFETY: reads next merged row.
        unsafe { heap_next_row(s, err) }?
    {
        let len = lf & BSORT_LEN_MASK;
        if s.bound > 0 && count >= (s.bound as u64) {
            break;
        }
        // SAFETY: checks interrupts.
        let ist = unsafe { sift_host_check_interrupts(err) };
        if ist != SiftStatus::Ok {
            // SAFETY: closes temp file on error.
            unsafe { sift_host_buffile_close(rf) };
            return Err(ist);
        }
        let mut cur_fn: c_int = 0;
        let mut cur_off: i64 = 0;
        // SAFETY: reads current file position.
        unsafe { sift_apc_bsort_buffile_tell(rf, &mut cur_fn, &mut cur_off) };
        let hdr = BsRandHdr {
            prev_fileno: prev_fn,
            len,
            prev_offset: prev_off,
        };
        // SAFETY: writes random-access record header.
        let w1 = unsafe {
            sift_host_buffile_write(
                rf,
                ptr::addr_of!(hdr).cast::<u8>(),
                size_of::<BsRandHdr>(),
                err,
            )
        };
        if w1 != SiftStatus::Ok {
            // SAFETY: closes temp file on error.
            unsafe { sift_host_buffile_close(rf) };
            return Err(w1);
        }
        if len > 0 {
            // SAFETY: writes record payload bytes.
            let w2 = unsafe { sift_host_buffile_write(rf, row, len as usize, err) };
            if w2 != SiftStatus::Ok {
                // SAFETY: closes temp file on error.
                unsafe { sift_host_buffile_close(rf) };
                return Err(w2);
            }
        }
        s.stats.written += (size_of::<BsRandHdr>() as u64) + u64::from(len);
        prev_fn = cur_fn;
        prev_off = cur_off;
        count += 1;
    }
    // SAFETY: updates peak memory and releases merge tape.
    let _ = unsafe { bsort_memory(s) };
    // SAFETY: frees heap runs.
    unsafe { bsort_heap_free_runs(s) };
    // SAFETY: closes spill tape.
    unsafe { bsort_tape_close(&mut s.tape) };
    s.rand_file = rf;
    s.total_rows = count;
    s.rpos = BsRandPos::default();
    s.rmark = BsRandPos::default();
    Ok(())
}

pub(crate) unsafe fn bsort_merge_runs(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_MERGE_RUNS) };
    // SAFETY: reads current memory usage.
    let used = unsafe { bsort_memory(s) };
    let plan = bsort_merge_plan(s.budget, used, s.row_bytes, size_of::<BsMergeRun>() as u64);
    s.stats.input_buffer = u64::from(plan.input_buffer);
    s.stats.fan = u64::from(plan.fan);
    let fan = plan.fan;
    // SAFETY: rewinds input tape directory.
    unsafe { tape_rewind(&s.tape, err) }?;
    while s.tape.nruns > u64::from(fan) {
        // SAFETY: creates destination tape for this merge pass.
        let mut dst = unsafe { tape_create(s.cx, err) }?;
        let mut left = s.tape.nruns;
        while left > 0 {
            let count = left.min(u64::from(fan)) as u32;
            // SAFETY: merges `count` runs into one run on `dst`.
            if let Err(st) = unsafe { merge_group(s, &mut dst, count, err) } {
                // SAFETY: cleans up destination tape on error.
                unsafe { bsort_tape_close(&mut dst) };
                return Err(st);
            }
            left -= u64::from(count);
        }
        // SAFETY: rewinds `dst` for next pass.
        unsafe { tape_rewind(&dst, err) }?;
        // SAFETY: closes old source tape.
        unsafe { bsort_tape_close(&mut s.tape) };
        s.tape = dst;
    }
    // SAFETY: opens final merge heap.
    unsafe { heap_init_runs(s, s.tape.nruns as u32, err) }?;
    if s.random_access {
        // SAFETY: materializes random-access file for backward/mark/restore cursors.
        unsafe { bsort_materialize_random_file(s, err) }?;
    }
    Ok(())
}
