//! Direct C-ABI entrypoints for SiftQL parsing, analysis, weighing, deparsing,
//! and document matching (replaces `src/bm25/bridge/query.c`).

use core::ffi::{c_char, c_int, c_void};
use core::fmt::Write as _;
use core::ptr;

use sift_abi::{SIFT_RS_ERR_HINT_CAP, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;

use crate::analyze::RsAnalyzer;
use crate::c_host::sift_host_limit_get;
use crate::host::{bm25_raise, check_interrupts, pg_mcxt_current, pg_raise_err, rs_register_drop};
#[cfg(feature = "host-pg")]
use crate::query::sift_rs_query_weigh;
use crate::query::{
    sift_rs_query_analyze, sift_rs_query_deparse, sift_rs_query_parse, sift_rs_query_parse_any,
};
use crate::query_match::{
    RsDoc, sift_rs_doc_drop, sift_rs_doc_leaf_tf, sift_rs_doc_match, sift_rs_doc_open,
    sift_rs_doc_recheck, sift_rs_doc_term_tf, sift_rs_query_leaf_dead_prefix,
    sift_rs_query_leaf_match, sift_rs_query_match_doc,
};
use crate::{SiftBm25Limits, SiftQNode, SiftQuery};

use crate::host_ops::{
    sift_bm25_host_analyzer_ts_begin, sift_bm25_host_is_utf8, sift_bm25_host_verify_mbstr_try,
};

pub(crate) fn read_bm25_limits() -> SiftBm25Limits {
    let d = SiftBm25Limits::default();
    // SAFETY: `sift_host_limit_get` is an infallible static lookup.
    unsafe {
        SiftBm25Limits {
            fields: sift_host_limit_get(c"fields".as_ptr(), i64::from(d.fields)) as i32,
            fold_bytes: sift_host_limit_get(c"fold_bytes".as_ptr(), i64::from(d.fold_bytes)) as i32,
            doc_terms: sift_host_limit_get(c"doc_terms".as_ptr(), i64::from(d.doc_terms)) as i32,
            doc_length: sift_host_limit_get(c"doc_length".as_ptr(), i64::from(d.doc_length)) as u32,
            term_tf: sift_host_limit_get(c"term_tf".as_ptr(), i64::from(d.term_tf)) as u32,
            term_bytes: sift_host_limit_get(c"term_bytes".as_ptr(), i64::from(d.term_bytes)) as i32,
            query_bytes: sift_host_limit_get(c"query_bytes".as_ptr(), d.query_bytes),
            query_any_bytes: sift_host_limit_get(c"query_any_bytes".as_ptr(), d.query_any_bytes),
            query_leaves: sift_host_limit_get(c"query_leaves".as_ptr(), i64::from(d.query_leaves))
                as i32,
            query_depth: sift_host_limit_get(c"query_depth".as_ptr(), i64::from(d.query_depth))
                as i32,
            phrase_terms: sift_host_limit_get(c"phrase_terms".as_ptr(), i64::from(d.phrase_terms))
                as i32,
            regex_bytes: sift_host_limit_get(c"regex_bytes".as_ptr(), i64::from(d.regex_bytes))
                as i32,
            boost: sift_host_limit_get(c"boost".as_ptr(), d.boost as i64) as f64,
        }
    }
}

#[inline]
pub(crate) fn max_term_bytes() -> c_int {
    // SAFETY: `sift_host_limit_get` is an infallible static lookup.
    unsafe { sift_host_limit_get(c"term_bytes".as_ptr(), SIFT_MAX_TERM_BYTES as i64) as c_int }
}

#[inline]
pub(crate) fn is_utf8() -> bool {
    // SAFETY: pure database encoding query.
    unsafe { sift_bm25_host_is_utf8() }
}

#[inline]
pub(crate) unsafe fn check_bm25(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals; `bm25_raise` diverges.
        unsafe { bm25_raise(st, eb) };
    }
}

#[inline]
pub(crate) unsafe fn check_r3(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals; `pg_raise_err` diverges.
        unsafe { pg_raise_err(st, eb) };
    }
}

