//! Flip 3: Whole-subsystem Format 2 storage, codec, shred, granule, skip,
//! cube, preagg, derived, scope, compact, and core F2 C-ABI cutovers.

#[cfg(feature = "host-pg")]
pub mod cfilt_cc_ffi;
pub mod cfilt_simd_ffi;
pub mod codec_blob_ffi;
pub mod codec_ffi;
pub mod codec_kern_ffi;
#[cfg(feature = "host-pg")]
pub mod cube_list_ffi;
#[cfg(feature = "host-pg")]
pub mod cube_meas_ffi;
#[cfg(feature = "host-pg")]
pub mod cube_opt_v2_ffi;
#[cfg(feature = "host-pg")]
pub mod granule_float_ffi;
#[cfg(feature = "host-pg")]
pub mod granule_promo_ffi;
#[cfg(feature = "host-pg")]
pub mod granule_tid_ffi;
pub mod planner_math_ffi;
pub mod rel_view_ffi;
#[cfg(feature = "host-pg")]
pub mod shred_dyn_ffi;
pub mod shred_kern_ffi;
pub mod shred_spec_ffi;
#[cfg(feature = "host-pg")]
pub mod skip_ffi;
#[cfg(feature = "host-pg")]
pub mod tier_page_ffi;

use sift_host::SiftError;

#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}
