//! Direct C-ABI entrypoints for `SiftPostingCursor` (replaces `src/bm25/bridge/posting.c`
//! and `src/bm25/posting/tf.h`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, offset_of};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::postw_logic::{CGroupScore, CTfCkpt, CWinDirEnt};
use sift_bm25::posting::tf_ops::{CGroupBounds, CTfPos};

use crate::bm25_engine::SiftBmw128;
use crate::bm25_engine::bmw128::sift_post_bmw128_ub_scan;
use crate::bm25_engine::query_api::{check_r3, copy_c_field};
use crate::bm25_simd::SiftGrp;
use crate::c_host::sift_host_limit_get;

use crate::flip1_bm25::pos_driver::RsPosCache;
use crate::flip1_bm25::post_stream::{
    RsPostStream, SiftPostStreamOpenOut, SiftPostStreamOps, sift_rs_ps_clone, sift_rs_ps_drop,
    sift_rs_ps_fmt11_bytes, sift_rs_ps_group_read, sift_rs_ps_groups_off, sift_rs_ps_locate,
    sift_rs_ps_nrows, sift_rs_ps_nwin, sift_rs_ps_open, sift_rs_ps_window_bound,
    sift_rs_ps_window_max_bound, sift_rs_ps_window_seek,
};
use crate::flip1_bm25::posting::{
    SiftPostSidecar, sift_rs_post_attach_parse, sift_rs_post_fmt11_bytes,
};
use crate::flip1_bm25::posting_tf_api::sift_post_rewind;
use crate::flip1_bm25::{SIFT_LIST_BLOCK, SiftCur, SiftTermInfo};
use crate::r3_bm25_ffi::host::{
    host_alloc_zero_checked, r3_host_alloc, r3_host_alloc_aligned, r3_host_check_interrupts,
    rs_register_drop, sift_codec_corrupt,
};
use crate::r3_bm25_ffi::kernels::sift_kern;
use crate::r3_bm25_ffi::seg_abi::CSiftStreamReader;
use crate::r3_bm25_ffi::walk_post_ffi::{
    sift_rs_post_blob_len, sift_rs_post_count_blkbound, sift_rs_post_cursor_buf_size,
    sift_rs_post_stream_preferred, sift_rs_post_validate_inline,
};

const BLOB_KEEP_MIN: i64 = 8192;
pub(super) const BOUNDS_CACHE_MIN_NG: u32 = 64;
const SIFT_KERN_PAD: usize = 64;
const SIFT_SIMD_ALIGN: usize = 64;
pub(super) const SIFT_SPAN_MIN_DF: u32 = 1024;
const SIFT_LIST_RESTART_STEP: u32 = (SIFT_LIST_BLOCK as u32) * 8;
const SIFT_POST_WINDOW: usize = 8;
const SIFT_BLKS_PER_SB: usize = 16;

const SIFT_TERM_SPARSE: u8 = 0x01;
pub(super) const SIFT_TERM_INLINE: u8 = 0x02;
pub(super) const SIFT_TERM_ALL_TF1: u8 = 0x04;
const SIFT_TERM_POS: u8 = 0x08;
const SIFT_TERM_FMT11: u8 = 0x80;
pub(super) const SIFT_GS_ALL_TF1: u8 = 0x01;

const SIFT_SEGCACHE_BLOB: c_int = 1;
pub(super) const SIFT_SEGCACHE_BOUNDS: c_int = 3;

/// C-ABI mirror of `struct SiftPostingCursor` in `src/bm25/posting/int.h`.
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
    pub mcxt: *mut c_void,
}

pub(super) use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_cur_seek_ext_try, r3_host_post_phase, r3_host_segcache_get_sr, r3_seg_segcache_ready,
};
use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_segcache_can_keep, r3_host_segcache_has, r3_seg_sr_read, r3_seg_sr_unlock,
};
use crate::r3_bm25_ffi::host_ops::r3_host_mem_chunk_space;
pub(super) use crate::r3_bm25_ffi::host_ops::stats::r3_host_post_stat;

