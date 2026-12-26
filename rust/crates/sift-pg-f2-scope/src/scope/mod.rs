//! Live C-ABI FFI for Format 2 scope storage, execution, and unnest (`f2::scope`).

pub mod common;
pub mod exec;
pub(crate) mod leaf;
pub mod store;
pub mod unnest;

pub use store as legacy_b;

pub mod legacy_f {
    pub use super::exec::{core as scope_core, dimensions as scope_ext, two_scope};
    pub use super::unnest::{core as unnest_core, two_stream_core as unnest_two_stream};
}

pub mod legacy_r3 {
    pub use super::unnest::{par as unnest_par, run as unnest_run};
}
