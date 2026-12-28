use super::*;
pub(crate) use crate::dispatch::io::seg_bad_format_err;
pub(crate) use crate::dispatch::io::{
    SegCallAttrFetchArgs, SegCorruptHdrArgs, SegLive2WriteArgs, SegSinkPostingsArgs,
    SegcacheGetArgs, seg_bump_dead_windows, seg_call_attr_close, seg_call_attr_fetch,
    seg_call_bulkdelete_cb, seg_call_progress, seg_call_read_term, seg_corrupt_hdr,
    seg_corrupt_msg, seg_docdir_get, seg_docdir_ready, seg_live_clear, seg_live_copy,
    seg_live_dirty, seg_live_ndead, seg_live_write, seg_live2_clear, seg_live2_dead,
    seg_live2_dirty, seg_live2_header, seg_live2_region, seg_live2_set_dead, seg_live2_write,
    seg_maint_budget, seg_mark_dirty, seg_note_docdir_read, seg_read_header, seg_sink_docs,
    seg_sink_postings, seg_sink_term, seg_spool_pool, seg_spool_shared, seg_sr_init, seg_sr_read,
    seg_sr_release, seg_sr_unlock, seg_sw_begin, seg_sw_finish, seg_sw_tell, seg_sw_write,
    seg_sw_write_spool, seg_test_segfmt, seg_wt_bm25_f21, seg_wt_write_seghdr, segcache_get,
    segcache_has, segcache_ready,
};
pub(crate) use crate::dispatch::stats::seg_note_stream_docs;
use crate::{SIFT_CT_AUTO, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::bm25::simd::SiftGrp;
/* ---- Direct Rust-to-Rust BM25 calls replacing former `seg_host.c` bounces ---- */
#[inline]
pub unsafe fn seg_chunk_encode(
    pm: *const u64,
    om: *const u64,
    out_buf: *mut u8,
    out_len: *mut u32,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_len = crate::chunk::sift_chunk_encode(pm, om, SIFT_CT_AUTO, out_buf) as u32 };
    SiftStatus::Ok
}
#[derive(Debug)]
pub struct SegChunkInspectArgs {
    pub chunk: *const u8,
    pub chunk_len: u32,
    pub out_count: *mut u32,
    pub out_bad: *mut *const c_char,
    pub pm_out: *mut u64,
    pub om_out: *mut u64,
    pub out_np: *mut c_int,
    pub out_width: *mut c_int,
    pub _err: *mut SiftErrBuf,
}
#[inline]
pub unsafe fn seg_chunk_inspect(
    SegChunkInspectArgs {
        chunk,
        chunk_len,
        out_count,
        out_bad,
        pm_out,
        om_out,
        out_np,
        out_width,
        _err,
    }: SegChunkInspectArgs,
) -> SiftStatus {
    let all = [u64::MAX; 4];
    unsafe {
        *out_count = crate::chunk::sift_chunk_count(chunk);
        *out_bad = crate::chunk::sift_chunk_check(chunk, chunk_len);
        if (*out_bad).is_null() {
            crate::chunk::sift_chunk_pagemask(chunk, pm_out);
            *out_np = crate::chunk::sift_chunk_offsets(chunk, all.as_ptr(), om_out) as i32;
            *out_width = crate::chunk::sift_chunk_width(opt_slice(chunk, 4)) as i32;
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
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pw = crate::postw_api::sift_postw_begin(sw, rf, mcxt);
        if spool_bytes != 0 {
            crate::postw_api::sift_postw_spool(&*pw, spool_bytes);
        }
        if fmt >= SIFT_SEGFMT_PACKED {
            crate::postw_api::sift_postw_pack(&*pw);
        }
        if fmt >= SIFT_SEGFMT_POSBLK {
            crate::postw_api::sift_postw_posblk(&*pw);
        }
        if fmt >= SIFT_SEGFMT_F21 {
            crate::postw_api::sift_postw_f21(&*pw);
        }
        if fmt >= SIFT_SEGFMT_FMT11 {
            crate::postw_api::sift_postw_fmt11(&*pw);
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    struct Wrap {
        cb: unsafe extern "C" fn(*mut c_void, *const SiftTermInfo),
        arg: *mut c_void,
    }
    unsafe extern "C" fn tramp(ctx: *mut c_void, info: *mut SiftTermInfo) {
        let w = ctx.cast::<Wrap>();
        unsafe { ((*w).cb)((*w).arg, info.cast_const()) };
    }
    let mut wrap = Wrap { cb, arg };
    unsafe {
        crate::postw_api::postw_emit_term_status(
            pw.cast(),
            Some(tramp),
            (&raw mut wrap).cast(),
            err,
        )
    }
}
#[derive(Debug)]
pub struct SegDictwBeginArgs<'a0> {
    pub sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub packed: bool,
    pub posblk: bool,
    pub f21: bool,
    pub pool: *mut CSiftSpoolPool,
    pub arena: *mut c_void,
    pub external_fst: bool,
    pub out_dw: *mut *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn seg_dictw_begin(
    SegDictwBeginArgs {
        sw,
        packed,
        posblk,
        f21,
        pool,
        arena,
        external_fst,
        out_dw,
        err,
    }: SegDictwBeginArgs<'_>,
) -> SiftStatus {
    let mut dw = core::ptr::null_mut();
    unsafe {
        crate::try_status!(crate::dict_api::dict_writer_begin_status(
            crate::dict_api::DictWriterBeginStatusArgs {
                sw,
                packed,
                pos2: posblk,
                fmt64: f21,
                pool: pool.cast(),
                arena,
                out: &mut dw,
                eb: err
            }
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
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::dict_api::sift_dict_writer_adopt_fst(dw.cast(), sp, estimate) };
    SiftStatus::Ok
}
#[derive(Debug)]
pub struct SegDictOpenArgs<'a0> {
    pub sr: *mut CSiftStreamReader,
    pub hdr: *const CSiftSegHeaderData,
    pub f21: bool,
    pub fmt11: bool,
    pub track_slots: bool,
    pub mcxt: *mut HostMemCtx,
    pub out: *mut *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn seg_dict_open(
    SegDictOpenArgs {
        sr,
        hdr,
        f21,
        fmt11,
        track_slots,
        mcxt,
        out,
        err,
    }: SegDictOpenArgs<'_>,
) -> SiftStatus {
    let mut d = core::ptr::null_mut();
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
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wrap = crate::host::DictVisitU8Wrap { cb, arg };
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut it = core::ptr::null_mut();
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
    unsafe {
        crate::dict_read_api::dict_iter_next_skipping_status(
            crate::dict_read_api::DictIterNextSkippingStatusArgs {
                it: it.cast(),
                hi: core::ptr::null(),
                hilen: 0,
                skip: None,
                arg: core::ptr::null_mut(),
                term: term.cast(),
                len,
                info,
                has_out: out_ok,
                eb: err,
            },
        )
    }
}
#[inline]
pub unsafe fn seg_refresh_bounds(
    seg: *mut CSiftSegment,
    rf: *const CSiftScoreRef,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::livebounds_api::sift_seg_refresh_bounds(seg, rf) };
    SiftStatus::Ok
}
#[derive(Debug)]
pub struct SegDocFieldDlArgs<'a0> {
    pub seg: *mut CSiftSegment,
    pub dc: *const CSiftDocChunk,
    pub page: c_int,
    pub off: c_int,
    pub legacy: *const u16,
    pub nf: c_int,
    pub field: c_int,
    pub out: *mut u16,
    pub _err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn seg_doc_field_dl(
    SegDocFieldDlArgs {
        seg,
        dc,
        page,
        off,
        legacy,
        nf,
        field,
        out,
        _err,
    }: SegDocFieldDlArgs<'_>,
) -> SiftStatus {
    unsafe {
        *out = crate::fielddl_api::sift_seg_doc_field_dl(seg, dc, page, off, legacy, nf, field)
    };
    SiftStatus::Ok
}
#[derive(Debug)]
pub struct SegDocFieldsArgs<'a0> {
    pub seg: &'a0 mut CSiftSegment,
    pub dc: *const CSiftDocChunk,
    pub page: c_int,
    pub off: c_int,
    pub legacy: *const u16,
    pub nf: c_int,
    pub out: *mut u16,
    pub _err: *mut SiftErrBuf,
}
#[inline]
pub unsafe fn seg_doc_fields(
    SegDocFieldsArgs {
        seg,
        dc,
        page,
        off,
        legacy,
        nf,
        out,
        _err,
    }: SegDocFieldsArgs<'_>,
) -> SiftStatus {
    unsafe { crate::fielddl_api::sift_seg_doc_fields(seg, dc, page, off, legacy, nf, out) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn seg_index_nfields(
    seg: *mut CSiftSegment,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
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
    unsafe { *out = crate::pos_api::sift_post_pos_reader(pc.cast(), mcxt).cast() };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn seg_post_pos_next(
    pr: *mut c_void,
    len: *mut u32,
    out: *mut *const u8,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = crate::pos_api::sift_post_pos_next(pr.cast(), len) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn seg_post_pos_record(
    pr: *mut c_void,
    rank: u32,
    len: *mut u32,
    out: *mut *const u8,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = crate::pos_api::sift_post_pos_record(pr.cast(), rank, len) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn seg_cur_next(
    cur: *mut c_void,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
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
    unsafe { *out = crate::bitmap_api::cur_seek(cur.cast(), target) };
    SiftStatus::Ok
}
