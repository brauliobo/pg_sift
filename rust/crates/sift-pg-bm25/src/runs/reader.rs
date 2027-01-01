use super::io::{
    attr_intlike, io_byte_rs, io_flush_rs, io_get_varint_rs, io_read_exact_rs, io_read_rs, io_seek_phys_rs,
    io_varint_rs, io_write_rs, put_varint, reader_buf,
};
use super::*;
use crate::host::{
    alloc_typed, check_interrupts_err, pg_alloc_res, pg_lz4_bound, pg_lz4_supported, pg_spool_close, repalloc_res,
    spool_budget, spool_read, spool_rewind, spool_write,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::unzigzag;
use sift_host::SiftError;
pub(super) unsafe fn run_sample_rs(io: &mut CRunIO, term: *const u8, len: c_int) -> Result<(), SiftError> {
    let at = io.off + (io.len as u64);
    unsafe {
        let sample_bytes = runs_test_sample_bytes();
        if io.nsmp > 0 && at.saturating_sub(io.smp_at) < sample_bytes {
            return Ok(());
        }
        if io.lz4 {
            io_flush_rs(io)?;
        }
        if io.samples.is_null() {
            io.samples = spool_budget(io.cap as usize)?;
        }
        let mut record = [0u8; SIFT_MAX_TERM_BYTES + 30];
        let ulen = len.max(0) as usize;
        let mut p = put_varint(record.as_mut_ptr(), ulen as u64);
        sift_pg_base::guard::copy_opt(term, p, ulen);
        p = put_varint(p.add(ulen), if io.lz4 { io.phys_off } else { at });
        p = put_varint(p, at);
        let nbytes = p.offset_from(record.as_ptr()) as usize;
        spool_write(io.samples, record.as_ptr().cast(), nbytes)?;
        io.smp_at = at;
        io.nsmp += 1;
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_run_sample(io: *mut CRunIO, term: *const u8, len: c_int) -> Result<(), SiftError> {
    unsafe { run_sample_rs(&mut *io, term, len) }
}
pub unsafe fn sift_rs_r3_run_finish(run: *mut CSiftRun, io: *mut CRunIO) -> Result<(), SiftError> {
    unsafe {
        runs_visit_finish();
        let io_ref = &mut *io;
        let run_ref = &mut *run;
        let end = io_ref.off + (io_ref.len as u64);
        io_varint_rs(io_ref, 0)?;
        io_flush_rs(io_ref)?;
        run_ref.trailer = io_ref.phys_off;
        io_ref.lz4 = false;
        io_varint_rs(io_ref, u64::from(io_ref.nsmp))?;
        io_varint_rs(io_ref, end)?;
        io_flush_rs(io_ref)?;
        if !io_ref.samples.is_null() {
            let mut left = sift_pg_core::sys::runtime::spool::sift_spool_len(io_ref.samples.cast());
            spool_rewind(io_ref.samples)?;
            while left > 0 {
                let n = left.min(io_ref.cap as u64) as usize;
                spool_read(io_ref.samples, io_ref.buf.cast(), n)?;
                io_write_rs(io_ref, io_ref.buf, n)?;
                left -= n as u64;
                check_interrupts_err()?;
            }
            pg_spool_close(io_ref.samples);
        }
        if !run_ref.fileset.is_null() {
            run_ref.storage = spool_export(run_ref.spool.cast())?;
            run_ref.spool = ptr::null_mut();
        } else {
            spool_rewind(run_ref.spool)?;
        }
    }
    Ok(())
}
pub(super) fn reader_next_term_rs(rd: &mut CRunReader) -> Result<(), SiftError> {
    unsafe {
        if !rd.sc.is_null() {
            let mut term = ptr::null();
            let mut len: c_int = 0;
            let Some((df, haspos)) = runs_seg_cursor_term(rd.sc, &raw mut term, &raw mut len)? else {
                rd.len = 0;
                return Ok(());
            };
            rd.len = len;
            sift_pg_base::guard::copy_opt(term, rd.term.as_mut_ptr(), len.max(0) as usize);
            rd.df = df;
            rd.thaspos = haspos;
            return Ok(());
        }
        let tlen = io_get_varint_rs(&mut rd.io)? as i32;
        rd.len = tlen;
        if tlen == 0 {
            return Ok(());
        }
        if tlen < 0 || (tlen as usize) > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::invariant("sift: corrupt build run term length"));
        }
        for i in 0..(tlen as usize) {
            rd.term[i] = io_byte_rs(&mut rd.io)?;
        }
        rd.df = io_get_varint_rs(&mut rd.io)?;
        rd.thaspos = io_get_varint_rs(&mut rd.io)? != 0;
        if rd.thaspos && !rd.haspos {
            return Err(SiftError::invariant("sift: corrupt build run (positions in a run without)"));
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_runs_reader_next_term(rd: *mut CRunReader) -> Result<(), SiftError> {
    unsafe { reader_next_term_rs(&mut *rd) }
}
pub(super) fn reader_next_doc_rs(rd: &mut CRunReader) -> Result<bool, SiftError> {
    unsafe {
        if !rd.sc.is_null() {
            let (mut fdl, mut ok) = (ptr::null(), false);
            crate::host::call_host(|err| {
                crate::livestream::sift_rs_r3_seg_cursor_doc(
                    rd.sc.cast(),
                    &raw mut rd.dkey,
                    &raw mut rd.ddl,
                    &raw mut fdl,
                    &raw mut ok,
                    err,
                )
            })?;
            if !ok {
                return Ok(false);
            }
            if !fdl.is_null() && rd.nf > 0 {
                sift_pg_base::guard::copy_opt(fdl, rd.dfdl.as_mut_ptr(), rd.nf.max(0) as usize);
            }
            return Ok(true);
        }
        if rd.dleft == 0 {
            return Ok(false);
        }
        rd.dkey = rd.dkey.wrapping_add(io_get_varint_rs(&mut rd.io)?);
        rd.ddl = io_get_varint_rs(&mut rd.io)? as u16;
        for f in 0..(rd.nf.max(0) as usize) {
            rd.dfdl[f] = io_get_varint_rs(&mut rd.io)? as u16;
        }
        if rd.attr_layout != 0 {
            rd.nulls = io_get_varint_rs(&mut rd.io)? as u8;
            let mut present = attr_intlike(rd.attr_layout) & !rd.nulls;
            while present != 0 {
                let idx = present.trailing_zeros() as usize;
                rd.attrs[idx] = unzigzag(io_get_varint_rs(&mut rd.io)?);
                present &= present - 1;
            }
        }
        rd.dleft -= 1;
    }
    Ok(true)
}
pub(super) unsafe fn post_read_rs(rd: &mut CRunReader, dst: *mut u8, cap: usize) -> Result<usize, SiftError> {
    let mut n = 0usize;
    unsafe {
        while rd.pos_left != 0 && n < cap {
            let c = io_byte_rs(&mut rd.io)?;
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
                    return Err(SiftError::invariant("sift: invalid build run position"));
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
pub(super) fn post_next_rs(rd: &mut CRunReader) -> Result<bool, SiftError> {
    unsafe {
        if !rd.sc.is_null() {
            let (mut rec, mut ok) = (ptr::null(), false);
            crate::host::call_host(|err| {
                crate::livestream::sift_rs_r3_seg_cursor_posting(
                    rd.sc.cast(),
                    &raw mut rd.pkey,
                    &raw mut rd.ptf,
                    &raw mut rd.pdl,
                    &raw mut rec,
                    &raw mut rd.prlen,
                    &raw mut ok,
                    err,
                )
            })?;
            if !ok {
                return Ok(false);
            }
            rd.prec = rec.cast_mut();
            return Ok(true);
        }
        while rd.pos_left != 0 {
            post_read_rs(rd, ptr::null_mut(), BLCKSZ)?;
            check_interrupts_err()?;
        }
        if rd.pleft == 0 {
            return Ok(false);
        }
        let v = io_get_varint_rs(&mut rd.io)?;
        rd.ptf = if (v & 1) != 0 { io_byte_rs(&mut rd.io)? } else { 1 };
        rd.pkey = rd.pkey.wrapping_add(v >> 1);
        rd.pdl = io_get_varint_rs(&mut rd.io)? as u16;
        rd.prlen = 0;
        rd.pos_header = rd.thaspos;
        rd.pos_left = u64::from(rd.thaspos);
        rd.pleft -= 1;
    }
    Ok(true)
}
pub unsafe fn sift_rs_r3_runs_open_readers(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
) -> Result<(*mut CRunReader, bool, u64), SiftError> {
    unsafe {
        let nr = nruns.max(0) as usize;
        let rd = alloc_typed::<CRunReader>(None, nr.max(1), true, false)?;
        let mut compressed: *mut u8 = ptr::null_mut();
        let mut frame_max = 0u32;
        let lz4_ok = pg_lz4_supported();
        let (mut positions, mut ndocs) = (true, 0u64);
        for i in 0..nr {
            let r = &mut *rd.add(i);
            r.idx = i as i32;
            r.khi = u64::MAX;
            r.io.spool = crate::runs::entry::run_open_read_res(*runs.add(i))?;
            io_seek_phys_rs(&mut r.io, 0)?;
            let mut used_lz4 = false;
            if lz4_ok {
                let mut magic = 0u32;
                let got = io_read_rs(&mut r.io, (&raw mut magic).cast(), size_of::<u32>())?;
                if got == size_of::<u32>() && magic == RUN_LZ4_MAGIC {
                    let mut frame = 0u32;
                    io_read_exact_rs(&mut r.io, (&raw mut frame).cast(), size_of::<u32>())?;
                    if (frame as usize) < BLCKSZ || (frame as usize) > IO_BUF {
                        return Err(SiftError::invariant("sift: invalid compressed build run frame size"));
                    }
                    r.io.lz4 = true;
                    r.io.cap = frame as i32;
                    r.io.buf = pg_alloc_res(None, frame as usize, false, false)?;
                    if frame > frame_max {
                        frame_max = frame;
                        let bound = pg_lz4_bound(frame_max as i32).max(1) as usize;
                        compressed = if compressed.is_null() {
                            pg_alloc_res(None, bound, false, false)?
                        } else {
                            repalloc_res(compressed, bound, false)?
                        };
                    }
                    r.io.cbuf = compressed;
                    used_lz4 = true;
                } else {
                    io_seek_phys_rs(&mut r.io, 0)?;
                }
            }
            if !used_lz4 {
                r.io.cap = reader_buf(budget, nruns);
                r.io.buf = pg_alloc_res(None, r.io.cap as usize, false, false)?;
            }
            r.dleft = io_get_varint_rs(&mut r.io)?;
            r.haspos = io_get_varint_rs(&mut r.io)? != 0;
            r.nf = io_get_varint_rs(&mut r.io)? as i32;
            r.attr_layout = io_get_varint_rs(&mut r.io)? as u16;
            let r0 = &*rd;
            if r.attr_layout != r0.attr_layout {
                return Err(SiftError::invariant("sift: inconsistent captured attributes in build runs"));
            }
            if r.nf != r0.nf {
                return Err(SiftError::invariant("sift: runs with different field counts cannot merge"));
            }
            ndocs += r.dleft;
            positions &= r.haspos;
        }
        if lz4_ok {
            for i in 0..nr {
                let r = &mut *rd.add(i);
                if r.io.lz4 {
                    r.io.cbuf = compressed;
                }
            }
        }
        Ok((rd, positions, ndocs))
    }
}

#[cfg(feature = "host-pg")]
pub(crate) struct BuildInput<'a> {
    io: &'a mut CRunIO,
    positions: bool,
}

#[cfg(feature = "host-pg")]
impl sift_bm25::write::RunInput for BuildInput<'_> {
    fn byte(&mut self) -> Result<u8, SiftError> {
        io_byte_rs(self.io)
    }

    fn number(&mut self) -> Result<u64, SiftError> {
        io_get_varint_rs(self.io)
    }

    fn term_positions(&mut self) -> Result<bool, SiftError> {
        let present = self.number()? != 0;
        if present && !self.positions {
            return Err(SiftError::invariant("sift: corrupt build run (positions in a run without)"));
        }
        Ok(present)
    }

    #[cfg(feature = "testing")]
    fn merged_term(count: u32, df: u64) -> Result<(), SiftError> {
        crate::planner_maintenance::segment_diagnostics::test_merge_term_rs(count, df)
    }
}

#[cfg(feature = "host-pg")]
impl CRunReader {
    /// # Safety
    /// The reader must be open and its run must stay open until the input is consumed.
    pub(crate) unsafe fn build_input(&mut self) -> Result<sift_bm25::write::Run<BuildInput<'_>>, SiftError> {
        use sift_bm25::segment::attributes::AttributeLayout;
        use sift_bm25::write::{Run, RunInfo};
        let attributes = AttributeLayout::new(io::attr_cols(self.attr_layout), attr_intlike(self.attr_layout))?;
        let info = RunInfo { docs: self.dleft, fields: self.nf as usize, attributes };
        Ok(Run { info, bytes: BuildInput { io: &mut self.io, positions: self.haspos } })
    }
}
