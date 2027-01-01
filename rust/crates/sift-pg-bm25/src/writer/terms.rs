use super::CSiftSegmentWriter;
use super::attrs::{report_write, sw_pad4, write_segfmt};
use super::sb::{postw_open, start_terms};
use super::taken;
use crate::runs::RunSpool;
use crate::seg_abi::{
    CSiftScoreRef, SIFT_FIELD_BASE, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_SEC_POSTINGS, SIFT_SEG_POSITIONS,
    SIFT_SEGFMT_FIELDLIVE, SIFT_TERM_INLINE, SIFT_TERM_POS, seg_live_write, seg_live2_write, seg_sw_finish,
    seg_sw_tell, seg_wt_write_seghdr, sift_field_term,
};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
pub(crate) unsafe fn begin_term<'a>(
    w: &'a mut CSiftSegmentWriter<'_>,
    term: &[u8],
) -> Result<&'a mut crate::postw_api::CSiftPostingWriter, SiftError> {
    unsafe {
        if w.postings_writer.is_none() {
            if w.range.is_some() {
                postw_open(w)?;
            } else {
                start_terms(w)?;
            }
        }
        if term.is_empty() || term.len() > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::invariant("sift: invalid term length"));
        }
        let b0 = term[0];
        let field = if sift_field_term(b0, SIFT_MAX_FIELDS) { c_int::from(b0 - SIFT_FIELD_BASE) } else { -1 };
        let writer = w.postings_writer.as_deref_mut().ok_or_else(missing_postings)?;
        writer.field(field);
        w.term[..term.len()].copy_from_slice(term);
        w.termlen = term.len() as i32;
        Ok(writer)
    }
}
pub(crate) unsafe fn end_term(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    unsafe {
        let writer = w.postings_writer.as_deref_mut().ok_or_else(missing_postings)?;
        if let Some(range) = w.range {
            let term = &w.term[..w.termlen as usize];
            if range.streaming() {
                writer.end_term(Some(&mut |info| write_entry(range, term, info)))?;
            } else {
                let info = writer.end_term(None)?;
                w.postings += u64::from(info.df);
                write_entry(range, term, &info)?;
                w.nterms += 1;
            }
            return Ok(());
        }
        let info = writer.end_term(None)?;
        w.postings += u64::from(info.df);
        w.dictionary.as_mut().ok_or_else(missing_dictionary)?.add(&w.term[..w.termlen as usize], &info)?;
        w.nterms += 1;
        if (w.nterms & 1023) == 0 {
            report_write(w)?;
        }
    }
    Ok(())
}
pub trait RangeSink: core::fmt::Debug {
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), SiftError>;
    fn streaming(&self) -> bool;
}
impl RangeSink for RunSpool {
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), SiftError> {
        self.write(bytes)
    }
    fn streaming(&self) -> bool {
        false
    }
}

unsafe fn write_entry(sink: &dyn RangeSink, term: &[u8], info: &SiftTermInfo) -> Result<(), SiftError> {
    sink.write_bytes(&[term.len() as u8])?;
    sink.write_bytes(term)?;
    sink.write_bytes(&info.range_bytes())?;
    if info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS) == (SIFT_TERM_INLINE | SIFT_TERM_POS) {
        sink.write_bytes(unsafe { crate::guard::opt_slice(info.inline_pos, info.pos_len as usize) })?;
    }
    Ok(())
}

