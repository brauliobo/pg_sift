//! C-ABI FFI exports for compressed-chunk filter pushdown
//! (`src/col/granule/cfilt/cc.c`), backed by `sift_granule::cfilt::filter_cc_live`.

use core::ffi::c_void;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::cfilt::{CfResult, filter_cc_live, set_i64_keys};

use crate::f2_part_l0_ffi::cfilt_types::{SiftCfTest, test_to_rust};
use crate::ffi_guard;
use crate::flip3_f2_storage::codec_ffi::RsCcHandle;
use crate::flip3_f2_storage::corrupt_data;

#[inline]
const fn col_nwords(n: u32) -> usize {
    ((n as usize).div_ceil(512)) * 8
}

#[inline]
const fn bit_words(n: u32) -> usize {
    (n as usize).div_ceil(64)
}

#[inline]
fn fill_ones(dst: &mut [u64], n: u32) {
    let full = (n / 64) as usize;
    let rem = n % 64;
    dst[..full].fill(u64::MAX);
    let mut i = full;
    if rem != 0 {
        dst[i] = (1u64 << rem) - 1;
        i += 1;
    }
    dst[i..].fill(0);
}

/// Evaluates `t` directly on an opened `RsCcHandle`, writing `dense[..SIFT_COL_NWORDS(n))`.
///
/// Sets `*handled_out = true` when handled and writes the unwrapped root tag to `*tag_out`.
///
/// # Safety
/// `rs_cc` must be a valid `RsCcHandle`; `t` must be valid `SiftCfTest`;
/// `live` is null or holds `ceil(n/64)` u64s; `dense` holds `SIFT_COL_NWORDS(n)` writable u64s.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cf_cc_filter_live(
    rs_cc: *const c_void,
    t: *const SiftCfTest,
    live: *const u64,
    dense: *mut u64,
    tag_out: *mut u8,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !handled_out.is_null() {
            // SAFETY: caller guarantees `handled_out` is writable.
            unsafe { *handled_out = false };
        }
        if rs_cc.is_null() || t.is_null() {
            return Err(corrupt_data("null cfilt chunk or test"));
        }
        // SAFETY: caller guarantees `rs_cc` points to a live `RsCcHandle`.
        let handle = unsafe { &*rs_cc.cast::<RsCcHandle>() };
        // SAFETY: caller guarantees `t` points to a valid `SiftCfTest`.
        let test = unsafe { test_to_rust(&*t) };
        let n = handle.chunk.nrows();
        let tag = handle.chunk.tag() as u8;
        if !tag_out.is_null() {
            // SAFETY: caller guarantees `tag_out` is writable.
            unsafe { *tag_out = tag };
        }
        if n == 0 {
            if !handled_out.is_null() {
                // SAFETY: caller guarantees `handled_out` is writable.
                unsafe { *handled_out = true };
            }
            return Ok(());
        }
        let total_w = col_nwords(n);
        let used_w = bit_words(n);
        // SAFETY: caller guarantees `dense` holds `SIFT_COL_NWORDS(n)` writable u64s.
        let out = unsafe { slice::from_raw_parts_mut(dense, total_w) };
        let live_s = if live.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `live` holds `ceil(n/64)` readable u64s.
            Some(unsafe { slice::from_raw_parts(live, used_w) })
        };
        let res = filter_cc_live(&handle.chunk, &test, live_s, &mut out[..used_w], None)?;
        match res {
            CfResult::Unsupported => {
                return Ok(());
            }
            CfResult::False => {
                out.fill(0);
            }
            CfResult::True => {
                if let Some(l) = live_s {
                    out[..used_w].copy_from_slice(l);
                    let rem = n % 64;
                    if rem != 0 {
                        out[used_w - 1] &= (1u64 << rem) - 1;
                    }
                    out[used_w..].fill(0);
                } else {
                    fill_ones(out, n);
                }
            }
            CfResult::Bits => {
                if used_w < total_w {
                    out[used_w..].fill(0);
                }
            }
        }
        if !handled_out.is_null() {
            // SAFETY: caller guarantees `handled_out` is writable.
            unsafe { *handled_out = true };
        }
        Ok(())
    })
}

/// Wide-span IN-set evaluation over decoded i64 keys (`sift_cf_set_i64_keys`).
///
/// # Safety
/// `keys` holds `nn` i64s; `set` holds `nset` sorted i64s; `live` is null or holds
/// `ceil(nn/64)` u64s; `out` holds `SIFT_COL_NWORDS(nn)` writable u64s.
pub unsafe extern "C" fn sift_cf_set_i64_keys(
    keys: *const i64,
    nn: u32,
    set: *const i64,
    nset: u32,
    live: *const u64,
    out: *mut u64,
) {
    if out.is_null() || nn == 0 {
        return;
    }
    let total_w = col_nwords(nn);
    let used_w = bit_words(nn);
    // SAFETY: caller guarantees `out` holds `SIFT_COL_NWORDS(nn)` writable u64s.
    let dst = unsafe { slice::from_raw_parts_mut(out, total_w) };
    if keys.is_null() || set.is_null() || nset == 0 {
        dst.fill(0);
        return;
    }
    // SAFETY: caller guarantees `keys` holds `nn` readable i64s.
    let key_s = unsafe { slice::from_raw_parts(keys, nn as usize) };
    // SAFETY: caller guarantees `set` holds `nset` readable i64s.
    let set_s = unsafe { slice::from_raw_parts(set, nset as usize) };
    let live_s = if live.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `live` holds `ceil(nn/64)` readable u64s.
        Some(unsafe { slice::from_raw_parts(live, used_w) })
    };
    set_i64_keys(key_s, set_s, live_s, &mut dst[..used_w]);
    if used_w < total_w {
        dst[used_w..].fill(0);
    }
}
