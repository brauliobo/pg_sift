use super::pos_driver::{
    RsPosCache, RsPosReader, sift_rs_pos_cache_new, sift_rs_pos_get, sift_rs_pr_ckpt_ok, sift_rs_pr_next,
    sift_rs_pr_open, sift_rs_pr_record, sift_rs_pr_rest,
};
use crate::SiftPosBuf;
use crate::dispatch::io::seg_sr_read;
use crate::dispatch::stats::pos_on_ckpt_bytes;
use crate::host::{alloc_typed, rs_register_drop, unwrap_or_raise};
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

struct PosCursorHost<'a, 'p>(&'a CSiftPostingCursor<'p>);

impl PosIoHost for PosCursorHost<'_, '_> {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cursor = self.0;
        unsafe { seg_sr_read(&mut *cursor.sr.cast(), cursor.posoff.wrapping_add(off), dst) }
    }

    fn on_ckpt_bytes(&mut self, bytes: u64) {
        pos_on_ckpt_bytes(bytes);
    }
}

impl CSiftPostingCursor<'_> {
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

pub unsafe extern "C" fn sift_post_has_positions(c: *const SiftPostingCursor) -> bool {
    // SAFETY: `c` is a valid posting cursor.
    unsafe { (*c.cast::<CSiftPostingCursor<'_>>()).poslen > 0 }
}

unsafe extern "C" fn pos_cache_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsPosCache>()) };
}

unsafe extern "C" fn pr_drop_void(p: *mut c_void) {
    // SAFETY: registered via `rs_register_drop`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsPosReader>()) };
}

pub(super) fn post_positions_rs(
    c: &mut CSiftPostingCursor<'_>,
    rank: u32,
    out: &mut SiftPosBuf,
) -> Result<(), SiftError> {
    // SAFETY: `c` is a valid posting cursor and `out` is a valid `SiftPosBuf`.
    unsafe {
        let cursor = &mut *c;
        if cursor.pos_cache.is_null() {
            cursor.pos_cache = Box::into_raw(sift_rs_pos_cache_new());
            rs_register_drop(crate::host::context_ptr(cursor.mcxt), cursor.pos_cache.cast(), pos_cache_drop_void);
        }
        let cache = &mut *cursor.pos_cache;
        let out_ref = &mut *out;
        let meta = cursor.position_meta();
        let inline = (!cursor.info.inline_pos.is_null())
            .then(|| crate::guard::opt_slice(cursor.info.inline_pos, cursor.info.pos_len as usize));
        let mut host = PosCursorHost(cursor);
        sift_rs_pos_get(cache, &mut host, meta, inline, rank, |n, tmp| {
            if n > out_ref.cap {
                sift_posbuf_grow(out_ref, n);
            }
            out_ref.n = n;
            if !tmp.is_empty() {
                crate::guard::opt_slice_mut(out_ref.v, n as usize).copy_from_slice(tmp);
            }
        })
    }
}

pub unsafe extern "C" fn sift_post_positions(c: *mut SiftPostingCursor, rank: u32, out: *mut SiftPosBuf) {
    unwrap_or_raise(unsafe { post_positions_rs(&mut *c.cast::<CSiftPostingCursor<'_>>(), rank, &mut *out) });
}

pub unsafe extern "C" fn sift_post_pos_reader(c: *mut SiftPostingCursor, mcxt: *mut HostMemCtx) -> *mut CSiftPosReader {
    // SAFETY: allocates `CSiftPosReader` in `mcxt` and registers drop callback for `RsPosReader`.
    unsafe {
        let r_ptr = unwrap_or_raise(alloc_typed::<CSiftPosReader>(mcxt.as_ref(), 1, true, false))
            .as_mut_ptr()
            .cast::<CSiftPosReader>();
        let r = &mut *r_ptr;
        let cursor = &*c.cast::<CSiftPostingCursor<'_>>();
        r.c = c.cast();
        let inline = (!cursor.info.inline_pos.is_null())
            .then(|| crate::guard::opt_slice(cursor.info.inline_pos, cursor.info.pos_len as usize));
        let rs = Box::into_raw(sift_rs_pr_open(cursor.position_meta(), inline));
        r.rs = rs;
        rs_register_drop(mcxt, rs.cast(), pr_drop_void);
        r_ptr
    }
}

pub unsafe extern "C" fn sift_post_pos_next(r: *mut CSiftPosReader, len: *mut u32) -> *const u8 {
    unsafe {
        let bytes = unwrap_or_raise(next_record(&mut *r));
        *len = bytes.len() as u32;
        bytes.as_ptr()
    }
}
impl CSiftPosReader {
    fn parts(&self) -> (&RsPosReader, PosCursorHost<'_, '_>) {
        unsafe { (&*self.rs, PosCursorHost(&*self.c.cast())) }
    }
    fn parts_mut(&mut self) -> (&mut RsPosReader, PosCursorHost<'_, '_>) {
        unsafe { (&mut *self.rs, PosCursorHost(&*self.c.cast())) }
    }
}
pub(crate) fn next_record(r: &mut CSiftPosReader) -> Result<&[u8], SiftError> {
    let (rs, mut host) = r.parts_mut();
    sift_rs_pr_next(rs, &mut host)
}
pub(crate) fn sift_post_pos_record(r: &mut CSiftPosReader, rank: u32) -> Result<&[u8], SiftError> {
    let (rs, mut host) = r.parts_mut();
    sift_rs_pr_record(rs, &mut host, rank)
}
pub(crate) fn sift_post_pos_ckpt_ok(r: &CSiftPosReader, rank: u32) -> bool {
    let (rs, mut host) = r.parts();
    unwrap_or_raise(sift_rs_pr_ckpt_ok(rs, &mut host, rank))
}

pub(crate) fn sift_post_pos_rest(r: &CSiftPosReader) -> u64 {
    sift_rs_pr_rest(r.parts().0)
}
