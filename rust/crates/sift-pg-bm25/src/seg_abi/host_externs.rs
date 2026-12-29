use super::*;
pub(crate) use crate::dispatch::io::seg_bad_format_err;
pub(crate) use crate::dispatch::io::{
    seg_bump_dead_windows, seg_call_attr_close, seg_call_attr_fetch, seg_call_bulkdelete_cb,
    seg_call_progress, seg_call_read_term, seg_corrupt_hdr, seg_corrupt_msg, seg_docdir_get,
    seg_docdir_ready, seg_live_clear, seg_live_copy, seg_live_dirty, seg_live_ndead,
    seg_live_write, seg_live2_clear, seg_live2_dead, seg_live2_dirty, seg_live2_header,
    seg_live2_region, seg_live2_set_dead, seg_live2_write, seg_maint_budget, seg_mark_dirty,
    seg_note_docdir_read, seg_read_header, seg_sink_docs, seg_sink_postings, seg_sink_term,
    seg_spool_pool, seg_spool_shared, seg_sr_init, seg_sr_read, seg_sr_release, seg_sr_unlock,
    seg_sw_begin, seg_sw_finish, seg_sw_tell, seg_sw_write, seg_sw_write_spool, seg_test_segfmt,
    seg_wt_bm25_f21, seg_wt_write_seghdr, segcache_get, segcache_has, segcache_ready,
};
pub(crate) use crate::dispatch::stats::seg_note_stream_docs;
use crate::{SIFT_CT_AUTO, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::bm25::simd::SiftGrp;

/* ---- Direct Rust-to-Rust BM25 calls ---- */

#[inline]
pub unsafe fn seg_chunk_encode(pm: *const u64, om: *const u64, out_buf: *mut u8) -> u32 {
    // SAFETY: caller provides valid pagemask, offset masks, and output buffer.
    unsafe { crate::chunk::sift_chunk_encode(pm, om, SIFT_CT_AUTO, out_buf) as u32 }
}

#[inline]
pub unsafe fn seg_chunk_inspect(
    chunk: *const u8,
    chunk_len: u32,
    pm_out: *mut u64,
    om_out: *mut u64,
) -> (u32, *const c_char, c_int, c_int) {
    let all = [u64::MAX; 4];
    // SAFETY: `chunk` has `chunk_len` readable bytes; `pm_out`/`om_out` are valid outputs.
    unsafe {
        let count = crate::chunk::sift_chunk_count(chunk);
        let bad = crate::chunk::sift_chunk_check(chunk, chunk_len);
        let (mut np, mut width) = (0, 0);
        if bad.is_null() {
            crate::chunk::sift_chunk_pagemask(chunk, pm_out);
            np = crate::chunk::sift_chunk_offsets(chunk, all.as_ptr(), om_out) as i32;
            width = crate::chunk::sift_chunk_width(opt_slice(chunk, 4)) as i32;
        }
        (count, bad, np, width)
    }
}

#[inline]
pub unsafe fn seg_postw_open(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    rf: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    spool_bytes: usize,
    fmt: u8,
) -> *mut c_void {
    // SAFETY: `sw`, `rf`, and `mcxt` are valid for the writer lifetime.
    unsafe {
        let pw = crate::postw_api::sift_postw_begin(sw, rf, mcxt);
        if spool_bytes != 0 {
            crate::postw_api::sift_postw_spool(&*pw, spool_bytes);
        }
        let sf = SegFormat(fmt);
        if sf.has_packed() {
            crate::postw_api::sift_postw_pack(&*pw);
        }
        if sf.has_posblk() {
            crate::postw_api::sift_postw_posblk(&*pw);
        }
        if sf.has_f21() {
            crate::postw_api::sift_postw_f21(&*pw);
        }
        if sf.has_fmt11() {
            crate::postw_api::sift_postw_fmt11(&*pw);
        }
        pw.cast()
    }
}

#[inline]
pub unsafe fn seg_postw_emit_term(
    pw: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const SiftTermInfo),
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    struct Wrap {
        cb: unsafe extern "C" fn(*mut c_void, *const SiftTermInfo),
        arg: *mut c_void,
    }
    unsafe extern "C" fn tramp(ctx: *mut c_void, info: *mut SiftTermInfo) {
        let w = ctx.cast::<Wrap>();
        // SAFETY: `ctx` points to `Wrap` on the caller's stack.
        unsafe { ((*w).cb)((*w).arg, info.cast_const()) };
    }
    let mut wrap = Wrap { cb, arg };
    // SAFETY: `pw` is a valid `CSiftPostingWriter`.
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut dw = core::ptr::null_mut();
    // SAFETY: forwards to `dict_writer_begin_status` and optional external FST setup.
    unsafe {
        crate::try_status!(crate::dict_api::dict_writer_begin_status(
            sw,
            packed,
            posblk,
            f21,
            pool.cast(),
            arena,
            &mut dw,
            err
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
    sp: *mut sift_abi::handles::SiftAggSpec,
    estimate: u64,
) {
    // SAFETY: `dw` is a valid `CSiftDictWriter`.
    unsafe { crate::dict_api::sift_dict_writer_adopt_fst(dw.cast(), sp, estimate) };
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut d = core::ptr::null_mut();
    // SAFETY: forwards to `dict_open_status` and configures format flags.
    unsafe {
        crate::try_status!(crate::dict_read_api::dict_open_status(
            sr, hdr, f21, mcxt, &mut d, err
        ));
        if fmt11 {
            crate::dict_read_api::sift_dict_set_fmt11(&*d);
        }
        if track_slots {
            crate::dict_read_api::sift_dict_track_slots(&*d);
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
) {
    let mut wrap = crate::host::DictVisitU8Wrap { cb, arg };
    // SAFETY: `dict` is a valid `CSiftDict`.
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
}

#[inline]
pub unsafe fn seg_dict_iter_new(
    dict: *mut c_void,
    lo: *const u8,
    lolen: c_int,
    cxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut it = core::ptr::null_mut();
    // SAFETY: `dict` is a valid `CSiftDict`.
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `it` is a valid `CSiftDictIter`.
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
pub unsafe fn seg_refresh_bounds(seg: *mut CSiftSegment, rf: *const CSiftScoreRef) {
    // SAFETY: `seg` and `rf` are valid.
    unsafe { crate::livebounds_api::sift_seg_refresh_bounds(seg, rf) };
}

#[inline]
pub unsafe fn seg_doc_field_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    field: c_int,
) -> u16 {
    // SAFETY: `seg` and `dc` are valid.
    unsafe { crate::fielddl_api::sift_seg_doc_field_dl(seg, dc, page, off, legacy, nf, field) }
}

#[inline]
pub unsafe fn seg_doc_fields(
    seg: &mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    off: c_int,
    legacy: *const u16,
    nf: c_int,
    out: *mut u16,
) {
    // SAFETY: `seg`, `dc`, and `out[..nf]` are valid.
    unsafe { crate::fielddl_api::sift_seg_doc_fields(seg, dc, page, off, legacy, nf, out) };
}

#[inline]
pub unsafe fn seg_index_nfields(seg: *mut CSiftSegment) -> c_int {
    // SAFETY: `seg` is valid.
    unsafe { crate::fielddl_api::sift_seg_index_nfields(seg) }
}

#[inline]
pub unsafe fn seg_legacy_field_dl(
    seg: *mut CSiftSegment,
    nf: c_int,
    mcxt: *mut HostMemCtx,
) -> *mut u16 {
    // SAFETY: `seg` and `mcxt` are valid.
    unsafe { crate::fielddl_api::sift_seg_legacy_field_dl(seg, nf, mcxt) }
}

#[inline]
pub unsafe fn seg_post_open(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
    stream_mode: bool,
) -> *mut c_void {
    // SAFETY: `seg`, `info`, and `mcxt` are valid.
    unsafe {
        if stream_mode {
            crate::posting_api::sift_post_open_stream(&raw mut (*seg).sr, info, mcxt).cast()
        } else {
            crate::livebounds_api::seg_post_open_local(seg, info, mcxt).cast()
        }
    }
}

#[inline]
pub unsafe fn seg_post_group_tf(pc: *mut c_void, dst: *mut u8) {
    // SAFETY: `pc` is a valid `CSiftPostingCursor` and `dst` is writable.
    unsafe { crate::posting_tf_api::sift_post_group_tf(pc.cast(), dst) };
}

#[inline]
pub unsafe fn seg_post_pos_reader(pc: *mut c_void, mcxt: *mut HostMemCtx) -> *mut c_void {
    // SAFETY: `pc` and `mcxt` are valid.
    unsafe { crate::pos_api::sift_post_pos_reader(pc.cast(), mcxt).cast() }
}

#[inline]
pub unsafe fn seg_post_pos_next(pr: *mut c_void, len: *mut u32) -> *const u8 {
    // SAFETY: `pr` and `len` are valid.
    unsafe { crate::pos_api::sift_post_pos_next(pr.cast(), len) }
}

#[inline]
pub unsafe fn seg_post_pos_record(pr: *mut c_void, rank: u32, len: *mut u32) -> *const u8 {
    // SAFETY: `pr` and `len` are valid.
    unsafe { crate::pos_api::sift_post_pos_record(pr.cast(), rank, len) }
}

#[inline]
pub unsafe fn seg_cur_next(cur: *mut c_void) -> *const SiftGrp {
    // SAFETY: `cur` is a valid `SiftCur`.
    unsafe { crate::bitmap_api::cur_next(cur.cast()) }
}

#[inline]
pub unsafe fn seg_cur_peek_gid(cur: *mut c_void, target: u32) -> u32 {
    // SAFETY: `cur` is a valid `SiftCur`.
    unsafe { crate::bitmap_api::sift_cur_peek_gid(cur.cast(), target) }
}

#[inline]
pub unsafe fn seg_cur_seek(cur: *mut c_void, target: u32) -> *const SiftGrp {
    // SAFETY: `cur` is a valid `SiftCur`.
    unsafe { crate::bitmap_api::cur_seek(cur.cast(), target) }
}
