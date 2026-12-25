//! Direct C-ABI entrypoints for BM25 KeySpool and position readers/caches
//! (replaces sections 1-2 of `src/bm25/bridge/pos.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::SiftPosBuf;
use crate::bm25_engine::posblk_api::sift_posbuf_grow;
use crate::flip1_bm25::posting_api::CSiftPostingCursor;
use crate::flip1_bm25::posting_tf_api::{pos_cursor_poslen, pos_cursor_view};
use crate::r3_bm25_ffi::host::{
    bm25_raise, r3_host_alloc, r3_host_mcxt_current, r3_host_spool_len, r3_host_spool_read,
    r3_host_spool_rewind, r3_host_spool_write, r3_raise_err, rs_register_drop,
};

use super::pos_driver::{
    RsKeySpoolRead, RsPosCache, RsPosReader, SiftKeySpoolOps, SiftPosIoOps, SiftPosMetaC,
    sift_rs_ks_add, sift_rs_ks_encode_list, sift_rs_ks_read_drop, sift_rs_ks_read_group,
    sift_rs_ks_read_open, sift_rs_pos_cache_drop, sift_rs_pos_cache_new, sift_rs_pos_get,
    sift_rs_pr_ckpt_ok, sift_rs_pr_drop, sift_rs_pr_next, sift_rs_pr_open, sift_rs_pr_record,
    sift_rs_pr_rest,
};
use super::pos_phrase::sift_rs_pos_next;

const SIFT_GRP_MAXTIDS: u32 = 256 * 512;

/// C-ABI mirror of `SiftKeySpool` in `src/bm25/posting/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeySpool {
    pub sp: *mut c_void,
    pub last: u64,
    pub maxoff: u32,
    pub n: u32,
}

/// C-ABI mirror of `SiftKeyRead` in `src/bm25/posting/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyRead {
    pub sp: *mut c_void,
    pub rs: *mut RsKeySpoolRead,
    pub drop_handle: *mut c_void,
}

/// C-ABI mirror of `struct SiftPosReader` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPosReader {
    pub c: *mut c_void,
    pub rs: *mut RsPosReader,
}

#[repr(C)]
struct KsCtx {
    sp: *mut c_void,
    sw: *mut c_void,
    tf_restarts: *mut c_void,
    out_restarts: *mut c_void,
}

impl KsCtx {
    #[inline]
    fn spool_only(sp: *mut c_void) -> Self {
        Self {
            sp,
            sw: ptr::null_mut(),
            tf_restarts: ptr::null_mut(),
            out_restarts: ptr::null_mut(),
        }
    }
}

struct CursorView {
    meta: SiftPosMetaC,
    inline_pos: *const u8,
    sr: *mut c_void,
    posoff: u64,
    cache_slot: *mut *mut RsPosCache,
    mcxt: *mut c_void,
}

use crate::r3_bm25_ffi::host_ops::io_ops::{r3_pos_sr_read_try, r3_pos_sw_write_try};
use crate::r3_bm25_ffi::host_ops::stats::r3_pos_on_ckpt_bytes;
use crate::r3_bm25_ffi::host_ops::{rs_drop_handle_now, rs_register_drop_handle};

#[inline]
pub(super) unsafe fn raise_r3_if_err(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals; `r3_raise_err` diverges.
        unsafe { r3_raise_err(st, eb) };
    }
}

unsafe fn read_cursor_view(c: *mut c_void) -> CursorView {
    let mut post_off = 0u64;
    let mut poslen = 0u64;
    let mut df = 0u32;
    let mut nck = 0u32;
    let mut flags = 0u8;
    let mut inline_pos: *const u8 = ptr::null();
    let mut sr: *mut c_void = ptr::null_mut();
    let mut posoff = 0u64;
    let mut cache_slot: *mut *mut c_void = ptr::null_mut();
    let mut mcxt: *mut c_void = ptr::null_mut();
    // SAFETY: `c` is a valid `SiftPostingCursor`.
    unsafe {
        pos_cursor_view(
            c.cast::<CSiftPostingCursor>(),
            &mut post_off,
            &mut poslen,
            &mut df,
            &mut nck,
            &mut flags,
            &mut inline_pos,
            &mut sr,
            &mut posoff,
            (&raw mut cache_slot).cast(),
            &mut mcxt,
        );
    }
    CursorView {
        meta: SiftPosMetaC {
            post_off,
            poslen,
            df,
            nck,
            flags,
        },
        inline_pos,
        sr,
        posoff,
        cache_slot: cache_slot.cast::<*mut RsPosCache>(),
        mcxt,
    }
}