#[inline]
fn blob_keep_min() -> usize {
    // SAFETY: static limit lookup.
    unsafe { sift_host_limit_get(c"blob_keep_min".as_ptr(), BLOB_KEEP_MIN) as usize }
}

pub(super) unsafe fn raise_corrupt_blob(info: *const SiftTermInfo) -> ! {
    let mut eb = SiftErrBuf::zeroed();
    eb.status = SiftStatus::ErrCorruptIndex as u32;
    // SAFETY: `info` is valid.
    let off = unsafe { (*info).post_off };
    let msg = format!("sift: term blob at {off} does not match its dictionary entry");
    copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
    drop(msg);
    // SAFETY: zero live `Drop` locals.
    unsafe { crate::r3_bm25_ffi::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb) }
}

unsafe fn raise_malformed_blob(info: *const SiftTermInfo, detail: *const c_char) -> ! {
    let mut eb = SiftErrBuf::zeroed();
    eb.status = SiftStatus::ErrCorruptIndex as u32;
    // SAFETY: `info` is valid; `detail` is static C string.
    let off = unsafe { (*info).post_off };
    let msg = format!("sift: term blob at {off} is malformed");
    copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
    drop(msg);
    if !detail.is_null() {
        // SAFETY: `detail` is a NUL-terminated static string from `sift_rs_post_attach_parse`.
        if let Ok(ds) = unsafe { CStr::from_ptr(detail) }.to_str() {
            let det = format!("{ds}.");
            copy_c_field(&mut eb.detail, &mut eb.detail_len, &det);
            drop(det);
        }
    }
    // SAFETY: zero live `Drop` locals.
    unsafe { crate::r3_bm25_ffi::host::bm25_raise(SiftStatus::ErrCorruptIndex, &eb) }
}

unsafe fn blob_len_checked(info: *const SiftTermInfo) -> usize {
    let mut len: u64 = 0;
    // SAFETY: `info` is valid.
    unsafe {
        if !sift_rs_post_blob_len((*info).flags, (*info).post_len, (*info).pos_len, &mut len) {
            raise_corrupt_blob(info);
        }
    }
    len as usize
}

unsafe fn post_stream_preferred(info: *const SiftTermInfo, len: usize) -> bool {
    // SAFETY: `info` is valid; delegates to Rust policy helper.
    unsafe {
        sift_rs_post_stream_preferred(
            (*info).flags,
            (*info).df,
            len,
            blob_keep_min(),
            r3_host_segcache_can_keep(len + SIFT_KERN_PAD),
        )
    }
}

/// Computes `(off, len)` of a term blob if resident caching is preferred (`sift_post_blob_range`).
///
/// # Safety
/// `info`, `off`, and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_blob_range(
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    // SAFETY: `info`, `off`, and `len` are valid.
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 {
            return false;
        }
        *off = (*info).post_off;
        let blen = blob_len_checked(info);
        *len = blen as u64;
        !post_stream_preferred(info, blen)
    }
}

/// Returns whether a term blob is already cached in segcache (`sift_post_blob_cached`).
///
/// # Safety
/// `sr` and `info` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_blob_cached(
    sr: *const CSiftStreamReader,
    info: *const SiftTermInfo,
) -> bool {
    let mut off: u64 = 0;
    let mut len: u64 = 0;
    // SAFETY: checks range and probes segcache.
    unsafe {
        sift_post_blob_range(info, &mut off, &mut len)
            && (len as usize) >= blob_keep_min()
            && r3_host_segcache_has(sr, SIFT_SEGCACHE_BLOB, off, (len as usize) + SIFT_KERN_PAD)
    }
}

