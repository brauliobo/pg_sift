use crate::f2::storage::codec::cfilt::types::{SiftCfTest, test_to_rust};
use crate::f2::storage::codec::core::{RsCcHandle, bit_words};
use crate::f2::storage::common::corrupt_data;
use sift_granule::cfilt::{CfResult, filter_cc_live};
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
pub(crate) unsafe fn sift_rs_cf_cc_filter_live(
    handle: &RsCcHandle,
    t: Option<&SiftCfTest>,
    out: &mut [u64],
) -> Result<(u8, bool), sift_host::SiftError> {
    let test = unsafe { test_to_rust(t.ok_or_else(|| corrupt_data("null cfilt test"))?) };
    let n = handle.chunk.nrows();
    let tag = handle.chunk.tag() as u8;
    if n == 0 {
        return Ok((tag, true));
    }
    let used = bit_words(n);
    match filter_cc_live(&handle.chunk, &test, None, &mut out[..used], None)? {
        CfResult::Unsupported => return Ok((tag, false)),
        CfResult::False => out.fill(0),
        CfResult::True => fill_ones(out, n),
        CfResult::Bits => out[used..].fill(0),
    }
    Ok((tag, true))
}
