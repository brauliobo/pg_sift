use crate::analyze::RsAnalyzer;
use crate::consts::{SIFT_ANALYZER_KEYWORD, SIFT_STEM_NONE, SIFT_STEM_TS};
use crate::dispatch::sift_bm25_host_options_read;
use crate::host::{rs_register_drop, unwrap_or_raise};
use crate::query_api::{is_utf8, max_term_bytes, read_bm25_limits};
use crate::terms::SiftTermFreq;
use crate::{SiftAnalyzerConfig, SiftToken, c_str_bytes};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::analyze::{Token, parse_and_validate_fields_max, term_encode_field_lim};
use sift_host::pg_consts::ERRCODE_INVALID_PARAMETER_VALUE;
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::guard::{opt_slice, write_opt};

pub(crate) fn invalid_option(msg: impl Into<String>, hint: &str) -> SiftError {
    SiftError::host_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE, msg).with_hint(hint)
}

fn max_fields() -> usize {
    read_bm25_limits().fields.max(0) as usize
}

pub fn validate_fields(names: &[u8]) -> Result<(), SiftError> {
    let Err(error) = parse_and_validate_fields_max(&String::from_utf8_lossy(names), max_fields()) else {
        return Ok(());
    };
    Err(match error.kind() {
        SiftErrorKind::InvalidParam { msg } if msg.starts_with("invalid sift field names") => {
            invalid_option(msg, "Use lowercase identifiers separated by commas.")
        }
        _ => error,
    })
}

/// Checks the option `fields` of an index.
pub unsafe extern "C" fn sift_analyze_validate_fields(names: *const c_char) {
    // SAFETY: the caller passes the value of the option.
    unwrap_or_raise(validate_fields(unsafe { c_str_bytes(names) }));
}

/// The analyzer options of an index whose sections are `fields`, or those of the options.
///
/// # Safety
/// `options` must be the options of a text index.
pub(crate) unsafe fn config_of_options(
    options: *const c_void,
    fields: Option<&[u8]>,
) -> Result<SiftAnalyzerConfig, SiftError> {
    let (mut case_fold, mut accent_fold, mut accent_fold_set) = (false, false, false);
    let (mut prefix_len, mut kind) = (0, 0);
    let (mut stemmer, mut own_fields) = (ptr::null(), ptr::null());
    // SAFETY: the caller passes options, whose strings live as long as they do.
    let (stemmer, own_fields) = unsafe {
        sift_bm25_host_options_read(
            options,
            &mut case_fold,
            &mut accent_fold,
            &mut accent_fold_set,
            &mut prefix_len,
            &mut kind,
            &mut stemmer,
            &mut own_fields,
        );
        (c_str_bytes(stemmer), c_str_bytes(own_fields))
    };
    let mut config = SiftAnalyzerConfig::new(case_fold, accent_fold);
    config.set_stemmer(stemmer);
    if config.stemmer == SIFT_STEM_TS && !accent_fold_set {
        config.set_accent_fold(false);
    }
    config.set_prefix_len(prefix_len as u8);
    config.set_fields(fields.unwrap_or(own_fields), max_fields())?;
    if kind == SIFT_ANALYZER_KEYWORD {
        if config.stemmer != SIFT_STEM_NONE || config.prefix_len != 0 || config.nfields != 0 {
            return Err(invalid_option(
                "analyzer = keyword cannot be combined with stemmer, prefix_index or fields",
                "Use analyzer = 'text' for stemming, prefixes or weighted fields, or drop those options for exact keyword matching.",
            ));
        }
        config.set_keyword(true);
    }
    Ok(config)
}

/// The term of `word` in the section `field`, which counts from 1.
pub(crate) fn field_term(field: u8, word: &[u8]) -> Vec<u8> {
    term_encode_field_lim(field, word, is_utf8(), (max_term_bytes().max(1) as usize).min(SIFT_MAX_TERM_BYTES))
}