unsafe fn cursor_buf_alloc(mcxt: *mut c_void, info: *const SiftTermInfo) -> *mut u8 {
    // SAFETY: computes buffer size and allocates SIMD-aligned buffer in `mcxt`.
    let size = unsafe { sift_rs_post_cursor_buf_size((*info).flags, (*info).df) };
    // SAFETY: testing stats.
    unsafe {
        r3_host_post_stat(0, 1);
        r3_host_post_stat(1, size as u64);
    }
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates aligned buffer.
    let st =
        unsafe { r3_host_alloc_aligned(mcxt, size, SIFT_SIMD_ALIGN, false, &mut raw, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    raw.cast::<u8>()
}

unsafe fn post_read_status(
    sr: *mut CSiftStreamReader,
    off: u64,
    bytes: usize,
    out: *mut u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `bytes` from `sr` into `out` and unlocks `sr`.
    unsafe {
        let st = r3_seg_sr_read(sr, off, bytes, out.cast(), eb);
        if st == SiftStatus::Ok {
            r3_seg_sr_unlock(sr);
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
    // SAFETY: `c` and `(*c).sr` are valid.
    unsafe { post_read_status((*c).sr, off, len, dst, eb) }
}

unsafe extern "C" fn ps_on_phase_cb(code: c_int) {
    // SAFETY: delegates to host phase visit.
    unsafe { r3_host_post_phase(code) };
}

unsafe extern "C" fn ps_on_meta_bytes_cb(n: usize) {
    // SAFETY: testing stat.
    unsafe { r3_host_post_stat(5, n as u64) };
}

unsafe extern "C" fn ps_on_meta_decoded_cb(n: u32) {
    // SAFETY: testing stat.
    unsafe { r3_host_post_stat(6, u64::from(n)) };
}

unsafe extern "C" fn ps_on_resident_groups_cb(n: u32) {
    // SAFETY: testing stat.
    unsafe { r3_host_post_stat(7, u64::from(n)) };
}

unsafe extern "C" fn ps_on_stream_group_cb() {
    // SAFETY: testing stat.
    unsafe { r3_host_post_stat(8, 1) };
}

unsafe extern "C" fn ps_on_stream_bytes_cb(ctx: *mut c_void, rs_bytes: usize) {
    let c = ctx.cast::<CSiftPostingCursor>();
    // SAFETY: computes total cursor resident bytes for testing stat.
    unsafe {
        let bytes = r3_host_mem_chunk_space(c.cast())
            + r3_host_mem_chunk_space((*c).curbuf.cast())
            + rs_bytes
            + SIFT_POST_WINDOW * SIFT_BLKS_PER_SB;
        r3_host_post_stat(9, bytes as u64);
    }
}

unsafe extern "C" fn ps_on_tf_decode_cb(is_block: bool, cnt: u32) {
    // SAFETY: testing stats.
    unsafe {
        r3_host_post_stat(if is_block { 10 } else { 11 }, 1);
        r3_host_post_stat(12, u64::from(cnt));
    }
}

unsafe extern "C" fn ps_tf_decode_cb(
    tf: *mut u8,
    l1: *const u8,
    nib: *const u8,
    esc: *const u8,
    pos: *mut CTfPos,
    n: u32,
) {
    // SAFETY: invokes active SIMD TF decode kernel directly in Rust.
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
    // SAFETY: invokes BMW128 SIMD scanner directly in Rust.
    unsafe { sift_post_bmw128_ub_scan(raw.cast::<SiftBmw128>(), n, k1_1mb, k1_b_inv, w_scale) }
}

pub(super) static PS_OPS: SiftPostStreamOps = SiftPostStreamOps {
    read_bytes: Some(ps_read_cb),
    check_interrupts: Some(r3_host_check_interrupts),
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
    // SAFETY: `p` was created by `sift_rs_ps_open` or `sift_rs_ps_clone`.
    unsafe { sift_rs_ps_drop(p.cast::<RsPostStream>()) };
}

/* ---- Resident open / attach ---- */

unsafe fn post_attach(
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
    blob: *const u8,
    sr: *mut CSiftStreamReader,
    verify: bool,
) -> *mut CSiftPostingCursor {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates zeroed `CSiftPostingCursor` in `mcxt`.
    let c = unsafe { host_alloc_zero_checked::<CSiftPostingCursor>(mcxt) };
    // SAFETY: populates `c` from `info` and `blob`.
    unsafe {
        (*c).info = *info;
        (*c).mcxt = mcxt;
        (*c).curbuf = cursor_buf_alloc(mcxt, info);
        if blob.is_null() {
            if !sift_rs_post_validate_inline(
                (*info).flags,
                (*info).df,
                (*info).inline_keys.as_ptr(),
            ) {
                raise_corrupt_blob(info);
            }
            if ((*info).flags & SIFT_TERM_POS) != 0 {
                (*c).poslen = (*info).pos_len;
                let mut praw: *mut c_void = ptr::null_mut();
                let pst = r3_host_alloc(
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
        let mut sc = MaybeUninit::<SiftPostSidecar>::zeroed().assume_init();
        let mut detail: *const c_char = ptr::null();
        let rc = sift_rs_post_attach_parse(
            info,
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
            raise_malformed_blob(info, detail);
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
    mcxt: *mut c_void,
    mode: PostOpenMode,
) -> *mut CSiftPostingCursor {
    let mut blob: *mut u8 = ptr::null_mut();
    let mut handle: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads/caches term blob if not inline.
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) == 0 {
            let len = blob_len_checked(info);
            let mut kept = false;
            if mode != PostOpenMode::Cached || len < blob_keep_min() {
                let mut braw: *mut c_void = ptr::null_mut();
                let st = r3_host_alloc_aligned(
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
                let mut obj: *mut c_void = ptr::null_mut();
                let st = r3_host_segcache_get_sr(
                    sr,
                    SIFT_SEGCACHE_BLOB,
                    (*info).post_off,
                    len + SIFT_KERN_PAD,
                    mcxt,
                    &mut obj,
                    &mut handle,
                    &mut kept,
                    &mut eb,
                );
                check_r3(st, &eb);
                blob = obj.cast::<u8>();
            }
            if kept {
                r3_host_post_stat(2, 1);
            } else {
                r3_host_post_stat(3, 1);
                r3_host_post_stat(4, (len + SIFT_KERN_PAD) as u64);
                let rst = post_read_status(sr, (*info).post_off, len, blob, &mut eb);
                check_r3(rst, &eb);
                ptr::write_bytes(blob.add(len), 0, SIFT_KERN_PAD);
            }
        }
        let c = post_attach(info, mcxt, blob, sr, mode == PostOpenMode::Verified);
        (*c).uncached = mode == PostOpenMode::Uncached;
        if !handle.is_null() {
            r3_seg_segcache_ready(handle);
        }
        c
    }
}

/// Opens a posting cursor (streaming or resident) (`sift_post_open`).
///
/// # Safety
/// `sr`, `info`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_open(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    // SAFETY: checks stream preference and opens accordingly.
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) == 0
            && post_stream_preferred(info, blob_len_checked(info))
        {
            return sift_post_open_stream(sr, info, mcxt);
        }
        post_open_mode(sr, info, mcxt, PostOpenMode::Cached)
    }
}

/// Opens an uncached resident posting cursor (`sift_post_open_uncached`).
///
/// # Safety
/// `sr`, `info`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_open_uncached(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    // SAFETY: delegates to `post_open_mode`.
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Uncached) }
}

/// Opens a posting cursor over an in-memory blob (`sift_post_open_blob`).
///
/// # Safety
/// `info`, `blob`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_open_blob(
    info: *const SiftTermInfo,
    blob: *const u8,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    // SAFETY: delegates to `post_attach`.
    unsafe { post_attach(info, mcxt, blob, ptr::null_mut(), false) }
}

/// Opens a verified resident posting cursor (`sift_post_open_verified`).
///
/// # Safety
/// `sr`, `info`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_open_verified(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    // SAFETY: delegates to `post_open_mode`.
    unsafe { post_open_mode(sr, info, mcxt, PostOpenMode::Verified) }
}