pub unsafe fn sift_segw_begin_range<'cx>(
    post: &'cx mut sift_pg_base::abi::engine::CStreamWriter,
    range: &'cx dyn RangeSink,
    score: &CSiftScoreRef,
    mcxt: &'cx sift_abi::HostMemCtx,
    f21: bool,
) -> Result<&'cx mut CSiftSegmentWriter<'cx>, SiftError> {
    unsafe {
        let w = CSiftSegmentWriter::allocate(Some(mcxt))?;
        w.fmt = write_segfmt(f21);
        w.mcxt = Some(mcxt);
        w.rf = *score;
        w.termlen = -1;
        w.sw = post;
        w.range = Some(range);
        Ok(w)
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn receive_term(
    w: &mut CSiftSegmentWriter<'_>,
    term: &[u8],
    mut info: SiftTermInfo,
    mut read: impl FnMut(&mut [u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut buf = [0u8; 4096];
    unsafe {
        let info_ref = &mut info;
        if w.postings_writer.is_none() {
            start_terms(w)?;
        }
        if (info_ref.flags & SIFT_TERM_INLINE) != 0 {
            info_ref.inline_pos = buf.as_ptr();
            if (info_ref.flags & SIFT_TERM_POS) != 0 {
                if (info_ref.pos_len as usize) > buf.len() {
                    return Err(SiftError::invariant("sift: oversized inline posting positions"));
                }
                read(&mut buf[..info_ref.pos_len as usize])?;
            }
        } else {
            sw_pad4(&mut *w.sw)?;
            info_ref.post_off = seg_sw_tell(&*w.sw);
            let mut left = info_ref.post_len;
            while left > 0 {
                let n = (left as usize).min(buf.len());
                read(&mut buf[..n])?;
                crate::seg_abi::seg_sw_write(&mut *w.sw, &buf[..n])?;
                left -= n as u64;
            }
        }
        w.dictionary.as_mut().ok_or_else(missing_dictionary)?.add(term, &info)?;
        w.nterms += 1;
        if (w.nterms & 1023) == 0 {
            report_write(w)?;
        }
    }
    Ok(())
}
fn missing_postings() -> SiftError {
    SiftError::invariant("sift: segment posting writer is not open")
}
fn missing_dictionary() -> SiftError {
    SiftError::invariant("sift: segment dictionary is not open")
}
pub fn sift_segw_adopt_fst(w: &mut CSiftSegmentWriter<'_>, spool: RunSpool, estimate: u64) -> Result<(), SiftError> {
    w.dictionary.as_mut().ok_or_else(missing_dictionary)?.adopt(spool, estimate);
    Ok(())
}

pub fn sift_segw_range_entry(
    ent: &RunSpool,
    term: &mut [u8; SIFT_MAX_TERM_BYTES],
) -> Result<(c_int, SiftTermInfo), SiftError> {
    let mut len = [0u8; 1];
    ent.read(&mut len)?;
    ent.read(&mut term[..usize::from(len[0])])?;
    let mut bytes = [0u8; size_of::<SiftTermInfo>()];
    ent.read(&mut bytes)?;
    Ok((c_int::from(len[0]), SiftTermInfo::from_range_bytes(bytes)))
}

pub unsafe fn sift_segw_adopt_range(
    w: &mut CSiftSegmentWriter<'_>,
    post: RunSpool,
    ent: &RunSpool,
    nterms: u64,
    r: &CSiftScoreRef,
) -> Result<(), SiftError> {
    unsafe {
        let post_len = post.len();
        if w.postings_writer.is_none() {
            start_terms(w)?;
        }
        let avg_eq = w.rf.avgdl == r.avgdl
            && w.rf.avgdl_ref.iter().zip(r.avgdl_ref.iter()).all(|(a, b)| a.to_bits() == b.to_bits());
        if !avg_eq {
            return Err(SiftError::invariant("sift: segment ranges have different average lengths than its documents"));
        }
        if post_len > 0 {
            sw_pad4(&mut *w.sw)?;
            post.drain_into(&mut *w.sw)?;
        } else {
            drop(post);
        }
        report_write(w)?;
        let base = seg_sw_tell(&*w.sw) - post_len;
        ent.rewind()?;
        let mut pos_buf: Vec<u8> = Vec::new();
        for _ in 0..nterms {
            let mut term = [0u8; SIFT_MAX_TERM_BYTES];
            let (tlen, mut info) = sift_segw_range_entry(ent, &mut term)?;
            if (info.flags & SIFT_TERM_INLINE) != 0 {
                if (info.flags & SIFT_TERM_POS) != 0 {
                    let need = info.pos_len as usize;
                    if pos_buf.len() < need {
                        pos_buf.resize(need.max(256), 0);
                    }
                    ent.read(&mut pos_buf[..need])?;
                }
                info.inline_pos = if pos_buf.is_empty() { ptr::null() } else { pos_buf.as_ptr() };
            } else {
                info.post_off += base;
            }
            w.dictionary.as_mut().ok_or_else(missing_dictionary)?.add(&term[..tlen as usize], &info)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_segw_finish(
    w: *mut CSiftSegmentWriter<'_>,
    entry: *mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        if w.postings_writer.is_none() {
            start_terms(w)?;
        }
        w.hdr.sections[SIFT_SEC_POSTINGS].len = seg_sw_tell(&*w.sw) - w.hdr.sections[SIFT_SEC_POSTINGS].off;
        report_write(w)?;
        let nslots = w.dictionary.take().ok_or_else(missing_dictionary)?.finish(&mut *w.sw, &mut w.hdr)?;
        report_write(w)?;
        let (ext, n) = seg_sw_finish(&mut *w.sw)?;
        let nsb = w.hdr.sb_hi - w.hdr.sb_lo + 1;
        if w.liverows.is_some() {
            let fields = w.fmt >= SIFT_SEGFMT_FIELDLIVE && w.nf > 0;
            (w.hdr.live_first, w.hdr.live_npages) =
                seg_live2_write(w.wt, w.seg_gen, nsb, nslots, taken(&mut w.reg)?, taken(&mut w.liverows)?, fields)?;
        } else {
            (w.hdr.live_first, w.hdr.live_npages) = seg_live_write(w.wt, w.seg_gen, nsb, w.ndocs)?;
        }
        w.hdr.seg_gen = w.seg_gen;
        w.hdr.ndocs = w.ndocs;
        w.hdr.sum_dl = w.sum_dl;
        w.hdr.avgdl_ref = w.rf.avgdl;
        w.hdr.nextents = n as u32;
        let mut blocks = 1u64 + u64::from(w.hdr.live_npages);
        for i in 0..(n.max(0) as usize) {
            blocks += u64::from((*ext.add(i)).nblocks);
        }
        let hdr_blk = seg_wt_write_seghdr(&*w.wt, &w.hdr, crate::guard::opt_slice(ext, n as usize))?;
        *entry = SiftSegEntry {
            seg_gen: w.seg_gen,
            kind: SIFT_SEG_IMMUTABLE,
            format: w.fmt,
            flags: if w.positions { SIFT_SEG_POSITIONS } else { 0 },
            header_blk: hdr_blk,
            sb_lo: w.hdr.sb_lo,
            sb_hi: w.hdr.sb_hi,
            reserved: 0,
            pad: 0,
            ndocs: w.ndocs,
            sum_dl: w.sum_dl,
            bytes: blocks * (BLCKSZ as u64),
        };
        #[cfg(feature = "host-pg")]
        drop(w.columns.take());
    }
    Ok(())
}
