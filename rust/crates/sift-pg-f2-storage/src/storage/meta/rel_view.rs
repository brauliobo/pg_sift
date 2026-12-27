use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use sift_f2_part::rel_view::{collect_exc_rows, expand_keyp_mask};
pub unsafe fn sift_f2rs_expand_keyp_mask(state: c_int, mask: *const u64, cnt: u16, dst: *mut bool) {
    {
        let n = usize::from(cnt);
        let words = n.div_ceil(64);
        let (m, d) = unsafe { (opt_slice(mask, words), opt_slice_mut(dst, n)) };
        expand_keyp_mask(state, m, n, d);
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn scatter<T: Copy>(
    rows: *const u16,
    vals: *const T,
    n: c_int,
    dst: *mut T,
    dst_len: c_int,
) {
    {
        let len = usize::try_from(n).unwrap_or(0);
        let dlen = usize::try_from(dst_len).unwrap_or(0);
        let (rs, vs, d) = unsafe {
            (
                opt_slice(rows, len),
                opt_slice(vals, len),
                opt_slice_mut(dst, dlen),
            )
        };
        sift_f2_part::rel_view::scatter_copy(rs, vs, d);
    }
}
pub unsafe fn sift_f2rs_collect_exc_rows(
    isnull: *const bool,
    tags: *const u8,
    n: c_int,
    rows_out: *mut u32,
) -> c_int {
    unsafe {
        let len = usize::try_from(n).unwrap_or(0);
        let found = collect_exc_rows(opt_slice(isnull, len), opt_slice(tags, len));
        let out = opt_slice_mut(rows_out, len);
        let k = found.len().min(out.len());
        out[..k].copy_from_slice(&found[..k]);
        k as c_int
    }
}
