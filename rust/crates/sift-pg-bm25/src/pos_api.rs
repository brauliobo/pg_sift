use super::pos_driver::{
    RsKeySpoolRead, RsPosCache, RsPosReader, sift_rs_ks_add, sift_rs_ks_encode_list,
    sift_rs_ks_read_drop, sift_rs_ks_read_group, sift_rs_ks_read_open, sift_rs_pos_cache_drop,
    sift_rs_pos_cache_new, sift_rs_pos_get, sift_rs_pr_ckpt_ok, sift_rs_pr_drop, sift_rs_pr_next,
    sift_rs_pr_open, sift_rs_pr_record, sift_rs_pr_rest,
};
use super::pos_phrase::sift_rs_pos_next;
use crate::SiftPosBuf;
use crate::consts::SIFT_GRP_MAXTIDS;
use crate::dispatch::io::pos_sr_read_try;
use crate::dispatch::stats::pos_on_ckpt_bytes;
use crate::dispatch::{rs_drop_handle_now, rs_register_drop_handle};
use crate::host::{
    bm25_raise, pg_alloc, pg_mcxt_current, pg_raise_err, pg_spool_read, pg_spool_rewind,
    pg_spool_write, rs_register_drop, status_to_err as pos_err,
};
use crate::posblk_api::sift_posbuf_grow;
use crate::posting_api::CSiftPostingCursor;
use crate::posting_tf_api::{pos_cursor_poslen, pos_cursor_view};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftPostingCursor;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::posting::pos_driver::{KeySpoolHost, PosIoHost, PosMeta};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeySpool {
    pub sp: *mut c_void,
    pub last: u64,
    pub maxoff: u32,
    pub n: u32,
}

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
    sw: *mut CStreamWriter,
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

impl KeySpoolHost for KsCtx {
    fn spool_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is an open spool.
        let st = unsafe { pg_spool_write(self.sp, data.as_ptr(), data.len(), &mut eb) };
        pos_err(st, &eb)
    }

    fn spool_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is an open spool.
        let st = unsafe { pg_spool_read(self.sp, dst.as_mut_ptr(), dst.len(), &mut eb) };
        pos_err(st, &eb)
    }

    fn spool_rewind(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sp` is an open spool.
        let st = unsafe { pg_spool_rewind(self.sp, &mut eb) };
        pos_err(st, &eb)
    }

    fn spool_len(&self) -> u64 {
        // SAFETY: `self.sp` is an open spool.
        unsafe { sift_pg_core::sys::runtime::spool::sift_spool_len(self.sp.cast()) }
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.sw` is an open stream writer.
        let st = unsafe {
            crate::dispatch::io::seg_sw_write(self.sw, data.as_ptr().cast(), data.len(), &mut eb)
        };
        pos_err(st, &eb)
    }

    fn tf_restarts_rewind(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.tf_restarts` is an open spool.
        let st = unsafe { pg_spool_rewind(self.tf_restarts, &mut eb) };
        pos_err(st, &eb)
    }

    fn tf_restarts_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.tf_restarts` is an open spool.
        let st = unsafe { pg_spool_read(self.tf_restarts, dst.as_mut_ptr(), dst.len(), &mut eb) };
        pos_err(st, &eb)
    }

    fn out_restarts_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.out_restarts` is an open spool.
        let st = unsafe { pg_spool_write(self.out_restarts, data.as_ptr(), data.len(), &mut eb) };
        pos_err(st, &eb)
    }
}

struct CursorView {
    meta: PosMeta,
    inline_pos: *const u8,
    sr: *mut c_void,
    posoff: u64,
    cache_slot: *mut *mut RsPosCache,
    mcxt: *mut HostMemCtx,
}

struct PosCursorHost(*mut CSiftPostingCursor);

impl PosIoHost for PosCursorHost {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.0` is a valid posting cursor.
        let view = unsafe { read_cursor_view(self.0) };
        // SAFETY: reads `dst.len()` bytes from `view.sr` at `view.posoff + off`.
        let st = unsafe {
            pos_sr_read_try(
                view.sr,
                view.posoff.wrapping_add(off),
                dst.as_mut_ptr(),
                dst.len(),
                &mut eb,
            )
        };
        pos_err(st, &eb)
    }

    fn on_ckpt_bytes(&mut self, bytes: u64) {
        pos_on_ckpt_bytes(bytes);
    }
}

#[inline]
pub(super) fn raise_r3_if_err(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: raises PG error from `st`/`eb`.
        unsafe { pg_raise_err(st, eb) };
    }
}