#[inline]
pub(crate) unsafe fn checked_call(call: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
    let mut err = SiftErrBuf::zeroed();
    let status = call(&mut err);
    // SAFETY: the closure has been consumed and callers hold no live Drop values.
    unsafe { check_r3(status, &err) };
}

#[inline]
pub(crate) unsafe fn checked_result(call: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    // SAFETY: checked_call provides the buffer and raises only after run_ffi returns.
    unsafe { checked_call(|err| sift_pg_base::guard::run_ffi(err, call)) }
}

pub(crate) fn copy_c_field(dst: &mut [u8], len_out: &mut u32, s: &str) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
    *len_out = n as u32;
}

struct QueryStackFmt<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl core::fmt::Write for QueryStackFmt<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.pos);
        let take = bytes.len().min(avail);
        self.buf[self.pos..self.pos + take].copy_from_slice(&bytes[..take]);
        self.pos += take;
        Ok(())
    }
}

fn format_limit_err(msg: &str, detail: &str, hint: &str) -> SiftErrBuf {
    let mut eb = SiftErrBuf::zeroed();
    eb.status = SiftStatus::ErrLimit as u32;
    copy_c_field(&mut eb.msg, &mut eb.msg_len, msg);
    copy_c_field(&mut eb.detail, &mut eb.detail_len, detail);
    if !hint.is_empty() {
        copy_c_field(&mut eb.hint, &mut eb.hint_len, hint);
    }
    eb
}

unsafe fn raise_query_too_long(len: c_int, max_bytes: i64) -> ! {
    let mut detail_buf = [0u8; 160];
    let detail_len = {
        let mut f = QueryStackFmt {
            buf: &mut detail_buf,
            pos: 0,
        };
        let _ = write!(
            f,
            "The query has {} bytes, the maximum is {}.",
            len, max_bytes as c_int
        );
        f.pos
    };
    let detail = core::str::from_utf8(&detail_buf[..detail_len]).unwrap_or("");
    let eb = format_limit_err("sift query is too long", detail, "");
    // SAFETY: zero live `Drop` locals; `bm25_raise` diverges.
    unsafe { bm25_raise(SiftStatus::ErrLimit, &eb) };
}

unsafe fn raise_query_array_too_long(total_bytes: i64, max_bytes: i64) -> ! {
    let mut detail_buf = [0u8; 160];
    let detail_len = {
        let mut f = QueryStackFmt {
            buf: &mut detail_buf,
            pos: 0,
        };
        let _ = write!(
            f,
            "The queries have {} bytes, the maximum is {}.",
            total_bytes, max_bytes
        );
        f.pos
    };
    let detail = core::str::from_utf8(&detail_buf[..detail_len]).unwrap_or("");
    let eb = format_limit_err(
        "sift query array is too long",
        detail,
        "Search fewer terms or split the query.",
    );
    // SAFETY: zero live `Drop` locals; `bm25_raise` diverges.
    unsafe { bm25_raise(SiftStatus::ErrLimit, &eb) };
}

