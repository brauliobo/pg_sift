use core::mem::MaybeUninit;
use sift_f2_part::rel_view::collect_exc_rows;
pub use sift_f2_part::rel_view::expand_keyp_mask;
#[cfg(feature = "host-pg")]
pub(crate) use sift_f2_part::rel_view::scatter_copy as scatter;

pub fn sift_f2rs_collect_exc_rows(isnull: &[bool], tags: &[u8], rows: &mut [MaybeUninit<u32>]) -> i32 {
    let found = collect_exc_rows(isnull, tags);
    let n = found.len().min(rows.len());
    rows[..n].write_copy_of_slice(&found[..n]);
    n as i32
}
