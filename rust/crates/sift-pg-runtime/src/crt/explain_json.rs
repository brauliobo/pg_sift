use super::copy_cstr;
use core::ffi::c_char;
use sift_maint::explain::{FormatExplainRefusalArgs, format_explain_refusal};
pub(crate) fn sift_rs_r3_explain_format_refusal(
    args: FormatExplainRefusalArgs<'_, '_, '_, '_, '_>,
    buf: &mut [c_char],
) {
    let line = format_explain_refusal(args);
    if !buf.is_empty() {
        copy_cstr(buf, &line);
    }
}