/// Parses a SiftQL query (`sift_query_parse`).
///
/// # Safety
/// `src` must hold `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_parse(src: *const c_char, len: c_int) -> *mut SiftQuery {
    let lim = read_bm25_limits();
    if i64::from(len) > lim.query_bytes {
        // SAFETY: zero live `Drop` locals.
        unsafe { raise_query_too_long(len, lim.query_bytes) };
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: verifies multibyte string encoding inside `BM25_TRY_RET`.
    let vst = unsafe { sift_bm25_host_verify_mbstr_try(src, len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(vst, &eb) };

    let mut q: *mut SiftQuery = ptr::null_mut();
    eb = SiftErrBuf::zeroed();
    // SAFETY: caller guarantees valid `src[..len]`.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_query_parse(src, len, &lim, is_utf8(), &mut q)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    q
}

/// Parses the OR of `n` SiftQL queries (`sift_query_parse_any`).
///
/// # Safety
/// `srcs[..n]` and `lens[..n]` must be valid.
pub unsafe fn sift_query_parse_any(
    srcs: *const *const c_char,
    lens: *const c_int,
    n: c_int,
) -> *mut SiftQuery {
    let lim = read_bm25_limits();
    let mut total_bytes = 0i64;
    let mut eb = SiftErrBuf::zeroed();

    for i in 0..n.max(0) as usize {
        // SAFETY: `srcs` and `lens` hold `n` valid entries per caller contract.
        let (s, l) = unsafe { (*srcs.add(i), *lens.add(i)) };
        total_bytes += i64::from(l);
        if total_bytes > lim.query_any_bytes {
            // SAFETY: zero live `Drop` locals.
            unsafe { raise_query_array_too_long(total_bytes, lim.query_any_bytes) };
        }
        if i64::from(l) > lim.query_bytes {
            // SAFETY: zero live `Drop` locals.
            unsafe { raise_query_too_long(l, lim.query_bytes) };
        }
        // SAFETY: verifies multibyte string inside `BM25_TRY_RET`.
        let vst = unsafe { sift_bm25_host_verify_mbstr_try(s, l, &mut eb) };
        // SAFETY: zero live `Drop` locals.
        unsafe { check_r3(vst, &eb) };
        if let Err(ist) = check_interrupts(&mut eb) {
            // SAFETY: zero live `Drop` locals.
            unsafe { check_r3(ist, &eb) };
        }
    }

    let mut q: *mut SiftQuery = ptr::null_mut();
    eb = SiftErrBuf::zeroed();
    // SAFETY: caller guarantees valid arrays.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_query_parse_any(srcs, lens, n, &lim, is_utf8(), &mut q)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    q
}

/// Analyzes and normalizes a raw `SiftQuery` (`sift_query_analyze`).
///
/// # Safety
/// `raw` and `a` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_analyze(
    raw: *const SiftQuery,
    a: *mut RsAnalyzer,
) -> *mut SiftQuery {
    let lim = read_bm25_limits();
    let mut q: *mut SiftQuery = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: prepares host snowball/ts stemmer before entering Rust.
    unsafe { sift_bm25_host_analyzer_ts_begin(a.cast::<c_void>()) };
    // SAFETY: `raw` and `a` are valid.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || sift_rs_query_analyze(raw, a, &lim, &mut q))
    };
    if st != SiftStatus::Ok {
        const PREFIX: &[u8] = b"sift query: unknown field ";
        if st == SiftStatus::ErrSyntax && (eb.msg_len as usize) >= PREFIX.len() {
            let mut matches = true;
            for (i, &b) in PREFIX.iter().enumerate() {
                if eb.msg[i] != b {
                    matches = false;
                    break;
                }
            }
            if matches {
                let hint = "Fields come from the fields option of the sift index; a literal colon is written \\:.";
                let cap = SIFT_RS_ERR_HINT_CAP;
                debug_assert!(eb.hint.len() == cap);
                copy_c_field(&mut eb.hint, &mut eb.hint_len, hint);
            }
        }
        // SAFETY: zero live `Drop` locals.
        unsafe { bm25_raise(st, &eb) };
    }
    q
}

/// Applies per-field weights in place (`sift_query_weigh`).
///
/// # Safety
/// `raw`, `names[..nf]`, and `weights[..nf]` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe extern "C" fn sift_query_weigh(
    raw: *mut SiftQuery,
    nf: c_int,
    names: *const *const c_char,
    weights: *const f64,
) -> *mut SiftQuery {
    let lim = read_bm25_limits();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_query_weigh(raw, nf, names, weights, &lim, is_utf8(), &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    raw
}

/// Deparses `q` to a `CurrentMemoryContext`-allocated string (`sift_query_deparse`).
///
/// # Safety
/// `q` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_deparse(q: *const SiftQuery) -> *mut c_char {
    let mut out: *mut c_char = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `q` is valid.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || sift_rs_query_deparse(q, is_utf8(), &mut out))
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    out
}

