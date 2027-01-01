use super::{copy_cstr, cstr_or_empty};
use core::ffi::c_char;
use sift_maint::explain::{FormatExplainRefusalArgs, format_explain_refusal};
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
