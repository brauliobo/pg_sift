use crate::analyze::{
    RsAnalyzer, sift_analyze_begin, sift_analyzer_config_set, sift_analyzer_config_set_accent_fold,
    sift_analyzer_config_set_keyword, sift_analyzer_config_set_stemmer, sift_analyzer_nfields,
    sift_rs_analyze_fold, sift_rs_analyze_next, sift_rs_analyze_tokens,
    sift_rs_analyze_validate_fields, sift_rs_analyzer_config_set_synthetic,
    sift_rs_analyzer_create, sift_rs_analyzer_drop, sift_rs_analyzer_ts, sift_rs_field_dl,
    sift_rs_term_encode_field,
};
use crate::analyze_doc::{
    SiftRsAnalyzeDocArgs, SiftRsAnalyzeEmitWordArgs, SiftSourceTerm, sift_rs_analyze_doc,
    sift_rs_analyze_emit_word, sift_rs_analyzer_expand_prefixes,
};
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_ANALYZER_KEYWORD, SIFT_FIELD_SEP, SIFT_STEM_NONE, SIFT_STEM_TS};
use crate::host::{
    check_interrupts, pg_alloc, pg_mcxt_current, pg_pfree, pg_repalloc, rs_register_drop,
};
use crate::query_api::{
    check_bm25, check_r3, copy_c_field, is_utf8, max_term_bytes, read_bm25_limits,
    read_doc_analyze_limits,
};
use crate::{SiftAnalyzerConfig, SiftTermFreq, SiftToken, SiftTokenStream};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
const SIFT_FIELD_GAP: u32 = 65536;
const SIFT_MAX_PREFIX_INDEX: usize = 15;
pub type SiftTextReadFn = Option<unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int)>;
pub type SiftTermEmitFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool)>;
use crate::dispatch::{
    SiftBm25HostOptionsReadArgs, sift_bm25_host_check_encoding, sift_bm25_host_options_read,
    sift_bm25_host_term_emit_try, sift_bm25_host_text_read_try, sift_bm25_host_ts_begin,
    sift_bm25_host_ts_open,
};
#[inline]
unsafe fn analyzer_ts_begin_local(a: *mut RsAnalyzer) {
    unsafe {
        let ts = sift_rs_analyzer_ts(a);
        if !ts.is_null() {
            sift_bm25_host_ts_begin(ts);
        }
    }
}
#[inline]
fn max_fields_limit() -> c_int {
    unsafe { sift_host_limit_get(c"fields".as_ptr(), SIFT_MAX_FIELDS as i64) as i32 }
}
pub unsafe extern "C" fn sift_analyze_validate_fields(names: *const c_char) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_analyze_validate_fields(names, max_fields_limit())
        });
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
            check_bm25(st, &eb);
        }
    }
}
pub unsafe extern "C" fn sift_analyzer_config_set_synthetic(
    cfg: *mut SiftAnalyzerConfig,
    prefix_len: c_int,
    fields: *const c_char,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_analyzer_config_set_synthetic(cfg, prefix_len, fields, max_fields_limit())
        });
        check_bm25(st, &eb);
    }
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
sift_pg_base::from_zeros!(OptionsSnapshot);
impl OptionsSnapshot {
    unsafe fn load(opts: *const c_void) -> Self {
        unsafe {
            let mut s: Self = FromZeros::new_zeroed();
            sift_bm25_host_options_read(SiftBm25HostOptionsReadArgs {
                opts,
                case_fold: &mut s.case_fold,
                accent_fold: &mut s.accent_fold,
                accent_fold_set: &mut s.accent_fold_set,
                prefix_index: &mut s.prefix_index,
                analyzer: &mut s.analyzer,
                stemmer: &mut s.stemmer,
                fields: &mut s.fields,
            });
            s
        }
    }
}
pub unsafe fn sift_analyzer_config_with_fields(
    opts: *const c_void,
    fields: *const c_char,
    cfg: *mut SiftAnalyzerConfig,
) {
    unsafe {
        let s = OptionsSnapshot::load(opts.cast());
        sift_analyzer_config_set(cfg, s.case_fold, s.accent_fold, u32::from(SIFT_STEM_NONE));
        sift_analyzer_config_set_stemmer(cfg, s.stemmer);
        if (*cfg).stemmer == SIFT_STEM_TS && !s.accent_fold_set {
            sift_analyzer_config_set_accent_fold(cfg, false);
        }
        sift_analyzer_config_set_synthetic(cfg, s.prefix_index, fields);
        if s.analyzer == SIFT_ANALYZER_KEYWORD {
            if (*cfg).stemmer != SIFT_STEM_NONE || (*cfg).prefix_len != 0 || (*cfg).nfields != 0 {
                let mut eb = SiftErrBuf::default();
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
pub unsafe extern "C" fn sift_analyzer_config_from_options(
    opts: *const sift_abi::handles::SiftOptions,
    cfg: *mut SiftAnalyzerConfig,
) {
    unsafe {
        let s = OptionsSnapshot::load(opts.cast());
        sift_analyzer_config_with_fields(opts.cast(), s.fields, cfg);
    }
}
pub unsafe extern "C" fn sift_analyzer_create(
    cfg: *const SiftAnalyzerConfig,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut RsAnalyzer {
    unsafe {
        let mut utf8 = false;
        let mut eb = SiftErrBuf::default();
        let st = sift_bm25_host_check_encoding(&mut utf8, &mut eb);
        check_r3(st, &eb);
        let mut ts = ptr::null_mut();
        let ts_st = if (*cfg).stemmer == SIFT_STEM_TS {
            sift_bm25_host_ts_open((*cfg).tsconfig.as_ptr(), mcxt, &mut ts, &mut eb)
        } else {
            SiftStatus::Ok
        };
        check_r3(ts_st, &eb);
        let a = sift_rs_analyzer_create(cfg, utf8, ts);
        rs_register_drop(mcxt, a.cast(), sift_rs_analyzer_drop);
        a
    }
}
pub unsafe extern "C" fn sift_field_dl(
    terms: *const SiftTermFreq,
    nterms: c_int,
    nfields: c_int,
    dl: *mut u16,
) {
    let lim = read_bm25_limits();
    unsafe {
        sift_rs_field_dl(
            opt_slice(terms, nterms as usize),
            nterms,
            nfields,
            dl,
            lim.doc_length,
        )
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_term_encode_field(
    dst: *mut c_char,
    field: c_int,
    word: *const c_char,
    n: c_int,
) -> c_int {
    unsafe { sift_rs_term_encode_field(dst, field, word, n, is_utf8(), max_term_bytes()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_tokens(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    out: *mut *mut SiftToken,
) -> c_int {
    let lim = read_bm25_limits();
    let mut ntok: c_int = 0;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        analyzer_ts_begin_local(a);
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_analyze_tokens(a, text, len, &lim, out, &mut ntok)
        })
    };
    check_bm25(st, &eb);
    ntok
}
pub unsafe extern "C" fn sift_analyze_next(
    a: *mut RsAnalyzer,
    ts: *mut SiftTokenStream,
    tok: *mut SiftToken,
) -> bool {
    let lim = read_bm25_limits();
    let mut has_next = false;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        if (*ts).off == 0 {
            analyzer_ts_begin_local(a);
        }
        sift_rs_analyze_next(a, ts, tok, &lim, &mut has_next, &mut eb)
    };
    check_bm25(st, &eb);
    has_next
}
pub unsafe extern "C" fn sift_analyze_doc(
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
    out: *mut *mut SiftTermFreq,
    dl: *mut u32,
) -> c_int {
    let lim = read_doc_analyze_limits();
    let mut nterms: c_int = 0;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        analyzer_ts_begin_local(a);
        sift_rs_analyze_doc(SiftRsAnalyzeDocArgs {
            a,
            text,
            len,
            lim: &lim,
            out,
            dl,
            out_nterms: &mut nterms,
            err: &mut eb,
        })
    };
    check_bm25(st, &eb);
    nterms
}
pub unsafe fn sift_analyzer_expand_prefixes(
    a: &mut RsAnalyzer,
    in_terms: *const SiftTermFreq,
    nterms: c_int,
    out: &mut *mut SiftTermFreq,
) -> c_int {
    unsafe {
        let lim = read_bm25_limits();
        let mut nout: c_int = 0;
        let mut eb = SiftErrBuf::default();
        let st =
            sift_rs_analyzer_expand_prefixes(a, in_terms, nterms, &lim, out, &mut nout, &mut eb);
        check_bm25(st, &eb);
        nout
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_fold(
    a: *mut RsAnalyzer,
    s: *const c_char,
    len: c_int,
    out: *mut *mut c_char,
) -> c_int {
    unsafe {
        let lim = read_bm25_limits();
        let mut flen: c_int = 0;
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_analyze_fold(a, s, len, &lim, out, &mut flen)
        });
        check_bm25(st, &eb);
        flen
    }
}
#[inline]
fn is_ascii_sep(c: u8) -> bool {
    c < 0x80 && !c.is_ascii_alphanumeric()
}
struct AnalyzeSourceInnerArgs<'a0, 'a1> {
    a: *mut RsAnalyzer,
    len: c_int,
    read: SiftTextReadFn,
    arg: *mut c_void,
    buf: *mut u8,
    cap: c_int,
    emit: SiftTermEmitFn,
    out: *mut c_void,
    dl_out: &'a0 mut u32,
    eb: &'a1 mut SiftErrBuf,
}
unsafe fn analyze_source_inner(
    AnalyzeSourceInnerArgs {
        a,
        len,
        read,
        arg,
        buf,
        cap,
        emit,
        out,
        dl_out,
        eb,
    }: AnalyzeSourceInnerArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let lim = read_bm25_limits();
        let nfields = sift_analyzer_nfields(a);
        let (max_tb, max_dl) = (lim.term_bytes, lim.doc_length);
        let (mut ntok, mut pos) = (0u32, 0u32);
        let mut section: c_int = 0;
        let mut pending_gap = false;
        let mut base: c_int = 0;
        let mut dyn_buf: *mut u8 = ptr::null_mut();
        let mut dyncap: c_int = 0;
        analyzer_ts_begin_local(a);
        while base < len {
            if let Err(st) = check_interrupts(eb) {
                pg_pfree(dyn_buf);
                return st;
            }
            let mut chunk = buf;
            let take = (len - base).min(cap);
            let mut cut = take;
            let st = sift_bm25_host_text_read_try(read, arg, base, chunk, take, eb);
            if st != SiftStatus::Ok {
                pg_pfree(dyn_buf);
                return st;
            }
            if base + take < len {
                let mut sep = take;
                while sep > 0 {
                    let b = *chunk.add((sep - 1) as usize);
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
                        let mut nb = ptr::null_mut();
                        let ast = if dyn_buf.is_null() {
                            pg_alloc(pg_mcxt_current(), ncap as usize, false, true, &mut nb, eb)
                        } else {
                            pg_repalloc(dyn_buf.cast(), ncap as usize, true, &mut nb, eb)
                        };
                        if ast != SiftStatus::Ok {
                            pg_pfree(dyn_buf);
                            return ast;
                        }
                        dyn_buf = nb.cast::<u8>();
                        dyncap = ncap;
                    }
                    ptr::copy_nonoverlapping(buf, dyn_buf, take as usize);
                    while base + need < len {
                        let step = (len - (base + need)).min(cap);
                        if need + step > dyncap {
                            let ncap = (dyncap * 2).max(need + step);
                            let mut nb = ptr::null_mut();
                            let ast = pg_repalloc(dyn_buf.cast(), ncap as usize, true, &mut nb, eb);
                            if ast != SiftStatus::Ok {
                                pg_pfree(dyn_buf);
                                return ast;
                            }
                            dyn_buf = nb.cast::<u8>();
                            dyncap = ncap;
                        }
                        let rst = sift_bm25_host_text_read_try(
                            read,
                            arg,
                            base + need,
                            dyn_buf.add(need as usize),
                            step,
                            eb,
                        );
                        if rst != SiftStatus::Ok {
                            pg_pfree(dyn_buf);
                            return rst;
                        }
                        let end = need + step;
                        let mut spos: c_int = -1;
                        for k in need..end {
                            if is_ascii_sep(*dyn_buf.add(k as usize)) {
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
            sift_analyze_begin(&mut ts, chunk.cast::<c_char>(), cut);
            ts.pos = pos;
            let mut prev: c_int = 0;
            loop {
                let mut has_next = false;
                let nst = sift_rs_analyze_next(a, &mut ts, &mut tok, &lim, &mut has_next, eb);
                if nst != SiftStatus::Ok {
                    pg_pfree(dyn_buf);
                    return nst;
                }
                if !has_next {
                    break;
                }
                if let Err(ist) = check_interrupts(eb) {
                    pg_pfree(dyn_buf);
                    return ist;
                }
                let before = section;
                if nfields > 0 {
                    let tstart = tok.start as i32;
                    for p in prev..tstart {
                        if section >= nfields {
                            break;
                        }
                        if *chunk.add(p as usize) == SIFT_FIELD_SEP {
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
                sift_rs_analyze_emit_word(SiftRsAnalyzeEmitWordArgs {
                    a,
                    word: tok.str,
                    wlen: c_int::from(tok.len),
                    section,
                    pos,
                    max_term_bytes: max_tb,
                    out_terms: batch.as_mut_ptr(),
                    out_cap: batch.len() as i32,
                    out_count: &mut nbatch,
                });
                for item in batch.iter().take(nbatch.max(0) as usize) {
                    let est = sift_bm25_host_term_emit_try(
                        emit,
                        out,
                        item.term,
                        item.len,
                        item.pos,
                        item.positioned,
                        eb,
                    );
                    if est != SiftStatus::Ok {
                        pg_pfree(dyn_buf);
                        return est;
                    }
                }
                pos = pos.wrapping_add(1);
                ntok = ntok.wrapping_add(1);
                prev = tok.end as i32;
            }
            if nfields > 0 {
                let before = section;
                for p in prev..cut {
                    if section >= nfields {
                        break;
                    }
                    if *chunk.add(p as usize) == SIFT_FIELD_SEP {
                        section += 1;
                    }
                }
                if section > before {
                    pending_gap = true;
                }
            }
            base += cut;
        }
        pg_pfree(dyn_buf);
        *dl_out = ntok.min(max_dl);
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftAnalyzeSourceArgs {
    pub a: *mut RsAnalyzer,
    pub len: c_int,
    pub read: SiftTextReadFn,
    pub arg: *mut c_void,
    pub buf: *mut u8,
    pub cap: c_int,
    pub emit: SiftTermEmitFn,
    pub out: *mut c_void,
}
pub unsafe fn sift_analyze_source(
    SiftAnalyzeSourceArgs {
        a,
        len,
        read,
        arg,
        buf,
        cap,
        emit,
        out,
    }: SiftAnalyzeSourceArgs,
) -> u32 {
    unsafe {
        let mut dl = 0u32;
        let mut eb = SiftErrBuf::default();
        let st = analyze_source_inner(AnalyzeSourceInnerArgs {
            a,
            len,
            read,
            arg,
            buf,
            cap,
            emit,
            out,
            dl_out: &mut dl,
            eb: &mut eb,
        });
        check_r3(st, &eb);
        dl
    }
}
