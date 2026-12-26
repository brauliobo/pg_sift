//! `#[repr(C)]` layouts and constants shared with the domains behind [`crate::host`].

pub mod agg;
mod f1;
#[cfg(feature = "host-pg")]
mod f1_store;
mod f2;
mod f2_abi;
#[cfg(feature = "host-pg")]
mod f2_gp;
pub mod part;
#[cfg(feature = "host-pg")]
mod sys;
mod table;

pub use f1::*;
#[cfg(feature = "host-pg")]
pub use f1_store::*;
pub use f2::*;
pub use f2_abi::*;
#[cfg(feature = "host-pg")]
pub use f2_gp::*;
#[cfg(feature = "host-pg")]
pub use sys::*;
pub use table::*;
