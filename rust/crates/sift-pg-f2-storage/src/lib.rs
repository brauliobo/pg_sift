//! Format 2 manifest and storage engine.

#[cfg(feature = "host-pg")]
use sift_pg_base::pg;
use sift_pg_base::{abi, c_host, ffi_guard};
#[cfg(feature = "host-pg")]
use sift_pg_bm25 as bm25;
use sift_pg_core::codec_policy;
#[cfg(feature = "host-pg")]
use sift_pg_core::{codec, kll, kll_wire, shred, sketches};
pub mod consts;
mod guard;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod manifest;
pub mod storage;
mod f2 {
    #[cfg(feature = "host-pg")]
    pub use crate::manifest;
    pub use crate::{consts, storage};
}

#[cfg(feature = "host-pg")]
#[inline]
fn pack_frame_field<T: Copy, const CAP: usize, const LEN: usize>(
    dst: &mut [T; CAP],
    src: [T; LEN],
) {
    const { assert!(LEN <= CAP) };
    dst[..LEN].copy_from_slice(&src);
}

#[cfg(feature = "host-pg")]
macro_rules! frame_fields {
    ($frame:ty, $($method:ident => $field:ident: $ty:ty),+ $(,)?) => {
        impl $frame {
            sift_pg_base::frame_pointers!();

            $(
                #[inline]
                pub(crate) fn $method<const N: usize>(mut self, values: [$ty; N]) -> Self {
                    $crate::pack_frame_field(&mut self.$field, values);
                    self
                }
            )+
        }
    };
}

#[cfg(feature = "host-pg")]
pub(crate) use frame_fields;
