//! Thin C-ABI shims driving `SiftDictWriter`, `SiftDict`, `SiftDictIter`,
//! and `SiftTermMatcher` through `#![forbid(unsafe_code)]` `sift_bm25::dict::driver`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::dict::driver::{
    DictEntryOut, DictIterState, DictReadHost, DictReaderState, DictWriteHost, DictWriterState,
    TermMatcherState,
};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::opt_slice;

use super::{SiftTermInfo, cb_call_bytes, cb_call_interrupts, cb_missing, cb_status_ok};

/// Host callbacks for `DictWriterState` (`src/bm25/bridge/dict.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDictWriteOps {
    pub write_dict:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub write_idx:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub fst_add: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u64, *mut SiftErrBuf) -> SiftStatus,
    >,
}

/// Host callbacks for `DictReaderState` / `DictIterState` (`src/bm25/bridge/dict.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDictReadOps {
    pub read_stream: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub unlock_stream: Option<unsafe extern "C" fn(*mut c_void)>,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub on_probe: Option<unsafe extern "C" fn()>,
    pub on_scan_block: Option<unsafe extern "C" fn()>,
    pub on_fst_bytes: Option<unsafe extern "C" fn(u64)>,
}

/// Opaque Rust handle for `DictWriterState`.
#[derive(Debug)]
pub struct RsDictWriter(DictWriterState);

/// Opaque Rust handle for `DictReaderState`.
#[derive(Debug)]
pub struct RsDictReader(DictReaderState);

/// Opaque Rust handle for `DictIterState`.
#[derive(Debug)]
pub struct RsDictIter(DictIterState);

/// Opaque Rust handle for `TermMatcherState`.
#[derive(Debug)]
pub struct RsTermMatcher(TermMatcherState);

fn errbuf_to_sift(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    SiftError::from_err_buf(st, eb)
}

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
        Some(off) if off <= buf.len() => {
            // SAFETY: `off <= buf.len()` inside the reader/iter block buffer.
            unsafe { buf.as_ptr().add(off) }
        }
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

struct WriteHostAdapter {
    ctx: *mut c_void,
    ops: SiftDictWriteOps,
}

impl DictWriteHost for WriteHostAdapter {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(self.ops.write_dict, self.ctx, bytes, "write_dict")
    }

    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(self.ops.write_idx, self.ctx, bytes, "write_idx")
    }

    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        if self.ops.fst_add.is_some() {
            super::cb_call_term_arg(self.ops.fst_add, self.ctx, term, block_id, "fst_add")?;
        }
        Ok(())
    }
}

struct ReadHostAdapter {
    ctx: *mut c_void,
    ops: SiftDictReadOps,
}

impl DictReadHost for ReadHostAdapter {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self
            .ops
            .read_stream
            .ok_or_else(|| cb_missing("read_stream"))?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `cb` wraps `sift_sr_get` in `R3_TRY`.
        cb_status_ok(
            unsafe { cb(self.ctx, off, dst.as_mut_ptr(), dst.len(), &mut eb) },
            &eb,
        )
    }

    fn unlock_stream(&mut self) {
        if let Some(cb) = self.ops.unlock_stream {
            // SAFETY: non-throwing stream unlock callback.
            unsafe { cb(self.ctx) };
        }
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        cb_call_interrupts(self.ops.check_interrupts)
    }

    fn on_probe(&mut self) {
        if let Some(cb) = self.ops.on_probe {
            // SAFETY: testing counter increment.
            unsafe { cb() };
        }
    }

    fn on_scan_block(&mut self) {
        if let Some(cb) = self.ops.on_scan_block {
            // SAFETY: testing counter increment.
            unsafe { cb() };
        }
    }

    fn on_fst_bytes(&mut self, bytes: u64) {
        if let Some(cb) = self.ops.on_fst_bytes {
            // SAFETY: testing counter update.
            unsafe { cb(bytes) };
        }
    }
}

/* ---- Writer exports ---- */

/// Allocates a `RsDictWriter`.
pub extern "C" fn sift_rs_dw_new(
    packed: bool,
    pos2: bool,
    fmt64: bool,
    post_end: u64,
) -> *mut RsDictWriter {
    Box::into_raw(Box::new(RsDictWriter(DictWriterState::new(
        packed, pos2, fmt64, post_end,
    ))))
}

