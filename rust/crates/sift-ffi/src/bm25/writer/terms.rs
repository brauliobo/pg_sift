//! Term/range ingestion and segment finalization C-ABI entrypoints for `CSiftSegmentWriter`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftExtent;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::{SiftSegEntry, SiftTermInfo};

use crate::bm25::host::{
    r3_host_spool_close, r3_host_spool_len, r3_host_spool_read, r3_host_spool_rewind,
    r3_host_spool_write, set_err,
};
use crate::bm25::seg_abi::{
    CSiftScoreRef, SIFT_FIELD_BASE, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_SEC_POSTINGS,
    SIFT_SEG_POSITIONS, SIFT_SEGFMT_FIELDLIVE, SIFT_TERM_INLINE, SIFT_TERM_POS,
    r3_seg_call_attr_close, r3_seg_call_read_term, r3_seg_dictw_add, r3_seg_dictw_adopt_fst,
    r3_seg_dictw_finish, r3_seg_dictw_nslots, r3_seg_live_write, r3_seg_live2_write,
    r3_seg_postw_emit_term, r3_seg_postw_end_term, r3_seg_postw_field, r3_seg_sw_finish,
    r3_seg_sw_tell, r3_seg_sw_write, r3_seg_sw_write_spool, r3_seg_wt_write_seghdr,
    sift_field_term,
};

use super::CSiftSegmentWriter;
use super::attrs::{report_write, sw_pad4, write_segfmt};
use super::sb::{postw_open, start_terms};

/// # Safety
/// `w`, `term`, and `out_pw` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_begin_term(
    w: *mut CSiftSegmentWriter,
    term: *const u8,
    len: c_int,
    out_pw: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let w = &mut *w;
        if w.pw.is_null() {
            let r = if !w.ent.is_null() || w.emit.is_some() {
                postw_open(w, err)
            } else {
                start_terms(w, err)
            };
            if let Err(st) = r {
                return st;
            }
        }
        if len < 1 || (len as usize) > SIFT_MAX_TERM_BYTES {
            return set_err(err, SiftStatus::ErrInvariant, "sift: invalid term length");
        }
        let b0 = *term;
        let field = if sift_field_term(b0, SIFT_MAX_FIELDS) {
            c_int::from(b0 - SIFT_FIELD_BASE)
        } else {
            -1
        };
        r3_seg_postw_field(w.pw, field);
        ptr::copy_nonoverlapping(term, w.term.as_mut_ptr(), len as usize);
        w.termlen = len;
        *out_pw = w.pw;
    }
    SiftStatus::Ok
}

