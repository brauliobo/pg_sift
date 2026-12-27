//! Zero-longjmp host callback declarations and direct Rust-to-Rust BM25 calls
//! for `bm25` segment modules.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::{SIFT_CT_AUTO, SiftTermInfo};
use sift_pg_core::bm25::simd::SiftGrp;

use super::*;

#[allow(unused_imports)]
pub(crate) use crate::dispatch::io::seg_bad_format_err;
pub(crate) use crate::dispatch::io::seg_bump_dead_windows;
pub(crate) use crate::dispatch::io::seg_call_attr_close;
pub(crate) use crate::dispatch::io::seg_call_attr_fetch;
pub(crate) use crate::dispatch::io::seg_call_bulkdelete_cb;
pub(crate) use crate::dispatch::io::seg_call_progress;
pub(crate) use crate::dispatch::io::seg_call_read_term;
pub(crate) use crate::dispatch::io::seg_corrupt_hdr;
pub(crate) use crate::dispatch::io::seg_corrupt_msg;
pub(crate) use crate::dispatch::io::seg_docdir_get;
pub(crate) use crate::dispatch::io::seg_docdir_ready;
pub(crate) use crate::dispatch::io::seg_live_clear;
pub(crate) use crate::dispatch::io::seg_live_copy;
pub(crate) use crate::dispatch::io::seg_live_dirty;
pub(crate) use crate::dispatch::io::seg_live_ndead;
pub(crate) use crate::dispatch::io::seg_live_write;
pub(crate) use crate::dispatch::io::seg_live2_clear;
pub(crate) use crate::dispatch::io::seg_live2_dead;
pub(crate) use crate::dispatch::io::seg_live2_dirty;
pub(crate) use crate::dispatch::io::seg_live2_header;
pub(crate) use crate::dispatch::io::seg_live2_region;
pub(crate) use crate::dispatch::io::seg_live2_set_dead;
pub(crate) use crate::dispatch::io::seg_live2_write;
pub(crate) use crate::dispatch::io::seg_maint_budget;
pub(crate) use crate::dispatch::io::seg_mark_dirty;
pub(crate) use crate::dispatch::io::seg_note_docdir_read;
pub(crate) use crate::dispatch::io::seg_read_header;
pub(crate) use crate::dispatch::io::seg_sink_docs;
pub(crate) use crate::dispatch::io::seg_sink_postings;
pub(crate) use crate::dispatch::io::seg_sink_term;
pub(crate) use crate::dispatch::io::seg_spool_pool;
pub(crate) use crate::dispatch::io::seg_spool_shared;
pub(crate) use crate::dispatch::io::seg_sr_init;
pub(crate) use crate::dispatch::io::seg_sr_read;
pub(crate) use crate::dispatch::io::seg_sr_release;
pub(crate) use crate::dispatch::io::seg_sr_unlock;
pub(crate) use crate::dispatch::io::seg_sw_begin;
pub(crate) use crate::dispatch::io::seg_sw_finish;
pub(crate) use crate::dispatch::io::seg_sw_tell;
pub(crate) use crate::dispatch::io::seg_sw_write;
pub(crate) use crate::dispatch::io::seg_sw_write_spool;
pub(crate) use crate::dispatch::io::seg_test_segfmt;
pub(crate) use crate::dispatch::io::seg_wt_bm25_f21;
pub(crate) use crate::dispatch::io::seg_wt_write_seghdr;
pub(crate) use crate::dispatch::io::segcache_get;
pub(crate) use crate::dispatch::io::segcache_has;
pub(crate) use crate::dispatch::io::segcache_ready;
#[allow(unused_imports)]
pub(crate) use crate::dispatch::stats::seg_note_stream_docs;

/* ---- Direct Rust-to-Rust BM25 calls replacing former `seg_host.c` bounces ---- */

