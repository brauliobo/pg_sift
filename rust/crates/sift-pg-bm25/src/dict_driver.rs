use super::SiftTermInfo;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::dict::driver::{
    DictEntryOut, DictIterState, DictReadHost, DictReaderState, DictWriteHost, DictWriterState,
    TermMatcherState,
};
use sift_host::SiftError;

#[derive(Debug)]
pub struct RsDictWriter(pub(crate) DictWriterState);

#[derive(Debug)]
pub struct RsDictReader(pub(crate) DictReaderState);

#[derive(Debug)]
pub struct RsDictIter(pub(crate) DictIterState);

#[derive(Debug)]
pub struct RsTermMatcher(pub(crate) TermMatcherState);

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

fn entry_to_c(entry: &DictEntryOut, buf: &[u8]) -> SiftTermInfo {
    let inline_pos = match entry.inline_pos_abs {
        // SAFETY: `off <= buf.len()` is checked in the match guard.
        Some(off) if off <= buf.len() => unsafe { buf.as_ptr().add(off) },
        _ => ptr::null(),
    };
    SiftTermInfo {
        df: entry.meta.df,
        ldf: entry.ldf,
        post_off: entry.meta.post_off,
        post_len: entry.meta.post_len,
        codec_len: entry.meta.codec_len,
        nnib: entry.meta.nnib,
        pos_len: entry.meta.pos_len,
        inline_pos,
        inline_keys: entry.meta.inline_keys,
        inline_tf: entry.meta.inline_tf,
        flags: entry.meta.flags,
        max_bound: entry.meta.max_bound,
        slot: entry.slot,
    }
}

/* ---- Writer exports ---- */

pub fn sift_rs_dw_new(packed: bool, pos2: bool, fmt64: bool, post_end: u64) -> *mut RsDictWriter {
    Box::into_raw(Box::new(RsDictWriter(DictWriterState::new(
        packed, pos2, fmt64, post_end,
    ))))
}

