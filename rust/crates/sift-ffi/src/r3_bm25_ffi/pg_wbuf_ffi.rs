//! Shared doc-term unpacker used by `pg_a::doc`.

use core::ffi::c_char;
use core::ptr;
use core::slice;

use sift_bm25::wbuf_pack::unpack_sorted_doc_head;

use crate::bm25_engine::SiftTermFreq;

/// Fills `terms_out[..nterms]` pointers/fields from a tuplesort-packed doc payload (`pg_a::doc`).
///
/// # Safety
/// `payload[..plen]` readable; `terms_out[..nterms]` writable.
pub(crate) unsafe fn sift_rs_bm25_unpack_doc_terms(
    payload: *const u8,
    plen: usize,
    terms_out: *mut SiftTermFreq,
) -> bool {
    let data = unsafe { crate::guard::opt_slice(payload, plen) };
    let Some(h) = unpack_sorted_doc_head(data) else {
        return false;
    };
    let nt = h.nterms as usize;
    if nt == 0 || terms_out.is_null() {
        return true;
    }
    let stride = if h.has_pos { 8usize } else { 6usize };
    let dst = unsafe { slice::from_raw_parts_mut(terms_out, nt) };
    let mut text_off = h.text_off;
    let mut pos_off = h.pos_off;
    for (i, slot) in dst.iter_mut().enumerate() {
        let e = 18 + i * stride;
        let len = data[e];
        let tf = data[e + 1];
        let hash = u32::from_ne_bytes([data[e + 2], data[e + 3], data[e + 4], data[e + 5]]);
        let poslen = if h.has_pos {
            u16::from_ne_bytes([data[e + 6], data[e + 7]])
        } else {
            0
        };
        let (tptr, pptr) = unsafe {
            (
                payload.add(text_off).cast::<c_char>(),
                if poslen > 0 {
                    payload.add(pos_off)
                } else {
                    ptr::null()
                },
            )
        };
        *slot = SiftTermFreq {
            term: tptr,
            len: u16::from(len),
            tf,
            hash,
            pos: pptr,
            poslen: u32::from(poslen),
            r#ref: 0,
        };
        text_off += usize::from(len);
        pos_off += usize::from(poslen);
    }
    true
}
