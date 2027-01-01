use crate::analyze::RsAnalyzer;
use crate::c::sift_host_limit_get;
use crate::dispatch::{sift_bm25_host_is_utf8, sift_bm25_host_verify_mbstr_try};
use crate::host::{bm25_raise, pg_mcxt_current, pg_raise_err, rs_register_drop};
#[cfg(feature = "host-pg")]
use crate::query::sift_rs_query_weigh;
use crate::query::{sift_rs_query_analyze, sift_rs_query_deparse, sift_rs_query_parse, sift_rs_query_parse_any};
use crate::query_match::{
    RsDoc, sift_rs_doc_drop, sift_rs_doc_leaf_tf, sift_rs_doc_match, sift_rs_doc_recheck, sift_rs_doc_term_tf,
    sift_rs_query_match_doc,
};
use crate::{SiftBm25Limits, SiftQNode, SiftQuery};
use core::ffi::{CStr, c_char, c_int};
use core::fmt::Write as _;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_pg_base::guard::ErrorText;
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
pub(crate) fn check_r3(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { pg_raise_err(st, eb) };
    }
}
#[inline]
pub(crate) fn checked_call(call: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
    let mut err = SiftErrBuf::default();
    let status = call(&mut err);
    check_r3(status, &err);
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
        crate::host::unwrap_or_raise(sift_bm25_host_verify_mbstr_try(crate::guard::opt_slice(
            src.cast(),
            len.max(0) as usize,
        )));
        let bytes = crate::guard::opt_slice(src.cast(), len.max(0) as usize);
        let cx = pg_mcxt_current().as_ref().expect("current memory context");
        core::ptr::from_mut(crate::host::unwrap_or_raise(sift_rs_query_parse(cx, bytes, &lim, is_utf8())))
    }
}
pub fn sift_query_parse_any<'a>(sources: &[&[u8]]) -> &'a mut SiftQuery {
    let lim = read_bm25_limits();
    let mut total_bytes = 0i64;
    for &bytes in sources {
        let l = bytes.len() as c_int;
        total_bytes += i64::from(l);
        if total_bytes > lim.query_any_bytes {
            raise_query_array_too_long(total_bytes, lim.query_any_bytes);
        }
        if i64::from(l) > lim.query_bytes {
            raise_query_too_long(l, lim.query_bytes);
        }
        crate::host::unwrap_or_raise(sift_bm25_host_verify_mbstr_try(bytes));
        crate::host::unwrap_or_raise(crate::host::check_interrupts_err());
    }
    let cx = unsafe { pg_mcxt_current().as_ref() }.expect("current memory context");
    crate::host::unwrap_or_raise(sift_rs_query_parse_any(cx, sources, &lim, is_utf8()))
}
pub unsafe extern "C" fn sift_query_analyze(raw: *const SiftQuery, a: *mut RsAnalyzer) -> *mut SiftQuery {
    unsafe {
        let lim = read_bm25_limits();
        let mut q = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            let (Some(raw_q), Some(an)) = (raw.as_ref(), a.as_ref()) else {
                return Err(sift_host::SiftError::invalid("sift_query_analyze: null input"));
            };
            let cx = pg_mcxt_current().as_ref().expect("current memory context");
            q = core::ptr::from_mut(sift_rs_query_analyze(cx, raw_q, an, &lim)?);
            Ok(())
        });
        if st != SiftStatus::Ok {
            let [message, _, _] = eb.text_bytes();
            if st == SiftStatus::ErrSyntax && message.starts_with(b"sift query: unknown field ") {
                let hint = "Fields come from the fields option of the sift index; a literal colon is written \\:.";
                eb.set_hint(hint.as_bytes());
            }
            pg_raise_err(st, &eb);
        }
        q
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_query_weigh<'a>(raw: &'a mut SiftQuery, names: &[&[u8]], weights: &[f64]) -> &'a mut SiftQuery {
    let lim = read_bm25_limits();
    crate::host::unwrap_or_raise(sift_rs_query_weigh(raw, names, weights, &lim, is_utf8()));
    raw
}
pub unsafe extern "C" fn sift_query_deparse(q: *const SiftQuery) -> *mut c_char {
    unsafe {
        let Some(query) = q.as_ref() else {
            crate::host::raise_sift_err(sift_host::SiftError::invalid("sift_query_deparse: null query"));
        };
        let bytes = crate::host::unwrap_or_raise(sift_rs_query_deparse(query, is_utf8()));
        crate::host::unwrap_or_raise(crate::abi::host_pnstrdup(&bytes))
    }
}
pub fn sift_query_leaf_match(leaf: &SiftQNode, term: &[u8]) -> bool {
    crate::host::unwrap_or_raise(crate::query_match::leaf_match_inner(leaf, term, is_utf8()))
}
pub fn sift_doc_open<'a>(a: Option<&RsAnalyzer>, text: &[u8]) -> &'a mut RsDoc {
    let Some(an) = a else {
        crate::host::raise_sift_err(sift_host::SiftError::invalid("sift_doc_open: null analyzer"));
    };
    let doc = crate::host::unwrap_or_raise(crate::query_match::RsDoc::open(an, text));
    let d = Box::into_raw(Box::new(doc));
    unsafe {
        let cx = pg_mcxt_current();
        rs_register_drop(cx, d.cast(), sift_rs_doc_drop);
        crate::host::in_context(cx.as_ref().expect("current memory context"), d)
    }
}
pub(crate) fn sift_doc_term_tf(d: &mut RsDoc, term: &[u8]) -> c_int {
    sift_rs_doc_term_tf(d, term, max_term_bytes())
}
pub(crate) fn sift_doc_leaf_tf(d: &mut RsDoc, leaf: &SiftQNode) -> c_int {
    crate::host::unwrap_or_raise(unsafe { sift_rs_doc_leaf_tf(d, leaf, max_term_bytes()) })
}
pub(crate) fn sift_doc_match(d: &mut RsDoc, n: &SiftQNode) -> bool {
    crate::host::unwrap_or_raise(unsafe { sift_rs_doc_match(d, n, max_term_bytes()) })
}
pub(crate) fn sift_doc_recheck(q: &SiftQuery, d: &mut RsDoc) -> bool {
    crate::host::unwrap_or_raise(unsafe { sift_rs_doc_recheck(q, d, max_term_bytes()) })
}
pub unsafe extern "C" fn sift_query_match_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
) -> bool {
    unsafe {
        let lim = read_bm25_limits();
        let bytes = crate::guard::opt_slice(text.cast(), len.max(0) as usize);
        let (Some(query), Some(an)) = (q.as_ref(), a.as_ref()) else {
            crate::host::raise_sift_err(sift_host::SiftError::invalid("sift_query_match_doc: null argument"));
        };
        crate::host::unwrap_or_raise(sift_rs_query_match_doc(query, an, bytes, &lim))
    }
}
pub unsafe extern "C" fn sift_query_recheck_doc(
    q: *const SiftQuery,
    a: *mut RsAnalyzer,
    text: *const c_char,
    len: c_int,
) -> bool {
    unsafe {
        let bytes = crate::guard::opt_slice(text.cast(), len.max(0) as usize);
        let Some(query) = q.as_ref() else { return false };
        sift_doc_recheck(query, sift_doc_open(a.as_ref(), bytes))
    }
}
