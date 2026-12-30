use super::SiftTermInfo;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::dict::driver::{DictWriteHost, DictWriterState};
use sift_host::SiftError;

#[derive(Debug)]
pub struct RsDictWriter(pub(crate) DictWriterState);

fn c_info_to_meta(info: &SiftTermInfo) -> DecodedTermMeta {
    DecodedTermMeta {
        df: info.df,
        post_off: info.post_off,
        post_len: info.post_len,
        codec_len: info.codec_len,
        nnib: info.nnib,
        pos_len: info.pos_len,
        inline_pos_off: None,
        inline_keys: info.inline_keys,
        inline_tf: info.inline_tf,
        flags: info.flags,
        max_bound: info.max_bound,
    }
}

/* ---- Writer exports ---- */

pub fn sift_rs_dw_new(packed: bool, pos2: bool, fmt64: bool, post_end: u64) -> *mut RsDictWriter {
    Box::into_raw(Box::new(RsDictWriter(DictWriterState::new(packed, pos2, fmt64, post_end))))
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_dw_add(
    w: &mut RsDictWriter,
    host: &mut impl DictWriteHost,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    dict_max: u64,
    max_block_bytes: u32,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid `info`, `term[..len]`, and `info.inline_pos[..info.pos_len]`.
    let (inf, tbytes, inline_pos) = unsafe {
        let inf = &*info;
        (inf, opt_slice(term.cast::<u8>(), len.max(0) as usize), opt_slice(inf.inline_pos, inf.pos_len as usize))
    };
    let meta = c_info_to_meta(inf);
    w.0.add(host, tbytes, &meta, inline_pos, dict_max, max_block_bytes)
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_dw_finish(
    w: &mut RsDictWriter,
    host: &mut impl DictWriteHost,
    max_block_bytes: u32,
    nterms_out: &mut u64,
    nslots_out: &mut u32,
    dict_len_out: &mut u64,
    idx_len_out: &mut u64,
    root_ptr_out: &mut *const u64,
    root_n_out: &mut u32,
) -> Result<(), SiftError> {
    let wr = &mut w.0;
    wr.flush_block(host, max_block_bytes)?;
    *nterms_out = wr.nterms;
    *nslots_out = wr.nslots;
    *dict_len_out = wr.dict_len;
    *idx_len_out = wr.idx_bytes();
    *root_ptr_out = wr.root.as_ptr();
    *root_n_out = wr.root_count();
    Ok(())
}

pub fn sift_rs_dw_nterms(w: &RsDictWriter) -> u64 {
    w.0.nterms
}
