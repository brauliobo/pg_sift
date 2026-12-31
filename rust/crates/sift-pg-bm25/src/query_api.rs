use crate::analyze::RsAnalyzer;
use crate::c::sift_host_limit_get;
use crate::dispatch::{sift_bm25_host_is_utf8, sift_bm25_host_verify_mbstr_try};
use crate::host::{bm25_raise, pg_mcxt_current, pg_raise_err, rs_register_drop};
#[cfg(feature = "host-pg")]
use crate::query::sift_rs_query_weigh;
use crate::query::{sift_rs_query_analyze, sift_rs_query_deparse, sift_rs_query_parse, sift_rs_query_parse_any};
use crate::query_match::{
    RsDoc, sift_rs_doc_drop, sift_rs_doc_leaf_tf, sift_rs_doc_match, sift_rs_doc_open, sift_rs_doc_recheck,
    sift_rs_doc_term_tf, sift_rs_query_leaf_match, sift_rs_query_match_doc,
};
use crate::{SiftBm25Limits, SiftQNode, SiftQuery};
use core::ffi::{CStr, c_char, c_int};
use core::fmt::Write as _;
use core::ptr;
use sift_abi::{SIFT_RS_ERR_HINT_CAP, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
fn host_limit(name: &CStr, default: i64) -> i64 {
    // SAFETY: the function reads the name.
    unsafe { sift_host_limit_get(name.as_ptr(), default) }
}
pub(crate) fn read_bm25_limits() -> SiftBm25Limits {
    let d = SiftBm25Limits::default();
    SiftBm25Limits {
        fields: host_limit(c"fields", i64::from(d.fields)) as i32,
        query_bytes: host_limit(c"query_bytes", d.query_bytes),
        query_any_bytes: host_limit(c"query_any_bytes", d.query_any_bytes),
        query_leaves: host_limit(c"query_leaves", i64::from(d.query_leaves)) as i32,
        query_depth: host_limit(c"query_depth", i64::from(d.query_depth)) as i32,
        phrase_terms: host_limit(c"phrase_terms", i64::from(d.phrase_terms)) as i32,
        regex_bytes: host_limit(c"regex_bytes", i64::from(d.regex_bytes)) as i32,
        boost: host_limit(c"boost", d.boost as i64) as f64,
        ..read_doc_analyze_limits()
    }
}
pub(crate) fn read_doc_analyze_limits() -> SiftBm25Limits {
    let d = SiftBm25Limits::default();
    SiftBm25Limits {
        fold_bytes: max_fold_bytes() as i32,
        doc_terms: host_limit(c"doc_terms", i64::from(d.doc_terms)) as i32,
        doc_length: max_doc_length(),
        term_tf: host_limit(c"term_tf", i64::from(d.term_tf)) as u32,
        term_bytes: max_term_bytes(),
        ..d
    }
}
pub(crate) fn max_fold_bytes() -> usize {
    host_limit(c"fold_bytes", i64::from(SiftBm25Limits::default().fold_bytes)).max(0) as usize
}
pub(crate) fn max_doc_length() -> u32 {
    host_limit(c"doc_length", i64::from(SiftBm25Limits::default().doc_length)) as u32
}
pub(crate) fn max_term_bytes() -> c_int {
    host_limit(c"term_bytes", SIFT_MAX_TERM_BYTES as i64) as i32
}
#[inline]
pub(crate) fn is_utf8() -> bool {
    sift_bm25_host_is_utf8()
}
#[inline]
pub(crate) fn check_bm25(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { bm25_raise(st, eb) };
    }
}
#[inline]
pub(crate) fn check_r3(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { pg_raise_err(st, eb) };
    }
}
#[inline]
fn bm25_call(call: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
    let mut err = SiftErrBuf::default();
    check_bm25(call(&mut err), &err);
}
#[inline]
pub(crate) fn checked_call(call: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
    let mut err = SiftErrBuf::default();
    let status = call(&mut err);
    check_r3(status, &err);
}
#[inline]
pub(crate) fn checked_result(call: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    crate::host::unwrap_or_raise(call());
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
    let mut eb = SiftErrBuf::default();
    eb.set(SiftStatus::ErrLimit, msg, detail, hint);
    eb
}
fn raise_query_too_long(len: c_int, max_bytes: i64) -> ! {
    let mut detail_buf = [0u8; 160];
    let detail_len = {
        let mut f = QueryStackFmt { buf: &mut detail_buf, pos: 0 };
        let _ = write!(f, "The query has {} bytes, the maximum is {}.", len, max_bytes as i32);
        f.pos
    };
    let detail = core::str::from_utf8(&detail_buf[..detail_len]).unwrap_or("");
    let eb = format_limit_err("sift query is too long", detail, "");
    unsafe { bm25_raise(SiftStatus::ErrLimit, &eb) };
}
fn raise_query_array_too_long(total_bytes: i64, max_bytes: i64) -> ! {
    let mut detail_buf = [0u8; 160];
    let detail_len = {
        let mut f = QueryStackFmt { buf: &mut detail_buf, pos: 0 };
        let _ = write!(f, "The queries have {} bytes, the maximum is {}.", total_bytes, max_bytes);
        f.pos
    };
    let detail = core::str::from_utf8(&detail_buf[..detail_len]).unwrap_or("");
    let eb = format_limit_err("sift query array is too long", detail, "Search fewer terms or split the query.");
    unsafe { bm25_raise(SiftStatus::ErrLimit, &eb) };
}
pub unsafe extern "C" fn sift_query_parse(src: *const c_char, len: c_int) -> *mut SiftQuery {
    unsafe {
        let lim = read_bm25_limits();
        if i64::from(len) > lim.query_bytes {
            raise_query_too_long(len, lim.query_bytes);
        }
        crate::host::unwrap_or_raise(sift_bm25_host_verify_mbstr_try(src, len));
        let mut q = ptr::null_mut();
        bm25_call(|eb| crate::guard::run_ffi(eb, || sift_rs_query_parse(src, len, &lim, is_utf8(), &mut q)));
        q
    }
}
pub unsafe fn sift_query_parse_any(srcs: *const *const c_char, lens: *const c_int, n: c_int) -> *mut SiftQuery {
    unsafe {
        let lim = read_bm25_limits();
        let mut total_bytes = 0i64;
        let count = n.max(0) as usize;
        let sources = crate::guard::opt_slice(srcs, count);
        let lengths = crate::guard::opt_slice(lens, count);
        for (&s, &l) in sources.iter().zip(lengths) {
            total_bytes += i64::from(l);
            if total_bytes > lim.query_any_bytes {
                raise_query_array_too_long(total_bytes, lim.query_any_bytes);
            }
            if i64::from(l) > lim.query_bytes {
                raise_query_too_long(l, lim.query_bytes);
            }
            crate::host::unwrap_or_raise(sift_bm25_host_verify_mbstr_try(s, l));
            crate::host::unwrap_or_raise(crate::host::check_interrupts_err());
        }
        let mut q = ptr::null_mut();
        bm25_call(|eb| crate::guard::run_ffi(eb, || sift_rs_query_parse_any(srcs, lens, n, &lim, is_utf8(), &mut q)));
        q
    }
}
pub unsafe extern "C" fn sift_query_analyze(raw: *const SiftQuery, a: *mut RsAnalyzer) -> *mut SiftQuery {
    unsafe {
        let lim = read_bm25_limits();
        let mut q = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || sift_rs_query_analyze(raw, a, &lim, &mut q));
        if st != SiftStatus::Ok {
            if st == SiftStatus::ErrSyntax && eb.msg.starts_with(b"sift query: unknown field ") {
                let hint = "Fields come from the fields option of the sift index; a literal colon is written \\:.";
                debug_assert!(eb.hint.len() == SIFT_RS_ERR_HINT_CAP);
                copy_c_field(&mut eb.hint, &mut eb.hint_len, hint);
            }
            bm25_raise(st, &eb);
        }
        q
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_query_weigh(
    raw: *mut SiftQuery,
    nf: c_int,
    names: *const *const c_char,
    weights: *const f64,
) -> *mut SiftQuery {
    let lim = read_bm25_limits();
    bm25_call(|eb| unsafe { sift_rs_query_weigh(raw, nf, names, weights, &lim, is_utf8(), eb) });
    raw
}
pub unsafe extern "C" fn sift_query_deparse(q: *const SiftQuery) -> *mut c_char {
    unsafe {
        let mut out = ptr::null_mut();
        bm25_call(|eb| crate::guard::run_ffi(eb, || sift_rs_query_deparse(q, is_utf8(), &mut out)));
        out
    }
}
pub unsafe extern "C" fn sift_query_leaf_match(leaf: *const SiftQNode, term: *const c_char, len: c_int) -> bool {
    let mut matched = false;
    bm25_call(|eb| unsafe { sift_rs_query_leaf_match(leaf, term, len, is_utf8(), &mut matched, eb) });
    matched
}
pub unsafe fn sift_doc_open(a: *mut RsAnalyzer, text: *const c_char, len: c_int) -> *mut RsDoc {
    unsafe {
        let mut d = ptr::null_mut();
        bm25_call(|eb| crate::guard::run_ffi(eb, || sift_rs_doc_open(a, text, len, &mut d)));
        rs_register_drop(pg_mcxt_current(), d.cast(), sift_rs_doc_drop);
        d
    }
}
pub(crate) unsafe fn sift_doc_term_tf(d: *mut RsDoc, term: *const c_char, len: c_int) -> c_int {
    unsafe { sift_rs_doc_term_tf(d, term, len, max_term_bytes()) }
}
pub(crate) unsafe fn sift_doc_leaf_tf(d: *mut RsDoc, leaf: *const SiftQNode) -> c_int {
    let mut tf = 0;
    bm25_call(|eb| unsafe { sift_rs_doc_leaf_tf(d, leaf, max_term_bytes(), &mut tf, eb) });
    tf
}
pub(crate) unsafe fn sift_doc_match(d: *mut RsDoc, n: *const SiftQNode) -> bool {
    let mut matched = false;
    bm25_call(|eb| unsafe { sift_rs_doc_match(d, n, max_term_bytes(), &mut matched, eb) });
    matched
}
pub(crate) unsafe fn sift_doc_recheck(q: *const SiftQuery, d: *mut RsDoc) -> bool {
    let mut matched = false;
    bm25_call(|eb| unsafe { sift_rs_doc_recheck(q, d, max_term_bytes(), &mut matched, eb) });
    matched
}
pub unsafe extern "C" fn sift_query_match_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
) -> bool {
    unsafe {
        let lim = read_bm25_limits();
        let mut matched = false;
        bm25_call(|eb| crate::guard::run_ffi(eb, || sift_rs_query_match_doc(q, a, text, len, &lim, &mut matched)));
        matched
    }
}
pub unsafe extern "C" fn sift_query_recheck_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
) -> bool {
    unsafe { sift_doc_recheck(q, sift_doc_open(a, text, len)) }
}
