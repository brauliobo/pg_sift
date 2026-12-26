//! Canonical Format 2 C-ABI constants shared across `f2/` submodules.

#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod domain_a;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod domain_b;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod shared;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod wire;

pub use domain_a::*;
pub use domain_b::*;
pub use shared::*;
pub use wire::*;
