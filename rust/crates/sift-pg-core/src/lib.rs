//! `sift-pg-core`: the server-side leaves shared by the access methods and the aggregate engine,
//! layered on [`sift_pg_base`]. Nothing here depends on a domain module.

pub use sift_pg_base::abi;
pub use sift_pg_base::c;
pub use sift_pg_base::ffi_catch_or;
pub use sift_pg_base::ffi_guard;
pub use sift_pg_base::guard;
pub use sift_pg_base::pg;
pub use sift_pg_base::try_status;

pub mod bm25;
pub mod codec;
pub mod codec_policy;
pub mod kll;
pub mod kll_wire;
pub mod shred;
pub mod shred_dec;
pub mod shred_simd;
pub mod sketches;
pub mod sys;

/// Returns a non-Ok `SiftStatus` from the enclosing function.
#[macro_export]
macro_rules! st_try {
    ($st:expr) => {{
        let st: ::sift_abi::SiftStatus = $st;
        if !st.is_ok() {
            return st;
        }
    }};
}
