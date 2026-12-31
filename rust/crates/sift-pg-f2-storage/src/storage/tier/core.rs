pub use crate::f2::consts::SIFT_TIER_OK;
pub use crate::f2::consts::{SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NOT_FOUND};
use crate::f2::storage::common::host_palloc_slice;
use core::ffi::c_char;
use core::ptr;
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::prefetch::{PrefetchPlan, RawRange};
use sift_f2_tier::{TierError, TierStatus};
pub use sift_f2_wire::tier_core_wire_types::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_IO, SIFT_TIER_E_NO_CRED, SIFT_TIER_E_NO_CURL, SIFT_TIER_E_TOO_LARGE, SIFT_TIER_E_URI,
    SiftTierPlanRangeC, SiftTierRawRangeC,
};
/// C-ABI mirror of `SiftTierErr` in `src/col/f2/tier/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierErrC {
    pub code: i32,
    pub msg: [c_char; 224],
}
impl Default for SiftTierErrC {
    fn default() -> Self {
        Self { code: 0, msg: [0; 224] }
    }
}
pub fn map_tier_status(st: TierStatus) -> i32 {
    match st {
        TierStatus::Arg => SIFT_TIER_E_ARG,
        TierStatus::Uri => SIFT_TIER_E_URI,
        TierStatus::NoCurl => SIFT_TIER_E_NO_CURL,
        TierStatus::NoCred => SIFT_TIER_E_NO_CRED,
        TierStatus::Io => SIFT_TIER_E_IO,
        TierStatus::NotFound => SIFT_TIER_E_NOT_FOUND,
        TierStatus::Corrupt => SIFT_TIER_E_CORRUPT,
        TierStatus::Mismatch => SIFT_TIER_E_MISMATCH,
        TierStatus::TooLarge => SIFT_TIER_E_TOO_LARGE,
    }
}
pub fn tier_error(code: i32, err: &SiftTierErrC) -> TierError {
    let status = match code {
        SIFT_TIER_E_ARG => TierStatus::Arg,
        SIFT_TIER_E_URI => TierStatus::Uri,
        SIFT_TIER_E_NO_CURL => TierStatus::NoCurl,
        SIFT_TIER_E_NO_CRED => TierStatus::NoCred,
        SIFT_TIER_E_NOT_FOUND => TierStatus::NotFound,
        SIFT_TIER_E_CORRUPT => TierStatus::Corrupt,
        SIFT_TIER_E_MISMATCH => TierStatus::Mismatch,
        SIFT_TIER_E_TOO_LARGE => TierStatus::TooLarge,
        _ => TierStatus::Io,
    };
    let msg: Vec<u8> = err.msg.iter().map(|&c| c as u8).take_while(|&b| b != 0).collect();
    TierError::new(status, String::from_utf8_lossy(&msg))
}
pub fn write_tier_err(err: &mut SiftTierErrC, code: i32, msg: &str) -> i32 {
    *err = SiftTierErrC { code, ..Default::default() };
    for (dst, byte) in err.msg.iter_mut().zip(msg.bytes().take(223)) {
        *dst = byte as c_char;
    }
    code
}
pub unsafe fn sift_tier_crc32c_extend(crc: u32, data: *const u8, len: usize) -> u32 {
    if len == 0 || data.is_null() {
        return crc;
    }
    let bytes = unsafe { sift_pg_base::guard::opt_slice(data.cast::<u8>(), len) };
    crc32c_extend(crc, bytes)
}
/* ---- Pure range coalescer (`sift_tier_plan_ranges`) ---- */
pub fn sift_tier_plan_ranges(input: &[SiftTierRawRangeC], nin: i32, out: &mut *mut SiftTierPlanRangeC) -> i32 {
    *out = ptr::null_mut();
    if nin <= 0 || input.is_empty() {
        return 0;
    }
    let raw: Vec<_> = input.iter().map(|r| RawRange::new(r.off, r.len)).collect();
    let plan = PrefetchPlan::plan_default(&raw);
    let ranges: Vec<_> = plan
        .ranges
        .into_iter()
        .map(|r| SiftTierPlanRangeC { off: r.off, len: r.len, useful_bytes: r.useful_bytes, gap_bytes: r.gap_bytes })
        .collect();
    *out = host_palloc_slice(&ranges);
    if out.is_null() { 0 } else { ranges.len() as i32 }
}
