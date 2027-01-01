use super::pos_driver::{
    RsPosCache, RsPosReader, sift_rs_pos_cache_drop, sift_rs_pos_cache_new, sift_rs_pos_get, sift_rs_pr_ckpt_ok,
    sift_rs_pr_drop, sift_rs_pr_next, sift_rs_pr_open, sift_rs_pr_record, sift_rs_pr_rest,
};
use super::pos_phrase::sift_rs_pos_next;
use crate::SiftPosBuf;
use crate::dispatch::io::pos_sr_read_try;
use crate::dispatch::stats::pos_on_ckpt_bytes;
use crate::host::{alloc_typed, raise_sift_err, rs_register_drop, unwrap_or_raise};
use crate::posblk_api::sift_posbuf_grow;
use crate::posting_api::CSiftPostingCursor;
use core::ffi::c_void;
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftPostingCursor;
use sift_bm25::posting::pos_driver::{PosIoHost, PosMeta};
use sift_host::SiftError;

/// C-ABI mirror of `struct SiftPosReader` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPosReader {
    pub c: *mut c_void,
    pub rs: *mut RsPosReader,
}

struct PosCursorHost<'a>(&'a CSiftPostingCursor);

impl PosIoHost for PosCursorHost<'_> {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cursor = self.0;
        unsafe { pos_sr_read_try(cursor.sr.cast(), cursor.posoff.wrapping_add(off), dst.as_mut_ptr(), dst.len()) }
    }

    fn on_ckpt_bytes(&mut self, bytes: u64) {
        pos_on_ckpt_bytes(bytes);
    }
}

impl CSiftPostingCursor {
    fn position_meta(&self) -> PosMeta {
        PosMeta {
            post_off: self.info.post_off,
            poslen: self.poslen,
            df: self.info.df,
            nck: self.nck,
            flags: self.info.flags,
        }
    }
}

pub(crate) unsafe fn sift_pos_skip(p: *const u8, end: *const u8, n: &mut u32, last: &mut u32) -> *const u8 {
    // SAFETY: `p..end` is a valid position record slice.
    let q = unsafe { sift_rs_pos_next(p, end, n, last) };
    if q.is_null() {
        raise_sift_err(SiftError::corrupt_index("sift: truncated position record"));
    }
    q
}

pub unsafe extern "C" fn sift_post_has_positions(c: *const SiftPostingCursor) -> bool {
    // SAFETY: `c` is a valid posting cursor.
    unsafe { (*c.cast::<CSiftPostingCursor>()).poslen > 0 }
}

unsafe extern "C" fn pos_cache_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop`.
    unsafe { sift_rs_pos_cache_drop(p.cast::<RsPosCache>()) };
}

unsafe extern "C" fn pr_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop`.
    unsafe { sift_rs_pr_drop(p.cast::<RsPosReader>()) };
}

pub(super) unsafe fn post_positions_rs(c: *mut c_void, rank: u32, out: *mut SiftPosBuf) -> Result<(), SiftError> {
    // SAFETY: `c` is a valid posting cursor and `out` is a valid `SiftPosBuf`.
    unsafe {
        let cursor = &mut *c.cast::<CSiftPostingCursor>();
        if cursor.pos_cache.is_null() {
            cursor.pos_cache = sift_rs_pos_cache_new();
            rs_register_drop(cursor.mcxt, cursor.pos_cache.cast(), pos_cache_drop_void);
        }
        let cache = &mut *cursor.pos_cache;
        let out_ref = &mut *out;
        let mut host = PosCursorHost(cursor);
        sift_rs_pos_get(cache, &mut host, cursor.position_meta(), cursor.info.inline_pos, rank, |n| {
            if n > out_ref.cap {
                sift_posbuf_grow(out_ref, n);
            }
            out_ref.n = n;
            out_ref.v
        })
    }
}

pub unsafe extern "C" fn sift_post_positions(c: *mut SiftPostingCursor, rank: u32, out: *mut SiftPosBuf) {
    unwrap_or_raise(unsafe { post_positions_rs(c.cast(), rank, out) });
}

pub unsafe extern "C" fn sift_post_pos_reader(c: *mut SiftPostingCursor, mcxt: *mut HostMemCtx) -> *mut CSiftPosReader {
    // SAFETY: allocates `CSiftPosReader` in `mcxt` and registers drop callback for `RsPosReader`.
    unsafe {
        let r_ptr = unwrap_or_raise(alloc_typed::<CSiftPosReader>(mcxt.as_ref(), 1, true, false));
        let r = &mut *r_ptr;
        let cursor = &*c.cast::<CSiftPostingCursor>();
        r.c = c.cast();
        let rs = sift_rs_pr_open(cursor.position_meta(), cursor.info.inline_pos);
        r.rs = rs;
        rs_register_drop(mcxt, rs.cast(), pr_drop_void);
        r_ptr
    }
}

pub unsafe extern "C" fn sift_post_pos_next(r: *mut CSiftPosReader, len: *mut u32) -> *const u8 {
    // SAFETY: `r` and `len` are valid.
    unsafe {
        let r = &*r;
        let mut host = PosCursorHost(&*r.c.cast::<CSiftPostingCursor>());
        let s = unwrap_or_raise(sift_rs_pr_next(&mut *r.rs, &mut host));
        *len = s.len() as u32;
        s.as_ptr()
    }
}

pub(crate) unsafe fn sift_post_pos_record(r: *mut CSiftPosReader, rank: u32, len: *mut u32) -> *const u8 {
    // SAFETY: `r` and `len` are valid.
    unsafe {
        let r = &*r;
        let mut host = PosCursorHost(&*r.c.cast::<CSiftPostingCursor>());
        let s = unwrap_or_raise(sift_rs_pr_record(&mut *r.rs, &mut host, rank));
        *len = s.len() as u32;
        s.as_ptr()
    }
}

pub(crate) unsafe fn sift_post_pos_ckpt_ok(r: *mut CSiftPosReader, rank: u32) -> bool {
    // SAFETY: `r` is valid.
    unsafe {
        let r = &*r;
        let mut host = PosCursorHost(&*r.c.cast::<CSiftPostingCursor>());
        unwrap_or_raise(sift_rs_pr_ckpt_ok(&*r.rs, &mut host, rank))
    }
}

pub(crate) unsafe fn sift_post_pos_rest(r: *const CSiftPosReader) -> u64 {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_pr_rest(&*(&*r).rs) }
}
