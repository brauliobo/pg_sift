use super::io::{
    attr_intlike, io_byte_rs, io_flush_rs, io_get_varint_rs, io_read_exact_rs, io_read_rs, io_seek_phys_rs,
    io_varint_rs, io_write_rs, reader_buf,
};
use super::*;
use crate::host::{alloc_typed, check_interrupts_err, pg_alloc_res, pg_lz4_bound, pg_lz4_supported, repalloc_res};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::unzigzag;
use sift_host::SiftError;
pub(crate) fn run_sample_rs(io: &mut CRunIO, term: &[u8]) -> Result<(), SiftError> {
    let at = io.off + io.len as u64;
    if io.nsmp > 0 && at.saturating_sub(io.smp_at) < runs_test_sample_bytes() {
        return Ok(());
    }
    if io.lz4 {
        io_flush_rs(io)?;
    }
    let samples = match &mut io.samples {
        Some(samples) => samples,
        empty => empty.insert(unsafe { RunSpool::local(io.cap as usize)? }),
    };
    use sift_abi::varint::write_varint;
    let mut record = [0u8; SIFT_MAX_TERM_BYTES + 30];
    let mut n = write_varint(&mut record, term.len() as u64);
    record[n..n + term.len()].copy_from_slice(term);
    n += term.len();
    n += write_varint(&mut record[n..], if io.lz4 { io.phys_off } else { at });
    n += write_varint(&mut record[n..], at);
    samples.write(&record[..n])?;
    io.smp_at = at;
    io.nsmp += 1;
    Ok(())
}
pub fn sift_rs_r3_run_finish(run: &mut CSiftRun, io: &mut CRunIO) -> Result<(), SiftError> {
    runs_visit_finish();
    let end = io.off + io.len as u64;
    io_varint_rs(io, 0)?;
    io_flush_rs(io)?;
    run.trailer = io.phys_off;
    io.lz4 = false;
    io_varint_rs(io, u64::from(io.nsmp))?;
    io_varint_rs(io, end)?;
    io_flush_rs(io)?;
    if let Some(samples) = io.samples.take() {
        let mut left = samples.len();
        samples.rewind()?;
        while left > 0 {
            let n = left.min(io.cap as u64) as usize;
            let buf = unsafe { crate::guard::opt_slice_mut(io.buf, n) };
            samples.read(buf)?;
            io_write_rs(io, buf)?;
            left -= n as u64;
            check_interrupts_err()?;
        }
    }
    let spool = io.spool.take().ok_or_else(|| SiftError::invariant("sift: finishing an unopened build run"))?;
    if run.files.fileset.is_none() {
        spool.rewind()?;
        run.spool = Some(spool);
    } else {
        run.storage = spool.export()?;
    }
    Ok(())
}
pub(super) fn reader_next_term_rs(rd: &mut CRunReader<'_>) -> Result<(), SiftError> {
    unsafe {
        if let Some(cursor) = rd.sc.as_deref_mut() {
            let Some((term, df, haspos)) = cursor.next_term()? else {
                rd.len = 0;
                return Ok(());
            };
            rd.len = term.len() as i32;
            rd.term[..term.len()].copy_from_slice(term);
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
pub(super) fn reader_next_doc_rs(rd: &mut CRunReader<'_>) -> Result<bool, SiftError> {
    unsafe {
        if let Some(cursor) = rd.sc.as_deref_mut() {
            let Some((key, dl, fdl)) = cursor.next_doc()? else { return Ok(false) };
            rd.dkey = key;
            rd.ddl = dl;
            rd.dfdl[..fdl.len()].copy_from_slice(fdl);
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
pub(super) fn post_read_rs(rd: &mut CRunReader<'_>, mut dst: Option<&mut [u8]>) -> Result<usize, SiftError> {
    let mut n = 0usize;
    let cap = dst.as_ref().map_or(BLCKSZ, |buf| buf.len());
    while rd.pos_left != 0 && n < cap {
        let c = io_byte_rs(&mut rd.io)?;
        if let Some(buf) = &mut dst {
            buf[n] = c;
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
    Ok(n)
}
pub(super) fn post_next_rs(rd: &mut CRunReader<'_>) -> Result<bool, SiftError> {
    unsafe {
        if let Some(cursor) = rd.sc.as_deref_mut() {
            let Some((key, tf, dl)) = cursor.next_posting()? else { return Ok(false) };
            rd.pkey = key;
            rd.ptf = tf;
            rd.pdl = dl;
            return Ok(true);
        }
        while rd.pos_left != 0 {
            post_read_rs(rd, None)?;
            check_interrupts_err()?;
        }
        if rd.pleft == 0 {
            return Ok(false);
        }
        let v = io_get_varint_rs(&mut rd.io)?;
        rd.ptf = if (v & 1) != 0 { io_byte_rs(&mut rd.io)? } else { 1 };
        rd.pkey = rd.pkey.wrapping_add(v >> 1);
        rd.pdl = io_get_varint_rs(&mut rd.io)? as u16;
        rd.pos_header = rd.thaspos;
        rd.pos_left = u64::from(rd.thaspos);
        rd.pleft -= 1;
    }
    Ok(true)
}
pub unsafe fn sift_rs_r3_runs_open_readers<'a>(
    runs: &'a mut [&mut CSiftRun],
    budget: usize,
) -> Result<(&'a mut [CRunReader<'a>], bool, u64), SiftError> {
    unsafe {
        let nr = runs.len();
        let nruns = nr as i32;
        let rd = alloc_typed::<CRunReader<'_>>(None, nr.max(1), true, false)?.as_mut_ptr().cast::<CRunReader<'_>>();
        let rd = crate::guard::opt_slice_mut(rd, nr);
        let mut layout = None;
        let mut compressed: *mut u8 = ptr::null_mut();
        let mut frame_max = 0u32;
        let mut scratch_len = 0;
        let lz4_ok = pg_lz4_supported();
        let (mut positions, mut ndocs) = (true, 0u64);
        for (i, (r, run)) in rd.iter_mut().zip(runs.iter_mut()).enumerate() {
            r.idx = i as i32;
            r.khi = u64::MAX;
            r.io.spool = Some(crate::runs::entry::run_open_read(run)?);
            io_seek_phys_rs(&mut r.io, 0)?;
            let mut used_lz4 = false;
            if lz4_ok {
                let mut magic = [0u8; 4];
                let got = io_read_rs(&mut r.io, &mut magic)?;
                if got == size_of::<u32>() && u32::from_ne_bytes(magic) == RUN_LZ4_MAGIC {
                    let mut frame = [0u8; 4];
                    io_read_exact_rs(&mut r.io, &mut frame)?;
                    let frame = u32::from_ne_bytes(frame);
                    if (frame as usize) < BLCKSZ || (frame as usize) > IO_BUF {
                        return Err(SiftError::invariant("sift: invalid compressed build run frame size"));
                    }
                    r.io.lz4 = true;
                    r.io.cap = frame as i32;
                    r.io.buf = pg_alloc_res(None, frame as usize, true, false)?.as_mut_ptr().cast();
                    if frame > frame_max {
                        frame_max = frame;
                        let bound = pg_lz4_bound(frame_max as i32).max(1) as usize;
                        compressed = if compressed.is_null() {
                            pg_alloc_res(None, bound, true, false)?.as_mut_ptr().cast()
                        } else {
                            let grown = repalloc_res(
                                crate::guard::opt_slice_mut(compressed.cast(), scratch_len),
                                bound,
                                false,
                            )?;
                            grown[scratch_len..].fill(core::mem::MaybeUninit::new(0));
                            grown.as_mut_ptr().cast()
                        };
                        scratch_len = bound;
                    }
                    r.io.cbuf = compressed;
                    used_lz4 = true;
                } else {
                    io_seek_phys_rs(&mut r.io, 0)?;
                }
            }
            if !used_lz4 {
                r.io.cap = reader_buf(budget, nruns);
                r.io.buf = pg_alloc_res(None, r.io.cap as usize, true, false)?.as_mut_ptr().cast();
            }
            r.dleft = io_get_varint_rs(&mut r.io)?;
            r.haspos = io_get_varint_rs(&mut r.io)? != 0;
            r.nf = io_get_varint_rs(&mut r.io)? as i32;
            r.attr_layout = io_get_varint_rs(&mut r.io)? as u16;
            let (attr_layout, nf) = *layout.get_or_insert((r.attr_layout, r.nf));
            if r.attr_layout != attr_layout {
                return Err(SiftError::invariant("sift: inconsistent captured attributes in build runs"));
            }
            if r.nf != nf {
                return Err(SiftError::invariant("sift: runs with different field counts cannot merge"));
            }
            ndocs += r.dleft;
            positions &= r.haspos;
        }
        if lz4_ok {
            for r in rd.iter_mut() {
                if r.io.lz4 {
                    r.io.cbuf = compressed;
                }
            }
        }
        Ok((rd, positions, ndocs))
    }
}

#[cfg(feature = "host-pg")]
pub(crate) struct BuildInput<'a, 's> {
    io: &'a mut InputIo<'s>,
    positions: bool,
}

#[cfg(feature = "host-pg")]
impl sift_bm25::write::RunInput for BuildInput<'_, '_> {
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
impl<'s> CRunReader<'s> {
    /// # Safety
    /// The reader must be open and its run must stay open until the input is consumed.
    pub(crate) fn build_input(&mut self) -> Result<sift_bm25::write::Run<BuildInput<'_, 's>>, SiftError> {
        use sift_bm25::segment::attributes::AttributeLayout;
        use sift_bm25::write::{Run, RunInfo};
        let attributes = AttributeLayout::new(io::attr_cols(self.attr_layout), attr_intlike(self.attr_layout))?;
        let info = RunInfo { docs: self.dleft, fields: self.nf as usize, attributes };
        Ok(Run { info, bytes: BuildInput { io: &mut self.io, positions: self.haspos } })
    }
}
