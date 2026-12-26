//! Sorted run sampling, trailer emission, and streaming doc/term/posting readers.

use crate::bm25::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::unzigzag;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::host::{
    check_interrupts, r3_host_alloc, r3_host_lz4_bound, r3_host_lz4_supported,
    r3_host_mcxt_current, r3_host_repalloc, r3_host_spool_budget, r3_host_spool_close,
    r3_host_spool_len, r3_host_spool_read, r3_host_spool_rewind, r3_host_spool_write, set_err,
};

use super::io::{
    attr_intlike, io_byte_rs, io_flush_rs, io_get_varint_rs, io_read_exact_rs, io_read_rs,
    io_seek_phys_rs, io_varint_rs, io_write_rs, put_varint, reader_buf,
};
use super::*;

pub(super) unsafe fn run_sample_rs(
    io: &mut CRunIO,
    term: *const u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let at = io.off + (io.len as u64);
    // SAFETY: knob lookup and buffer manipulation within fixed stack array.
    unsafe {
        let sample_bytes = r3_runs_test_sample_bytes();
        if io.nsmp > 0 && at.saturating_sub(io.smp_at) < sample_bytes {
            return Ok(());
        }
        if io.lz4 {
            io_flush_rs(io, err)?;
        }
        if io.samples.is_null() {
            let mut sp: *mut c_void = ptr::null_mut();
            status_ok(r3_host_spool_budget(io.cap as usize, &raw mut sp, err))?;
            io.samples = sp;
        }
        let mut record = [0u8; SIFT_MAX_TERM_BYTES + 30];
        let ulen = len.max(0) as usize;
        let mut p = put_varint(record.as_mut_ptr(), ulen as u64);
        ptr::copy_nonoverlapping(term, p, ulen);
        p = put_varint(p.add(ulen), if io.lz4 { io.phys_off } else { at });
        p = put_varint(p, at);
        let nbytes = p.offset_from(record.as_ptr()) as usize;
        status_ok(r3_host_spool_write(
            io.samples,
            record.as_ptr().cast(),
            nbytes,
            err,
        ))?;
        io.smp_at = at;
        io.nsmp += 1;
    }
    Ok(())
}