pub unsafe extern "C" fn sift_analyzer_config_from_options(
    options: *const sift_abi::handles::SiftOptions,
    config: *mut SiftAnalyzerConfig,
) {
    // SAFETY: the caller passes the options of an index and a place for the result.
    unsafe { config.write(unwrap_or_raise(config_of_options(options.cast(), None))) };
}

unsafe extern "C" fn drop_analyzer(analyzer: *mut c_void) {
    // SAFETY: the context calls this once, for the analyzer that `sift_analyzer_create` gave it.
    unsafe { sift_pg_base::guard::drop_raw_box(analyzer.cast::<RsAnalyzer>()) };
}

/// Moves an analyzer into `context`, for structs that C lays out.
///
/// # Safety
/// `context` must be a memory context. Can raise an error.
pub(crate) unsafe fn analyzer_in(analyzer: RsAnalyzer, context: *mut sift_abi::HostMemCtx) -> *mut RsAnalyzer {
    let analyzer = Box::into_raw(Box::new(analyzer));
    // SAFETY: the context owns the value from here on.
    unsafe { rs_register_drop(context, analyzer.cast(), drop_analyzer) };
    analyzer
}

pub unsafe extern "C" fn sift_analyzer_create(
    config: *const SiftAnalyzerConfig,
    context: *mut sift_abi::HostMemCtx,
) -> *mut RsAnalyzer {
    // SAFETY: the caller passes a configuration and a memory context.
    unsafe { analyzer_in(unwrap_or_raise(RsAnalyzer::open(*config)), context) }
}

pub unsafe extern "C" fn sift_analyzer_reset(analyzer: *mut RsAnalyzer) {
    // SAFETY: the caller passes its analyzer, and reads none of its terms any more.
    unsafe { (*analyzer).reset() };
}

pub unsafe extern "C" fn sift_analyzer_set_positions(analyzer: *mut RsAnalyzer, on: bool) {
    // SAFETY: the caller passes its analyzer.
    unsafe { (*analyzer).set_positions(on) };
}

pub unsafe extern "C" fn sift_analyze_doc(
    analyzer: *mut RsAnalyzer,
    text: *const c_char,
    length: c_int,
    out: *mut *mut SiftTermFreq<'_>,
    words: *mut u32,
) -> c_int {
    // SAFETY: the caller passes its analyzer, a text, and places for the results, which it reads before the next text.
    unsafe {
        let text = opt_slice(text.cast(), length.max(0) as usize);
        let Some(document) = unwrap_or_raise((*analyzer).document(text, None)) else {
            return -1;
        };
        write_opt(words, document.length);
        write_opt(out, document.terms.as_mut_ptr().cast());
        document.terms.len() as c_int
    }
}

/// Owns the tokens that C reads after [`sift_analyze_tokens`].
#[derive(Debug, Default)]
pub(crate) struct TokensForC {
    words: Vec<Token>,
    tokens: Vec<SiftToken>,
}

impl TokensForC {
    fn set(&mut self, words: Vec<Token>) -> &mut [SiftToken] {
        self.words = words;
        self.tokens.clear();
        self.tokens.extend(self.words.iter().map(|word| SiftToken {
            str: word.term.as_ptr().cast(),
            len: word.term.len() as u16,
            pos: word.pos,
            start: word.start as u32,
            end: word.end as u32,
        }));
        &mut self.tokens
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_tokens(
    analyzer: *mut RsAnalyzer,
    text: *const c_char,
    length: c_int,
    out: *mut *mut SiftToken,
) -> c_int {
    // SAFETY: as in `sift_analyze_doc`.
    unsafe {
        let analyzer = &mut *analyzer;
        let words = unwrap_or_raise(analyzer.tokens(opt_slice(text.cast(), length.max(0) as usize)));
        let tokens = analyzer.tokens_for_c.set(words);
        write_opt(out, tokens.as_mut_ptr());
        tokens.len() as c_int
    }
}
