use super::{copy_cstr, cstr_or_empty};
pub(crate) use crate::crt::host::misc::{
    sift_r3_host_explain_is_text, sift_r3_host_explain_is_verbose, sift_r3_host_explain_prop_float,
    sift_r3_host_explain_prop_int, sift_r3_host_explain_prop_text,
};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::PgExplainState;
use sift_maint::explain::{
    EXPLAIN_XI_KEEP, EXPLAIN_XI_OPT, FormatExplainRefusalArgs, format_explain_item, format_explain_refusal,
};
pub use sift_pg_base::abi::engine::ExplainLine;
use sift_pg_base::cstr::cstring_lossy;
fn state(es: &PgExplainState) -> *mut PgExplainState {
    ptr::from_ref(es).cast_mut()
}
fn text_item(ln: &mut ExplainLine, num: &str, unit: Option<&CStr>, words: Option<&CStr>, flags: i32) {
    let unit = unit.map(|unit| unit.to_str().unwrap_or_default());
    let words = words.map(|words| words.to_str().unwrap_or_default());
    let item = format_explain_item(!ln.text.is_empty(), &mut ln.open, num, unit, words, flags);
    ln.text.push_str(&item);
}
pub fn sift_explain_int(
    es: &PgExplainState,
    ln: &mut ExplainLine,
    prop: &CStr,
    unit: Option<&CStr>,
    words: Option<&CStr>,
    v: i64,
    flags: i32,
) {
    // SAFETY: the state is that of the running EXPLAIN.
    let (is_text, is_verbose) =
        unsafe { (sift_r3_host_explain_is_text(state(es)), sift_r3_host_explain_is_verbose(state(es))) };
    if !is_text {
        if v != 0 || (flags & EXPLAIN_XI_OPT) == 0 {
            let unit = unit.map_or(ptr::null(), CStr::as_ptr);
            // SAFETY: as above, and the names end with a zero byte.
            unsafe { sift_r3_host_explain_prop_int(state(es), prop.as_ptr(), unit, v) };
        }
    } else if v != 0 || is_verbose || (flags & EXPLAIN_XI_KEEP) != 0 {
        text_item(ln, &format!("{v}"), unit, words, flags);
    }
}
pub fn sift_explain_pct(es: &PgExplainState, ln: &mut ExplainLine, prop: &CStr, words: &CStr, pct: f64, flags: i32) {
    // SAFETY: the state is that of the running EXPLAIN.
    if unsafe { sift_r3_host_explain_is_text(state(es)) } {
        text_item(ln, &format!("{pct:.1}%"), None, Some(words), flags);
    } else {
        // SAFETY: as above.
        unsafe { sift_r3_host_explain_prop_float(state(es), prop, c"%", pct, 1) };
    }
}
pub fn sift_explain_end(es: &PgExplainState, mut ln: ExplainLine) {
    if ln.open {
        ln.text.push(')');
    }
    if !ln.text.is_empty() {
        let text = cstring_lossy(ln.text);
        // SAFETY: the state is that of the running EXPLAIN, and both texts end with a zero byte.
        unsafe { sift_r3_host_explain_prop_text(state(es), ln.label.as_ptr(), text.as_ptr()) };
    }
}

pub(crate) unsafe fn sift_rs_r3_explain_format_refusal(
    has_oid: bool,
    candidate: *const c_char,
    candidate_name: *const c_char,
    candidate_am: *const c_char,
    cube_ordinal: i32,
    coverage: f64,
    linked_ratio: f64,
    scan_cost: f64,
    slug: *const c_char,
    reason: *const c_char,
    out: &'_ mut [c_char],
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
