//! Canonical Format 2 C-ABI constants shared across `f2/` submodules.

#[allow(dead_code)]
mod domain_a;
#[allow(dead_code)]
mod domain_b;
#[allow(dead_code)]
mod wire;

#[allow(unused_imports)]
pub use domain_a::*;
#[allow(unused_imports)]
pub use domain_b::*;
#[allow(unused_imports)]
pub use wire::*;
