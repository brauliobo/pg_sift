//! `sift-pg-agg-exec`: vectorized aggregate execution, one module per domain.
//!
//! Calls into the rest of the extension go through [`host`], a table `sift-ffi` registers at load.

pub use sift_pg_base::c;
pub use sift_pg_base::ffi_catch_or;
pub use sift_pg_base::ffi_guard;
pub use sift_pg_base::guard;
pub use sift_pg_base::try_status;

pub mod abi;
#[cfg(feature = "host-pg")]
pub mod batch;
#[cfg(feature = "host-pg")]
pub mod common;
pub mod consts;
#[cfg(feature = "host-pg")]
pub mod distinct;
pub mod f2;
pub mod ffi_exports;
pub mod filter;
#[cfg(feature = "host-pg")]
pub mod first;
#[cfg(feature = "host-pg")]
pub mod generic;
pub mod gpu;
pub mod group;
pub mod hash;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod par;
pub mod pg;
#[cfg(feature = "host-pg")]
pub mod pipe;
#[cfg(feature = "host-pg")]
pub mod scan;
#[cfg(feature = "host-pg")]
pub mod spill;
#[cfg(feature = "host-pg")]
pub mod sweep;
#[cfg(feature = "host-pg")]
pub mod test;
#[cfg(feature = "host-pg")]
pub mod topn;
pub mod two;
#[cfg(feature = "host-pg")]
pub mod unnest;
pub mod vexpr;
pub mod win;

pub mod shared;

#[cfg(feature = "host-pg")]
pub use crate::abi::misc;
#[cfg(feature = "host-pg")]
pub use crate::abi::safety;
#[cfg(feature = "host-pg")]
pub use crate::distinct::dict_seen as dictseen;
#[cfg(feature = "host-pg")]
pub use crate::distinct::key as distinct_key;
#[cfg(feature = "host-pg")]
pub use crate::f2::bridge_stream as f2_bridge_stream;
#[cfg(feature = "host-pg")]
pub use crate::f2::prefetch as f2_prefetch;
pub use crate::f2::proj as f2_proj;
pub use crate::f2::proj_pred as f2_proj_pred;
#[cfg(feature = "host-pg")]
pub use crate::filter::eval as filter_eval;
#[cfg(feature = "host-pg")]
pub use crate::filter::inset;
#[cfg(feature = "host-pg")]
pub use crate::filter::periodic;
pub use crate::filter::pivot as filter_pivot;
pub use crate::filter::sip;
#[cfg(feature = "host-pg")]
pub use crate::filter::sip_pg;
#[cfg(feature = "host-pg")]
pub use crate::generic::exports as gen_exports;
#[cfg(feature = "host-pg")]
pub use crate::generic::exports as s1_gen_exports;
#[cfg(feature = "host-pg")]
pub use crate::generic::{agg as gen_agg, eval as gen_eval, eval as s1_gen};
#[cfg(feature = "host-pg")]
pub use crate::group::cmp as group_cmp;
#[cfg(feature = "host-pg")]
pub use crate::group::cube_approx;
#[cfg(feature = "host-pg")]
pub use crate::group::gj_bits;
#[cfg(feature = "host-pg")]
pub use crate::group::keys_src;
pub use crate::group::lock as group_lock;
pub use crate::hash::fused as ht_fused;
#[cfg(feature = "host-pg")]
pub use crate::hash::rec as ht_rec;
#[cfg(feature = "host-pg")]
pub use crate::hash::table as ht;
#[cfg(feature = "host-pg")]
pub use crate::hash::twolevel as ht_twolevel;
#[cfg(feature = "host-pg")]
pub use crate::par::group_key as par_group_key;
#[cfg(feature = "host-pg")]
pub use crate::par::keytab as par_keytab;
#[cfg(feature = "host-pg")]
pub use crate::par::plan as par_plan;
#[cfg(feature = "host-pg")]
pub use crate::scan::bounds;
#[cfg(feature = "host-pg")]
pub use crate::scan::gather;
pub use crate::two::bridge as two_bridge;
pub use crate::vexpr::agg_kern as kern;
#[cfg(feature = "host-pg")]
pub use crate::vexpr::compile as vexpr_compile;
#[cfg(feature = "host-pg")]
pub use crate::vexpr::eval as vexpr_eval;
pub use crate::vexpr::expr_str;
pub use crate::vexpr::kern as vexpr_kern;
#[cfg(feature = "host-pg")]
pub use crate::vexpr::text;
pub use crate::win::tseries as tseries_win;
pub use abi::vec::*;

pub use ffi_exports as compat;
