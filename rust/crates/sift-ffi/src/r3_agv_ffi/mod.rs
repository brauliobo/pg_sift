//! Agg Vulkan, Gen, Inset, Scalar Kern, Bounds, Safety & SIP FFI (`r3_agv_ffi`).
//!
//! Portable submodules (`kern`) are compiled unconditionally so `host-embed` links cleanly.
//! PostgreSQL-specific submodules are gated on `#[cfg(feature = "host-pg")]`.

pub mod gen_agg;
pub mod kern;
#[cfg(feature = "host-pg")]
pub mod s1_gen;
#[cfg(feature = "host-pg")]
pub mod s1_gen_exports;

#[cfg(feature = "host-pg")]
pub mod bounds;
#[cfg(feature = "host-pg")]
pub mod cube_approx;
#[cfg(feature = "host-pg")]
pub mod gj_bits;
#[cfg(feature = "host-pg")]
pub mod inset;
#[cfg(feature = "host-pg")]
pub mod keys_src;
#[cfg(feature = "host-pg")]
pub mod misc;
#[cfg(feature = "host-pg")]
pub mod periodic;
#[cfg(feature = "host-pg")]
pub mod safety;
#[cfg(feature = "host-pg")]
pub mod sip;
#[cfg(feature = "host-pg")]
pub mod spec_pack;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_pg_host;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_radix;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_store_bridge;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_suites;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_suites_topn;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_vexpr;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_win;
#[cfg(feature = "host-pg")]
pub mod text;
#[cfg(feature = "host-pg")]
pub mod vk;