unsafe extern "C" fn emit_term_trampoline(arg: *mut c_void, info: *const SiftTermInfo) {
    // SAFETY: `arg` is `&CSiftSegmentWriter` with `emit.is_some()`.
    unsafe {
        let w = &*arg.cast::<CSiftSegmentWriter>();
        if let Some(cb) = w.emit {
            cb(w.emit_arg, w.term.as_ptr(), w.termlen, info);
        }
    }
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_end_term(
    w: *mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `w`.
    unsafe {
        let w = &mut *w;
        if w.emit.is_some() {
            return r3_seg_postw_emit_term(
                w.pw,
                emit_term_trampoline,
                (w as *mut CSiftSegmentWriter).cast(),
                err,
            );
        }
        let mut info = core::mem::zeroed::<SiftTermInfo>();
        crate::try_status!(r3_seg_postw_end_term(w.pw, &raw mut info, err));
        w.postings += u64::from(info.df);
        if !w.ent.is_null() {
            let tlen = w.termlen as u8;
            crate::try_status!(r3_host_spool_write(w.ent, (&raw const tlen).cast(), 1, err));
            crate::try_status!(r3_host_spool_write(
                w.ent,
                w.term.as_ptr().cast(),
                usize::from(tlen),
                err
            ));
            crate::try_status!(r3_host_spool_write(
                w.ent,
                (&raw const info).cast(),
                size_of::<SiftTermInfo>(),
                err,
            ));
            if (info.flags & SIFT_TERM_INLINE) != 0 && (info.flags & SIFT_TERM_POS) != 0 {
                crate::try_status!(r3_host_spool_write(
                    w.ent,
                    info.inline_pos.cast(),
                    info.pos_len as usize,
                    err
                ));
            }
            w.nterms += 1;
            return SiftStatus::Ok;
        }
        let st = r3_seg_dictw_add(w.dw, w.term.as_ptr(), w.termlen, &raw const info, err);
        crate::try_status!(st);
        w.nterms += 1;
        if (w.nterms & 1023) == 0
            && let Err(st) = report_write(w, err)
        {
            return st;
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_segw_begin_range(
    post: *mut c_void,
    ent: *mut c_void,
    emit: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    emit_arg: *mut c_void,
    rf: *const CSiftScoreRef,
    mcxt: *mut c_void,
    f21: bool,
    out_w: *mut *mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed writer in `mcxt`.
    unsafe {
        let raw = match crate::bm25::host::host_alloc_typed::<CSiftSegmentWriter>(
            mcxt, 1, true, false, err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let w = &mut *raw;
        w.fmt = write_segfmt(f21);
        w.mcxt = mcxt;
        w.rf = *rf;
        w.termlen = -1;
        w.sw = post;
        w.ent = ent;
        w.emit = emit;
        w.emit_arg = emit_arg;
        *out_w = raw.cast();
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_segw_receive_term(
    w: *mut CSiftSegmentWriter,
    term: *const u8,
    len: c_int,
    info: *mut SiftTermInfo,
    read_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = [0u8; 4096];
    // SAFETY: caller provides valid pointers.
    unsafe {
        let w = &mut *w;
        let info_ref = &mut *info;
        if w.pw.is_null()
            && let Err(st) = start_terms(w, err)
        {
            return st;
        }
        if (info_ref.flags & SIFT_TERM_INLINE) != 0 {
            info_ref.inline_pos = buf.as_ptr();
            if (info_ref.flags & SIFT_TERM_POS) != 0 {
                if (info_ref.pos_len as usize) > buf.len() {
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "sift: oversized inline posting positions",
                    );
                }
                crate::try_status!(r3_seg_call_read_term(
                    read_cb,
                    arg,
                    buf.as_mut_ptr(),
                    info_ref.pos_len as usize,
                    err,
                ));
            }
        } else {
            if let Err(st) = sw_pad4(w.sw, err) {
                return st;
            }
            info_ref.post_off = r3_seg_sw_tell(w.sw);
            let mut left = info_ref.post_len;
            while left > 0 {
                let n = (left as usize).min(buf.len());
                crate::try_status!(r3_seg_call_read_term(
                    read_cb,
                    arg,
                    buf.as_mut_ptr(),
                    n,
                    err
                ));
                crate::try_status!(r3_seg_sw_write(w.sw, buf.as_ptr().cast(), n, err));
                left -= n as u64;
            }
        }
        let st = r3_seg_dictw_add(w.dw, term, len, info, err);
        crate::try_status!(st);
        w.nterms += 1;
        if (w.nterms & 1023) == 0
            && let Err(st) = report_write(w, err)
        {
            return st;
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `w` and `sp` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_adopt_fst(
    w: *mut CSiftSegmentWriter,
    sp: *mut c_void,
    estimate: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe { r3_seg_dictw_adopt_fst((*w).dw, sp, estimate, err) }
}

/// # Safety
/// `ent`, `term`, `info`, `out_len` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_range_entry(
    ent: *mut c_void,
    term: *mut u8,
    info: *mut SiftTermInfo,
    out_len: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let mut tlen = 0u8;
        crate::try_status!(r3_host_spool_read(ent, (&raw mut tlen).cast(), 1, err));
        crate::try_status!(r3_host_spool_read(ent, term.cast(), usize::from(tlen), err));
        crate::try_status!(r3_host_spool_read(
            ent,
            info.cast(),
            size_of::<SiftTermInfo>(),
            err
        ));
        *out_len = c_int::from(tlen);
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_segw_adopt_range(
    w: *mut CSiftSegmentWriter,
    post: *mut c_void,
    ent: *mut c_void,
    nterms: u64,
    rf: *const CSiftScoreRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let w = &mut *w;
        let r = &*rf;
        let post_len = r3_host_spool_len(post);
        if w.pw.is_null()
            && let Err(st) = start_terms(w, err)
        {
            return st;
        }
        let avg_eq = w.rf.avgdl == r.avgdl
            && w.rf
                .avgdl_ref
                .iter()
                .zip(r.avgdl_ref.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits());
        if !avg_eq {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: segment ranges have different average lengths than its documents",
            );
        }
        if post_len > 0 {
            if let Err(st) = sw_pad4(w.sw, err) {
                return st;
            }
            crate::try_status!(r3_seg_sw_write_spool(w.sw, post, err));
        } else {
            r3_host_spool_close(post);
        }
        if let Err(st) = report_write(w, err) {
            return st;
        }
        let base = r3_seg_sw_tell(w.sw) - post_len;
        crate::try_status!(r3_host_spool_rewind(ent, err));
        let mut pos_buf: Vec<u8> = Vec::new();
        for _ in 0..nterms {
            let mut info = core::mem::zeroed::<SiftTermInfo>();
            let mut term = [0u8; SIFT_MAX_TERM_BYTES];
            let mut tlen = 0;
            crate::try_status!(sift_rs_r3_segw_range_entry(
                ent,
                term.as_mut_ptr(),
                &raw mut info,
                &raw mut tlen,
                err,
            ));
            if (info.flags & SIFT_TERM_INLINE) != 0 {
                if (info.flags & SIFT_TERM_POS) != 0 {
                    let need = info.pos_len as usize;
                    if pos_buf.len() < need {
                        pos_buf.resize(need.max(256), 0);
                    }
                    crate::try_status!(r3_host_spool_read(
                        ent,
                        pos_buf.as_mut_ptr().cast(),
                        need,
                        err
                    ));
                }
                info.inline_pos = if pos_buf.is_empty() {
                    ptr::null()
                } else {
                    pos_buf.as_ptr()
                };
            } else {
                info.post_off += base;
            }
            crate::try_status!(r3_seg_dictw_add(
                w.dw,
                term.as_ptr(),
                tlen,
                &raw const info,
                err
            ));
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `w` and `entry` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_finish(
    w: *mut CSiftSegmentWriter,
    entry: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `w` and `entry`.
    unsafe {
        let w = &mut *w;
        if w.pw.is_null()
            && let Err(st) = start_terms(w, err)
        {
            return st;
        }
        w.hdr.sections[SIFT_SEC_POSTINGS].len =
            r3_seg_sw_tell(w.sw) - w.hdr.sections[SIFT_SEC_POSTINGS].off;
        if let Err(st) = report_write(w, err) {
            return st;
        }
        let st = r3_seg_dictw_finish(w.dw, &raw mut w.hdr, err);
        crate::try_status!(st);
        if let Err(st) = report_write(w, err) {
            return st;
        }
        let mut ext: *mut CSiftExtent = ptr::null_mut();
        let mut n = 0;
        crate::try_status!(r3_seg_sw_finish(w.sw, &raw mut ext, &raw mut n, err));
        let nsb = w.hdr.sb_hi - w.hdr.sb_lo + 1;
        if !w.liverows.is_null() {
            let nslots = r3_seg_dictw_nslots(w.dw);
            let fields = w.fmt >= SIFT_SEGFMT_FIELDLIVE && w.nf > 0;
            crate::try_status!(r3_seg_live2_write(
                w.wt,
                w.seg_gen,
                nsb,
                nslots,
                w.reg,
                w.liverows,
                fields,
                &raw mut w.hdr.live_first,
                &raw mut w.hdr.live_npages,
                err,
            ));
            w.liverows = ptr::null_mut();
        } else {
            crate::try_status!(r3_seg_live_write(
                w.wt,
                w.seg_gen,
                nsb,
                w.ndocs,
                &raw mut w.hdr.live_first,
                &raw mut w.hdr.live_npages,
                err,
            ));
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
        let mut hdr_blk = 0u32;
        crate::try_status!(r3_seg_wt_write_seghdr(
            w.wt,
            &raw const w.hdr,
            ext,
            n,
            &raw mut hdr_blk,
            err
        ));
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
            crate::try_status!(r3_seg_call_attr_close(close_cb, w.attr.arg, err));
        }
    }
    SiftStatus::Ok
}