/// Drops a `RsDictWriter`.
///
/// # Safety
/// `w` must be null or a pointer returned by `sift_rs_dw_new`.
pub unsafe extern "C" fn sift_rs_dw_drop(w: *mut RsDictWriter) {
    if !w.is_null() {
        // SAFETY: `w` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(w) });
    }
}

/// Adds one term to `RsDictWriter`.
///
/// # Safety
/// `w`, `ops`, `term[..len]`, `info`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dw_add(
    w: *mut RsDictWriter,
    ctx: *mut c_void,
    ops: *const SiftDictWriteOps,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    dict_max: u64,
    max_block_bytes: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (wr, ops_v, inf, tbytes) = unsafe {
            (
                &mut (*w).0,
                *ops,
                &*info,
                opt_slice(term.cast::<u8>(), len.max(0) as usize),
            )
        };
        let meta = c_info_to_meta(inf);
        // SAFETY: `inline_pos` is valid for `pos_len` bytes when inline+pos.
        let inline_pos = unsafe { opt_slice(inf.inline_pos, inf.pos_len as usize) };
        let mut host = WriteHostAdapter { ctx, ops: ops_v };
        wr.add(
            &mut host,
            tbytes,
            &meta,
            inline_pos,
            dict_max,
            max_block_bytes,
        )
    })
}

/// Flushes any partial block and reports final section sizes and root slice.
///
/// # Safety
/// `w`, `ops`, output pointers, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dw_finish(
    w: *mut RsDictWriter,
    ctx: *mut c_void,
    ops: *const SiftDictWriteOps,
    max_block_bytes: u32,
    nterms_out: *mut u64,
    dict_len_out: *mut u64,
    idx_len_out: *mut u64,
    root_ptr_out: *mut *const u64,
    root_n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (wr, ops_v) = unsafe { (&mut (*w).0, *ops) };
        let mut host = WriteHostAdapter { ctx, ops: ops_v };
        wr.flush_block(&mut host, max_block_bytes)?;
        // SAFETY: output pointers are writable.
        unsafe {
            *nterms_out = wr.nterms;
            *dict_len_out = wr.dict_len;
            *idx_len_out = wr.idx_bytes();
            *root_ptr_out = wr.root.as_ptr();
            *root_n_out = wr.root_count();
        }
        Ok(())
    })
}

/// Returns `nslots` of `RsDictWriter`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_dw_nslots(w: *const RsDictWriter) -> u32 {
    // SAFETY: `w` is valid.
    unsafe { (*w).0.nslots }
}

/// Returns `nterms` of `RsDictWriter`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_dw_nterms(w: *const RsDictWriter) -> u64 {
    // SAFETY: `w` is valid.
    unsafe { (*w).0.nterms }
}

/* ---- Reader & Iterator exports ---- */

/// Opens a `RsDictReader`, validating geometry and loading the root array and optional FST header.
///
/// # Safety
/// `ops`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dr_open(
    ctx: *mut c_void,
    ops: *const SiftDictReadOps,
    dict_off: u64,
    dict_len: u64,
    idx_off: u64,
    idx_len: u64,
    root_off: u64,
    nroot: u32,
    nterms: u64,
    fmt64: bool,
    stream_end: u64,
    out: *mut *mut RsDictReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let dr = DictReaderState::open(
            &mut host, dict_off, dict_len, idx_off, idx_len, root_off, nroot, nterms, fmt64,
            stream_end,
        )?;
        // SAFETY: `out` is writable.
        unsafe { *out = Box::into_raw(Box::new(RsDictReader(dr))) };
        Ok(())
    })
}

/// Drops a `RsDictReader`.
///
/// # Safety
/// `d` must be null or returned by `sift_rs_dr_open`.
pub unsafe extern "C" fn sift_rs_dr_drop(d: *mut RsDictReader) {
    if !d.is_null() {
        // SAFETY: `d` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(d) });
    }
}

/// Marks `fmt11` on `RsDictReader`.
///
/// # Safety
/// `d` must be valid.
pub unsafe extern "C" fn sift_rs_dr_set_fmt11(d: *mut RsDictReader) {
    // SAFETY: `d` is valid.
    unsafe { (*d).0.fmt11 = true };
}

