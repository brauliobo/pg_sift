//! Buffered and LZ4-framed sorted run I/O, varint/zigzag codecs, and fan-in sizing.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::zigzag;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::{
    r3_host_alloc, r3_host_lz4_bound, r3_host_lz4_compress, r3_host_lz4_decompress,
    r3_host_lz4_supported, r3_host_spool_len, r3_host_spool_read, r3_host_spool_seek,
    r3_host_spool_write, set_err,
};

use super::*;

#[inline]
pub(super) fn put_varint(mut dst: *mut u8, mut v: u64) -> *mut u8 {
    // SAFETY: caller guarantees at least 10 writable bytes at `dst`.
    unsafe {
        while v >= 0x80 {
            *dst = (v as u8) | 0x80;
            dst = dst.add(1);
            v >>= 7;
        }
        *dst = v as u8;
        dst.add(1)
    }
}

#[inline]
pub(super) const fn attr_cols(layout: u16) -> usize {
    (layout & 0xff) as usize
}

#[inline]
pub(super) const fn attr_intlike(layout: u16) -> u8 {
    (layout >> 8) as u8
}

#[inline]
pub(crate) const fn batch_pos_limit(budget: usize) -> usize {
    let eighth = budget / 8;
    let lo = if eighth > BLCKSZ { eighth } else { BLCKSZ };
    if lo < 256 * 1024 { lo } else { 256 * 1024 }
}

/// Exported directly as `sift_merge_fanin`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_merge_fanin(budget: usize) -> c_int {
    let mut available = budget / 2;
    let mut reader = size_of::<CRunReader>() + BLCKSZ;
    // SAFETY: pure feature/knob query helpers.
    unsafe {
        if r3_host_lz4_supported() {
            let bound = r3_host_lz4_bound(IO_BUF as c_int).max(0) as usize;
            available -= available.min(bound);
            reader += IO_BUF;
        } else {
            reader += BLCKSZ;
        }
        let normal = MAX_MERGE_FANIN.min(available / reader);
        let knob = r3_runs_test_fanin();
        let chosen = if knob > 0 { knob as usize } else { normal };
        chosen.max(2) as c_int
    }
}

/// Exported directly as `sift_runs_reader_mem`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_runs_reader_mem(nruns: c_int) -> usize {
    (nruns.max(0) as usize) * (size_of::<CRunReader>() + IO_BUF) + 2 * IO_BUF
}

pub(super) fn reader_buf(budget: usize, nruns: c_int) -> c_int {
    let n = nruns.max(1) as usize;
    let share = ((budget / 2) / n).min(i32::MAX as usize) as i64;
    let net = share - (BLCKSZ as i64) - (size_of::<CRunReader>() as i64);
    net.clamp(BLCKSZ as i64, IO_BUF as i64) as c_int
}

pub(super) unsafe fn io_write_rs(
    io: &mut CRunIO,
    src: *const u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if bytes == 0 {
        return Ok(());
    }
    // SAFETY: `io.spool` is a valid `SiftSpool`; `src` has `bytes` readable bytes.
    status_ok(unsafe { r3_host_spool_write(io.spool, src.cast(), bytes, err) })?;
    io.phys_off += bytes as u64;
    Ok(())
}

pub(super) unsafe fn io_read_rs(
    io: &mut CRunIO,
    dst: *mut u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    // SAFETY: `io.spool` is valid.
    let total = unsafe { r3_host_spool_len(io.spool) };
    let rem = total.saturating_sub(io.phys_off) as usize;
    let got = bytes.min(rem);
    if got > 0 {
        // SAFETY: `dst` has at least `got` writable bytes.
        status_ok(unsafe { r3_host_spool_read(io.spool, dst.cast(), got, err) })?;
        io.phys_off += got as u64;
    }
    Ok(got)
}

pub(super) unsafe fn io_read_exact_rs(
    io: &mut CRunIO,
    dst: *mut u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: forwarded from caller.
    let got = unsafe { io_read_rs(io, dst, bytes, err)? };
    if got != bytes {
        return Err(set_err(
            err,
            SiftStatus::ErrInvariant,
            "sift: truncated build run",
        ));
    }
    Ok(())
}

