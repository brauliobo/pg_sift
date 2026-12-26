//! Internal Rust helpers for `view_api.rs` backed by `#![forbid(unsafe_code)]`
//! `sift_f2_part::rel_view`.

use core::ffi::c_int;
use core::ptr;

use sift_f2_part::rel_view::{collect_exc_rows, expand_keyp_mask, scatter_copy};

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Expands a `SiftMaskState` key-present bitmap into `dst[0..cnt]` (`sift_f2_decode_keyp`).
///
/// # Safety
/// `mask` holds `(cnt + 63) / 64` `u64`s when `state == 2`; `dst` holds `cnt` `bool`s.
pub unsafe extern "C" fn sift_f2rs_expand_keyp_mask(
    state: c_int,
    mask: *const u64,
    cnt: u16,
    dst: *mut bool,
) {
    let _ = ffi_guard!(ptr::null_mut(), {
        let n = usize::from(cnt);
        let words = n.div_ceil(64);
        // SAFETY: slices match `words` and `n`.
        let (m, d) = unsafe { (opt_slice(mask, words), opt_slice_mut(dst, n)) };
        expand_keyp_mask(state, m, n, d);
        Ok(())
    });
}

/// Shared scatter helper for `sift_f2rs_scatter_*`.
///
/// # Safety
/// `rows` and `vals` hold `n` readable items; `dst` holds `dst_len` writable items.
unsafe fn scatter_ffi<T: Copy>(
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
        scatter_copy(rs, vs, d);
        Ok(())
    });
}

/// Scatters `vals[0..n)` into `dst[rows[j]]`.
///
/// # Safety
/// `rows` and `vals` hold `n` items; `dst` holds `dst_len` items.
pub unsafe extern "C" fn sift_f2rs_scatter_i64(
    rows: *const u16,
    vals: *const i64,
    n: c_int,
    dst: *mut i64,
    dst_len: c_int,
) {
    // SAFETY: forwarded to `scatter_ffi`.
    unsafe { scatter_ffi(rows, vals, n, dst, dst_len) };
}

/// Scatters `vals[0..n)` into `dst[rows[j]]`.
///
/// # Safety
/// `rows` and `vals` hold `n` items; `dst` holds `dst_len` items.
pub unsafe extern "C" fn sift_f2rs_scatter_f64(
    rows: *const u16,
    vals: *const f64,
    n: c_int,
    dst: *mut f64,
    dst_len: c_int,
) {
    // SAFETY: forwarded to `scatter_ffi`.
    unsafe { scatter_ffi(rows, vals, n, dst, dst_len) };
}

/// Scatters `vals[0..n)` into `dst[rows[j]]`.
///
/// # Safety
/// `rows` and `vals` hold `n` items; `dst` holds `dst_len` items.
pub unsafe extern "C" fn sift_f2rs_scatter_u32(
    rows: *const u16,
    vals: *const u32,
    n: c_int,
    dst: *mut u32,
    dst_len: c_int,
) {
    // SAFETY: forwarded to `scatter_ffi`.
    unsafe { scatter_ffi(rows, vals, n, dst, dst_len) };
}

/// Scatters `vals[0..n)` into `dst[rows[j]]`.
///
/// # Safety
/// `rows` and `vals` hold `n` items; `dst` holds `dst_len` items.
pub unsafe extern "C" fn sift_f2rs_scatter_bool(
    rows: *const u16,
    vals: *const bool,
    n: c_int,
    dst: *mut bool,
    dst_len: c_int,
) {
    // SAFETY: forwarded to `scatter_ffi`.
    unsafe { scatter_ffi(rows, vals, n, dst, dst_len) };
}

/// Collects exception-payload row indices (`sift_f2_decode_payloads`).
///
/// # Safety
/// `isnull`, `tags`, and `rows_out` hold `n` entries.
pub unsafe extern "C" fn sift_f2rs_collect_exc_rows(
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