/// Marks `slots` tracking on `RsDictReader`.
///
/// # Safety
/// `d` must be valid.
pub unsafe extern "C" fn sift_rs_dr_track_slots(d: *mut RsDictReader) {
    // SAFETY: `d` is valid.
    unsafe { (*d).0.slots = true };
}

/// Returns FST metadata (`fst_off`, `fst_len`, `nblocks`) of `RsDictReader`.
///
/// # Safety
/// `d` and non-null outputs must be valid.
pub unsafe extern "C" fn sift_rs_dr_fst_meta(
    d: *const RsDictReader,
    fst_off_out: *mut u64,
    fst_len_out: *mut u64,
    nblocks_out: *mut u64,
) {
    // SAFETY: `d` is valid; write any requested metadata fields.
    let dr = unsafe { &(*d).0 };
    for (slot, val) in [
        (fst_off_out, dr.fst_off),
        (fst_len_out, dr.fst_len),
        (nblocks_out, dr.nblocks),
    ] {
        if !slot.is_null() {
            // SAFETY: `slot` checked non-null.
            unsafe { *slot = val };
        }
    }
}

/// Performs an exact dictionary lookup.
///
/// # Safety
/// `d`, `ops`, `term[..len]`, `info`, `found_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dr_lookup(
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: *const SiftDictReadOps,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (dr, ops_v, tbytes) = unsafe {
            (
                &mut (*d).0,
                *ops,
                opt_slice(term.cast::<u8>(), len.max(0) as usize),
            )
        };
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let res = dr.lookup(&mut host, tbytes)?;
        // SAFETY: `info` and `found_out` are writable.
        unsafe {
            match res {
                Some(entry) => {
                    *info = entry_to_c(&entry, &dr.blk_buf);
                    *found_out = true;
                }
                None => *found_out = false,
            }
        }
        Ok(())
    })
}

/// Visits uniformly spaced dictionary samples.
///
/// # Safety
/// `d`, `ops`, `visit_try`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dr_samples(
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: *const SiftDictReadOps,
    max_samples: c_int,
    visit_try: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            u64,
            u64,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    visit_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (dr, ops_v) = unsafe { (&mut (*d).0, *ops) };
        let cb = visit_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing sample callback".to_owned(),
        })?;
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        dr.samples(&mut host, max_samples.max(1) as usize, |t, post, cnt| {
            let mut eb = SiftErrBuf::default();
            // SAFETY: `cb` wraps C sample visitor in `R3_TRY`.
            let st = unsafe {
                cb(
                    visit_arg,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as c_int,
                    post,
                    cnt,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(errbuf_to_sift(st, &eb));
            }
            Ok(())
        })
    })
}

/// Visits matching terms inside one block (used by FST block scan).
///
/// # Safety
/// `d`, `ops`, `match_try`, `visit_try`, `cont_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dr_visit_block(
    d: *const RsDictReader,
    ctx: *mut c_void,
    ops: *const SiftDictReadOps,
    block_id: u64,
    match_try: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    visit_try: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *const SiftTermInfo,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    cb_arg: *mut c_void,
    cont_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (dr, ops_v) = unsafe { (&(*d).0, *ops) };
        let mcb = match_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing match_try".to_owned(),
        })?;
        let vcb = visit_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing visit_try".to_owned(),
        })?;
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let mut buf = Vec::new();
        let cont = dr.visit_block_matching(
            &mut host,
            block_id,
            &mut buf,
            |t| {
                let mut ok = false;
                let mut eb = SiftErrBuf::default();
                // SAFETY: `mcb` wraps C matcher in `R3_TRY`.
                let st = unsafe {
                    mcb(
                        cb_arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as c_int,
                        &mut ok,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(errbuf_to_sift(st, &eb));
                }
                Ok(ok)
            },
            |t, entry, blk_buf| {
                let info = entry_to_c(entry, blk_buf);
                let mut keep = true;
                let mut eb = SiftErrBuf::default();
                // SAFETY: `vcb` wraps C visitor in `R3_TRY`.
                let st = unsafe {
                    vcb(
                        cb_arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as c_int,
                        &info,
                        &mut keep,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(errbuf_to_sift(st, &eb));
                }
                Ok(keep)
            },
        )?;
        // SAFETY: `cont_out` is writable.
        unsafe { *cont_out = cont };
        Ok(())
    })
}

