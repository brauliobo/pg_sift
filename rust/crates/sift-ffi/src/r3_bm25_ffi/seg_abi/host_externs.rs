//! Zero-longjmp host callback declarations and direct Rust-to-Rust BM25 calls
//! for `r3_bm25_ffi` segment modules.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CSiftExtent;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::{SIFT_CT_AUTO, SiftSegEntry, SiftTermInfo};

use super::*;

#[allow(unused_imports)]
pub(crate) use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_seg_bad_format_err, r3_seg_bump_dead_windows, r3_seg_call_attr_close,
    r3_seg_call_attr_fetch, r3_seg_call_bulkdelete_cb, r3_seg_call_progress, r3_seg_call_read_term,
    r3_seg_corrupt_hdr, r3_seg_corrupt_msg, r3_seg_docdir_get, r3_seg_docdir_ready,
    r3_seg_live_clear, r3_seg_live_copy, r3_seg_live_dirty, r3_seg_live_ndead, r3_seg_live_write,
    r3_seg_live2_clear, r3_seg_live2_dead, r3_seg_live2_dirty, r3_seg_live2_header,
    r3_seg_live2_region, r3_seg_live2_set_dead, r3_seg_live2_write, r3_seg_maint_budget,
    r3_seg_mark_dirty, r3_seg_note_docdir_read, r3_seg_read_header, r3_seg_segcache_get,
    r3_seg_segcache_has, r3_seg_segcache_ready, r3_seg_sink_docs, r3_seg_sink_postings,
    r3_seg_sink_term, r3_seg_spool_pool, r3_seg_spool_shared, r3_seg_sr_init, r3_seg_sr_read,
    r3_seg_sr_release, r3_seg_sr_unlock, r3_seg_sw_begin, r3_seg_sw_finish, r3_seg_sw_tell,
    r3_seg_sw_write, r3_seg_sw_write_spool, r3_seg_test_segfmt, r3_seg_wt_bm25_f21,
    r3_seg_wt_write_seghdr,
};
#[allow(unused_imports)]
pub(crate) use crate::r3_bm25_ffi::host_ops::stats::r3_seg_note_stream_docs;

/* ---- Direct Rust-to-Rust BM25 calls replacing former `seg_host.c` bounces ---- */

