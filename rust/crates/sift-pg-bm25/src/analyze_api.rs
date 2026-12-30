use crate::analyze::{
    RsAnalyzer, sift_analyzer_config_set, sift_analyzer_config_set_accent_fold, sift_analyzer_config_set_keyword,
    sift_analyzer_config_set_stemmer, sift_rs_analyze_fold, sift_rs_analyze_next, sift_rs_analyze_tokens,
    sift_rs_analyze_validate_fields, sift_rs_analyzer_config_set_synthetic, sift_rs_analyzer_create,
    sift_rs_analyzer_drop, sift_rs_analyzer_ts, sift_rs_field_dl, sift_rs_term_encode_field,
};
use crate::analyze_doc::{SiftRsAnalyzeDocArgs, sift_rs_analyze_doc, sift_rs_analyzer_expand_prefixes};
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_ANALYZER_KEYWORD, SIFT_STEM_NONE, SIFT_STEM_TS};
use crate::dispatch::{
    sift_bm25_host_check_encoding, sift_bm25_host_options_read, sift_bm25_host_ts_begin, sift_bm25_host_ts_open,
};
use crate::host::rs_register_drop;
use crate::query_api::{check_bm25, copy_c_field, is_utf8, max_term_bytes, read_bm25_limits, read_doc_analyze_limits};
use crate::{SiftAnalyzerConfig, SiftTermFreq, SiftToken, SiftTokenStream};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) unsafe fn analyzer_ts_begin_local(a: *mut RsAnalyzer) {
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
        let st = crate::guard::run_ffi(&mut eb, || sift_rs_analyze_validate_fields(names, max_fields_limit()));
        if st != SiftStatus::Ok {
            if st == SiftStatus::ErrInvalidParam && eb.msg.len() >= 24 && &eb.msg[..24] == b"invalid sift field names" {
                copy_c_field(&mut eb.hint, &mut eb.hint_len, "Use lowercase identifiers separated by commas.");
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
        let utf8 = crate::host::unwrap_or_raise(sift_bm25_host_check_encoding());
        let ts = if (*cfg).stemmer == SIFT_STEM_TS {
            crate::host::unwrap_or_raise(sift_bm25_host_ts_open((*cfg).tsconfig.as_ptr(), mcxt))
        } else {
            ptr::null_mut()
        };
        let a = sift_rs_analyzer_create(cfg, utf8, ts);
        rs_register_drop(mcxt, a.cast(), sift_rs_analyzer_drop);
        a
    }
}
pub unsafe extern "C" fn sift_field_dl(terms: *const SiftTermFreq, nterms: c_int, nfields: c_int, dl: *mut u16) {
    let lim = read_bm25_limits();
    unsafe { sift_rs_field_dl(opt_slice(terms, nterms.max(0) as usize), nterms, nfields, dl, lim.doc_length) };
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
        crate::guard::run_ffi(&mut eb, || sift_rs_analyze_tokens(a, text, len, &lim, out, &mut ntok))
    };
    check_bm25(st, &eb);
    ntok
}
pub unsafe extern "C" fn sift_analyze_next(a: *mut RsAnalyzer, ts: *mut SiftTokenStream, tok: *mut SiftToken) -> bool {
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
        let st = sift_rs_analyzer_expand_prefixes(a, in_terms, nterms, &lim, out, &mut nout, &mut eb);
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
        let st = crate::guard::run_ffi(&mut eb, || sift_rs_analyze_fold(a, s, len, &lim, out, &mut flen));
        check_bm25(st, &eb);
        flen
    }
}