/* ---- 1. KeySpool bridge ---- */

unsafe extern "C" fn ks_sp_write(
    c: *mut c_void,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_write((*c.cast::<KsCtx>()).sp, d.cast::<c_void>(), n, e) }
}

unsafe extern "C" fn ks_sp_read(
    c: *mut c_void,
    d: *mut u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_read((*c.cast::<KsCtx>()).sp, d.cast::<c_void>(), n, e) }
}

unsafe extern "C" fn ks_sp_rewind(c: *mut c_void, e: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_rewind((*c.cast::<KsCtx>()).sp, e) }
}

unsafe extern "C" fn ks_sp_len(c: *mut c_void) -> u64 {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_len((*c.cast::<KsCtx>()).sp) }
}

unsafe extern "C" fn ks_sw_write(
    c: *mut c_void,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_pos_sw_write_try((*c.cast::<KsCtx>()).sw, d, n, e) }
}

unsafe extern "C" fn ks_tf_rewind(c: *mut c_void, e: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_rewind((*c.cast::<KsCtx>()).tf_restarts, e) }
}

unsafe extern "C" fn ks_tf_read(
    c: *mut c_void,
    d: *mut u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_read((*c.cast::<KsCtx>()).tf_restarts, d.cast::<c_void>(), n, e) }
}

unsafe extern "C" fn ks_out_write(
    c: *mut c_void,
    d: *const u8,
    n: usize,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid `KsCtx`.
    unsafe { r3_host_spool_write((*c.cast::<KsCtx>()).out_restarts, d.cast::<c_void>(), n, e) }
}

static KS_OPS: SiftKeySpoolOps = SiftKeySpoolOps {
    spool_write: Some(ks_sp_write),
    spool_read: Some(ks_sp_read),
    spool_rewind: Some(ks_sp_rewind),
    spool_len: Some(ks_sp_len),
    sw_write: Some(ks_sw_write),
    tf_rewind: Some(ks_tf_rewind),
    tf_read: Some(ks_tf_read),
    out_write: Some(ks_out_write),
};

unsafe extern "C" fn ks_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_ks_read_open`.
    unsafe { sift_rs_ks_read_drop(p.cast::<RsKeySpoolRead>()) };
}

/// Appends keys to a keyspool (`sift_keyspool_add`).
///
pub(crate) unsafe fn keyspool_add_status(
    ks: *mut CSiftKeySpool,
    keys: *const u64,
    n: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe {
        let mut ctx = KsCtx::spool_only((*ks).sp);
        sift_rs_ks_add(
            (&raw mut ctx).cast::<c_void>(),
            &KS_OPS,
            keys,
            n,
            &raw mut (*ks).last,
            &raw mut (*ks).maxoff,
            eb,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { (*ks).n = (*ks).n.wrapping_add(n) };
    }
    st
}

/// # Safety
/// `ks` and `keys[..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keyspool_add(ks: *mut CSiftKeySpool, keys: *const u64, n: u32) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { keyspool_add_status(ks, keys, n, &mut eb) };
    unsafe { raise_r3_if_err(st, &eb) };
}

pub(crate) unsafe fn keyspool_read_status(
    ks: *mut CSiftKeySpool,
    r: *mut CSiftKeyRead,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe {
        let mut ctx = KsCtx::spool_only((*ks).sp);
        sift_rs_ks_read_open(
            (&raw mut ctx).cast::<c_void>(),
            &KS_OPS,
            (*ks).n,
            &raw mut (*r).rs,
            eb,
        )
    };
    if st == SiftStatus::Ok {
        unsafe {
            (*r).sp = (*ks).sp;
            (*r).drop_handle = rs_register_drop_handle(
                r3_host_mcxt_current(),
                (*r).rs.cast::<c_void>(),
                ks_drop_void,
            );
        }
    }
    st
}

/// Opens a reader over a keyspool (`sift_keyspool_read`).
///
/// # Safety
/// `ks` and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keyspool_read(ks: *mut CSiftKeySpool, r: *mut CSiftKeyRead) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { keyspool_read_status(ks, r, &mut eb) };
    unsafe { raise_r3_if_err(st, &eb) };
}