/// Opens a `RsDictIter` positioned at `lo[..lolen]` (or start if `lo` is null).
///
/// # Safety
/// `d`, `ops`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_di_open(
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: *const SiftDictReadOps,
    lo: *const c_char,
    lolen: c_int,
    out: *mut *mut RsDictIter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (dr, ops_v) = unsafe { (&mut (*d).0, *ops) };
        let lo_opt = if lo.is_null() {
            None
        } else {
            // SAFETY: `lo` is readable for `lolen` bytes.
            Some(unsafe { opt_slice(lo.cast::<u8>(), lolen.max(0) as usize) })
        };
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let iter = DictIterState::open(dr, &mut host, lo_opt)?;
        // SAFETY: `out` is writable.
        unsafe { *out = Box::into_raw(Box::new(RsDictIter(iter))) };
        Ok(())
    })
}

/// Drops a `RsDictIter`.
///
/// # Safety
/// `it` must be null or returned by `sift_rs_di_open`.
pub unsafe extern "C" fn sift_rs_di_drop(it: *mut RsDictIter) {
    if !it.is_null() {
        // SAFETY: `it` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(it) });
    }
}

/// Advances `RsDictIter` to the next entry `< hi`, optionally skipping via `skip_try`.
///
/// # Safety
/// All non-null pointers must be valid per C-ABI contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_di_next(
    it: *mut RsDictIter,
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: *const SiftDictReadOps,
    hi: *const c_char,
    hilen: c_int,
    skip_try: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *mut *const c_char,
            *mut c_int,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    skip_arg: *mut c_void,
    term_out: *mut *const c_char,
    len_out: *mut c_int,
    info_out: *mut SiftTermInfo,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (itr, dr, ops_v) = unsafe { (&mut (*it).0, &mut (*d).0, *ops) };
        let hi_opt = if hi.is_null() {
            None
        } else {
            // SAFETY: `hi` is readable for `hilen` bytes.
            Some(unsafe { opt_slice(hi.cast::<u8>(), hilen.max(0) as usize) })
        };
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let res = if let Some(scb) = skip_try {
            itr.next_skipping(
                dr,
                &mut host,
                hi_opt,
                Some(|t: &[u8]| {
                    let mut next_p: *const c_char = ptr::null();
                    let mut next_len: c_int = 0;
                    let mut did_skip = false;
                    let mut eb = SiftErrBuf::default();
                    // SAFETY: `scb` wraps C skip callback in `R3_TRY`.
                    let st = unsafe {
                        scb(
                            skip_arg,
                            t.as_ptr().cast::<c_char>(),
                            t.len() as c_int,
                            &mut next_p,
                            &mut next_len,
                            &mut did_skip,
                            &mut eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return Err(errbuf_to_sift(st, &eb));
                    }
                    if !did_skip {
                        return Ok(None);
                    }
                    if next_len <= 0 || next_p.is_null() {
                        return Ok(Some(Vec::new()));
                    }
                    // SAFETY: `next_p[..next_len]` is readable.
                    let slice = unsafe { opt_slice(next_p.cast::<u8>(), next_len as usize) };
                    Ok(Some(slice.to_vec()))
                }),
            )?
        } else {
            itr.next_skipping::<_, fn(&[u8]) -> Result<Option<Vec<u8>>, SiftError>>(
                dr, &mut host, hi_opt, None,
            )?
        };
        // SAFETY: output pointers are writable.
        unsafe {
            match res {
                Some(entry) => {
                    *info_out = entry_to_c(&entry, &itr.blk_buf);
                    *term_out = itr.term_buf.as_ptr().cast::<c_char>();
                    *len_out = itr.term_len as c_int;
                    *has_out = true;
                }
                None => *has_out = false,
            }
        }
        Ok(())
    })
}

/* ---- TermMatcher exports ---- */