pub(super) unsafe fn io_flush_rs(io: &mut CRunIO, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    if io.len == 0 {
        return Ok(());
    }
    let raw_len = io.len as usize;
    // SAFETY: `io.buf` holds `raw_len` bytes; `io.cbuf` holds `lz4_bound(io.cap)` when `io.lz4`.
    unsafe {
        if io.lz4 && r3_host_lz4_supported() {
            let bound = r3_host_lz4_bound(io.cap);
            let clen = r3_host_lz4_compress(io.buf, io.cbuf, io.len, bound);
            let hdr: [u32; 2] = if clen > 0 && clen < io.len {
                [raw_len as u32, clen as u32]
            } else {
                [raw_len as u32, 0]
            };
            io_write_rs(io, hdr.as_ptr().cast(), size_of::<[u32; 2]>(), err)?;
            if hdr[1] != 0 {
                io_write_rs(io, io.cbuf, clen as usize, err)?;
            } else {
                io_write_rs(io, io.buf, raw_len, err)?;
            }
        } else {
            io_write_rs(io, io.buf, raw_len, err)?;
        }
    }
    io.off += raw_len as u64;
    io.len = 0;
    Ok(())
}

pub(crate) unsafe fn io_put_rs(
    io: &mut CRunIO,
    mut src: *const u8,
    mut n: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller guarantees `src` has `n` readable bytes and `io.buf` has `io.cap` bytes.
    unsafe {
        while n > 0 {
            if io.len == io.cap {
                io_flush_rs(io, err)?;
            }
            if !io.lz4 && io.len == 0 && n > io.cap as usize {
                io_write_rs(io, src, n, err)?;
                io.off += n as u64;
                return Ok(());
            }
            let take = n.min((io.cap - io.len) as usize);
            ptr::copy_nonoverlapping(src, io.buf.add(io.len as usize), take);
            io.len += take as c_int;
            src = src.add(take);
            n -= take;
        }
    }
    Ok(())
}

pub(super) unsafe fn io_varint_rs(
    io: &mut CRunIO,
    v: u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `io.buf` has `io.cap >= 10` bytes.
    unsafe {
        if io.len > io.cap - 10 {
            io_flush_rs(io, err)?;
        }
        let end = put_varint(io.buf.add(io.len as usize), v);
        io.len = end.offset_from(io.buf) as c_int;
    }
    Ok(())
}

pub(super) unsafe fn io_put_attrs_rs(
    io: &mut CRunIO,
    layout: u16,
    values: *const i64,
    nulls: u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `values` holds `attr_cols(layout)` i64s.
    unsafe {
        io_varint_rs(io, u64::from(nulls), err)?;
        let mut present = attr_intlike(layout) & !nulls;
        while present != 0 {
            let idx = present.trailing_zeros() as usize;
            io_varint_rs(io, zigzag(*values.add(idx)), err)?;
            present &= present - 1;
        }
    }
    Ok(())
}

pub(super) unsafe fn io_seek_phys_rs(
    io: &mut CRunIO,
    phys_off: u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `io.spool` is valid.
    status_ok(unsafe { r3_host_spool_seek(io.spool, phys_off, err) })?;
    io.pos = 0;
    io.len = 0;
    io.phys_off = phys_off;
    Ok(())
}

pub(super) unsafe fn io_refill_rs(io: &mut CRunIO, err: *mut SiftErrBuf) -> Result<u8, SiftStatus> {
    // SAFETY: `io.buf` and `io.cbuf` are valid per `io.cap` and `io.lz4`.
    unsafe {
        if io.lz4 && r3_host_lz4_supported() {
            let mut hdr = [0u32; 2];
            let got = io_read_rs(io, hdr.as_mut_ptr().cast(), size_of::<[u32; 2]>(), err)?;
            if got != size_of::<[u32; 2]>() || hdr[0] == 0 || hdr[0] > io.cap as u32 {
                return Err(set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: unexpected end or corrupt chunk in compressed build run",
                ));
            }
            if hdr[1] == 0 {
                io_read_exact_rs(io, io.buf, hdr[0] as usize, err)?;
            } else {
                let bound = r3_host_lz4_bound(io.cap).max(0) as u32;
                if hdr[1] > bound {
                    return Err(set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "sift: corrupt compressed build run chunk",
                    ));
                }
                io_read_exact_rs(io, io.cbuf, hdr[1] as usize, err)?;
                let dec = r3_host_lz4_decompress(io.cbuf, io.buf, hdr[1] as c_int, hdr[0] as c_int);
                if dec != hdr[0] as c_int {
                    return Err(set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "sift: LZ4 decompression failed in build run",
                    ));
                }
            }
            io.len = hdr[0] as c_int;
            io.pos = 1;
            return Ok(*io.buf);
        }
        if io.slice_end != 0 {
            status_ok(r3_host_spool_seek(io.spool, io.phys_off, err))?;
            let want = (io.cap as u64).min(io.slice_end.saturating_sub(io.phys_off)) as usize;
            io.len = io_read_rs(io, io.buf, want, err)? as c_int;
        } else {
            io.len = io_read_rs(io, io.buf, io.cap as usize, err)? as c_int;
        }
        io.pos = 0;
        if io.len == 0 {
            return Err(set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: unexpected end of a build run",
            ));
        }
        let b = *io.buf;
        io.pos = 1;
        Ok(b)
    }
}

