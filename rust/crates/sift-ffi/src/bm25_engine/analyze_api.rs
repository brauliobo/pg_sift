//! Direct C-ABI entrypoints for BM25 analyzer and FST1 builder/reader
//! (replaces `src/bm25/bridge/analyze.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;

use crate::bm25_engine::analyze::{
    RsAnalyzer, sift_analyze_begin, sift_analyzer_config_set, sift_analyzer_config_set_accent_fold,
    sift_analyzer_config_set_keyword, sift_analyzer_config_set_stemmer, sift_analyzer_nfields,
    sift_rs_analyze_fold, sift_rs_analyze_next, sift_rs_analyze_tokens,
    sift_rs_analyze_validate_fields, sift_rs_analyzer_config_set_synthetic,
    sift_rs_analyzer_create, sift_rs_analyzer_drop, sift_rs_analyzer_ts, sift_rs_field_dl,
    sift_rs_term_encode_field,
};
use crate::bm25_engine::analyze_doc::{
    SiftSourceTerm, sift_rs_analyze_doc, sift_rs_analyze_emit_word,
    sift_rs_analyzer_expand_prefixes,
};
use crate::bm25_engine::query_api::{
    check_bm25, check_r3, copy_c_field, is_utf8, max_term_bytes, read_bm25_limits,
};
use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq, SiftToken, SiftTokenStream};
use crate::c_host::sift_host_limit_get;
use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_current, r3_host_pfree, r3_host_repalloc,
    rs_register_drop,
};

const SIFT_STEM_NONE: u32 = 0;
const SIFT_STEM_TS: u8 = 2;
const SIFT_ANALYZER_KEYWORD: c_int = 1;
const SIFT_FIELD_SEP: u8 = 0x1D;
const SIFT_FIELD_GAP: u32 = 65536;
const SIFT_MAX_PREFIX_INDEX: usize = 15;
/// C-ABI callback matching `SiftTextRead` in `src/bm25/analyze/analyze.h`.
pub type SiftTextReadFn = Option<unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int)>;
/// C-ABI callback matching `SiftTermEmit` in `src/bm25/analyze/analyze.h`.
pub type SiftTermEmitFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool)>;
use crate::r3_bm25_ffi::host_ops::{
    sift_bm25_host_check_encoding, sift_bm25_host_options_read, sift_bm25_host_term_emit_try,
    sift_bm25_host_text_read_try, sift_bm25_host_ts_begin, sift_bm25_host_ts_open,
};

#[inline]
unsafe fn analyzer_ts_begin_local(a: *mut RsAnalyzer) {
    // SAFETY: `sift_rs_analyzer_ts` reads `a`'s TS stemmer pointer; `sift_bm25_host_ts_begin` is a no-op if null or embedded.
    unsafe {
        let ts = sift_rs_analyzer_ts(a);
        if !ts.is_null() {
            sift_bm25_host_ts_begin(ts);
        }
    }
}

#[inline]
fn max_fields_limit() -> c_int {
    // SAFETY: static limit lookup.
    unsafe { sift_host_limit_get(c"fields".as_ptr(), SIFT_MAX_FIELDS as i64) as c_int }
}

/// Validates comma-separated BM25 field names (`sift_analyze_validate_fields`).
///
/// # Safety
/// `names` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_validate_fields(names: *const c_char) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: validates field names in Rust.
    let st = unsafe { sift_rs_analyze_validate_fields(names, max_fields_limit(), &mut eb) };
    if st != SiftStatus::Ok {
        if st == SiftStatus::ErrInvalidParam
            && eb.msg.len() >= 24
            && &eb.msg[..24] == b"invalid sift field names"
        {
            copy_c_field(
                &mut eb.hint,
                &mut eb.hint_len,
                "Use lowercase identifiers separated by commas.",
            );
        }
        // SAFETY: zero live `Drop` locals.
        unsafe { check_bm25(st, &eb) };
    }
}