/// Tests whether an analyzed leaf matches `term[..len]` (`sift_query_leaf_match`).
///
/// # Safety
/// `leaf` and `term[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_leaf_match(
    leaf: *const SiftQNode,
    term: *const c_char,
    len: c_int,
) -> bool {
    let mut matched = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_query_leaf_match(leaf, term, len, is_utf8(), &mut matched, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    matched
}

/// Computes shortest dead prefix length (`sift_query_leaf_dead_prefix`).
///
/// # Safety
/// `leaf` and `term[..len]` must be valid.
pub(crate) unsafe fn sift_query_leaf_dead_prefix(
    leaf: *const SiftQNode,
    term: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_query_leaf_dead_prefix(leaf, term, len, is_utf8()) }
}

/// Opens an analyzed document in `CurrentMemoryContext` (`sift_doc_open`).
///
/// # Safety
/// `a` and `text[..len]` must be valid.
pub unsafe fn sift_doc_open(a: *mut RsAnalyzer, text: *const c_char, len: c_int) -> *mut RsDoc {
    let lim = read_bm25_limits();
    let mut d: *mut RsDoc = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: prepares host snowball/ts stemmer before entering Rust.
    unsafe { sift_bm25_host_analyzer_ts_begin(a.cast::<c_void>()) };
    // SAFETY: caller provides valid pointers.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || sift_rs_doc_open(a, text, len, &lim, &mut d))
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    // SAFETY: registers `sift_rs_doc_drop` on `CurrentMemoryContext`.
    unsafe { rs_register_drop(pg_mcxt_current(), d.cast::<c_void>(), sift_rs_doc_drop) };
    d
}

/// Returns term frequency in `d` (`sift_doc_term_tf`).
///
/// # Safety
/// `d` and `term[..len]` must be valid.
pub(crate) unsafe extern "C" fn sift_doc_term_tf(
    d: *mut RsDoc,
    term: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_doc_term_tf(d, term, len, max_term_bytes()) }
}

/// Returns leaf max term frequency in `d` (`sift_doc_leaf_tf`).
///
/// # Safety
/// `d` and `leaf` must be valid.
pub(crate) unsafe extern "C" fn sift_doc_leaf_tf(d: *mut RsDoc, leaf: *const SiftQNode) -> c_int {
    let mut tf = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_doc_leaf_tf(d, leaf, max_term_bytes(), &mut tf, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    tf
}

/// Evaluates `n` against `d` (`sift_doc_match`).
///
/// # Safety
/// `d` and `n` must be valid.
pub(crate) unsafe extern "C" fn sift_doc_match(d: *mut RsDoc, n: *const SiftQNode) -> bool {
    let mut matched = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_doc_match(d, n, max_term_bytes(), &mut matched, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    matched
}

/// Rechecks relaxed parts of `q` against `d` (`sift_doc_recheck`).
///
/// # Safety
/// `q` and `d` must be valid.
pub(crate) unsafe extern "C" fn sift_doc_recheck(q: *const SiftQuery, d: *mut RsDoc) -> bool {
    let mut matched = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_doc_recheck(q, d, max_term_bytes(), &mut matched, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    matched
}

/// Evaluates `q` directly against raw `text[..len]` (`sift_query_match_doc`).
///
/// # Safety
/// `q`, `a`, and `text[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_match_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
) -> bool {
    let lim = read_bm25_limits();
    let mut matched = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: prepares host snowball/ts stemmer before entering Rust.
    unsafe { sift_bm25_host_analyzer_ts_begin(a.cast::<c_void>()) };
    // SAFETY: caller provides valid pointers.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_query_match_doc(q, a, text, len, &lim, &mut matched)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_bm25(st, &eb) };
    matched
}

/// Opens `text[..len]` and rechecks `q` (`sift_query_recheck_doc`).
///
/// # Safety
/// `q`, `a`, and `text[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_recheck_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
) -> bool {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_doc_recheck(q, sift_doc_open(a, text, len)) }
}
