//! Canonical Format 2 C-ABI constants shared across `f2/` submodules.

#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod derived_and_cube;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod preagg_and_scope;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod shared;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
mod wire;

pub use derived_and_cube::*;
pub use preagg_and_scope::*;
pub use shared::*;
pub use wire::*;