#[inline]
pub unsafe fn r3_seg_chunk_encode(
    pm: *const u64,
    om: *const u64,
    out_buf: *mut u8,
    out_len: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust chunk encoder.
    unsafe {
        *out_len = crate::flip1_bm25::chunk::sift_chunk_encode(pm, om, SIFT_CT_AUTO, out_buf) as u32
    };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn r3_seg_chunk_inspect(
    chunk: *const u8,
    chunk_len: u32,
    out_count: *mut u32,
    out_bad: *mut *const c_char,
    pm_out: *mut u64,
    om_out: *mut u64,
    out_np: *mut c_int,
    out_width: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let all = [u64::MAX; 4];
    // SAFETY: direct Rust chunk inspection.
    unsafe {
        *out_count = crate::flip1_bm25::chunk::sift_chunk_count(chunk);
        *out_bad = crate::flip1_bm25::chunk::sift_chunk_check(chunk, chunk_len);
        if (*out_bad).is_null() {
            crate::flip1_bm25::chunk::sift_chunk_pagemask(chunk, pm_out);
            *out_np =
                crate::flip1_bm25::chunk::sift_chunk_offsets(chunk, all.as_ptr(), om_out) as c_int;
            *out_width = crate::flip1_bm25::chunk::sift_chunk_width(chunk) as c_int;
        }
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_postw_open(
    sw: *mut c_void,
    rf: *const CSiftScoreRef,
    mcxt: *mut c_void,
    spool_bytes: usize,
    fmt: u8,
    out_pw: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust posting writer creation.
    unsafe {
        let pw = crate::flip1_bm25::postw_api::sift_postw_begin(sw, rf.cast(), mcxt);
        if spool_bytes != 0 {
            crate::flip1_bm25::postw_api::sift_postw_spool(pw, spool_bytes);
        }
        if fmt >= SIFT_SEGFMT_PACKED {
            crate::flip1_bm25::postw_api::sift_postw_pack(pw);
        }
        if fmt >= SIFT_SEGFMT_POSBLK {
            crate::flip1_bm25::postw_api::sift_postw_posblk(pw);
        }
        if fmt >= SIFT_SEGFMT_F21 {
            crate::flip1_bm25::postw_api::sift_postw_f21(pw);
        }
        if fmt >= SIFT_SEGFMT_FMT11 {
            crate::flip1_bm25::postw_api::sift_postw_fmt11(pw);
        }
        *out_pw = pw.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_postw_end_term(
    pw: *mut c_void,
    info: *mut SiftTermInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust posting writer end_term.
    unsafe { crate::flip1_bm25::postw_api::postw_end_term_status(pw.cast(), info, err) }
}

#[inline]
pub unsafe fn r3_seg_postw_emit_term(
    pw: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const SiftTermInfo),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    struct Wrap {
        cb: unsafe extern "C" fn(*mut c_void, *const SiftTermInfo),
        arg: *mut c_void,
    }
    unsafe extern "C" fn tramp(ctx: *mut c_void, info: *mut SiftTermInfo) {
        let w = ctx.cast::<Wrap>();
        // SAFETY: invokes `cb` with original `arg` and const `info`.
        unsafe { ((*w).cb)((*w).arg, info.cast_const()) };
    }
    let mut wrap = Wrap { cb, arg };
    // SAFETY: `wrap` lives for the duration of `postw_emit_term_status`.
    unsafe {
        crate::flip1_bm25::postw_api::postw_emit_term_status(
            pw.cast(),
            Some(tramp),
            (&raw mut wrap).cast(),
            err,
        )
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn r3_seg_dictw_begin(
    sw: *mut c_void,
    packed: bool,
    posblk: bool,
    f21: bool,
    pool: *mut CSiftSpoolPool,
    arena: *mut c_void,
    external_fst: bool,
    out_dw: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dw: *mut crate::flip1_bm25::dict_api::CSiftDictWriter = core::ptr::null_mut();
    // SAFETY: direct Rust dict writer creation.
    unsafe {
        let st = crate::flip1_bm25::dict_api::dict_writer_begin_status(
            sw,
            packed,
            posblk,
            f21,
            pool.cast(),
            arena,
            &mut dw,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        if external_fst {
            crate::flip1_bm25::dict_api::sift_dict_writer_external_fst(dw);
        }
        *out_dw = dw.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_dictw_add(
    dw: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict writer add.
    unsafe { crate::flip1_bm25::dict_api::dict_add_status(dw.cast(), term.cast(), len, info, err) }
}

#[inline]
pub unsafe fn r3_seg_dictw_adopt_fst(
    dw: *mut c_void,
    sp: *mut c_void,
    estimate: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict writer adopt_fst.
    unsafe { crate::flip1_bm25::dict_api::sift_dict_writer_adopt_fst(dw.cast(), sp, estimate) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_dictw_nslots(dw: *const c_void) -> u32 {
    // SAFETY: direct Rust dict writer nslots.
    unsafe { crate::flip1_bm25::dict_api::sift_dict_writer_nslots(dw.cast()) }
}

#[inline]
pub unsafe fn r3_seg_dictw_finish(
    dw: *mut c_void,
    hdr: *mut CSiftSegHeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict writer finish.
    unsafe { crate::flip1_bm25::dict_api::dict_writer_finish_status(dw.cast(), hdr, err) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn r3_seg_dict_open(
    sr: *mut CSiftStreamReader,
    hdr: *const CSiftSegHeaderData,
    f21: bool,
    fmt11: bool,
    track_slots: bool,
    mcxt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d: *mut crate::flip1_bm25::dict_api::CSiftDict = core::ptr::null_mut();
    // SAFETY: direct Rust dict open.
    unsafe {
        let st =
            crate::flip1_bm25::dict_read_api::dict_open_status(sr, hdr, f21, mcxt, &mut d, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if fmt11 {
            crate::flip1_bm25::dict_read_api::sift_dict_set_fmt11(d);
        }
        if track_slots {
            crate::flip1_bm25::dict_read_api::sift_dict_track_slots(d);
        }
        *out = d.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_dict_lookup(
    dict: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *mut SiftTermInfo,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict lookup.
    unsafe {
        crate::flip1_bm25::dict_read_api::dict_lookup_status(
            dict.cast(),
            term.cast(),
            len,
            info,
            out_ok,
            err,
        )
    }
}

#[inline]
pub unsafe fn r3_seg_dict_scan(
    dict: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo) -> bool,
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wrap = crate::r3_bm25_ffi::host::DictVisitU8Wrap { cb, arg };
    // SAFETY: direct Rust dict scan.
    unsafe {
        crate::flip1_bm25::dict_read_api::sift_dict_scan(
            dict.cast(),
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            Some(crate::r3_bm25_ffi::host::dict_visit_u8_tramp),
            (&raw mut wrap).cast(),
        );
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_dict_iter_new(
    dict: *mut c_void,
    lo: *const u8,
    lolen: c_int,
    cxt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it: *mut crate::flip1_bm25::dict_api::CSiftDictIter = core::ptr::null_mut();
    // SAFETY: direct Rust dict iter open.
    unsafe {
        let st = crate::flip1_bm25::dict_read_api::dict_iter_open_status(
            dict.cast(),
            lo.cast(),
            lolen,
            cxt,
            &mut it,
            err,
        );
        if st == SiftStatus::Ok {
            *out = it.cast();
        }
        st
    }
}

#[inline]
pub unsafe fn r3_seg_dict_iter_next(
    it: *mut c_void,
    term: *mut *const u8,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict iter next.
    unsafe {
        crate::flip1_bm25::dict_read_api::dict_iter_next_skipping_status(
            it.cast(),
            core::ptr::null(),
            0,
            None,
            core::ptr::null_mut(),
            term.cast(),
            len,
            info,
            out_ok,
            err,
        )
    }
}

#[inline]
pub unsafe fn r3_seg_refresh_bounds(
    seg: *mut CSiftSegment,
    rf: *const CSiftScoreRef,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust refresh_bounds.
    unsafe { crate::flip1_bm25::livebounds_api::sift_seg_refresh_bounds(seg, rf) };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn r3_seg_doc_field_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    field: c_int,
    out: *mut u16,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust doc_field_dl.
    unsafe {
        *out = crate::flip1_bm25::fielddl_api::sift_seg_doc_field_dl(
            seg, dc, page, off, legacy, nf, field,
        )
    };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn r3_seg_doc_fields(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    out: *mut u16,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust doc_fields.
    unsafe {
        crate::flip1_bm25::fielddl_api::sift_seg_doc_fields(seg, dc, page, off, legacy, nf, out)
    };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_index_nfields(
    seg: *mut CSiftSegment,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust index_nfields.
    unsafe { *out = crate::flip1_bm25::fielddl_api::sift_seg_index_nfields(seg) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_legacy_field_dl(
    seg: *mut CSiftSegment,
    nf: c_int,
    mcxt: *mut c_void,
    out: *mut *mut u16,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust legacy_field_dl.
    unsafe { *out = crate::flip1_bm25::fielddl_api::sift_seg_legacy_field_dl(seg, nf, mcxt) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_post_open(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
    stream_mode: bool,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust posting open.
    unsafe {
        let pc = if stream_mode {
            crate::flip1_bm25::posting_api::sift_post_open_stream(&raw mut (*seg).sr, info, mcxt)
        } else {
            crate::flip1_bm25::livebounds_api::seg_post_open_local(seg, info, mcxt)
        };
        *out = pc.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_post_cursor(pc: *mut c_void) -> *mut c_void {
    // SAFETY: direct Rust post_cursor.
    unsafe { crate::flip1_bm25::posting_api::sift_post_cursor(pc.cast()).cast() }
}

#[inline]
pub unsafe fn r3_seg_post_rewind(pc: *mut c_void) {
    // SAFETY: direct Rust post_rewind.
    unsafe { crate::flip1_bm25::posting_tf_api::sift_post_rewind(pc.cast()) };
}

#[inline]
pub unsafe fn r3_seg_post_group_tf(
    pc: *mut c_void,
    dst: *mut u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust post_group_tf.
    unsafe { crate::flip1_bm25::posting_tf_api::sift_post_group_tf(pc.cast(), dst) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_post_pos_reader(
    pc: *mut c_void,
    mcxt: *mut c_void,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust pos_reader.
    unsafe { *out = crate::flip1_bm25::pos_api::sift_post_pos_reader(pc, mcxt).cast() };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_post_pos_next(
    pr: *mut c_void,
    len: *mut u32,
    out: *mut *const u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust pos_next.
    unsafe { *out = crate::flip1_bm25::pos_api::sift_post_pos_next(pr.cast(), len) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_post_pos_record(
    pr: *mut c_void,
    rank: u32,
    len: *mut u32,
    out: *mut *const u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust pos_record.
    unsafe { *out = crate::flip1_bm25::pos_api::sift_post_pos_record(pr.cast(), rank, len) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_cur_next(
    cur: *mut c_void,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust cur_next.
    unsafe { *out = crate::flip1_bm25::bitmap_api::cur_next(cur.cast()) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_cur_peek_gid(
    cur: *mut c_void,
    target: u32,
    out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust cur_peek_gid.
    unsafe { *out = crate::flip1_bm25::bitmap_api::sift_cur_peek_gid(cur.cast(), target) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_cur_seek(
    cur: *mut c_void,
    target: u32,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust cur_seek.
    unsafe { *out = crate::flip1_bm25::bitmap_api::cur_seek(cur.cast(), target) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn r3_seg_live_cursor_new(
    seg: *mut CSiftSegment,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `LiveCur` allocation.
    unsafe { crate::r3_bm25_ffi::seg_live_api::seg_live_cursor_new_rs(seg, cx, out, err) }
}

#[inline]
pub unsafe fn r3_seg_postw_field(pw: *mut c_void, field: c_int) {
    // SAFETY: caller upholds `sift_postw_field` contract.
    unsafe { crate::flip1_bm25::postw_api::sift_postw_field(pw.cast(), field) }
}

#[inline]
pub unsafe fn r3_seg_grp_and_count(a: *const SiftGrp, b: *const SiftGrp) -> u32 {
    // SAFETY: caller upholds `sift_grp_and_count` contract.
    unsafe { crate::flip1_bm25::chunk::sift_grp_and_count(a.cast(), b.cast()) as u32 }
}

#[inline]
pub unsafe fn r3_seg_grp_count(g: *const SiftGrp) -> u32 {
    // SAFETY: caller upholds `sift_grp_count` contract.
    unsafe { crate::flip1_bm25::chunk::sift_grp_count(g.cast()) as u32 }
}

#[inline]
pub unsafe fn r3_seg_grp_count_mask(g: *const SiftGrp, mask: *const u64) -> u32 {
    // SAFETY: caller upholds `sift_grp_count_mask` contract.
    unsafe { crate::flip1_bm25::chunk::sift_grp_count_mask(g.cast(), mask) as u32 }
}

#[inline]
pub unsafe fn r3_seg_grp_tids(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32 {
    // SAFETY: caller upholds `sift_grp_tids` contract.
    unsafe { crate::flip1_bm25::chunk::sift_grp_tids(g.cast(), mask, out) }
}