#[inline]
pub(super) unsafe fn io_byte_rs(io: &mut CRunIO, err: *mut SiftErrBuf) -> Result<u8, SiftStatus> {
    if io.pos == io.len {
        // SAFETY: forwarded to refill.
        return unsafe { io_refill_rs(io, err) };
    }
    // SAFETY: `io.pos < io.len <= io.cap`.
    unsafe {
        let b = *io.buf.add(io.pos as usize);
        io.pos += 1;
        Ok(b)
    }
}

#[inline]
pub(super) unsafe fn io_get_varint_rs(
    io: &mut CRunIO,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut x = 0u64;
    let mut s = 0u32;
    loop {
        // SAFETY: forwarded from caller.
        let c = unsafe { io_byte_rs(io, err)? };
        x |= u64::from(c & 0x7f) << s;
        if (c & 0x80) == 0 {
            return Ok(x);
        }
        s += 7;
    }
}

/// # Safety
/// `io` and `run` must be valid pointers.
pub unsafe extern "C" fn sift_rs_r3_io_init_write(
    io: *mut CRunIO,
    run: *mut CSiftRun,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `io` and `run`.
    unsafe {
        ptr::write_bytes(io, 0, 1);
        let io_ref = &mut *io;
        let run_ref = &mut *run;
        if !run_ref.fileset.is_null() {
            run_ref.resident_limit = r3_runs_limit_resident(run_ref.resident_limit);
        }
        let mut sp: *mut c_void = ptr::null_mut();
        st_try!(r3_runs_open_write(run, &raw mut sp, err));
        io_ref.spool = sp;
        let cap = IO_BUF.min(BLCKSZ.max(budget / 16));
        io_ref.cap = cap as c_int;
        let mut buf: *mut c_void = ptr::null_mut();
        st_try!(r3_host_alloc(
            ptr::null_mut(),
            cap,
            false,
            false,
            &raw mut buf,
            err
        ));
        io_ref.buf = buf.cast();
        if r3_host_lz4_supported() {
            let hdr: [u32; 2] = [RUN_LZ4_MAGIC, io_ref.cap as u32];
            io_ref.lz4 = true;
            let bound = r3_host_lz4_bound(io_ref.cap).max(1) as usize;
            let mut cbuf: *mut c_void = ptr::null_mut();
            let st = r3_host_alloc(ptr::null_mut(), bound, false, false, &raw mut cbuf, err);
            crate::try_status!(st);
            io_ref.cbuf = cbuf.cast();
            if let Err(st) = io_write_rs(io_ref, hdr.as_ptr().cast(), size_of::<[u32; 2]>(), err) {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `io` and `src` must be valid.
pub unsafe extern "C" fn sift_rs_r3_io_write(
    io: *mut CRunIO,
    src: *const u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match io_write_rs(&mut *io, src, bytes, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// # Safety
/// `io` must be valid.
pub unsafe extern "C" fn sift_rs_r3_io_flush(io: *mut CRunIO, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller provides valid `io`.
    unsafe {
        match io_flush_rs(&mut *io, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// # Safety
/// `io` must be valid.
pub unsafe extern "C" fn sift_rs_r3_io_seek_phys(
    io: *mut CRunIO,
    phys_off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `io`.
    unsafe {
        match io_seek_phys_rs(&mut *io, phys_off, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// # Safety
/// `io` and `out_byte` must be valid.
pub unsafe extern "C" fn sift_rs_r3_io_refill(
    io: *mut CRunIO,
    out_byte: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        match io_refill_rs(&mut *io, err) {
            Ok(b) => {
                *out_byte = b;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