pub unsafe fn sift_rs_dw_drop(w: *mut RsDictWriter) {
    if !w.is_null() {
        // SAFETY: `w` was allocated via `Box::into_raw` in `sift_rs_dw_new`.
        drop(unsafe { Box::from_raw(w) });
    }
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
        (
            inf,
            opt_slice(term.cast::<u8>(), len.max(0) as usize),
            opt_slice(inf.inline_pos, inf.pos_len as usize),
        )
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

/* ---- Reader & Iterator exports ---- */

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_dr_open(
    host: &mut impl DictReadHost,
    dict_off: u64,
    dict_len: u64,
    idx_off: u64,
    idx_len: u64,
    root_off: u64,
    nroot: u32,
    nterms: u64,
    fmt64: bool,
    stream_end: u64,
) -> Result<*mut RsDictReader, SiftError> {
    let dr = DictReaderState::open(
        host, dict_off, dict_len, idx_off, idx_len, root_off, nroot, nterms, fmt64, stream_end,
    )?;
    Ok(Box::into_raw(Box::new(RsDictReader(dr))))
}

pub unsafe fn sift_rs_dr_drop(d: *mut RsDictReader) {
    if !d.is_null() {
        // SAFETY: `d` was allocated via `Box::into_raw` in `sift_rs_dr_open`.
        drop(unsafe { Box::from_raw(d) });
    }
}

pub fn sift_rs_dr_set_fmt11(d: &mut RsDictReader) {
    d.0.fmt11 = true;
}

pub fn sift_rs_dr_track_slots(d: &mut RsDictReader) {
    d.0.slots = true;
}

pub unsafe fn sift_rs_dr_fst_meta(
    d: &RsDictReader,
    fst_off_out: *mut u64,
    fst_len_out: *mut u64,
    nblocks_out: *mut u64,
) {
    let dr = &d.0;
    for (slot, val) in [
        (fst_off_out, dr.fst_off),
        (fst_len_out, dr.fst_len),
        (nblocks_out, dr.nblocks),
    ] {
        // SAFETY: `write_opt` checks for null before writing.
        unsafe { sift_pg_base::guard::write_opt(slot, val) };
    }
}

pub unsafe fn sift_rs_dr_lookup(
    d: &mut RsDictReader,
    host: &mut impl DictReadHost,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
    found_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides `term[..len]` and valid `info`/`found_out`.
    let tbytes = unsafe { opt_slice(term.cast::<u8>(), len.max(0) as usize) };
    let res = d.0.lookup(host, tbytes)?;
    // SAFETY: caller provides valid `info` and `found_out`.
    unsafe {
        match res {
            Some(entry) => {
                *info = entry_to_c(&entry, &d.0.blk_buf);
                *found_out = true;
            }
            None => *found_out = false,
        }
    }
    Ok(())
}

pub fn sift_rs_dr_samples(
    d: &mut RsDictReader,
    host: &mut impl DictReadHost,
    max_samples: c_int,
    mut on_sample: impl FnMut(&[u8], u64, u64) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    d.0.samples(host, max_samples.max(1) as usize, |t, post, cnt| {
        on_sample(t, post, cnt)
    })
}

pub fn sift_rs_dr_visit_block(
    d: &RsDictReader,
    host: &mut impl DictReadHost,
    block_id: u64,
    mut on_match: impl FnMut(&[u8]) -> Result<bool, SiftError>,
    mut on_visit: impl FnMut(&[u8], &SiftTermInfo) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut buf = Vec::new();
    d.0.visit_block_matching(
        host,
        block_id,
        &mut buf,
        |t| on_match(t),
        |t, entry, blk_buf| {
            let info = entry_to_c(entry, blk_buf);
            on_visit(t, &info)
        },
    )
}

pub unsafe fn sift_rs_di_open(
    d: &mut RsDictReader,
    host: &mut impl DictReadHost,
    lo: *const c_char,
    lolen: c_int,
) -> Result<*mut RsDictIter, SiftError> {
    let lo_opt = if lo.is_null() {
        None
    } else {
        // SAFETY: caller provides `lo[..lolen]` when non-null.
        Some(unsafe { opt_slice(lo.cast::<u8>(), lolen.max(0) as usize) })
    };
    let iter = DictIterState::open(&mut d.0, host, lo_opt)?;
    Ok(Box::into_raw(Box::new(RsDictIter(iter))))
}

pub unsafe fn sift_rs_di_drop(it: *mut RsDictIter) {
    if !it.is_null() {
        // SAFETY: `it` was allocated via `Box::into_raw` in `sift_rs_di_open`.
        drop(unsafe { Box::from_raw(it) });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_di_next(
    it: &mut RsDictIter,
    d: &mut RsDictReader,
    host: &mut impl DictReadHost,
    hi: *const c_char,
    hilen: c_int,
    skip_fn: Option<impl FnMut(&[u8]) -> Result<Option<Vec<u8>>, SiftError>>,
    term_out: *mut *const c_char,
    len_out: *mut c_int,
    info_out: *mut SiftTermInfo,
    has_out: *mut bool,
) -> Result<(), SiftError> {
    let hi_opt = if hi.is_null() {
        None
    } else {
        // SAFETY: caller provides `hi[..hilen]` when non-null.
        Some(unsafe { opt_slice(hi.cast::<u8>(), hilen.max(0) as usize) })
    };
    let res = it.0.next_skipping(&mut d.0, host, hi_opt, skip_fn)?;
    // SAFETY: caller provides valid output pointers.
    unsafe {
        match res {
            Some(entry) => {
                *info_out = entry_to_c(&entry, &it.0.blk_buf);
                *term_out = it.0.term_buf.as_ptr().cast::<c_char>();
                *len_out = it.0.term_len as i32;
                *has_out = true;
            }
            None => *has_out = false,
        }
    }
    Ok(())
}

/* ---- TermMatcher exports ---- */

pub unsafe fn sift_rs_tm_new(
    kind: c_int,
    text: *const c_char,
    textlen: c_int,
    field_num: u8,
    raw_pfx: *const c_char,
    raw_pfx_len: c_int,
    out: *mut *mut RsTermMatcher,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid `text[..textlen]`, `raw_pfx[..raw_pfx_len]`, and `out`.
    unsafe {
        let (t, pfx) = (
            opt_slice(text.cast::<u8>(), textlen.max(0) as usize),
            opt_slice(raw_pfx.cast::<u8>(), raw_pfx_len.max(0) as usize),
        );
        let tm = TermMatcherState::new(kind, t, field_num, pfx)?;
        *out = Box::into_raw(Box::new(RsTermMatcher(tm)));
    }
    Ok(())
}

pub unsafe fn sift_rs_tm_drop(m: *mut RsTermMatcher) {
    if !m.is_null() {
        // SAFETY: `m` was allocated via `Box::into_raw` in `sift_rs_tm_new`.
        drop(unsafe { Box::from_raw(m) });
    }
}

fn write_opt_cstr(opt: Option<&[u8]>, ptr_out: *mut *const c_char, len_out: &mut c_int) {
    // SAFETY: caller provides valid `ptr_out`.
    unsafe {
        match opt {
            Some(s) => {
                *ptr_out = s.as_ptr().cast::<c_char>();
                *len_out = s.len() as i32;
            }
            None => {
                *ptr_out = ptr::null();
                *len_out = 0;
            }
        }
    }
}

pub unsafe fn sift_rs_tm_bounds(
    m: *const RsTermMatcher,
    lo_out: *mut *const c_char,
    lolen_out: *mut c_int,
    hi_out: *mut *const c_char,
    hilen_out: *mut c_int,
) {
    // SAFETY: caller provides valid `m` and output pointers.
    unsafe {
        let tm = &(*m).0;
        write_opt_cstr(Some(tm.lo.as_slice()), lo_out, &mut *lolen_out);
        write_opt_cstr(tm.hi.as_deref(), hi_out, &mut *hilen_out);
    }
}

pub fn sift_rs_tm_field(m: &RsTermMatcher) -> c_char {
    m.0.field as c_char
}

pub fn sift_rs_tm_skips(m: &RsTermMatcher) -> bool {
    m.0.skips
}

pub unsafe fn sift_rs_tm_strip(
    m: &RsTermMatcher,
    term: *const c_char,
    len: c_int,
    stripped_out: &mut *const c_char,
    slen_out: &mut c_int,
) -> bool {
    // SAFETY: caller provides `term[..len]`.
    let tbytes = unsafe { opt_slice(term.cast::<u8>(), len.max(0) as usize) };
    match m.0.strip_for_match(tbytes) {
        Some(s) => {
            *stripped_out = s.as_ptr().cast::<c_char>();
            *slen_out = s.len() as i32;
            true
        }
        None => false,
    }
}

pub unsafe fn sift_rs_tm_finish_skip(
    m: *mut RsTermMatcher,
    term: *const c_char,
    len: c_int,
    dead: c_int,
    next_out: *mut *const c_char,
    nextlen_out: *mut c_int,
) -> bool {
    if dead <= 0 {
        return false;
    }
    // SAFETY: caller provides valid `m`, `term[..len]`, and output pointers.
    unsafe {
        let tbytes = opt_slice(term.cast::<u8>(), len.max(0) as usize);
        let res = (*m).0.finish_skip(tbytes, dead as usize);
        write_opt_cstr(res, next_out, &mut *nextlen_out);
    }
    true
}
