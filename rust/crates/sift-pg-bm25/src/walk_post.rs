use core::ffi::c_int;
use sift_bm25::posting::postw_logic::CGroupScore;
use sift_bm25::posting::tf::{post_blob_len, post_bounds_span_plan, post_count_blkbound_rows, post_validate_inline};
/* ---- bm25/bridge/walk.c ---- */
/* ---- bm25/bridge/posting.c ---- */
pub unsafe fn sift_rs_post_blob_len(flags: u8, post_len: u64, pos_len: u64, out: &mut u64) -> bool {
    let Some(len) = post_blob_len(flags, post_len, pos_len) else {
        return false;
    };
    unsafe { sift_pg_base::guard::write_opt(out, len) };
    true
}
pub fn sift_rs_post_validate_inline(flags: u8, df: u32, inline_keys: &[u64]) -> bool {
    let keys = inline_keys;
    post_validate_inline(flags, df, keys)
}
pub fn sift_rs_post_count_blkbound(gs: &[CGroupScore]) -> u32 {
    let slice = gs;
    post_count_blkbound_rows(slice)
}
pub unsafe fn sift_rs_post_bounds_span_plan(has_blob: bool, df: u32, lo: u32, hi: u32, count_out: &mut usize) -> c_int {
    let (mode, cnt) = post_bounds_span_plan(has_blob, df, lo, hi);
    unsafe { sift_pg_base::guard::write_opt(count_out, cnt) };
    mode
}