/* ---- Streaming window & cursor callbacks ---- */

#[inline]
pub(super) unsafe fn cursor_from_cur(cur: *mut SiftCur) -> *mut CSiftPostingCursor {
    // SAFETY: `cur` is the `cur` field of `CSiftPostingCursor`.
    unsafe {
        cur.cast::<u8>()
            .sub(offset_of!(CSiftPostingCursor, cur))
            .cast()
    }
}

/// Returns bounds for streamed group `i` (`sift_post_window_bound`).
///
/// # Safety
/// `c` must be valid and streaming.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_window_bound(
    c: *mut CSiftPostingCursor,
    i: u32,
) -> *const CGroupBounds {
    let mut out: *const CGroupBounds = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust stream driver.
    let st =
        unsafe { sift_rs_ps_window_bound((*c).stream, c.cast(), &PS_OPS, i, &mut out, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    out
}

/// Returns streaming window count (`sift_post_window_count`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_window_count(c: *const CSiftPostingCursor) -> u32 {
    // SAFETY: `c` is valid.
    unsafe {
        if (*c).stream.is_null() {
            0
        } else {
            sift_rs_ps_nwin((*c).stream)
        }
    }
}

/// Returns max bound of window `win`, or -1 (`sift_post_window_max_bound`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_window_max_bound(
    c: *const CSiftPostingCursor,
    win: u32,
) -> c_int {
    // SAFETY: `c` is valid.
    unsafe {
        if (*c).stream.is_null() {
            return -1;
        }
        let mut out: c_int = -1;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_ps_window_max_bound(
            (*c).stream,
            c.cast_mut().cast(),
            &PS_OPS,
            win,
            &mut out,
            &mut eb,
        );
        check_r3(st, &eb);
        out
    }
}

