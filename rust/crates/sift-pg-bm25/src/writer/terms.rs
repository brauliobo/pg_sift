use super::CSiftSegmentWriter;
use super::attrs::{report_write, sw_pad4, write_segfmt};
use super::sb::{postw_open, start_terms};
use crate::host::{alloc_typed, pg_spool_close, spool_read, spool_rewind, spool_write};
use crate::seg_abi::{
    CSiftScoreRef, SIFT_FIELD_BASE, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_SEC_POSTINGS,
    SIFT_SEG_POSITIONS, SIFT_SEGFMT_FIELDLIVE, SIFT_TERM_INLINE, SIFT_TERM_POS,
    seg_call_attr_close, seg_call_read_term, seg_dictw_adopt_fst, seg_live_write, seg_live2_write,
    seg_postw_emit_term, seg_sw_finish, seg_sw_tell, seg_sw_write, seg_sw_write_spool,
    seg_wt_write_seghdr, sift_field_term,
};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
pub unsafe fn sift_rs_r3_segw_begin_term(
    w: *mut CSiftSegmentWriter,
    term: *const u8,
    len: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let w = &mut *w;
        if w.pw.is_null() {
            if !w.ent.is_null() || w.emit.is_some() {
                postw_open(w);
            } else {
                start_terms(w)?;
            }
        }
        if len < 1 || (len as usize) > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::invariant("sift: invalid term length"));
        }
        let b0 = *term;
        let field = if sift_field_term(b0, SIFT_MAX_FIELDS) {
            c_int::from(b0 - SIFT_FIELD_BASE)
        } else {
            -1
        };
        crate::postw_api::sift_postw_field(w.pw.cast(), field);
        sift_pg_base::guard::copy_opt(term, w.term.as_mut_ptr(), len.max(0) as usize);
        w.termlen = len;
        Ok(w.pw)
    }
}
unsafe extern "C" fn emit_term_trampoline(arg: *mut c_void, info: *const SiftTermInfo) {
    unsafe {
        let w = &*arg.cast::<CSiftSegmentWriter>();
        if let Some(cb) = w.emit {
            cb(w.emit_arg, w.term.as_ptr(), w.termlen, info);
        }
    }
}
pub unsafe fn sift_rs_r3_segw_end_term(w: *mut CSiftSegmentWriter) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        if w.emit.is_some() {
            return seg_postw_emit_term(w.pw, emit_term_trampoline, core::ptr::from_mut(w).cast());
        }
        let mut info: SiftTermInfo = sift_pg_base::zero::FromZeros::new_zeroed();
        crate::postw_api::postw_end_term(w.pw.cast(), &raw mut info)?;
        w.postings += u64::from(info.df);
        if !w.ent.is_null() {
            let tlen = w.termlen as u8;
            spool_write(w.ent, (&raw const tlen).cast(), 1)?;
            spool_write(w.ent, w.term.as_ptr().cast(), usize::from(tlen))?;
            spool_write(w.ent, (&raw const info).cast(), size_of::<SiftTermInfo>())?;
            if (info.flags & SIFT_TERM_INLINE) != 0 && (info.flags & SIFT_TERM_POS) != 0 {
                spool_write(w.ent, info.inline_pos.cast(), info.pos_len as usize)?;
            }
            w.nterms += 1;
            return Ok(());
        }
        crate::dict_api::dict_add(
            w.dw.cast(),
            w.term.as_ptr().cast(),
            w.termlen,
            &raw const info,
        )?;
        w.nterms += 1;
        if (w.nterms & 1023) == 0 {
            report_write(w)?;
        }
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_segw_begin_range(
    post: *mut sift_pg_base::abi::engine::CStreamWriter,
    ent: *mut c_void,
    emit: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    emit_arg: *mut c_void,
    rf: *const CSiftScoreRef,
    mcxt: *mut sift_abi::HostMemCtx,
    f21: bool,
) -> Result<*mut CSiftSegmentWriter, SiftError> {
    unsafe {
        let raw = alloc_typed::<CSiftSegmentWriter>(mcxt, 1, true, false)?;
        let w = &mut *raw;
        w.fmt = write_segfmt(f21);
        w.mcxt = mcxt;
        w.rf = *rf;
        w.termlen = -1;
        w.sw = post;
        w.ent = ent;
        w.emit = emit;
        w.emit_arg = emit_arg;
        Ok(raw)
    }
}
pub unsafe fn sift_rs_r3_segw_receive_term(
    w: *mut CSiftSegmentWriter,
    term: *const u8,
    len: c_int,
    info: *mut SiftTermInfo,
    read_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut buf = [0u8; 4096];
    unsafe {
        let w = &mut *w;
        let info_ref = &mut *info;
        if w.pw.is_null() {
            start_terms(w)?;
        }
        if (info_ref.flags & SIFT_TERM_INLINE) != 0 {
            info_ref.inline_pos = buf.as_ptr();
            if (info_ref.flags & SIFT_TERM_POS) != 0 {
                if (info_ref.pos_len as usize) > buf.len() {
                    return Err(SiftError::invariant(
                        "sift: oversized inline posting positions",
                    ));
                }
                seg_call_read_term(read_cb, arg, buf.as_mut_ptr(), info_ref.pos_len as usize)?;
            }
        } else {
            sw_pad4(w.sw)?;
            info_ref.post_off = seg_sw_tell(w.sw);
            let mut left = info_ref.post_len;
            while left > 0 {
                let n = (left as usize).min(buf.len());
                seg_call_read_term(read_cb, arg, buf.as_mut_ptr(), n)?;
                seg_sw_write(w.sw, buf.as_ptr().cast(), n)?;
                left -= n as u64;
            }
        }
        crate::dict_api::dict_add(w.dw.cast(), term.cast(), len, info)?;
        w.nterms += 1;
        if (w.nterms & 1023) == 0 {
            report_write(w)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_segw_adopt_fst(
    w: *mut CSiftSegmentWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
    estimate: u64,
) {
    unsafe { seg_dictw_adopt_fst((*w).dw, sp, estimate) };
}
pub unsafe fn sift_rs_r3_segw_range_entry(
    ent: *mut c_void,
    term: *mut u8,
    info: *mut SiftTermInfo,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut tlen = 0u8;
        spool_read(ent, (&raw mut tlen).cast(), 1)?;
        spool_read(ent, term.cast(), usize::from(tlen))?;
        spool_read(ent, info.cast(), size_of::<SiftTermInfo>())?;
        Ok(c_int::from(tlen))
    }
}
pub unsafe fn sift_rs_r3_segw_adopt_range(
    w: *mut CSiftSegmentWriter,
    post: *mut c_void,
    ent: *mut c_void,
    nterms: u64,
    rf: *const CSiftScoreRef,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        let r = &*rf;
        let post_len = sift_pg_core::sys::runtime::spool::sift_spool_len(post.cast());
        if w.pw.is_null() {
            start_terms(w)?;
        }
        let avg_eq = w.rf.avgdl == r.avgdl
            && w.rf
                .avgdl_ref
                .iter()
                .zip(r.avgdl_ref.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits());
        if !avg_eq {
            return Err(SiftError::invariant(
                "sift: segment ranges have different average lengths than its documents",
            ));
        }
        if post_len > 0 {
            sw_pad4(w.sw)?;
            seg_sw_write_spool(w.sw, post.cast())?;
        } else {
            pg_spool_close(post);
        }
        report_write(w)?;
        let base = seg_sw_tell(w.sw) - post_len;
        spool_rewind(ent)?;
        let mut pos_buf: Vec<u8> = Vec::new();
        for _ in 0..nterms {
            let mut info: SiftTermInfo = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut term = [0u8; SIFT_MAX_TERM_BYTES];
            let tlen = sift_rs_r3_segw_range_entry(ent, term.as_mut_ptr(), &raw mut info)?;
            if (info.flags & SIFT_TERM_INLINE) != 0 {
                if (info.flags & SIFT_TERM_POS) != 0 {
                    let need = info.pos_len as usize;
                    if pos_buf.len() < need {
                        pos_buf.resize(need.max(256), 0);
                    }
                    spool_read(ent, pos_buf.as_mut_ptr().cast(), need)?;
                }
                info.inline_pos = if pos_buf.is_empty() {
                    ptr::null()
                } else {
                    pos_buf.as_ptr()
                };
            } else {
                info.post_off += base;
            }
            crate::dict_api::dict_add(w.dw.cast(), term.as_ptr().cast(), tlen, &raw const info)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_segw_finish(
    w: *mut CSiftSegmentWriter,
    entry: *mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        if w.pw.is_null() {
            start_terms(w)?;
        }
        w.hdr.sections[SIFT_SEC_POSTINGS].len =
            seg_sw_tell(w.sw) - w.hdr.sections[SIFT_SEC_POSTINGS].off;
        report_write(w)?;
        let nslots = crate::dict_api::dict_writer_finish(w.dw.cast(), &raw mut w.hdr)?;
        report_write(w)?;
        let (mut ext, mut n) = (ptr::null_mut(), 0);
        seg_sw_finish(w.sw, &raw mut ext, &raw mut n)?;
        let nsb = w.hdr.sb_hi - w.hdr.sb_lo + 1;
        if !w.liverows.is_null() {
            let fields = w.fmt >= SIFT_SEGFMT_FIELDLIVE && w.nf > 0;
            seg_live2_write(
                w.wt,
                w.seg_gen,
                nsb,
                nslots,
                w.reg.cast(),
                w.liverows.cast(),
                fields,
                &raw mut w.hdr.live_first,
                &raw mut w.hdr.live_npages,
            )?;
            w.liverows = ptr::null_mut();
        } else {
            seg_live_write(
                w.wt,
                w.seg_gen,
                nsb,
                w.ndocs,
                &raw mut w.hdr.live_first,
                &raw mut w.hdr.live_npages,
            )?;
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
        let hdr_blk = seg_wt_write_seghdr(w.wt, &raw const w.hdr, ext, n)?;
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
        if let Some(close_cb) = w.attr.close {
            seg_call_attr_close(close_cb, w.attr.arg)?;
        }
    }
    Ok(())
}
