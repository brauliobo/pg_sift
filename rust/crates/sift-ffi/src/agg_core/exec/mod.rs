//! Consolidated analytical execution C-ABI modules (`agg_core::exec`).

pub mod abi;
pub mod consts;
pub use abi::*;

#[cfg(feature = "host-pg")]
pub mod bounds;
#[cfg(feature = "host-pg")]
pub mod cube_approx;
#[cfg(feature = "host-pg")]
pub mod dictseen;
#[cfg(feature = "host-pg")]
pub mod distinct_key;
pub mod expr_str;
#[cfg(feature = "host-pg")]
pub mod f2_bridge_stream;
#[cfg(feature = "host-pg")]
pub mod f2_prefetch;
pub mod f2_proj;
pub mod f2_proj_pred;
#[cfg(feature = "host-pg")]
pub mod filter_eval;
pub mod filter_pivot;
#[cfg(feature = "host-pg")]
pub mod gather;
#[cfg(feature = "host-pg")]
pub mod gen_agg;
#[cfg(feature = "host-pg")]
pub mod gen_eval;
#[cfg(feature = "host-pg")]
pub mod gen_exports;
#[cfg(feature = "host-pg")]
pub mod gj_bits;
pub mod gpu;
#[cfg(feature = "host-pg")]
pub mod gpu_emit;
#[cfg(feature = "host-pg")]
pub mod gpu_unwrap;
#[cfg(feature = "host-pg")]
pub mod group_cmp;
pub mod group_lock;
#[cfg(feature = "host-pg")]
pub mod group_str;
#[cfg(feature = "host-pg")]
pub mod ht;
#[cfg(feature = "host-pg")]
pub mod ht_dist;
pub mod ht_fused;
#[cfg(feature = "host-pg")]
pub mod ht_rec;
#[cfg(feature = "host-pg")]
pub mod ht_twolevel;
#[cfg(feature = "host-pg")]
pub mod inset;
pub mod kern;
#[cfg(feature = "host-pg")]
pub mod keys_src;
#[cfg(feature = "host-pg")]
pub mod misc;
#[cfg(feature = "host-pg")]
pub mod par_distinct_p2;
#[cfg(feature = "host-pg")]
pub mod par_group_key;
#[cfg(feature = "host-pg")]
pub mod par_keytab;
#[cfg(feature = "host-pg")]
pub mod par_plan;
#[cfg(feature = "host-pg")]
pub mod par_tseries;
#[cfg(feature = "host-pg")]
pub mod periodic;
#[cfg(feature = "host-pg")]
pub mod safety;
pub mod sip;
#[cfg(feature = "host-pg")]
pub mod sip_pg;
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
pub mod tseries_win;
pub mod two_bridge;
#[cfg(feature = "host-pg")]
pub mod vexpr_compile;
#[cfg(feature = "host-pg")]
pub mod vexpr_eval;
pub mod vexpr_kern;
#[cfg(feature = "host-pg")]
pub mod vexpr_ops;
#[cfg(feature = "host-pg")]
pub mod vexpr_types;
#[cfg(feature = "host-pg")]
pub mod vk;
#[cfg(feature = "host-pg")]
pub mod win_whole;

// Transitional submodule aliases for untouched callers
#[cfg(feature = "host-pg")]
pub use gen_eval as s1_gen;
#[cfg(feature = "host-pg")]
pub use gen_exports as s1_gen_exports;