unsafe fn read_cursor_view(c: *mut CSiftPostingCursor) -> CursorView {
    let mut post_off = 0u64;
    let mut poslen = 0u64;
    let mut df = 0u32;
    let mut nck = 0u32;
    let mut flags = 0u8;
    let mut inline_pos = ptr::null();
    let mut sr = ptr::null_mut();
    let mut posoff = 0u64;
    let mut cache_slot: *mut *mut c_void = ptr::null_mut();
    let mut mcxt = ptr::null_mut();
    // SAFETY: `c` is a valid posting cursor.
    unsafe {
        pos_cursor_view(
            c,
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
        meta: PosMeta {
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

unsafe extern "C" fn ks_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop_handle`.
    unsafe { sift_rs_ks_read_drop(p.cast::<RsKeySpoolRead>()) };
}

pub(crate) unsafe fn keyspool_add_status(
    ks: *mut CSiftKeySpool,
    keys: *const u64,
    n: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ks` and `keys[..n]` are valid.
    let st = unsafe {
        let mut ctx = KsCtx::spool_only((*ks).sp);
        crate::guard::run_ffi(eb, || {
            sift_rs_ks_add(
                &mut ctx,
                opt_slice(keys, n as usize),
                &mut (*ks).last,
                &mut (*ks).maxoff,
            )
        })
    };
    if st == SiftStatus::Ok {
        // SAFETY: `ks` is valid.
        unsafe { (*ks).n = (*ks).n.wrapping_add(n) };
    }
    st
}

pub(crate) unsafe fn keyspool_read_status(
    ks: *mut CSiftKeySpool,
    r: *mut CSiftKeyRead,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ks` and `r` are valid.
    let st = unsafe {
        let mut ctx = KsCtx::spool_only((*ks).sp);
        crate::guard::run_ffi(eb, || {
            (*r).rs = sift_rs_ks_read_open(&mut ctx, (*ks).n)?;
            Ok(())
        })
    };
    if st == SiftStatus::Ok {
        // SAFETY: `r` is valid and `(*r).rs` was just initialized.
        unsafe {
            (*r).sp = (*ks).sp;
            (*r).drop_handle =
                rs_register_drop_handle(pg_mcxt_current(), (*r).rs.cast(), ks_drop_void);
        }
    }
    st
}

pub(crate) unsafe fn keyspool_group_status(
    r: *mut CSiftKeyRead,
    keys: *mut u64,
    k_out: *mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    let rs = unsafe { (*r).rs };
    if rs.is_null() {
        // SAFETY: `k_out` is valid.
        unsafe { *k_out = 0 };
        return SiftStatus::Ok;
    }
    let mut k = 0u32;
    // SAFETY: `r`, `rs`, and `keys[..SIFT_GRP_MAXTIDS]` are valid.
    crate::try_status!(unsafe {
        let mut ctx = KsCtx::spool_only((*r).sp);
        crate::guard::run_ffi(eb, || {
            k = sift_rs_ks_read_group(&mut *rs, &mut ctx, opt_slice_mut(keys, SIFT_GRP_MAXTIDS))?;
            Ok(())
        })
    });
    if k == 0 {
        // SAFETY: drops reader handle once exhausted.
        unsafe {
            rs_drop_handle_now((*r).drop_handle);
            (*r).rs = ptr::null_mut();
        }
    }
    // SAFETY: `k_out` is valid.
    unsafe { *k_out = k };
    SiftStatus::Ok
}

pub(crate) unsafe fn keyspool_encode_list_status(
    ks: *mut CSiftKeySpool,
    sw: *mut CStreamWriter,
    tf_restarts: *mut c_void,
    out_restarts: *mut c_void,
    len_out: *mut u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ks` and `len_out` are valid.
    unsafe {
        let mut ctx = KsCtx {
            sp: (*ks).sp,
            sw,
            tf_restarts,
            out_restarts,
        };
        crate::guard::run_ffi(eb, || {
            *len_out = sift_rs_ks_encode_list(
                &mut ctx,
                (*ks).n,
                (*ks).maxoff,
                !sw.is_null(),
                !tf_restarts.is_null(),
                !out_restarts.is_null(),
            )?;
            Ok(())
        })
    }
}

/* ---- 2. Position reader & random-access bridge ---- */

pub(crate) unsafe fn sift_pos_skip(
    p: *const u8,
    end: *const u8,
    n: &mut u32,
    last: &mut u32,
) -> *const u8 {
    // SAFETY: `p..end` is a valid position record slice.
    let q = unsafe { sift_rs_pos_next(p, end, n, last) };
    if q.is_null() {
        let mut eb = SiftErrBuf::default();
        eb.status = SiftStatus::ErrCorruptIndex as u32;
        let msg = b"sift: truncated position record";
        eb.msg[..msg.len()].copy_from_slice(msg);
        eb.msg_len = msg.len() as u32;
        // SAFETY: raises corrupt index error.
        unsafe { bm25_raise(SiftStatus::ErrCorruptIndex, &eb) };
    }
    q
}

pub unsafe extern "C" fn sift_post_has_positions(c: *const SiftPostingCursor) -> bool {
    // SAFETY: `c` is a valid posting cursor.
    unsafe { pos_cursor_poslen(&*c.cast::<CSiftPostingCursor>()) > 0 }
}

unsafe extern "C" fn pos_cache_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop`.
    unsafe { sift_rs_pos_cache_drop(p.cast::<RsPosCache>()) };
}

unsafe extern "C" fn pr_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop`.
    unsafe { sift_rs_pr_drop(p.cast::<RsPosReader>()) };
}

pub(super) unsafe fn post_positions_rs(
    c: *mut c_void,
    rank: u32,
    out: *mut SiftPosBuf,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is a valid posting cursor and `out` is a valid `SiftPosBuf`.
    unsafe {
        let view = read_cursor_view(c.cast());
        let cache = {
            if (*view.cache_slot).is_null() {
                let nc = sift_rs_pos_cache_new();
                *view.cache_slot = nc;
                rs_register_drop(view.mcxt, nc.cast(), pos_cache_drop_void);
            }
            *view.cache_slot
        };
        let mut host = PosCursorHost(c.cast());
        crate::guard::run_ffi(err, || {
            sift_rs_pos_get(
                &mut *cache,
                &mut host,
                view.meta,
                view.inline_pos,
                rank,
                |n| {
                    if n > (*out).cap {
                        sift_posbuf_grow(&mut *out, n);
                    }
                    (*out).n = n;
                    (*out).v
                },
            )
        })
    }
}

pub unsafe extern "C" fn sift_post_positions(
    c: *mut SiftPostingCursor,
    rank: u32,
    out: *mut SiftPosBuf,
) {
    let mut eb = SiftErrBuf::zero();
    // SAFETY: delegates to `post_positions_rs`.
    let st = unsafe { post_positions_rs(c.cast(), rank, out, &mut eb) };
    raise_r3_if_err(st, &eb);
}

pub unsafe extern "C" fn sift_post_pos_reader(
    c: *mut SiftPostingCursor,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftPosReader {
    // SAFETY: allocates `CSiftPosReader` in `mcxt` and registers drop callback for `RsPosReader`.
    unsafe {
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc(
            mcxt,
            size_of::<CSiftPosReader>(),
            true,
            false,
            &mut raw,
            &mut eb,
        );
        raise_r3_if_err(st, &eb);
        let r = raw.cast::<CSiftPosReader>();
        let view = read_cursor_view(c.cast());
        (*r).c = c.cast();
        let rs = sift_rs_pr_open(view.meta, view.inline_pos);
        (*r).rs = rs;
        rs_register_drop(mcxt, rs.cast(), pr_drop_void);
        r
    }
}

pub unsafe extern "C" fn sift_post_pos_next(r: *mut CSiftPosReader, len: *mut u32) -> *const u8 {
    // SAFETY: `r` and `len` are valid.
    unsafe {
        let mut rec = ptr::null();
        let mut eb = SiftErrBuf::default();
        let mut host = PosCursorHost((*r).c.cast());
        let st = crate::guard::run_ffi(&mut eb, || {
            let s = sift_rs_pr_next(&mut *(*r).rs, &mut host)?;
            rec = s.as_ptr();
            *len = s.len() as u32;
            Ok(())
        });
        raise_r3_if_err(st, &eb);
        rec
    }
}

pub(crate) unsafe fn sift_post_pos_record(
    r: *mut CSiftPosReader,
    rank: u32,
    len: *mut u32,
) -> *const u8 {
    // SAFETY: `r` and `len` are valid.
    unsafe {
        let mut rec = ptr::null();
        let mut eb = SiftErrBuf::default();
        let mut host = PosCursorHost((*r).c.cast());
        let st = crate::guard::run_ffi(&mut eb, || {
            let s = sift_rs_pr_record(&mut *(*r).rs, &mut host, rank)?;
            rec = s.as_ptr();
            *len = s.len() as u32;
            Ok(())
        });
        raise_r3_if_err(st, &eb);
        rec
    }
}

pub(crate) unsafe fn sift_post_pos_ckpt_ok(r: *mut CSiftPosReader, rank: u32) -> bool {
    // SAFETY: `r` is valid.
    unsafe {
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        let mut host = PosCursorHost((*r).c.cast());
        let st = crate::guard::run_ffi(&mut eb, || {
            ok = sift_rs_pr_ckpt_ok(&*(*r).rs, &mut host, rank)?;
            Ok(())
        });
        raise_r3_if_err(st, &eb);
        ok
    }
}

pub(crate) unsafe fn sift_post_pos_rest(r: *const CSiftPosReader) -> u64 {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_pr_rest(&*(*r).rs) }
}