/// Creates a `RsTermMatcher`.
///
/// # Safety
/// `text[..textlen]`, `raw_pfx[..raw_pfx_len]`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tm_new(
    kind: c_int,
    text: *const c_char,
    textlen: c_int,
    field_num: u8,
    raw_pfx: *const c_char,
    raw_pfx_len: c_int,
    out: *mut *mut RsTermMatcher,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: input slices are readable when non-null.
        let (t, pfx) = unsafe {
            (
                opt_slice(text.cast::<u8>(), textlen.max(0) as usize),
                opt_slice(raw_pfx.cast::<u8>(), raw_pfx_len.max(0) as usize),
            )
        };
        let tm = TermMatcherState::new(kind, t, field_num, pfx)?;
        // SAFETY: `out` is writable.
        unsafe { *out = Box::into_raw(Box::new(RsTermMatcher(tm))) };
        Ok(())
    })
}

/// Drops a `RsTermMatcher`.
///
/// # Safety
/// `m` must be null or returned by `sift_rs_tm_new`.
pub unsafe extern "C" fn sift_rs_tm_drop(m: *mut RsTermMatcher) {
    if !m.is_null() {
        // SAFETY: `m` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(m) });
    }
}

fn write_opt_cstr(opt: Option<&[u8]>, ptr_out: *mut *const c_char, len_out: *mut c_int) {
    // SAFETY: caller provides writable `ptr_out` and `len_out`.
    unsafe {
        match opt {
            Some(s) => {
                *ptr_out = s.as_ptr().cast::<c_char>();
                *len_out = s.len() as c_int;
            }
            None => {
                *ptr_out = ptr::null();
                *len_out = 0;
            }
        }
    }
}

/// Returns `(lo, lolen, hi, hilen)` pointers from `RsTermMatcher`.
///
/// # Safety
/// `m` and output pointers must be valid.
pub unsafe extern "C" fn sift_rs_tm_bounds(
    m: *const RsTermMatcher,
    lo_out: *mut *const c_char,
    lolen_out: *mut c_int,
    hi_out: *mut *const c_char,
    hilen_out: *mut c_int,
) {
    // SAFETY: `m` and output pointers are valid.
    let tm = unsafe { &(*m).0 };
    write_opt_cstr(Some(tm.lo.as_slice()), lo_out, lolen_out);
    write_opt_cstr(tm.hi.as_deref(), hi_out, hilen_out);
}

/// Returns `field` byte and `skips` flag of `RsTermMatcher`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_tm_field(m: *const RsTermMatcher) -> c_char {
    // SAFETY: `m` is valid.
    unsafe { (*m).0.field as c_char }
}

/// Returns whether `RsTermMatcher` supports skipping (`SQ_FUZZY`).
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_tm_skips(m: *const RsTermMatcher) -> bool {
    // SAFETY: `m` is valid.
    unsafe { (*m).0.skips }
}

/// Strips optional field byte and rejects synthetic terms; returns false if rejected.
///
/// # Safety
/// `m`, `term[..len]`, `stripped_out`, and `slen_out` must be valid.
pub unsafe extern "C" fn sift_rs_tm_strip(
    m: *const RsTermMatcher,
    term: *const c_char,
    len: c_int,
    stripped_out: *mut *const c_char,
    slen_out: *mut c_int,
) -> bool {
    // SAFETY: caller provides valid pointers.
    let (tm, tbytes) = unsafe { (&(*m).0, opt_slice(term.cast::<u8>(), len.max(0) as usize)) };
    match tm.strip_for_match(tbytes) {
        Some(s) => {
            // SAFETY: output pointers are writable.
            unsafe {
                *stripped_out = s.as_ptr().cast::<c_char>();
                *slen_out = s.len() as c_int;
            }
            true
        }
        None => false,
    }
}

/// Computes skip successor into `RsTermMatcher`'s internal buffer.
///
/// # Safety
/// `m`, `term[..len]`, `next_out`, and `nextlen_out` must be valid.
pub unsafe extern "C" fn sift_rs_tm_finish_skip(
    m: *mut RsTermMatcher,
    term: *const c_char,
    len: c_int,
    dead: c_int,
    next_out: *mut *const c_char,
    nextlen_out: *mut c_int,
) -> bool {
    // SAFETY: caller provides valid pointers.
    let (tm, tbytes) = unsafe {
        (
            &mut (*m).0,
            opt_slice(term.cast::<u8>(), len.max(0) as usize),
        )
    };
    if dead <= 0 {
        return false;
    }
    let res = tm.finish_skip(tbytes, dead as usize);
    write_opt_cstr(res, next_out, nextlen_out);
    true
}
