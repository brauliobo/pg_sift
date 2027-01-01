use crate::bm25::SiftSegEntry;
use crate::build::{ColRangesC, sift_r3_bld_publish_dir};
use core::ffi::{CStr, c_int};
pub use sift_f1_col::key_ranges::range_of_key;
pub(crate) fn sift_rs_colb_range_of_key(gr: &ColRangesC, key: i64) -> c_int {
    range_of_key(&gr.bounds, key) as i32
}
pub fn sift_rs_colb_publish(
    index: &sift_abi::HostRel,
    slice: &mut [SiftSegEntry],
    stamped: bool,
) -> Result<(), sift_host::SiftError> {
    if slice.is_empty() {
        return Ok(());
    }
    sift_host::sort::sort_unstable_by(slice, &mut |a, b| a.sb_lo.cmp(&b.sb_lo).then_with(|| a.seg_gen.cmp(&b.seg_gen)));
    sift_r3_bld_publish_dir(index, slice, stamped)
}
pub(crate) fn volatile_name(name: &CStr) -> bool {
    let lower = name.to_string_lossy().to_ascii_lowercase();
    const EXACT: &[&str] = &["version", "likes", "views", "hits", "counter", "count"];
    const SUFFIX: &[&str] = &[
        "updated_at",
        "updated_on",
        "modified_at",
        "modified_on",
        "touched_at",
        "synced_at",
        "checked_at",
        "_count",
        "_counter",
        "_version",
    ];
    EXACT.iter().any(|&e| lower == e) || SUFFIX.iter().any(|&s| lower.ends_with(s))
}
