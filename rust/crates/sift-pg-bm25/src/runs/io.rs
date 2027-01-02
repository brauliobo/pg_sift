use super::*;
use crate::host::{pg_alloc_res, pg_lz4_bound, pg_lz4_compress, pg_lz4_decompress, pg_lz4_supported};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::zigzag;
use sift_host::SiftError;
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
pub fn sift_merge_fanin(budget: usize) -> c_int {
    let mut available = budget / 2;
    let mut reader = size_of::<CRunReader<'_>>() + BLCKSZ;
    if pg_lz4_supported() {
        let bound = pg_lz4_bound(IO_BUF as i32).max(0) as usize;
        available -= available.min(bound);
        reader += IO_BUF;
    } else {
        reader += BLCKSZ;
    }
    let normal = MAX_MERGE_FANIN.min(available / reader);
    let knob = runs_test_fanin();
    let chosen = if knob > 0 { knob as usize } else { normal };
    chosen.max(2) as i32
}
pub fn sift_runs_reader_mem(nruns: c_int) -> usize {
    (nruns.max(0) as usize) * (size_of::<CRunReader<'_>>() + IO_BUF) + 2 * IO_BUF
}
pub(super) fn reader_buf(budget: usize, nruns: c_int) -> c_int {
    let n = nruns.max(1) as usize;
    let share = ((budget / 2) / n).min(i32::MAX as usize) as i64;
    let net = share - (BLCKSZ as i64) - (size_of::<CRunReader<'_>>() as i64);
    net.clamp(BLCKSZ as i64, IO_BUF as i64) as i32
}
impl<S> RunIo<S> {
    pub(super) fn storage(&self) -> Result<&S, SiftError> {
        self.spool.as_ref().ok_or_else(|| SiftError::invariant("sift: no open build run"))
    }
}
pub(super) fn io_write_rs(io: &mut CRunIO, src: &[u8]) -> Result<(), SiftError> {
    io.storage()?.write(src)?;
    io.phys_off += src.len() as u64;
    Ok(())
}
pub(super) fn io_read_rs(io: &mut InputIo<'_>, dst: &mut [u8]) -> Result<usize, SiftError> {
    let spool = io.storage()?;
    let rem = spool.len().saturating_sub(io.phys_off) as usize;
    let got = dst.len().min(rem);
    if got > 0 {
        spool.read(&mut dst[..got])?;
        io.phys_off += got as u64;
    }
    Ok(got)
}
pub(super) fn io_read_exact_rs(io: &mut InputIo<'_>, dst: &mut [u8]) -> Result<(), SiftError> {
    if io_read_rs(io, dst)? != dst.len() {
        return Err(SiftError::invariant("sift: truncated build run"));
    }
    Ok(())
}
pub(super) fn io_flush_rs(io: &mut CRunIO) -> Result<(), SiftError> {
    if io.len == 0 {
        return Ok(());
    }
    let raw_len = io.len as usize;
    unsafe {
        if io.lz4 && pg_lz4_supported() {
            let bound = pg_lz4_bound(io.cap);
            let src = crate::guard::opt_slice(io.buf, io.len.max(0) as usize);
            let clen = pg_lz4_compress(src, crate::guard::opt_slice_mut(io.cbuf, bound.max(0) as usize));
            let hdr: [u32; 2] =
                if clen > 0 && clen < io.len { [raw_len as u32, clen as u32] } else { [raw_len as u32, 0] };
            io_write_rs(io, crate::guard::opt_slice(hdr.as_ptr().cast(), size_of::<[u32; 2]>()))?;
            if hdr[1] != 0 {
                io_write_rs(io, crate::guard::opt_slice(io.cbuf, clen as usize))?;
            } else {
                io_write_rs(io, crate::guard::opt_slice(io.buf, raw_len))?;
            }
        } else {
            io_write_rs(io, crate::guard::opt_slice(io.buf, raw_len))?;
        }
    }
    io.off += raw_len as u64;
    io.len = 0;
    Ok(())
}
pub(crate) fn io_put_rs(io: &mut CRunIO, mut src: &[u8]) -> Result<(), SiftError> {
    while !src.is_empty() {
        if io.len == io.cap {
            io_flush_rs(io)?;
        }
        if !io.lz4 && io.len == 0 && src.len() > io.cap as usize {
            io_write_rs(io, src)?;
            io.off += src.len() as u64;
            return Ok(());
        }
        let n = src.len().min((io.cap - io.len) as usize);
        let len = io.len as usize;
        unsafe { &mut crate::guard::opt_slice_mut(io.buf, io.cap as usize)[len..len + n] }.copy_from_slice(&src[..n]);
        io.len += n as i32;
        src = &src[n..];
    }
    Ok(())
}
pub(crate) fn io_varint_rs(io: &mut CRunIO, v: u64) -> Result<(), SiftError> {
    if io.len > io.cap - 10 {
        io_flush_rs(io)?;
    }
    let len = io.len as usize;
    let dst = unsafe { &mut crate::guard::opt_slice_mut(io.buf, io.cap as usize)[len..len + 10] };
    io.len += sift_abi::varint::write_varint(dst, v) as i32;
    Ok(())
}
pub(crate) fn io_put_attrs_rs(io: &mut CRunIO, layout: u16, values: &[i64], nulls: u8) -> Result<(), SiftError> {
    io_varint_rs(io, u64::from(nulls))?;
    let mut present = attr_intlike(layout) & !nulls;
    while present != 0 {
        let idx = present.trailing_zeros() as usize;
        io_varint_rs(io, zigzag(values[idx]))?;
        present &= present - 1;
    }
    Ok(())
}
pub(super) fn io_seek_phys_rs(io: &mut InputIo<'_>, phys_off: u64) -> Result<(), SiftError> {
    io.storage()?.seek(phys_off)?;
    io.pos = 0;
    io.len = 0;
    io.phys_off = phys_off;
    Ok(())
}
crate::pg_safe_fns! {
pub(super) fn io_refill_rs(io: &mut InputIo<'_>) -> Result<u8, SiftError> {
        if io.lz4 && pg_lz4_supported() {
            let mut hdr = [0u32; 2];
            let got = io_read_rs(io, crate::guard::opt_slice_mut(hdr.as_mut_ptr().cast(), size_of::<[u32; 2]>()))?;
            if got != size_of::<[u32; 2]>() || hdr[0] == 0 || hdr[0] > io.cap as u32 {
                return Err(SiftError::invariant("sift: unexpected end or corrupt chunk in compressed build run"));
            }
            if hdr[1] == 0 {
                io_read_exact_rs(io, crate::guard::opt_slice_mut(io.buf, hdr[0] as usize))?;
            } else {
                let bound = pg_lz4_bound(io.cap).max(0) as u32;
                if hdr[1] > bound {
                    return Err(SiftError::invariant("sift: corrupt compressed build run chunk"));
                }
                io_read_exact_rs(io, crate::guard::opt_slice_mut(io.cbuf, hdr[1] as usize))?;
                let src = crate::guard::opt_slice(io.cbuf, hdr[1] as usize);
                let dec = pg_lz4_decompress(src, crate::guard::opt_slice_mut(io.buf, hdr[0] as usize));
                if dec != hdr[0] as i32 {
                    return Err(SiftError::invariant("sift: LZ4 decompression failed in build run"));
                }
            }
            io.len = hdr[0] as i32;
            io.pos = 1;
            return Ok(*io.buf);
        }
        if io.slice_end != 0 {
            io.storage()?.seek(io.phys_off)?;
            let want = (io.cap as u64).min(io.slice_end.saturating_sub(io.phys_off)) as usize;
            io.len = io_read_rs(io, crate::guard::opt_slice_mut(io.buf, want))? as i32;
        } else {
            io.len = io_read_rs(io, crate::guard::opt_slice_mut(io.buf, io.cap as usize))? as i32;
        }
        io.pos = 0;
        if io.len == 0 {
            return Err(SiftError::invariant("sift: unexpected end of a build run"));
        }
        let b = *io.buf;
        io.pos = 1;
        Ok(b)
    }
#[inline]
pub(super) fn io_byte_rs(io: &mut InputIo<'_>) -> Result<u8, SiftError> {
        if io.pos == io.len {
            return io_refill_rs(io);
        }
        let b = crate::guard::opt_slice(io.buf, io.len as usize)[io.pos as usize];
        io.pos += 1;
        Ok(b)
    }
}
#[inline]
pub(super) fn io_get_varint_rs(io: &mut InputIo<'_>) -> Result<u64, SiftError> {
    let (mut x, mut s) = (0u64, 0u32);
    loop {
        let c = io_byte_rs(io)?;
        x |= u64::from(c & 0x7f) << s;
        if (c & 0x80) == 0 {
            return Ok(x);
        }
        s += 7;
    }
}
pub fn sift_rs_r3_io_init_write(io_ref: &mut CRunIO, run_ref: &mut CSiftRun, budget: usize) -> Result<(), SiftError> {
    unsafe {
        if run_ref.files.fileset.is_some() {
            run_ref.resident_limit = runs_limit_resident(run_ref.resident_limit);
        }
        io_ref.spool = Some(crate::runs::entry::run_open_write(run_ref)?);
        let cap = IO_BUF.min(BLCKSZ.max(budget / 16));
        io_ref.cap = cap as i32;
        io_ref.buf = pg_alloc_res(None, cap, true, false)?.as_mut_ptr().cast();
        if pg_lz4_supported() {
            let hdr: [u32; 2] = [RUN_LZ4_MAGIC, io_ref.cap as u32];
            io_ref.lz4 = true;
            let bound = pg_lz4_bound(io_ref.cap).max(1) as usize;
            io_ref.cbuf = pg_alloc_res(None, bound, true, false)?.as_mut_ptr().cast();
            io_write_rs(io_ref, crate::guard::opt_slice(hdr.as_ptr().cast(), size_of::<[u32; 2]>()))?;
        }
    }
    Ok(())
}