pub(crate) unsafe fn keyspool_group_status(
    r: *mut CSiftKeyRead,
    keys: *mut u64,
    k_out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let rs = unsafe { (*r).rs };
    if rs.is_null() {
        unsafe { *k_out = 0 };
        return SiftStatus::Ok;
    }
    let mut k = 0u32;
    let st = unsafe {
        let mut ctx = KsCtx::spool_only((*r).sp);
        sift_rs_ks_read_group(
            rs,
            (&raw mut ctx).cast::<c_void>(),
            &KS_OPS,
            keys,
            SIFT_GRP_MAXTIDS,
            &mut k,
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if k == 0 {
        unsafe {
            rs_drop_handle_now((*r).drop_handle);
            (*r).rs = ptr::null_mut();
        }
    }
    unsafe { *k_out = k };
    SiftStatus::Ok
}

/// Reads the next superblock group of keys from `r` (`sift_keyspool_group`).
///
/// # Safety
/// `r` and `keys` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keyspool_group(r: *mut CSiftKeyRead, keys: *mut u64) -> u32 {
    let mut k = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { keyspool_group_status(r, keys, &mut k, &mut eb) };
    unsafe { raise_r3_if_err(st, &eb) };
    k
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn keyspool_encode_list_status(
    ks: *mut CSiftKeySpool,
    sw: *mut c_void,
    tf_restarts: *mut c_void,
    out_restarts: *mut c_void,
    len_out: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ctx = KsCtx {
            sp: (*ks).sp,
            sw,
            tf_restarts,
            out_restarts,
        };
        sift_rs_ks_encode_list(
            (&raw mut ctx).cast::<c_void>(),
            &KS_OPS,
            (*ks).n,
            (*ks).maxoff,
            !sw.is_null(),
            !tf_restarts.is_null(),
            !out_restarts.is_null(),
            len_out,
            eb,
        )
    }
}

/// Encodes a keyspool as a LIST blob with optional Format 11 restarts (`sift_keyspool_list_restarts`).
///
/// # Safety
/// `ks` must be valid; optional stream/spool pointers must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keyspool_list_restarts(
    ks: *mut CSiftKeySpool,
    sw: *mut c_void,
    tf_restarts: *mut c_void,
    out_restarts: *mut c_void,
) -> u64 {
    let mut len = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        keyspool_encode_list_status(ks, sw, tf_restarts, out_restarts, &mut len, &mut eb)
    };
    unsafe { raise_r3_if_err(st, &eb) };
    len
}

/// Encodes a keyspool as a LIST blob without restarts (`sift_keyspool_list`).
///
/// # Safety
/// `ks` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keyspool_list(ks: *mut CSiftKeySpool, sw: *mut c_void) -> u64 {
    // SAFETY: delegates to `sift_keyspool_list_restarts`.
    unsafe { sift_keyspool_list_restarts(ks, sw, ptr::null_mut(), ptr::null_mut()) }
}

/* ---- 2. Position reader & random-access bridge ---- */

/// Skips one LEB128 position record at `p..end`, raising index corruption on truncation (`sift_pos_skip`).
///
/// # Safety
/// `p..end`, `n`, and `last` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pos_skip(
    p: *const u8,
    end: *const u8,
    n: *mut u32,
    last: *mut u32,
) -> *const u8 {
    // SAFETY: caller provides valid pointers.
    let q = unsafe { sift_rs_pos_next(p, end, n, last) };
    if q.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        eb.status = SiftStatus::ErrCorruptIndex as u32;
        let msg = b"sift: truncated position record";
        eb.msg[..msg.len()].copy_from_slice(msg);
        eb.msg_len = msg.len() as u32;
        // SAFETY: zero live `Drop` locals; `bm25_raise` diverges with `SIFT_DAMAGE_INDEX`.
        unsafe { bm25_raise(SiftStatus::ErrCorruptIndex, &eb) };
    }
    q
}

/// Returns whether `c` has a position stream (`sift_post_has_positions`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_has_positions(c: *const c_void) -> bool {
    // SAFETY: `c` is a valid `SiftPostingCursor`.
    unsafe { pos_cursor_poslen(c.cast::<CSiftPostingCursor>()) > 0 }
}

