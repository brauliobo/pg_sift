use crate::SiftBmw128;
use crate::bmw128::sift_post_bmw128_ub_scan;
use crate::c::sift_host_limit_get;
use crate::host::{
    host_alloc_zero_checked, pg_alloc, pg_alloc_aligned, pg_check_interrupts, rs_register_drop,
    sift_codec_corrupt,
};
use crate::kernels::sift_kern;
use crate::pos_driver::RsPosCache;
use crate::post_stream::{
    RsPostStream, SiftPostStreamOpenOut, SiftPostStreamOps, SiftRsPsOpenArgs, sift_rs_ps_clone,
    sift_rs_ps_drop, sift_rs_ps_fmt11_bytes, sift_rs_ps_group_read, sift_rs_ps_groups_off,
    sift_rs_ps_locate, sift_rs_ps_nrows, sift_rs_ps_nwin, sift_rs_ps_open, sift_rs_ps_window_bound,
    sift_rs_ps_window_max_bound, sift_rs_ps_window_seek,
};
use crate::posting::{SiftPostSidecar, sift_rs_post_attach_parse, sift_rs_post_fmt11_bytes};
use crate::posting_tf_api::sift_post_rewind;
use crate::query_api::checked_call;
use crate::query_api::{check_r3, copy_c_field};
use crate::seg_abi::CSiftStreamReader;
use crate::walk_post::{
    sift_rs_post_blob_len, sift_rs_post_count_blkbound, sift_rs_post_validate_inline,
};
use crate::{SiftCur, SiftTermInfo};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::posting::postw_logic::{CGroupScore, CTfCkpt, CWinDirEnt};
use sift_bm25::posting::tf::{CGroupBounds, CTfPos};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::bm25::simd::SiftGrp;
const BLOB_KEEP_MIN: i64 = 8192;
pub(super) const BOUNDS_CACHE_MIN_NG: u32 = 64;
use crate::consts::{
    SIFT_BLKS_PER_SB, SIFT_KERN_PAD, SIFT_SIMD_ALIGN, SIFT_TERM_FMT11, SIFT_TERM_POS,
    SIFT_TERM_SPARSE,
};
pub(super) use crate::consts::{SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE};
pub(super) const SIFT_SPAN_MIN_DF: u32 = 1024;
use crate::posting::{SIFT_LIST_RESTART_STEP, SIFT_POST_WINDOW};
pub(super) const SIFT_GS_ALL_TF1: u8 = 0x01;
const SIFT_SEGCACHE_BLOB: c_int = 1;
pub(super) const SIFT_SEGCACHE_BOUNDS: c_int = 3;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPostingCursor {
    pub info: SiftTermInfo,
    pub cur: SiftCur,
    pub curbuf: *mut u8,
    pub blob: *const u8,
    pub stream: *mut RsPostStream,
    pub gs: *const CGroupScore,
    pub ng: u32,
    pub blkrows: *const u8,
    pub windir: *const CWinDirEnt,
    pub nwin: u32,
    pub tf_ckpts: *const CTfCkpt,
    pub ntf_ckpts: u32,
    pub list_restarts: *const u8,
    pub nlist_restart: u32,
    pub ls_seek: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub bmw: *const SiftBmw128,
    pub nbmw: u32,
    pub l1: *const u8,
    pub nib: *const u8,
    pub esc: *const u8,
    pub bloblen: usize,
    pub sr: *mut CSiftStreamReader,
    pub uncached: bool,
    pub posoff: u64,
    pub poslen: u64,
    pub nck: u32,
    pub pos_cache: *mut RsPosCache,
    pub next: CTfPos,
    pub bounds: *mut CGroupBounds,
    pub nbounds: c_int,
    pub mcxt: *mut HostMemCtx,
}
pub(super) use crate::dispatch::io::{
    PgSegcacheGetSrArgs, cur_seek_ext_try, pg_post_phase, pg_segcache_get_sr, segcache_ready,
};
use crate::dispatch::io::{pg_segcache_can_keep, seg_sr_read, seg_sr_unlock};
use crate::dispatch::pg_mem_chunk_space;
pub(super) use crate::dispatch::stats::pg_post_stat;
#[inline]
fn blob_keep_min() -> usize {
    unsafe { sift_host_limit_get(c"blob_keep_min".as_ptr(), BLOB_KEEP_MIN) as usize }
}
pub(super) unsafe fn raise_corrupt_blob(info: *const SiftTermInfo) -> ! {
    let mut eb = SiftErrBuf::default();
    eb.status = SiftStatus::ErrCorruptIndex as u32;
    let off = unsafe { (*info).post_off };
    let msg = format!("sift: term blob at {off} does not match its dictionary entry");
    copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
    drop(msg);
    unsafe { crate::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb) }
}
unsafe fn raise_malformed_blob(info: &SiftTermInfo, detail: *const c_char) -> ! {
    unsafe {
        let mut eb = SiftErrBuf::default();
        eb.status = SiftStatus::ErrCorruptIndex as u32;
        let off = info.post_off;
        let msg = format!("sift: term blob at {off} is malformed");
        copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
        drop(msg);
        if !detail.is_null() {
            if let Ok(ds) = CStr::from_ptr(detail).to_str() {
                let det = format!("{ds}.");
                copy_c_field(&mut eb.detail, &mut eb.detail_len, &det);
                drop(det);
            }
        }
        crate::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb)
    }
}
unsafe fn blob_len_checked(info: *const SiftTermInfo) -> usize {
    let mut len: u64 = 0;
    unsafe {
        if !sift_rs_post_blob_len((*info).flags, (*info).post_len, (*info).pos_len, &mut len) {
            raise_corrupt_blob(info);
        }
    }
    len as usize
}
fn post_stream_preferred(info: &SiftTermInfo, len: usize) -> bool {
    sift_bm25::posting::tf::post_stream_preferred(
        info.flags,
        info.df,
        len,
        blob_keep_min(),
        pg_segcache_can_keep(len + SIFT_KERN_PAD),
    )
}
pub(crate) unsafe fn sift_post_blob_range(
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 {
            return false;
        }
        *off = (*info).post_off;
        let blen = blob_len_checked(info);
        *len = blen as u64;
        !post_stream_preferred(&*(info), blen)
    }
}
pub(crate) unsafe fn sift_post_blob_cached(
    sr: *const CSiftStreamReader,
    info: *const SiftTermInfo,
) -> bool {
    let mut off: u64 = 0;
    let mut len: u64 = 0;
    unsafe {
        sift_post_blob_range(info, &mut off, &mut len)
            && (len as usize) >= blob_keep_min()
            && crate::dispatch::io::segcache_has(
                sr,
                SIFT_SEGCACHE_BLOB,
                off,
                (len as usize) + SIFT_KERN_PAD,
            )
    }
}
unsafe fn cursor_buf_alloc(mcxt: *mut HostMemCtx, info: &SiftTermInfo) -> *mut u8 {
    unsafe {
        let size = sift_bm25::posting::tf::post_cursor_buf_size(info.flags, info.df);
        pg_post_stat(0, 1);
        pg_post_stat(1, size as u64);
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc_aligned(mcxt, size, SIFT_SIMD_ALIGN, false, &mut raw, &mut eb);
        check_r3(st, &eb);
        raw.cast::<u8>()
    }
}
unsafe fn post_read_status(
    sr: *mut CSiftStreamReader,
    off: u64,
    bytes: usize,
    out: *mut u8,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = seg_sr_read(sr, off, bytes, out.cast(), eb);
        if st == SiftStatus::Ok {
            seg_sr_unlock(sr);
        }
        st
    }
}
/* ---- Callbacks for `sift_bm25::posting::stream_driver` ---- */
unsafe extern "C" fn ps_read_cb(
    ctx: *mut c_void,
    off: u64,
    dst: *mut u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let c = ctx.cast::<CSiftPostingCursor>();
    unsafe { post_read_status((*c).sr, off, len, dst, &mut *eb) }
}
unsafe extern "C" fn ps_on_phase_cb(code: c_int) {
    pg_post_phase(code);
}
unsafe extern "C" fn ps_on_meta_bytes_cb(n: usize) {
    pg_post_stat(5, n as u64);
}
unsafe extern "C" fn ps_on_meta_decoded_cb(n: u32) {
    pg_post_stat(6, u64::from(n));
}
unsafe extern "C" fn ps_on_resident_groups_cb(n: u32) {
    pg_post_stat(7, u64::from(n));
}
unsafe extern "C" fn ps_on_stream_group_cb() {
    pg_post_stat(8, 1);
}
unsafe extern "C" fn ps_on_stream_bytes_cb(ctx: *mut c_void, rs_bytes: usize) {
    let c = ctx.cast::<CSiftPostingCursor>();
    unsafe {
        let bytes = pg_mem_chunk_space(c.cast())
            + pg_mem_chunk_space((*c).curbuf.cast())
            + rs_bytes
            + SIFT_POST_WINDOW as usize * SIFT_BLKS_PER_SB;
        pg_post_stat(9, bytes as u64);
    }
}
unsafe extern "C" fn ps_on_tf_decode_cb(is_block: bool, cnt: u32) {
    pg_post_stat(if is_block { 10 } else { 11 }, 1);
    pg_post_stat(12, u64::from(cnt));
}
unsafe extern "C" fn ps_tf_decode_cb(
    tf: *mut u8,
    l1: *const u8,
    nib: *const u8,
    esc: *const u8,
    pos: *mut CTfPos,
    n: u32,
) {
    unsafe {
        let k = &*sift_kern.load(Ordering::Relaxed);
        (k.tf_decode)(tf, l1, nib, esc, pos.cast(), n);
    }
}
unsafe extern "C" fn ps_bmw128_scan_cb(
    raw: *const u8,
    n: u32,
    k1_1mb: f32,
    k1_b_inv: f32,
    w_scale: f32,
) -> f32 {
    unsafe { sift_post_bmw128_ub_scan(raw.cast::<SiftBmw128>(), n, k1_1mb, k1_b_inv, w_scale) }
}
pub(super) static PS_OPS: SiftPostStreamOps = SiftPostStreamOps {
    read_bytes: Some(ps_read_cb),
    check_interrupts: Some(pg_check_interrupts),
    on_phase: Some(ps_on_phase_cb),
    on_meta_bytes: Some(ps_on_meta_bytes_cb),
    on_meta_decoded: Some(ps_on_meta_decoded_cb),
    on_resident_groups: Some(ps_on_resident_groups_cb),
    on_stream_group: Some(ps_on_stream_group_cb),
    on_stream_bytes: Some(ps_on_stream_bytes_cb),
    on_tf_decode: Some(ps_on_tf_decode_cb),
    tf_decode: Some(ps_tf_decode_cb),
    bmw128_ub_scan: Some(ps_bmw128_scan_cb),
};
unsafe extern "C" fn ps_drop_void(p: *mut c_void) {
    unsafe { sift_rs_ps_drop(p.cast::<RsPostStream>()) };
}
/* ---- Resident open / attach ---- */
unsafe fn post_attach(
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
    blob: *const u8,
    sr: *mut CSiftStreamReader,
    verify: bool,
) -> *mut CSiftPostingCursor {
    let mut eb = SiftErrBuf::default();
    let c = unsafe { host_alloc_zero_checked::<CSiftPostingCursor>(mcxt) };
    unsafe {
        (*c).info = *info;
        (*c).mcxt = mcxt;
        (*c).curbuf = cursor_buf_alloc(mcxt, &*(info));
        if blob.is_null() {
            if !sift_rs_post_validate_inline(
                (*info).flags,
                (*info).df,
                opt_slice((*info).inline_keys.as_ptr(), ((*info).df as usize).min(2)),
            ) {
                raise_corrupt_blob(info);
            }
            if ((*info).flags & SIFT_TERM_POS) != 0 {
                (*c).poslen = (*info).pos_len;
                let mut praw = ptr::null_mut();
                let pst = pg_alloc(
                    mcxt,
                    (*info).pos_len as usize,
                    false,
                    false,
                    &mut praw,
                    &mut eb,
                );
                check_r3(pst, &eb);
                ptr::copy_nonoverlapping(
                    (*info).inline_pos,
                    praw.cast::<u8>(),
                    (*info).pos_len as usize,
                );
                (*c).info.inline_pos = praw.cast::<u8>();
            }
            sift_post_rewind(c);
            return c;
        }
        (*c).bloblen = blob_len_checked(info);
        (*c).sr = sr;
        (*c).posoff = (*info).post_off + ((*c).bloblen as u64);
        (*c).blob = blob;
        let mut sc = SiftPostSidecar::default();
        let mut detail = ptr::null();
        let rc = sift_rs_post_attach_parse(
            &*info,
            blob,
            (*c).bloblen as u64,
            verify,
            &mut sc,
            &mut detail,
        );
        if rc == 1 {
            raise_corrupt_blob(info);
        }
        if rc == 2 {
            raise_malformed_blob(&*(info), detail);
        }
        if rc == 3 {
            sift_codec_corrupt(detail);
        }
        if ((*info).flags & SIFT_TERM_POS) != 0 {
            (*c).poslen = (*info).pos_len;
        }
        (*c).nck = sc.nck;
        (*c).ng = sc.ng;
        (*c).nwin = sc.nwin;
        (*c).ntf_ckpts = sc.ntf_ckpts;
        (*c).nlist_restart = sc.nlist_restart;
        (*c).nbmw = sc.nbmw;
        (*c).windir = sc.windir;
        (*c).gs = sc.gs;
        (*c).blkrows = sc.blkrows;
        (*c).tf_ckpts = sc.tf_ckpts;
        (*c).list_restarts = sc.list_restarts;
        (*c).bmw = sc.bmw.cast::<SiftBmw128>();
        (*c).l1 = sc.l1;
        (*c).nib = sc.nib;
        (*c).esc = sc.esc;
        sift_post_rewind(c);
    }
    c
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum PostOpenMode {
    Cached,
    Uncached,
    Verified,
}
unsafe fn post_open_mode(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
    mode: PostOpenMode,
) -> *mut CSiftPostingCursor {
    let mut blob: *mut u8 = ptr::null_mut();
    let mut handle = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) == 0 {
            let len = blob_len_checked(info);
            let mut kept = false;
            if mode != PostOpenMode::Cached || len < blob_keep_min() {
                let mut braw = ptr::null_mut();
                let st = pg_alloc_aligned(
                    mcxt,
                    len + SIFT_KERN_PAD,
                    SIFT_SIMD_ALIGN,
                    false,
                    &mut braw,
                    &mut eb,
                );
                check_r3(st, &eb);
                blob = braw.cast::<u8>();
            } else {
                let mut obj = ptr::null_mut();
                let st = pg_segcache_get_sr(PgSegcacheGetSrArgs {
                    sr,
                    kind: SIFT_SEGCACHE_BLOB,
                    id: (*info).post_off,
                    size: len + SIFT_KERN_PAD,
                    mcxt,
                    obj: &mut obj,
                    handle: &mut handle,
                    hit_out: &mut kept,
                    err: &mut eb,
                });
                check_r3(st, &eb);
                blob = obj.cast::<u8>();
            }
            if kept {
                pg_post_stat(2, 1);
            } else {
                pg_post_stat(3, 1);
                pg_post_stat(4, (len + SIFT_KERN_PAD) as u64);
                let rst = post_read_status(sr, (*info).post_off, len, blob, &mut eb);
                check_r3(rst, &eb);
                ptr::write_bytes(blob.add(len), 0, SIFT_KERN_PAD);
            }
        }
        let c = post_attach(info, mcxt, blob, sr, mode == PostOpenMode::Verified);
        (*c).uncached = mode == PostOpenMode::Uncached;
        if !handle.is_null() {
            segcache_ready(handle);
        }
        c
    }
}
pub unsafe extern "C" fn sift_post_open(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) == 0
            && post_stream_preferred(&*(info), blob_len_checked(info))
        {
            return sift_post_open_stream(sr, info, mcxt);
        }
        post_open_mode(sr, info, mcxt, PostOpenMode::Cached)
    }
}
pub unsafe fn sift_post_open_uncached(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Uncached) }
}
pub unsafe fn sift_post_open_blob(
    info: *const SiftTermInfo,
    blob: *const u8,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe { post_attach(info, mcxt, blob, ptr::null_mut(), false) }
}
pub unsafe extern "C" fn sift_post_open_verified(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Verified) }
}
/* ---- Streaming window & cursor callbacks ---- */
#[inline]
pub(super) unsafe fn cursor_from_cur(cur: *mut SiftCur) -> *mut CSiftPostingCursor {
    unsafe { cur.byte_sub(offset_of!(CSiftPostingCursor, cur)).cast() }
}
pub unsafe fn sift_post_window_bound(c: *mut CSiftPostingCursor, i: u32) -> *const CGroupBounds {
    let mut out = ptr::null();
    unsafe {
        crate::query_api::checked_result(|| {
            sift_rs_ps_window_bound((*c).stream, c.cast(), &PS_OPS, i, &mut out)
        })
    };
    out
}
pub(crate) unsafe fn sift_post_window_count(c: *const CSiftPostingCursor) -> u32 {
    unsafe {
        if (*c).stream.is_null() {
            0
        } else {
            sift_rs_ps_nwin(&*(*c).stream)
        }
    }
}
pub(crate) unsafe fn sift_post_window_max_bound(c: *const CSiftPostingCursor, win: u32) -> c_int {
    unsafe {
        if (*c).stream.is_null() {
            return -1;
        }
        let mut out: c_int = -1;
        crate::query_api::checked_result(|| {
            sift_rs_ps_window_max_bound(&*(*c).stream, c.cast_mut().cast(), &PS_OPS, win, &mut out)
        });
        out
    }
}
pub unsafe fn sift_post_window_seek(c: *mut CSiftPostingCursor, start: u32, gid: u32) -> u32 {
    let mut out: u32 = 0;
    unsafe {
        crate::query_api::checked_result(|| {
            sift_rs_ps_window_seek((*c).stream, c.cast(), &PS_OPS, start, gid, &mut out)
        })
    };
    out
}
pub(super) unsafe extern "C" fn post_locate(cur: *mut SiftCur, start: u32, gid: u32) -> u32 {
    let mut out: u32 = 0;
    unsafe {
        crate::query_api::checked_result(|| {
            let c = cursor_from_cur(cur);
            sift_rs_ps_locate((*c).stream, cur, c.cast(), &PS_OPS, start, gid, &mut out)
        })
    };
    out
}
pub(super) unsafe extern "C" fn post_group_peek(cur: *const SiftCur, off: u64, out: *mut u8) {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        let c = cursor_from_cur(cur.cast_mut());
        post_read_status(
            (*c).sr,
            sift_rs_ps_groups_off(&*(*c).stream) + off,
            32,
            out,
            &mut eb,
        )
    };
    check_r3(st, &eb);
}
pub(super) unsafe extern "C" fn post_group_read(
    cur: *mut SiftCur,
    off: u64,
    len: u32,
) -> *const u8 {
    let mut out = ptr::null();
    unsafe {
        crate::query_api::checked_result(|| {
            let c = cursor_from_cur(cur);
            sift_rs_ps_group_read((*c).stream, c.cast(), &PS_OPS, off, len, &mut out)
        })
    };
    out
}
pub unsafe fn sift_post_open_stream(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let len = blob_len_checked(info);
        if len < blob_keep_min() {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let restart_cnt = (*info).df / SIFT_LIST_RESTART_STEP as u32;
        if ((*info).flags & SIFT_TERM_SPARSE) != 0
            && !(((*info).flags & SIFT_TERM_FMT11) != 0 && restart_cnt > 0)
        {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc(
            mcxt,
            core::mem::size_of::<CSiftPostingCursor>(),
            true,
            false,
            &mut raw,
            &mut eb,
        );
        check_r3(st, &eb);
        let c = raw.cast::<CSiftPostingCursor>();
        (*c).info = *info;
        (*c).mcxt = mcxt;
        (*c).sr = sr;
        (*c).bloblen = len;
        (*c).curbuf = cursor_buf_alloc(mcxt, &*(info));
        (*c).posoff = (*info).post_off + (len as u64);
        let mut meta = SiftPostStreamOpenOut::default();
        let ost = crate::guard::run_ffi(&mut eb, || {
            sift_rs_ps_open(SiftRsPsOpenArgs {
                ctx: c.cast(),
                ops: &PS_OPS,
                post_off: (*info).post_off,
                blob_len: len as u64,
                codec_len: (*info).codec_len,
                df: (*info).df,
                nnib: (*info).nnib,
                pos_len: (*info).pos_len,
                flags: (*info).flags,
                meta_out: &mut meta,
                out: &mut (*c).stream,
            })
        });
        check_r3(ost, &eb);
        rs_register_drop(mcxt, (*c).stream.cast(), ps_drop_void);
        (*c).ng = meta.ng;
        (*c).nbmw = meta.nbmw;
        (*c).poslen = meta.poslen;
        (*c).nck = meta.nck;
        sift_post_rewind(c);
        c
    }
}
pub(crate) unsafe fn sift_post_clone(
    src: *const CSiftPostingCursor,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        let mut raw = ptr::null_mut();
        checked_call(|eb| {
            pg_alloc(
                mcxt,
                core::mem::size_of::<CSiftPostingCursor>(),
                false,
                false,
                &mut raw,
                eb,
            )
        });
        let c = raw.cast::<CSiftPostingCursor>();
        ptr::copy_nonoverlapping(src, c, 1);
        (*c).mcxt = mcxt;
        (*c).bounds = ptr::null_mut();
        (*c).pos_cache = ptr::null_mut();
        (*c).curbuf = cursor_buf_alloc(mcxt, &(*src).info);
        if !(*src).stream.is_null() {
            (*c).stream = sift_rs_ps_clone((*src).stream);
            rs_register_drop(mcxt, (*c).stream.cast(), ps_drop_void);
        }
        sift_post_rewind(c);
        c
    }
}
pub unsafe extern "C" fn sift_post_cursor(c: *mut CSiftPostingCursor) -> *mut SiftCur {
    unsafe { &raw mut (*c).cur }
}
pub(crate) unsafe fn sift_post_has_bmw128(c: *const CSiftPostingCursor) -> bool {
    unsafe { (*c).nbmw > 0 }
}
pub(crate) unsafe fn sift_post_max_bound(c: *const CSiftPostingCursor) -> u8 {
    unsafe { (*c).info.max_bound }
}
pub unsafe fn sift_post_group_stats(c: &CSiftPostingCursor, ng: &mut u32, nrows: &mut u32) {
    unsafe {
        *ng = c.ng;
        *nrows = if !c.stream.is_null() {
            sift_rs_ps_nrows(&*c.stream)
        } else {
            sift_rs_post_count_blkbound(opt_slice(c.gs, c.ng as usize))
        };
    }
}
pub(crate) unsafe fn sift_post_fmt11_bytes(c: &CSiftPostingCursor) -> u64 {
    unsafe {
        if !c.stream.is_null() {
            sift_rs_ps_fmt11_bytes(&*c.stream)
        } else {
            sift_rs_post_fmt11_bytes(c.info.flags, c.nlist_restart, c.nwin, c.ntf_ckpts)
        }
    }
}
