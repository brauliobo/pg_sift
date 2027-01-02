#[cfg(feature = "host-pg")]
use sift_pg_base::pg;
use sift_pg_base::{abi, c};
use sift_pg_core::codec_policy;
#[cfg(feature = "host-pg")]
use sift_pg_core::{codec, kll, shred, sketches};
#[cfg(feature = "host-pg")]
pub(crate) mod buf_page_pg;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub use buf_page_pg::build::{sift_f2_stage_stats_cur, sift_l0_events, sift_test_derived_entity_batches};
pub mod consts;
pub mod guard;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod manifest;
pub mod storage;
#[cfg(feature = "host-pg")]
pub mod wal_pg;
mod f2 {
    #[cfg(feature = "host-pg")]
    pub use crate::manifest;
    pub use crate::{consts, storage};
}
mod host_callbacks;
#[cfg(feature = "host-pg")]
macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis $name:ident$(<$($g:tt),*>)?($($params:tt)*) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($g),*>)?($($params)*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
#[cfg(feature = "host-pg")]
pub(crate) use pg_safe_fns;
