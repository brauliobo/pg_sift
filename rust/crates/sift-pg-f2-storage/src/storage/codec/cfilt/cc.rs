use crate::f2::storage::codec::cfilt::types::{SiftCfTest, test_to_rust};
use crate::f2::storage::codec::core::{RsCcHandle, bit_words, col_nwords};
use crate::f2::storage::common::corrupt_data;
use core::ffi::c_void;
use core::slice;
use sift_granule::cfilt::{CfResult, filter_cc_live, set_i64_keys};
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_cf_cc_filter_live(
    rs_cc: *const c_void,
    t: *const SiftCfTest,
    live: *const u64,
    dense: *mut u64,
    tag_out: &mut u8,
    handled_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(handled_out, false);
        if rs_cc.is_null() || t.is_null() {
            return Err(corrupt_data("null cfilt chunk or test"));
        }
        let handle = &*rs_cc.cast::<RsCcHandle>();
        let test = test_to_rust(&*t);
        let n = handle.chunk.nrows();
        let tag = handle.chunk.tag() as u8;
        *tag_out = tag;
        if n == 0 {
            sift_pg_base::guard::write_opt(handled_out, true);
            return Ok(());
        }
        let total_w = col_nwords(n);
        let used_w = bit_words(n);
        let out = slice::from_raw_parts_mut(dense, total_w);
        let live_s = if live.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(live, used_w))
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
        sift_pg_base::guard::write_opt(handled_out, true);
        Ok(())
    }
}
pub unsafe fn sift_cf_set_i64_keys(
    keys: *const i64,
    nn: u32,
    set: *const i64,
    nset: u32,
    live: *const u64,
    out: *mut u64,
) {
    unsafe {
        if out.is_null() || nn == 0 {
            return;
        }
        let total_w = col_nwords(nn);
        let used_w = bit_words(nn);
        let dst = slice::from_raw_parts_mut(out, total_w);
        if keys.is_null() || set.is_null() || nset == 0 {
            dst.fill(0);
            return;
        }
        let (key_s, set_s) = (
            slice::from_raw_parts(keys, nn as usize),
            slice::from_raw_parts(set, nset as usize),
        );
        let live_s = if live.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(live, used_w))
        };
        set_i64_keys(key_s, set_s, live_s, &mut dst[..used_w]);
        if used_w < total_w {
            dst[used_w..].fill(0);
        }
    }
}