unsafe extern "C" fn pos_read_try(
    ctx: *mut c_void,
    off: u64,
    dst: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` is a valid `SiftPostingCursor`.
    let view = unsafe { read_cursor_view(ctx) };
    // SAFETY: reads `len` bytes from stream reader inside `BM25_TRY_RET`.
    unsafe { r3_pos_sr_read_try(view.sr, view.posoff.wrapping_add(off), dst, len, err) }
}

static POS_IO_OPS: SiftPosIoOps = SiftPosIoOps {
    read_pos: Some(pos_read_try),
    on_ckpt_bytes: Some(r3_pos_on_ckpt_bytes),
};

unsafe extern "C" fn pos_cache_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_pos_cache_new`.
    unsafe { sift_rs_pos_cache_drop(p.cast::<RsPosCache>()) };
}

unsafe extern "C" fn pr_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_pr_open`.
    unsafe { sift_rs_pr_drop(p.cast::<RsPosReader>()) };
}

unsafe extern "C" fn posbuf_reserve_cb(arg: *mut c_void, n: u32) -> *mut u32 {
    let out = arg.cast::<SiftPosBuf>();
    // SAFETY: `out` is a valid `SiftPosBuf`.
    unsafe {
        if n > (*out).cap {
            sift_posbuf_grow(out, n);
        }
        (*out).n = n;
        (*out).v
    }
}

pub(super) unsafe fn post_positions_rs(
    c: *mut c_void,
    rank: u32,
    out: *mut SiftPosBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid `SiftPostingCursor`.
    let view = unsafe { read_cursor_view(c) };
    // SAFETY: initializes per-cursor `RsPosCache` on first use and registers drop on `mcxt`.
    let cache = unsafe {
        if (*view.cache_slot).is_null() {
            let nc = sift_rs_pos_cache_new();
            *view.cache_slot = nc;
            rs_register_drop(view.mcxt, nc.cast::<c_void>(), pos_cache_drop_void);
        }
        *view.cache_slot
    };
    // SAFETY: `cache`, `c`, `out`, and `err` are valid.
    unsafe {
        sift_rs_pos_get(
            cache,
            c,
            &POS_IO_OPS,
            &view.meta,
            view.inline_pos,
            rank,
            Some(posbuf_reserve_cb),
            out.cast::<c_void>(),
            err,
        )
    }
}

/// Decodes positions for `rank` into `out` (`sift_post_positions`).
///
/// # Safety
/// `c` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_positions(c: *mut c_void, rank: u32, out: *mut SiftPosBuf) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { post_positions_rs(c, rank, out, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
}

/// Opens a sequential position reader (`sift_post_pos_reader`).
///
/// # Safety
/// `c` and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_pos_reader(
    c: *mut c_void,
    mcxt: *mut c_void,
) -> *mut CSiftPosReader {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates zeroed `CSiftPosReader` in `mcxt`.
    let st = unsafe {
        r3_host_alloc(
            mcxt,
            size_of::<CSiftPosReader>(),
            true,
            false,
            &mut raw,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
    let r = raw.cast::<CSiftPosReader>();
    // SAFETY: `c` and `r` are valid.
    unsafe {
        let view = read_cursor_view(c);
        (*r).c = c;
        let rs = sift_rs_pr_open(&view.meta, view.inline_pos);
        (*r).rs = rs;
        rs_register_drop(mcxt, rs.cast::<c_void>(), pr_drop_void);
    }
    r
}

/// Reads next raw position record from `r` (`sift_post_pos_next`).
///
/// # Safety
/// `r` and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_pos_next(r: *mut CSiftPosReader, len: *mut u32) -> *const u8 {
    let mut rec: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `r` and `len` are valid.
    let st = unsafe { sift_rs_pr_next((*r).rs, (*r).c, &POS_IO_OPS, &mut rec, len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
    rec
}

/// Reads raw position record at `rank` (`sift_post_pos_record`).
///
/// # Safety
/// `r` and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_pos_record(
    r: *mut CSiftPosReader,
    rank: u32,
    len: *mut u32,
) -> *const u8 {
    let mut rec: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `r` and `len` are valid.
    let st =
        unsafe { sift_rs_pr_record((*r).rs, (*r).c, &POS_IO_OPS, rank, &mut rec, len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
    rec
}

/// Checks whether checkpoint at `rank` is well-formed (`sift_post_pos_ckpt_ok`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_pos_ckpt_ok(r: *mut CSiftPosReader, rank: u32) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `r` is valid.
    let st = unsafe { sift_rs_pr_ckpt_ok((*r).rs, (*r).c, &POS_IO_OPS, rank, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
    ok
}

/// Returns remaining unread bytes in `r` (`sift_post_pos_rest`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_pos_rest(r: *const CSiftPosReader) -> u64 {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_pr_rest((*r).rs) }
}