/// Seeks streamed window directory for `gid` starting at `start` (`sift_post_window_seek`).
///
/// # Safety
/// `c` must be valid and streaming.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_window_seek(
    c: *mut CSiftPostingCursor,
    start: u32,
    gid: u32,
) -> u32 {
    let mut out: u32 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust stream driver.
    let st = unsafe {
        sift_rs_ps_window_seek(
            (*c).stream,
            c.cast(),
            &PS_OPS,
            start,
            gid,
            &mut out,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    out
}

pub(super) unsafe extern "C" fn post_locate(cur: *mut SiftCur, start: u32, gid: u32) -> u32 {
    let mut out: u32 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `cur` is embedded in `CSiftPostingCursor`.
    let st = unsafe {
        let c = cursor_from_cur(cur);
        sift_rs_ps_locate(
            (*c).stream,
            cur,
            c.cast(),
            &PS_OPS,
            start,
            gid,
            &mut out,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    out
}

pub(super) unsafe extern "C" fn post_group_peek(cur: *const SiftCur, off: u64, out: *mut u8) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `cur` is embedded in `CSiftPostingCursor`.
    let st = unsafe {
        let c = cursor_from_cur(cur.cast_mut());
        post_read_status(
            (*c).sr,
            sift_rs_ps_groups_off((*c).stream) + off,
            32,
            out,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

pub(super) unsafe extern "C" fn post_group_read(
    cur: *mut SiftCur,
    off: u64,
    len: u32,
) -> *const u8 {
    let mut out: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `cur` is embedded in `CSiftPostingCursor`.
    let st = unsafe {
        let c = cursor_from_cur(cur);
        sift_rs_ps_group_read((*c).stream, c.cast(), &PS_OPS, off, len, &mut out, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    out
}

/// Opens a streaming posting cursor (`sift_post_open_stream`).
///
/// # Safety
/// `sr`, `info`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_open_stream(
    sr: *mut CSiftStreamReader,
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    // SAFETY: validates eligibility for streaming and opens `RsPostStream`.
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let len = blob_len_checked(info);
        if len < blob_keep_min() {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let restart_cnt = (*info).df / SIFT_LIST_RESTART_STEP;
        if ((*info).flags & SIFT_TERM_SPARSE) != 0
            && !(((*info).flags & SIFT_TERM_FMT11) != 0 && restart_cnt > 0)
        {
            return sift_post_open_uncached(sr, info, mcxt);
        }
        let mut raw: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = r3_host_alloc(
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
        (*c).curbuf = cursor_buf_alloc(mcxt, info);
        (*c).posoff = (*info).post_off + (len as u64);
        let mut meta = SiftPostStreamOpenOut::default();
        let ost = sift_rs_ps_open(
            c.cast(),
            &PS_OPS,
            (*info).post_off,
            len as u64,
            (*info).codec_len,
            (*info).df,
            (*info).nnib,
            (*info).pos_len,
            (*info).flags,
            &mut meta,
            &mut (*c).stream,
            &mut eb,
        );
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

/// Clones `src` into `mcxt` (`sift_post_clone`).
///
/// # Safety
/// `src` and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_clone(
    src: *const CSiftPostingCursor,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates clone struct in `mcxt`.
    let st = unsafe {
        r3_host_alloc(
            mcxt,
            core::mem::size_of::<CSiftPostingCursor>(),
            false,
            false,
            &mut raw,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let c = raw.cast::<CSiftPostingCursor>();
    // SAFETY: copies fields, allocates fresh curbuf, clones stream state, rewinds.
    unsafe {
        ptr::copy_nonoverlapping(src, c, 1);
        (*c).mcxt = mcxt;
        (*c).bounds = ptr::null_mut();
        (*c).pos_cache = ptr::null_mut();
        (*c).curbuf = cursor_buf_alloc(mcxt, &raw const (*src).info);
        if !(*src).stream.is_null() {
            (*c).stream = sift_rs_ps_clone((*src).stream);
            rs_register_drop(mcxt, (*c).stream.cast(), ps_drop_void);
        }
        sift_post_rewind(c);
    }
    c
}

/// Returns embedded `sift_cur` pointer (`sift_post_cursor`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_cursor(c: *mut CSiftPostingCursor) -> *mut SiftCur {
    // SAFETY: `c` is valid.
    unsafe { &raw mut (*c).cur }
}

/// Returns whether cursor has BMW128 blocks (`sift_post_has_bmw128`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_has_bmw128(c: *const CSiftPostingCursor) -> bool {
    // SAFETY: `c` is valid.
    unsafe { (*c).nbmw > 0 }
}

/// Returns term's quantized max bound (`sift_post_max_bound`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_max_bound(c: *const CSiftPostingCursor) -> u8 {
    // SAFETY: `c` is valid.
    unsafe { (*c).info.max_bound }
}

/// Returns `(ng, nrows)` group stats (`sift_post_group_stats`).
///
/// # Safety
/// `c`, `ng`, and `nrows` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_group_stats(
    c: *const CSiftPostingCursor,
    ng: *mut u32,
    nrows: *mut u32,
) {
    // SAFETY: `c`, `ng`, and `nrows` are valid.
    unsafe {
        *ng = (*c).ng;
        *nrows = if !(*c).stream.is_null() {
            sift_rs_ps_nrows((*c).stream)
        } else {
            sift_rs_post_count_blkbound((*c).gs, (*c).ng)
        };
    }
}

/// Returns Format 11 sidecar byte count (`sift_post_fmt11_bytes`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_fmt11_bytes(c: *const CSiftPostingCursor) -> u64 {
    // SAFETY: `c` is valid.
    unsafe {
        if !(*c).stream.is_null() {
            sift_rs_ps_fmt11_bytes((*c).stream)
        } else {
            sift_rs_post_fmt11_bytes(
                (*c).info.flags,
                (*c).nlist_restart,
                (*c).nwin,
                (*c).ntf_ckpts,
            )
        }
    }
}
