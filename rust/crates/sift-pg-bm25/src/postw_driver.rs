use super::SiftTermInfo;
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use core::ptr;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::bitmap::ContainerType;
use sift_bm25::posting::postw_driver::{EmittedTermMeta, PostwDriver, PostwHost};
use sift_host::SiftError;

#[derive(Debug)]
pub struct RsPostw(pub(crate) PostwDriver);

#[inline]
pub(crate) fn meta_to_c(m: &EmittedTermMeta, inline_pos: *const u8) -> SiftTermInfo {
    SiftTermInfo {
        df: m.df,
        ldf: 0,
        post_off: m.post_off,
        post_len: m.post_len,
        codec_len: m.codec_len,
        nnib: m.nnib,
        pos_len: m.pos_len,
        inline_pos,
        inline_keys: m.inline_keys,
        inline_tf: m.inline_tf,
        flags: m.flags,
        max_bound: m.max_bound,
        slot: 0,
    }
}

pub unsafe fn sift_rs_pw_new(
    has_sw: bool,
    k1: f32,
    b: f32,
    avgdl: f32,
    avgdl_ref: *const f32,
    grouped_min: u32,
) -> *mut RsPostw {
    let mut refs = [0.0f32; SIFT_MAX_FIELDS];
    if !avgdl_ref.is_null() {
        // SAFETY: caller provides SIFT_MAX_FIELDS floats when non-null.
        let s = unsafe { opt_slice(avgdl_ref, SIFT_MAX_FIELDS) };
        refs.copy_from_slice(s);
    }
    Box::into_raw(Box::new(RsPostw(PostwDriver::new(
        has_sw,
        k1,
        b,
        avgdl,
        refs,
        grouped_min,
    ))))
}

pub unsafe fn sift_rs_pw_drop(w: *mut RsPostw) {
    if !w.is_null() {
        // SAFETY: `w` was allocated via `Box::into_raw` in `sift_rs_pw_new`.
        drop(unsafe { Box::from_raw(w) });
    }
}

pub fn sift_rs_pw_set_field(w: &mut RsPostw, field: c_int) {
    w.0.set_field(field);
}

pub fn sift_rs_pw_set_opt(w: &mut RsPostw, which: c_int, val: u64) {
    let d = &mut w.0;
    match which {
        0 => d.posblk = true,
        1 => d.fmt64 = true,
        2 => d.fmt11 = true,
        3 => d.ctype = ContainerType::Packed,
        4 => d.expected = val,
        5 => d.enable_spool(val as usize),
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_pw_add(
    w: &mut RsPostw,
    host: &mut impl PostwHost,
    keys: &[u64],
    tf: &[u8],
    dl: &[u16],
    n: c_int,
    pos: *const u8,
    poslen: *const u32,
) -> Result<(), SiftError> {
    let nu = n.max(0) as usize;
    let (pos_opt, pl_opt) = if !pos.is_null() && !poslen.is_null() {
        // SAFETY: caller provides `nu` position lengths and `sum(poslen)` bytes.
        let pls = unsafe { opt_slice(poslen, nu) };
        let total: usize = pls.iter().map(|&x| x as usize).sum();
        // SAFETY: `pos` points to `total` readable bytes.
        let ps = unsafe { opt_slice(pos, total) };
        (Some(ps), Some(pls))
    } else {
        (None, None)
    };
    w.0.add(host, keys, tf, dl, pos_opt, pl_opt)
}

pub fn sift_rs_pw_add_source(
    w: &mut RsPostw,
    host: &mut impl PostwHost,
    key: u64,
    tf: u8,
    dl: u16,
    prefix: &[u8],
) -> Result<(), SiftError> {
    w.0.add_source(host, key, tf, dl, prefix)
}

pub unsafe fn sift_rs_pw_end_term(
    w: &mut RsPostw,
    host: &mut impl PostwHost,
    info_out: *mut SiftTermInfo,
) -> Result<(), SiftError> {
    let meta = w.0.end_term(host)?;
    let inl_pos = if (meta.flags & 0x08) != 0 && (meta.flags & 0x02) != 0 {
        w.0.inline_pos_buf.as_ptr()
    } else {
        ptr::null()
    };
    if !info_out.is_null() {
        // SAFETY: caller provides valid `info_out`.
        unsafe { *info_out = meta_to_c(&meta, inl_pos) };
    }
    Ok(())
}

pub unsafe fn sift_rs_pw_end_term_mem(
    w: &mut RsPostw,
    host: &mut impl PostwHost,
    info_out: *mut SiftTermInfo,
    alloc_cb: impl FnOnce(usize) -> *mut u8,
    blob_out: *mut *const u8,
) -> Result<(), SiftError> {
    let (meta, has_blob) = w.0.end_term_mem_prep(host)?;
    let mut blob_ptr: *const u8 = ptr::null();
    if has_blob {
        let len = meta.post_len as usize;
        let dst = alloc_cb(len);
        // SAFETY: `alloc_cb` returned a writable buffer of at least `len` bytes.
        let dst_slice = unsafe { opt_slice_mut(dst, len) };
        dst_slice.copy_from_slice(&w.0.out[..len]);
        blob_ptr = dst;
    }
    let inl_pos = if !has_blob && (meta.flags & 0x08) != 0 {
        w.0.inline_pos_buf.as_ptr()
    } else {
        ptr::null()
    };
    // SAFETY: caller provides valid `info_out` and `blob_out`.
    unsafe {
        *info_out = meta_to_c(&meta, inl_pos);
        *blob_out = blob_ptr;
    }
    w.0.term_done(host);
    Ok(())
}