/// # Safety
/// `io` and `term` must be valid.
pub unsafe extern "C" fn sift_rs_r3_run_sample(
    io: *mut CRunIO,
    term: *const u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match run_sample_rs(&mut *io, term, len, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// # Safety
/// `run` and `io` must be valid.
pub unsafe extern "C" fn sift_rs_r3_run_finish(
    run: *mut CSiftRun,
    io: *mut CRunIO,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `run` and `io`.
    unsafe {
        r3_runs_visit_finish();
        let io_ref = &mut *io;
        let run_ref = &mut *run;
        let end = io_ref.off + (io_ref.len as u64);
        if let Err(st) = io_varint_rs(io_ref, 0, err) {
            return st;
        }
        if let Err(st) = io_flush_rs(io_ref, err) {
            return st;
        }
        run_ref.trailer = io_ref.phys_off;
        io_ref.lz4 = false;
        if let Err(st) = io_varint_rs(io_ref, u64::from(io_ref.nsmp), err) {
            return st;
        }
        if let Err(st) = io_varint_rs(io_ref, end, err) {
            return st;
        }
        if let Err(st) = io_flush_rs(io_ref, err) {
            return st;
        }
        if !io_ref.samples.is_null() {
            let mut left = r3_host_spool_len(io_ref.samples);
            crate::try_status!(r3_host_spool_rewind(io_ref.samples, err));
            while left > 0 {
                let n = left.min(io_ref.cap as u64) as usize;
                let st = r3_host_spool_read(io_ref.samples, io_ref.buf.cast(), n, err);
                crate::try_status!(st);
                if let Err(st) = io_write_rs(io_ref, io_ref.buf, n, err) {
                    return st;
                }
                left -= n as u64;
                if let Err(st) = check_interrupts(err) {
                    return st;
                }
            }
            r3_host_spool_close(io_ref.samples);
        }
        if !run_ref.fileset.is_null() {
            crate::try_status!(r3_runs_spool_export(
                run_ref.spool,
                &raw mut run_ref.storage,
                err
            ));
            run_ref.spool = ptr::null_mut();
        } else {
            crate::try_status!(r3_host_spool_rewind(run_ref.spool, err));
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn reader_next_term_rs(
    rd: &mut CRunReader,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `rd` is a valid initialized `RunReader`.
    unsafe {
        if !rd.sc.is_null() {
            let mut term: *const u8 = ptr::null();
            let mut len: c_int = 0;
            let mut df: u64 = 0;
            let mut haspos = false;
            let mut ok = false;
            status_ok(r3_runs_seg_cursor_term(
                rd.sc,
                &raw mut term,
                &raw mut len,
                &raw mut df,
                &raw mut haspos,
                &raw mut ok,
                err,
            ))?;
            if !ok {
                rd.len = 0;
                return Ok(());
            }
            rd.len = len;
            ptr::copy_nonoverlapping(term, rd.term.as_mut_ptr(), len.max(0) as usize);
            rd.df = df;
            rd.thaspos = haspos;
            return Ok(());
        }
        let tlen = io_get_varint_rs(&mut rd.io, err)? as c_int;
        rd.len = tlen;
        if tlen == 0 {
            return Ok(());
        }
        if tlen < 0 || (tlen as usize) > SIFT_MAX_TERM_BYTES {
            return Err(set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: corrupt build run term length",
            ));
        }
        for i in 0..(tlen as usize) {
            rd.term[i] = io_byte_rs(&mut rd.io, err)?;
        }
        rd.df = io_get_varint_rs(&mut rd.io, err)?;
        rd.thaspos = io_get_varint_rs(&mut rd.io, err)? != 0;
        if rd.thaspos && !rd.haspos {
            return Err(set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: corrupt build run (positions in a run without)",
            ));
        }
    }
    Ok(())
}

/// # Safety
/// `rd` must be valid.
pub unsafe fn sift_rs_r3_runs_reader_next_term(
    rd: *mut CRunReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `rd`.
    unsafe {
        match reader_next_term_rs(&mut *rd, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

pub(super) unsafe fn reader_next_doc_rs(
    rd: &mut CRunReader,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `rd` is valid.
    unsafe {
        if !rd.sc.is_null() {
            let mut fdl: *const u16 = ptr::null();
            let mut ok = false;
            status_ok(r3_runs_seg_cursor_doc(
                rd.sc,
                &raw mut rd.dkey,
                &raw mut rd.ddl,
                &raw mut fdl,
                &raw mut ok,
                err,
            ))?;
            if !ok {
                return Ok(false);
            }
            if !fdl.is_null() && rd.nf > 0 {
                ptr::copy_nonoverlapping(fdl, rd.dfdl.as_mut_ptr(), rd.nf as usize);
            }
            return Ok(true);
        }
        if rd.dleft == 0 {
            return Ok(false);
        }
        rd.dkey = rd.dkey.wrapping_add(io_get_varint_rs(&mut rd.io, err)?);
        rd.ddl = io_get_varint_rs(&mut rd.io, err)? as u16;
        for f in 0..(rd.nf.max(0) as usize) {
            rd.dfdl[f] = io_get_varint_rs(&mut rd.io, err)? as u16;
        }
        if rd.attr_layout != 0 {
            rd.nulls = io_get_varint_rs(&mut rd.io, err)? as u8;
            let mut present = attr_intlike(rd.attr_layout) & !rd.nulls;
            while present != 0 {
                let idx = present.trailing_zeros() as usize;
                rd.attrs[idx] = unzigzag(io_get_varint_rs(&mut rd.io, err)?);
                present &= present - 1;
            }
        }
        rd.dleft -= 1;
    }
    Ok(true)
}

/// # Safety
/// `rd` and `out_ok` must be valid.
pub unsafe extern "C" fn sift_rs_r3_runs_reader_next_doc(
    rd: *mut CRunReader,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match reader_next_doc_rs(&mut *rd, err) {
            Ok(ok) => {
                *out_ok = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

pub(super) unsafe fn post_read_rs(
    rd: &mut CRunReader,
    dst: *mut u8,
    cap: usize,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut n = 0usize;
    // SAFETY: `rd.io` is valid; `dst` is either null or has `cap` writable bytes.
    unsafe {
        while rd.pos_left != 0 && n < cap {
            let c = io_byte_rs(&mut rd.io, err)?;
            if !dst.is_null() {
                *dst.add(n) = c;
            }
            n += 1;
            if rd.pos_header || rd.pos_count {
                rd.pos_value |= u64::from(c & 0x7f) << (rd.pos_shift as u32);
            }
            if (c & 0x80) != 0 {
                rd.pos_shift += 7;
                if rd.pos_shift >= 35 {
                    return Err(set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "sift: invalid build run position",
                    ));
                }
                continue;
            }
            rd.pos_shift = 0;
            rd.pos_left -= 1;
            if rd.pos_header {
                rd.pos_header = false;
                rd.pos_count = (rd.pos_value & 1) != 0;
                rd.pos_left = u64::from(rd.pos_count);
            } else if rd.pos_count {
                rd.pos_count = false;
                rd.pos_left = rd.pos_value + 1;
            }
            rd.pos_value = 0;
        }
    }
    Ok(n)
}

/// # Safety
/// `rd` and `out_n` must be valid.
pub unsafe extern "C" fn sift_rs_r3_runs_post_read(
    rd: *mut CRunReader,
    dst: *mut u8,
    cap: usize,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match post_read_rs(&mut *rd, dst, cap, err) {
            Ok(n) => {
                *out_n = n;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

pub(super) unsafe fn post_next_rs(
    rd: &mut CRunReader,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `rd` is valid.
    unsafe {
        if !rd.sc.is_null() {
            let mut rec: *const u8 = ptr::null();
            let mut ok = false;
            status_ok(r3_runs_seg_cursor_posting(
                rd.sc,
                &raw mut rd.pkey,
                &raw mut rd.ptf,
                &raw mut rd.pdl,
                &raw mut rec,
                &raw mut rd.prlen,
                &raw mut ok,
                err,
            ))?;
            if !ok {
                return Ok(false);
            }
            rd.prec = rec.cast_mut();
            return Ok(true);
        }
        while rd.pos_left != 0 {
            post_read_rs(rd, ptr::null_mut(), BLCKSZ, err)?;
            check_interrupts(err)?;
        }
        if rd.pleft == 0 {
            return Ok(false);
        }
        let v = io_get_varint_rs(&mut rd.io, err)?;
        rd.ptf = if (v & 1) != 0 {
            io_byte_rs(&mut rd.io, err)?
        } else {
            1
        };
        rd.pkey = rd.pkey.wrapping_add(v >> 1);
        rd.pdl = io_get_varint_rs(&mut rd.io, err)? as u16;
        rd.prlen = 0;
        rd.pos_header = rd.thaspos;
        rd.pos_left = u64::from(rd.thaspos);
        rd.pleft -= 1;
    }
    Ok(true)
}

/// # Safety
/// `rd` and `out_ok` must be valid.
pub unsafe extern "C" fn sift_rs_r3_runs_post_next(
    rd: *mut CRunReader,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match post_next_rs(&mut *rd, err) {
            Ok(ok) => {
                *out_ok = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// `runs` must hold `nruns` valid `CSiftRun` pointers; outputs must be writable.
pub unsafe extern "C" fn sift_rs_r3_runs_open_readers(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    positions: *mut bool,
    ndocs: *mut u64,
    out_rd: *mut *mut CRunReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid `runs[0..nruns]` and output pointers.
    unsafe {
        let nr = nruns.max(0) as usize;
        let mut raw_rd: *mut c_void = ptr::null_mut();
        crate::try_status!(r3_host_alloc(
            ptr::null_mut(),
            nr.max(1) * size_of::<CRunReader>(),
            true,
            false,
            &raw mut raw_rd,
            err,
        ));
        let rd = raw_rd.cast::<CRunReader>();
        let mut compressed: *mut u8 = ptr::null_mut();
        let mut frame_max = 0u32;
        let lz4_ok = r3_host_lz4_supported();
        *positions = true;
        *ndocs = 0;

        for i in 0..nr {
            let r = &mut *rd.add(i);
            r.idx = i as c_int;
            r.khi = u64::MAX;
            let mut sp: *mut c_void = ptr::null_mut();
            let st = r3_runs_open_read(*runs.add(i), &raw mut sp, err);
            crate::try_status!(st);
            r.io.spool = sp;
            if let Err(st) = io_seek_phys_rs(&mut r.io, 0, err) {
                return st;
            }
            let mut used_lz4 = false;
            if lz4_ok {
                let mut magic = 0u32;
                let got =
                    match io_read_rs(&mut r.io, (&raw mut magic).cast(), size_of::<u32>(), err) {
                        Ok(g) => g,
                        Err(st) => return st,
                    };
                if got == size_of::<u32>() && magic == RUN_LZ4_MAGIC {
                    let mut frame = 0u32;
                    if let Err(st) =
                        io_read_exact_rs(&mut r.io, (&raw mut frame).cast(), size_of::<u32>(), err)
                    {
                        return st;
                    }
                    if (frame as usize) < BLCKSZ || (frame as usize) > IO_BUF {
                        return set_err(
                            err,
                            SiftStatus::ErrInvariant,
                            "sift: invalid compressed build run frame size",
                        );
                    }
                    r.io.lz4 = true;
                    r.io.cap = frame as c_int;
                    let mut b: *mut c_void = ptr::null_mut();
                    crate::try_status!(r3_host_alloc(
                        ptr::null_mut(),
                        frame as usize,
                        false,
                        false,
                        &raw mut b,
                        err,
                    ));
                    r.io.buf = b.cast();
                    if frame > frame_max {
                        frame_max = frame;
                        let bound = r3_host_lz4_bound(frame_max as c_int).max(1) as usize;
                        let mut nb: *mut c_void = ptr::null_mut();
                        crate::try_status!(if compressed.is_null() {
                            r3_host_alloc(
                                r3_host_mcxt_current(),
                                bound,
                                false,
                                false,
                                &raw mut nb,
                                err,
                            )
                        } else {
                            r3_host_repalloc(compressed.cast(), bound, false, &raw mut nb, err)
                        });
                        compressed = nb.cast();
                    }
                    r.io.cbuf = compressed;
                    used_lz4 = true;
                } else if let Err(st) = io_seek_phys_rs(&mut r.io, 0, err) {
                    return st;
                }
            }
            if !used_lz4 {
                r.io.cap = reader_buf(budget, nruns);
                let mut b: *mut c_void = ptr::null_mut();
                crate::try_status!(r3_host_alloc(
                    ptr::null_mut(),
                    r.io.cap as usize,
                    false,
                    false,
                    &raw mut b,
                    err,
                ));
                r.io.buf = b.cast();
            }
            r.dleft = match io_get_varint_rs(&mut r.io, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            r.haspos = match io_get_varint_rs(&mut r.io, err) {
                Ok(v) => v != 0,
                Err(st) => return st,
            };
            r.nf = match io_get_varint_rs(&mut r.io, err) {
                Ok(v) => v as c_int,
                Err(st) => return st,
            };
            r.attr_layout = match io_get_varint_rs(&mut r.io, err) {
                Ok(v) => v as u16,
                Err(st) => return st,
            };
            let r0 = &*rd;
            if r.attr_layout != r0.attr_layout {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: inconsistent captured attributes in build runs",
                );
            }
            if r.nf != r0.nf {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: runs with different field counts cannot merge",
                );
            }
            *ndocs += r.dleft;
            *positions &= r.haspos;
        }
        if lz4_ok {
            for i in 0..nr {
                let r = &mut *rd.add(i);
                if r.io.lz4 {
                    r.io.cbuf = compressed;
                }
            }
        }
        *out_rd = rd;
    }
    SiftStatus::Ok
}