#[inline]
pub unsafe fn seg_chunk_encode(
    pm: *const u64,
    om: *const u64,
    out_buf: *mut u8,
    out_len: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust chunk encoder.
    unsafe { *out_len = crate::chunk::sift_chunk_encode(pm, om, SIFT_CT_AUTO, out_buf) as u32 };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn seg_chunk_inspect(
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
        *out_count = crate::chunk::sift_chunk_count(chunk);
        *out_bad = crate::chunk::sift_chunk_check(chunk, chunk_len);
        if (*out_bad).is_null() {
            crate::chunk::sift_chunk_pagemask(chunk, pm_out);
            *out_np = crate::chunk::sift_chunk_offsets(chunk, all.as_ptr(), om_out) as c_int;
            *out_width = crate::chunk::sift_chunk_width(chunk) as c_int;
        }
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_postw_open(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    rf: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    spool_bytes: usize,
    fmt: u8,
    out_pw: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust posting writer creation.
    unsafe {
        let pw = crate::postw_api::sift_postw_begin(sw, rf, mcxt);
        if spool_bytes != 0 {
            crate::postw_api::sift_postw_spool(pw, spool_bytes);
        }
        if fmt >= SIFT_SEGFMT_PACKED {
            crate::postw_api::sift_postw_pack(pw);
        }
        if fmt >= SIFT_SEGFMT_POSBLK {
            crate::postw_api::sift_postw_posblk(pw);
        }
        if fmt >= SIFT_SEGFMT_F21 {
            crate::postw_api::sift_postw_f21(pw);
        }
        if fmt >= SIFT_SEGFMT_FMT11 {
            crate::postw_api::sift_postw_fmt11(pw);
        }
        *out_pw = pw.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_postw_emit_term(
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
        crate::postw_api::postw_emit_term_status(
            pw.cast(),
            Some(tramp),
            (&raw mut wrap).cast(),
            err,
        )
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn seg_dictw_begin(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    packed: bool,
    posblk: bool,
    f21: bool,
    pool: *mut CSiftSpoolPool,
    arena: *mut c_void,
    external_fst: bool,
    out_dw: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dw = core::ptr::null_mut();
    // SAFETY: direct Rust dict writer creation.
    unsafe {
        crate::try_status!(crate::dict_api::dict_writer_begin_status(
            sw,
            packed,
            posblk,
            f21,
            pool.cast(),
            arena,
            &mut dw,
            err,
        ));
        if external_fst {
            crate::dict_api::sift_dict_writer_external_fst(dw);
        }
        *out_dw = dw.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_dictw_adopt_fst(
    dw: *mut c_void,
    sp: *mut c_void,
    estimate: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict writer adopt_fst.
    unsafe { crate::dict_api::sift_dict_writer_adopt_fst(dw.cast(), sp, estimate) };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn seg_dict_open(
    sr: *mut CSiftStreamReader,
    hdr: *const CSiftSegHeaderData,
    f21: bool,
    fmt11: bool,
    track_slots: bool,
    mcxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = core::ptr::null_mut();
    // SAFETY: direct Rust dict open.
    unsafe {
        crate::try_status!(crate::dict_read_api::dict_open_status(
            sr, hdr, f21, mcxt, &mut d, err
        ));
        if fmt11 {
            crate::dict_read_api::sift_dict_set_fmt11(d);
        }
        if track_slots {
            crate::dict_read_api::sift_dict_track_slots(d);
        }
        *out = d.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_dict_scan(
    dict: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo) -> bool,
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wrap = crate::host::DictVisitU8Wrap { cb, arg };
    // SAFETY: direct Rust dict scan.
    unsafe {
        crate::dict_read_api::sift_dict_scan(
            dict.cast(),
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            Some(crate::host::dict_visit_u8_tramp),
            (&raw mut wrap).cast(),
        );
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_dict_iter_new(
    dict: *mut c_void,
    lo: *const u8,
    lolen: c_int,
    cxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it = core::ptr::null_mut();
    // SAFETY: direct Rust dict iter open.
    unsafe {
        let st = crate::dict_read_api::dict_iter_open_status(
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
pub unsafe fn seg_dict_iter_next(
    it: *mut c_void,
    term: *mut *const u8,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust dict iter next.
    unsafe {
        crate::dict_read_api::dict_iter_next_skipping_status(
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
pub unsafe fn seg_refresh_bounds(
    seg: *mut CSiftSegment,
    rf: *const CSiftScoreRef,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust refresh_bounds.
    unsafe { crate::livebounds_api::sift_seg_refresh_bounds(seg, rf) };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn seg_doc_field_dl(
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
        *out = crate::fielddl_api::sift_seg_doc_field_dl(seg, dc, page, off, legacy, nf, field)
    };
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn seg_doc_fields(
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
    unsafe { crate::fielddl_api::sift_seg_doc_fields(seg, dc, page, off, legacy, nf, out) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_index_nfields(
    seg: *mut CSiftSegment,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust index_nfields.
    unsafe { *out = crate::fielddl_api::sift_seg_index_nfields(seg) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_legacy_field_dl(
    seg: *mut CSiftSegment,
    nf: c_int,
    mcxt: *mut HostMemCtx,
    out: *mut *mut u16,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust legacy_field_dl.
    unsafe { *out = crate::fielddl_api::sift_seg_legacy_field_dl(seg, nf, mcxt) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_post_open(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
    stream_mode: bool,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust posting open.
    unsafe {
        let pc = if stream_mode {
            crate::posting_api::sift_post_open_stream(&raw mut (*seg).sr, info, mcxt)
        } else {
            crate::livebounds_api::seg_post_open_local(seg, info, mcxt)
        };
        *out = pc.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_post_group_tf(
    pc: *mut c_void,
    dst: *mut u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust post_group_tf.
    unsafe { crate::posting_tf_api::sift_post_group_tf(pc.cast(), dst) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_post_pos_reader(
    pc: *mut c_void,
    mcxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust pos_reader.
    unsafe { *out = crate::pos_api::sift_post_pos_reader(pc, mcxt).cast() };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_post_pos_next(
    pr: *mut c_void,
    len: *mut u32,
    out: *mut *const u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust pos_next.
    unsafe { *out = crate::pos_api::sift_post_pos_next(pr.cast(), len) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_post_pos_record(
    pr: *mut c_void,
    rank: u32,
    len: *mut u32,
    out: *mut *const u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust pos_record.
    unsafe { *out = crate::pos_api::sift_post_pos_record(pr.cast(), rank, len) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_cur_next(
    cur: *mut c_void,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust cur_next.
    unsafe { *out = crate::bitmap_api::cur_next(cur.cast()) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_cur_peek_gid(
    cur: *mut c_void,
    target: u32,
    out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust cur_peek_gid.
    unsafe { *out = crate::bitmap_api::sift_cur_peek_gid(cur.cast(), target) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn seg_cur_seek(
    cur: *mut c_void,
    target: u32,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust cur_seek.
    unsafe { *out = crate::bitmap_api::cur_seek(cur.cast(), target) };
    SiftStatus::Ok
}
