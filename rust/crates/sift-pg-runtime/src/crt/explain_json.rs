use super::{copy_cstr, cstr_or_empty};
pub(crate) use crate::crt::host::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::crt::host::misc::{
    sift_r3_host_explain_append, sift_r3_host_explain_init_buf, sift_r3_host_explain_is_text,
    sift_r3_host_explain_is_verbose, sift_r3_host_explain_prop_float,
    sift_r3_host_explain_prop_int, sift_r3_host_explain_prop_text,
};
use core::ffi::{c_char, c_void};
pub use sift_abi::ffi::CStringInfoData;
use sift_maint::explain::{
    EXPLAIN_XI_KEEP, EXPLAIN_XI_OPT, FormatExplainRefusalArgs, format_explain_item,
    format_explain_refusal,
};
pub use sift_pg_base::abi::engine::CExplainLine;
fn append_str(buf: *mut CStringInfoData, s: &str) {
    if !s.is_empty() {
        unsafe { sift_r3_host_explain_append(buf, s.as_ptr().cast::<c_char>(), s.len()) };
    }
}
fn text_item(
    ln: &mut CExplainLine,
    num: &str,
    unit: *const c_char,
    words: *const c_char,
    flags: i32,
) {
    let (u, w) = unsafe {
        (
            (!unit.is_null()).then(|| cstr_or_empty(unit)),
            (!words.is_null()).then(|| cstr_or_empty(words)),
        )
    };
    let frag = format_explain_item(ln.buf.len > 0, &mut ln.open, num, u, w, flags);
    append_str(&raw mut ln.buf, &frag);
}
pub unsafe fn sift_explain_begin(
    ln: *mut CExplainLine,
    es: *mut sift_abi::PgExplainState,
    label: *const c_char,
) {
    unsafe {
        (*ln).es = es;
        (*ln).label = label;
        (*ln).open = false;
        sift_r3_host_explain_init_buf(&raw mut (*ln).buf);
    }
}
pub unsafe fn sift_explain_int(
    ln_ptr: *mut CExplainLine,
    prop: *const c_char,
    unit: *const c_char,
    words: *const c_char,
    v: i64,
    flags: i32,
) {
    unsafe {
        let (ln, is_text, is_verbose) = {
            let ln = &mut *ln_ptr;
            let is_text = sift_r3_host_explain_is_text(ln.es);
            let is_verbose = sift_r3_host_explain_is_verbose(ln.es);
            (ln, is_text, is_verbose)
        };
        if !is_text {
            if v != 0 || (flags & EXPLAIN_XI_OPT) == 0 {
                sift_r3_host_explain_prop_int(ln.es, prop, unit, v);
            }
        } else if v != 0 || is_verbose || (flags & EXPLAIN_XI_KEEP) != 0 {
            let num = format!("{v}");
            text_item(ln, &num, unit, words, flags);
        }
    }
}
pub unsafe fn sift_explain_pct(
    ln_ptr: &mut CExplainLine,
    prop: *const c_char,
    words: *const c_char,
    pct: f64,
    flags: i32,
) {
    unsafe {
        let (ln, is_text) = {
            let ln = &mut *ln_ptr;
            let is_text = sift_r3_host_explain_is_text(ln.es);
            (ln, is_text)
        };
        if !is_text {
            sift_r3_host_explain_prop_float(ln.es, prop, c"%".as_ptr(), pct, 1);
        } else {
            let num = format!("{pct:.1}%");
            text_item(ln, &num, core::ptr::null(), words, flags);
        }
    }
}
pub unsafe fn sift_explain_end(ln_ptr: *mut CExplainLine) {
    unsafe {
        let ln = &mut *ln_ptr;
        if ln.open {
            append_str(&raw mut ln.buf, ")");
        }
        if ln.buf.len > 0 {
            sift_r3_host_explain_prop_text(ln.es, ln.label, ln.buf.data);
        }
        sift_r3_host_pfree(ln.buf.data.cast::<c_void>());
    }
}
pub(crate) struct SiftRsR3ExplainFormatRefusalArgs<'a0> {
    pub(crate) has_oid: bool,
    pub(crate) candidate: *const c_char,
    pub(crate) candidate_name: *const c_char,
    pub(crate) candidate_am: *const c_char,
    pub(crate) cube_ordinal: i32,
    pub(crate) coverage: f64,
    pub(crate) linked_ratio: f64,
    pub(crate) scan_cost: f64,
    pub(crate) slug: *const c_char,
    pub(crate) reason: *const c_char,
    pub(crate) out: &'a0 mut [c_char],
}
pub(crate) unsafe fn sift_rs_r3_explain_format_refusal(
    SiftRsR3ExplainFormatRefusalArgs {
        has_oid,
        candidate,
        candidate_name,
        candidate_am,
        cube_ordinal,
        coverage,
        linked_ratio,
        scan_cost,
        slug,
        reason,
        out,
    }: SiftRsR3ExplainFormatRefusalArgs<'_>,
) {
    let (cand, cname, cam, slug_s, reason_s, slice) = unsafe {
        (
            cstr_or_empty(candidate),
            (!candidate_name.is_null()).then(|| cstr_or_empty(candidate_name)),
            (!candidate_am.is_null()).then(|| cstr_or_empty(candidate_am)),
            cstr_or_empty(slug),
            cstr_or_empty(reason),
            out,
        )
    };
    let line = format_explain_refusal(FormatExplainRefusalArgs {
        has_oid,
        cand,
        candidate_name: cname,
        candidate_am: cam,
        cube_ordinal,
        coverage,
        linked_ratio,
        scan_cost,
        slug: slug_s,
        reason: reason_s,
    });
    if !slice.is_empty() {
        copy_cstr(slice, &line);
    }
}
