#![deny(unsafe_code)]
//! The jobs of `sift.gpu` on a Vulkan device: opening it, the chunks it keeps, and the kernels that aggregate them.
//! It needs no PostgreSQL. Only the calls into Vulkan are unsafe.
pub mod adapter;
mod batch;
mod cache;
mod device;
mod driver;
mod kernels;
mod ledger;
mod plan;
mod result;
mod run;
mod seat;
#[allow(unsafe_code)]
mod sys;

pub use cache::sums_are_finite;
pub use device::{Caps, Gpu};
pub use kernels::is_fast;
pub use ledger::{Charge, Ledger};
pub use seat::Seat;

/// Whether this build has the shaders, and so can use a device.
pub const IS_BUILT: bool = cfg!(feature = "vulkan");