/// Sets prefix_len and fields on `cfg` (`sift_analyzer_config_set_synthetic`).
///
/// # Safety
/// `cfg` must be valid; `fields` must be null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_set_synthetic(
    cfg: *mut SiftAnalyzerConfig,
    prefix_len: c_int,
    fields: *const c_char,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust analyzer config setter.
    let st = unsafe {
        sift_rs_analyzer_config_set_synthetic(cfg, prefix_len, fields, max_fields_limit(), &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
}

struct OptionsSnapshot {
    case_fold: bool,
    accent_fold: bool,
    accent_fold_set: bool,
    prefix_index: c_int,
    analyzer: c_int,
    stemmer: *const c_char,
    fields: *const c_char,
}

impl OptionsSnapshot {
    unsafe fn load(opts: *const c_void) -> Self {
        // SAFETY: all fields are primitive/pointer types where zero is valid; filled by host.
        unsafe {
            let mut s: Self = core::mem::MaybeUninit::zeroed().assume_init();
            sift_bm25_host_options_read(
                opts,
                &mut s.case_fold,
                &mut s.accent_fold,
                &mut s.accent_fold_set,
                &mut s.prefix_index,
                &mut s.analyzer,
                &mut s.stemmer,
                &mut s.fields,
            );
            s
        }
    }
}

/// Builds a `SiftAnalyzerConfig` from `SiftOptions` with an explicit `fields` override.
///
/// # Safety
/// `opts` and `cfg` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_with_fields(
    opts: *const c_void,
    fields: *const c_char,
    cfg: *mut SiftAnalyzerConfig,
) {
    // SAFETY: reads `SiftOptions` and populates `cfg`.
    unsafe {
        let s = OptionsSnapshot::load(opts);
        sift_analyzer_config_set(cfg, s.case_fold, s.accent_fold, SIFT_STEM_NONE);
        sift_analyzer_config_set_stemmer(cfg, s.stemmer);
        if (*cfg).stemmer == SIFT_STEM_TS && !s.accent_fold_set {
            sift_analyzer_config_set_accent_fold(cfg, false);
        }
        sift_analyzer_config_set_synthetic(cfg, s.prefix_index, fields);
        if s.analyzer == SIFT_ANALYZER_KEYWORD {
            if (*cfg).stemmer != SIFT_STEM_NONE as u8
                || (*cfg).prefix_len != 0
                || (*cfg).nfields != 0
            {
                let mut eb = SiftErrBuf::zeroed();
                eb.status = SiftStatus::ErrInvalidParam as u32;
                copy_c_field(
                    &mut eb.msg,
                    &mut eb.msg_len,
                    "analyzer = keyword cannot be combined with stemmer, prefix_index or fields",
                );
                copy_c_field(
                    &mut eb.hint,
                    &mut eb.hint_len,
                    "Use analyzer = 'text' for stemming, prefixes or weighted fields, or drop those options for exact keyword matching.",
                );
                check_bm25(SiftStatus::ErrInvalidParam, &eb);
            }
            sift_analyzer_config_set_keyword(cfg, true);
        }
    }
}

/// Builds a `SiftAnalyzerConfig` from `SiftOptions` (`sift_analyzer_config_from_options`).
///
/// # Safety
/// `opts` and `cfg` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_from_options(
    opts: *const c_void,
    cfg: *mut SiftAnalyzerConfig,
) {
    // SAFETY: reads `SiftOptions` fields via C host adapter and delegates to `with_fields`.
    unsafe {
        let s = OptionsSnapshot::load(opts);
        sift_analyzer_config_with_fields(opts, s.fields, cfg);
    }
}

/// Creates a `SiftAnalyzer` owned by `mcxt` (`sift_analyzer_create`).
///
/// # Safety
/// `cfg` and `mcxt` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_create(
    cfg: *const SiftAnalyzerConfig,
    mcxt: *mut c_void,
) -> *mut RsAnalyzer {
    let mut utf8 = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: checks UTF8 / SQL_ASCII database encoding.
    let st = unsafe { sift_bm25_host_check_encoding(&mut utf8, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let mut ts: *mut c_void = ptr::null_mut();
    // SAFETY: opens PG text search config when stemmer == SIFT_STEM_TS.
    let ts_st = unsafe {
        if (*cfg).stemmer == SIFT_STEM_TS {
            sift_bm25_host_ts_open((*cfg).tsconfig.as_ptr(), mcxt, &mut ts, &mut eb)
        } else {
            SiftStatus::Ok
        }
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(ts_st, &eb) };
    // SAFETY: constructs `RsAnalyzer` and registers drop callback on `mcxt`.
    unsafe {
        let a = sift_rs_analyzer_create(cfg, utf8, ts);
        rs_register_drop(mcxt, a.cast::<c_void>(), sift_rs_analyzer_drop);
        a
    }
}

/// Computes per-field document lengths from an analyzed term bag (`sift_field_dl`).
///
/// # Safety
/// `terms` and `dl` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_field_dl(
    terms: *const SiftTermFreq,
    nterms: c_int,
    nfields: c_int,
    dl: *mut u16,
) {
    let lim = read_bm25_limits();
    // SAFETY: delegates to Rust `sift_rs_field_dl`.
    unsafe { sift_rs_field_dl(terms, nterms, nfields, dl, lim.doc_length) };
}

/// Encodes a field-qualified term into `dst` (`sift_term_encode_field`).
///
/// # Safety
/// `dst` must hold `SIFT_MAX_TERM_BYTES` writable bytes; `word` must hold `n` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_term_encode_field(
    dst: *mut c_char,
    field: c_int,
    word: *const c_char,
    n: c_int,
) -> c_int {
    // SAFETY: delegates to Rust `sift_rs_term_encode_field`.
    unsafe { sift_rs_term_encode_field(dst, field, word, n, is_utf8(), max_term_bytes()) }
}

