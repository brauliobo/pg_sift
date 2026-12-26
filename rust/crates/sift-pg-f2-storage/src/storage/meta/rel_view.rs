//! Internal Rust helpers for `view_api.rs` backed by `#![forbid(unsafe_code)]`
//! `sift_f2_part::rel_view`.

use core::ffi::c_int;
use core::ptr;

use sift_f2_part::rel_view::{collect_exc_rows, expand_keyp_mask};

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Expands a `SiftMaskState` key-present bitmap into `dst[0..cnt]` (`sift_f2_decode_keyp`).
///
/// # Safety
/// `mask` holds `(cnt + 63) / 64` `u64`s when `state == 2`; `dst` holds `cnt` `bool`s.
pub unsafe fn sift_f2rs_expand_keyp_mask(state: c_int, mask: *const u64, cnt: u16, dst: *mut bool) {
    let _ = ffi_guard!(ptr::null_mut(), {
        let n = usize::from(cnt);
        let words = n.div_ceil(64);
        // SAFETY: slices match `words` and `n`.
        let (m, d) = unsafe { (opt_slice(mask, words), opt_slice_mut(dst, n)) };
        expand_keyp_mask(state, m, n, d);
        Ok(())
    });
}

/// Scatters values into the destination rows.
///
/// # Safety
/// `rows` and `vals` hold `n` readable items; `dst` holds `dst_len` writable items.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn scatter<T: Copy>(
    rows: *const u16,
    vals: *const T,
    n: c_int,
    dst: *mut T,
    dst_len: c_int,
) {
    let _ = ffi_guard!(ptr::null_mut(), {
        let len = usize::try_from(n).unwrap_or(0);
        let dlen = usize::try_from(dst_len).unwrap_or(0);
        // SAFETY: slices match caller-provided counts.
        let (rs, vs, d) = unsafe {
            (
                opt_slice(rows, len),
                opt_slice(vals, len),
                opt_slice_mut(dst, dlen),
            )
        };
        sift_f2_part::rel_view::scatter_copy(rs, vs, d);
        Ok(())
    });
}

/// Collects exception-payload row indices (`sift_f2_decode_payloads`).
///
/// # Safety
/// `isnull`, `tags`, and `rows_out` hold `n` entries.
pub unsafe fn sift_f2rs_collect_exc_rows(
    isnull: *const bool,
    tags: *const u8,
    n: c_int,
    rows_out: *mut u32,
) -> c_int {
    let len = usize::try_from(n).unwrap_or(0);
    // SAFETY: input slices hold `len` entries.
    let found = collect_exc_rows(unsafe { opt_slice(isnull, len) }, unsafe {
        opt_slice(tags, len)
    });
    // SAFETY: `rows_out` holds `len` writable entries.
    let out = unsafe { opt_slice_mut(rows_out, len) };
    let k = found.len().min(out.len());
    out[..k].copy_from_slice(&found[..k]);
    k as c_int
}