/// Tokenizes `text[..len]` (`sift_analyze_tokens`).
///
/// # Safety
/// `a`, `text`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_tokens(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    out: *mut *mut SiftToken,
) -> c_int {
    let lim = read_bm25_limits();
    let mut ntok: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: invokes analyzer directly in Rust.
    let st = unsafe {
        analyzer_ts_begin_local(a);
        sift_rs_analyze_tokens(a, text, len, &lim, out, &mut ntok, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    ntok
}

/// Reads next token from `ts` (`sift_analyze_next`).
///
/// # Safety
/// `a`, `ts`, and `tok` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_next(
    a: *mut RsAnalyzer,
    ts: *mut SiftTokenStream,
    tok: *mut SiftToken,
) -> bool {
    let lim = read_bm25_limits();
    let mut has_next = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: invokes streaming analyzer in Rust.
    let st = unsafe {
        if (*ts).off == 0 {
            analyzer_ts_begin_local(a);
        }
        sift_rs_analyze_next(a, ts, tok, &lim, &mut has_next, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    has_next
}

/// Analyzes a document into sorted distinct `SiftTermFreq` entries (`sift_analyze_doc`).
///
/// # Safety
/// `a`, `text`, `out`, and `dl` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_doc(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    out: *mut *mut SiftTermFreq,
    dl: *mut u32,
) -> c_int {
    let lim = read_bm25_limits();
    let mut nterms: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: invokes document analyzer in Rust.
    let st = unsafe {
        analyzer_ts_begin_local(a);
        sift_rs_analyze_doc(a, text, len, &lim, out, dl, &mut nterms, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    nterms
}

/// Expands prefix terms for a document term bag (`sift_analyzer_expand_prefixes`).
///
/// # Safety
/// `a`, `in_terms`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_expand_prefixes(
    a: *mut RsAnalyzer,
    in_terms: *const SiftTermFreq,
    nterms: c_int,
    out: *mut *mut SiftTermFreq,
) -> c_int {
    let lim = read_bm25_limits();
    let mut nout: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust prefix expander.
    let st = unsafe {
        sift_rs_analyzer_expand_prefixes(a, in_terms, nterms, &lim, out, &mut nout, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    nout
}

/// Folds `s[..len]` without tokenizing or stemming (`sift_analyze_fold`).
///
/// # Safety
/// `a`, `s`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_fold(
    a: *mut RsAnalyzer,
    s: *const c_char,
    len: c_int,
    out: *mut *mut c_char,
) -> c_int {
    let lim = read_bm25_limits();
    let mut flen: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust folder.
    let st = unsafe { sift_rs_analyze_fold(a, s, len, &lim, out, &mut flen, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    flen
}

#[inline]
fn is_ascii_sep(c: u8) -> bool {
    c < 0x80 && !c.is_ascii_alphanumeric()
}

#[allow(clippy::too_many_arguments)]
unsafe fn analyze_source_inner(
    a: *mut RsAnalyzer,
    len: c_int,
    read: SiftTextReadFn,
    arg: *mut c_void,
    buf: *mut u8,
    cap: c_int,
    emit: SiftTermEmitFn,
    out: *mut c_void,
    dl_out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let lim = read_bm25_limits();
    // SAFETY: `a` is a valid `RsAnalyzer`.
    let nfields = unsafe { sift_analyzer_nfields(a) };
    let max_tb = lim.term_bytes;
    let max_dl = lim.doc_length;
    let mut ntok: u32 = 0;
    let mut pos: u32 = 0;
    let mut section: c_int = 0;
    let mut pending_gap = false;
    let mut base: c_int = 0;
    let mut dyn_buf: *mut u8 = ptr::null_mut();
    let mut dyncap: c_int = 0;

    // SAFETY: initializes text search stemmer if configured.
    unsafe { analyzer_ts_begin_local(a) };

    while base < len {
        if let Err(st) = check_interrupts(eb) {
            // SAFETY: frees temporary buffer if allocated.
            unsafe { r3_host_pfree(dyn_buf.cast()) };
            return st;
        }
        let mut chunk = buf;
        let take = (len - base).min(cap);
        let mut cut = take;
        // SAFETY: invokes C `read` callback inside `BM25_TRY_RET`.
        let st = unsafe { sift_bm25_host_text_read_try(read, arg, base, chunk, take, eb) };
        if st != SiftStatus::Ok {
            // SAFETY: frees temporary buffer if allocated.
            unsafe { r3_host_pfree(dyn_buf.cast()) };
            return st;
        }
        if base + take < len {
            let mut sep = take;
            while sep > 0 {
                // SAFETY: `sep - 1 < take <= cap`.
                let b = unsafe { *chunk.add((sep - 1) as usize) };
                if is_ascii_sep(b) {
                    break;
                }
                sep -= 1;
            }
            if sep > 0 {
                cut = sep;
            } else {
                let mut need = take;
                if dyncap < need * 2 {
                    let ncap = (need * 2).max(65536);
                    let mut nb: *mut c_void = ptr::null_mut();
                    // SAFETY: grows or allocates huge scratch buffer in `CurrentMemoryContext`.
                    let ast = unsafe {
                        if dyn_buf.is_null() {
                            r3_host_alloc(
                                r3_host_mcxt_current(),
                                ncap as usize,
                                false,
                                true,
                                &mut nb,
                                eb,
                            )
                        } else {
                            r3_host_repalloc(dyn_buf.cast(), ncap as usize, true, &mut nb, eb)
                        }
                    };
                    if ast != SiftStatus::Ok {
                        // SAFETY: frees old buffer if non-null.
                        unsafe { r3_host_pfree(dyn_buf.cast()) };
                        return ast;
                    }
                    dyn_buf = nb.cast::<u8>();
                    dyncap = ncap;
                }
                // SAFETY: `dyn_buf` has `>= take` bytes; `buf` has `take` bytes.
                unsafe { ptr::copy_nonoverlapping(buf, dyn_buf, take as usize) };
                while base + need < len {
                    let step = (len - (base + need)).min(cap);
                    if need + step > dyncap {
                        let ncap = (dyncap * 2).max(need + step);
                        let mut nb: *mut c_void = ptr::null_mut();
                        // SAFETY: reallocates huge scratch buffer.
                        let ast = unsafe {
                            r3_host_repalloc(dyn_buf.cast(), ncap as usize, true, &mut nb, eb)
                        };
                        if ast != SiftStatus::Ok {
                            // SAFETY: frees buffer on failure.
                            unsafe { r3_host_pfree(dyn_buf.cast()) };
                            return ast;
                        }
                        dyn_buf = nb.cast::<u8>();
                        dyncap = ncap;
                    }
                    // SAFETY: reads next chunk into `dyn_buf + need`.
                    let rst = unsafe {
                        sift_bm25_host_text_read_try(
                            read,
                            arg,
                            base + need,
                            dyn_buf.add(need as usize),
                            step,
                            eb,
                        )
                    };
                    if rst != SiftStatus::Ok {
                        // SAFETY: frees buffer on failure.
                        unsafe { r3_host_pfree(dyn_buf.cast()) };
                        return rst;
                    }
                    let end = need + step;
                    let mut spos: c_int = -1;
                    for k in need..end {
                        // SAFETY: `k < end <= dyncap`.
                        if is_ascii_sep(unsafe { *dyn_buf.add(k as usize) }) {
                            spos = k + 1;
                            break;
                        }
                    }
                    if spos > 0 {
                        need = spos;
                        break;
                    }
                    need = end;
                }
                chunk = dyn_buf;
                cut = need;
            }
        }

        let mut ts = SiftTokenStream {
            text: ptr::null(),
            len: 0,
            off: 0,
            pos: 0,
        };
        let mut tok = SiftToken {
            str: ptr::null(),
            len: 0,
            pos: 0,
            start: 0,
            end: 0,
        };
        // SAFETY: initializes `ts` over `chunk[..cut]`.
        unsafe { sift_analyze_begin(&mut ts, chunk.cast::<c_char>(), cut) };
        ts.pos = pos;
        let mut prev: c_int = 0;

        loop {
            let mut has_next = false;
            // SAFETY: reads next token in Rust without longjmp.
            let nst =
                unsafe { sift_rs_analyze_next(a, &mut ts, &mut tok, &lim, &mut has_next, eb) };
            if nst != SiftStatus::Ok {
                // SAFETY: frees buffer on error.
                unsafe { r3_host_pfree(dyn_buf.cast()) };
                return nst;
            }
            if !has_next {
                break;
            }
            if let Err(ist) = check_interrupts(eb) {
                // SAFETY: frees buffer on cancel.
                unsafe { r3_host_pfree(dyn_buf.cast()) };
                return ist;
            }
            let before = section;
            if nfields > 0 {
                let tstart = tok.start as c_int;
                for p in prev..tstart {
                    if section >= nfields {
                        break;
                    }
                    // SAFETY: `p < tstart <= cut`.
                    if unsafe { *chunk.add(p as usize) } == SIFT_FIELD_SEP {
                        section += 1;
                    }
                }
            }
            if pending_gap {
                if section == before {
                    tok.pos = tok.pos.wrapping_add(SIFT_FIELD_GAP);
                }
                ts.pos = tok.pos.wrapping_add(1);
                pending_gap = false;
            }
            pos = tok.pos;
            let mut batch = [SiftSourceTerm {
                term: ptr::null(),
                len: 0,
                pos: 0,
                positioned: false,
            }; 2 * (SIFT_MAX_PREFIX_INDEX + 1)];
            let mut nbatch: c_int = 0;
            // SAFETY: expands word/field/prefix terms into `batch`.
            unsafe {
                sift_rs_analyze_emit_word(
                    a,
                    tok.str,
                    c_int::from(tok.len),
                    section,
                    pos,
                    max_tb,
                    batch.as_mut_ptr(),
                    batch.len() as c_int,
                    &mut nbatch,
                );
            }
            for item in batch.iter().take(nbatch.max(0) as usize) {
                // SAFETY: invokes C `emit` callback inside `BM25_TRY_RET`.
                let est = unsafe {
                    sift_bm25_host_term_emit_try(
                        emit,
                        out,
                        item.term,
                        item.len,
                        item.pos,
                        item.positioned,
                        eb,
                    )
                };
                if est != SiftStatus::Ok {
                    // SAFETY: frees buffer on error.
                    unsafe { r3_host_pfree(dyn_buf.cast()) };
                    return est;
                }
            }
            pos = pos.wrapping_add(1);
            ntok = ntok.wrapping_add(1);
            prev = tok.end as c_int;
        }
        if nfields > 0 {
            let before = section;
            for p in prev..cut {
                if section >= nfields {
                    break;
                }
                // SAFETY: `p < cut`.
                if unsafe { *chunk.add(p as usize) } == SIFT_FIELD_SEP {
                    section += 1;
                }
            }
            if section > before {
                pending_gap = true;
            }
        }
        base += cut;
    }

    // SAFETY: frees temporary buffer if allocated; writes output dl.
    unsafe {
        r3_host_pfree(dyn_buf.cast());
        *dl_out = ntok.min(max_dl);
    }
    SiftStatus::Ok
}

/// Streams analysis of a chunked text source (`sift_analyze_source`).
///
/// # Safety
/// `a` and `buf[..cap]` must be valid; `read` and `emit` must be valid callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_source(
    a: *mut RsAnalyzer,
    len: c_int,
    read: SiftTextReadFn,
    arg: *mut c_void,
    buf: *mut u8,
    cap: c_int,
    emit: SiftTermEmitFn,
    out: *mut c_void,
) -> u32 {
    let mut dl: u32 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to zero-Drop-on-exit inner helper.
    let st =
        unsafe { analyze_source_inner(a, len, read, arg, buf, cap, emit, out, &mut dl, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    dl
}
