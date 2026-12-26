//! Live C-ABI FFI for Format 2 preagg, derived, lookup, and projection (`f2::preagg`).
//! Backed by `sift-f2-preagg` and `sift-f2-derived`.

pub mod api;
pub mod common;
pub mod cond;
pub mod cond_io;
pub mod contrib_cd;
pub mod corr;
pub mod decl;
pub mod delta;
pub mod delta_rows_api;
pub mod derived_abi;
pub mod derived_budget;
pub mod derived_check;
pub mod derived_demand;
pub mod derived_dirty;
pub mod derived_epochs;
pub mod derived_host_ops;
pub mod derived_host_ops_ext;
pub mod derived_host_plan;
pub mod derived_io;
pub mod derived_io_read;
pub mod derived_ledger;
pub mod derived_ledger_api;
pub mod derived_maint_api;
pub mod derived_ops;
pub mod derived_par;
pub mod derived_plan_api;
pub mod derived_refresh;
pub mod derived_sched_tail;
pub mod derived_status;
pub mod derived_v4;
pub mod derived_v4_api;
pub mod distinct;
pub mod distinct_write;
pub mod elem;
pub mod elem_map;
pub mod fold;
pub mod fresh;
pub mod host_try;
pub mod inline_compat;
pub mod lookup_cache_rs;
pub mod lookup_deps;
pub mod lookup_deps_sec;
pub mod lookup_host_rs;
pub mod lookup_rdep;
pub mod lookup_read_api;
pub mod lookup_route;
pub mod merge;
pub mod meta;
pub mod ops;
pub mod overlay;
pub mod path;
pub mod pdl_pg;
pub mod plan;
pub mod proj_build;
pub mod range_finish_api;
pub mod sketch;
pub mod soa_pack;
pub mod soa_read;
pub mod spec;
pub mod v2_join;

pub use common::*;

// Transitional submodule aliases for untouched sibling branches.
#[allow(unused_imports)]
pub use api as preagg_api;
#[allow(unused_imports)]
pub use cond as preagg_cond;
#[allow(unused_imports)]
pub use cond_io as preagg_cond_io;
#[allow(unused_imports)]
pub use contrib_cd as preagg_contrib_cd_ffi;
#[allow(unused_imports)]
pub use corr as preagg_corr_ffi;
#[allow(unused_imports)]
pub use decl as preagg_decl;
#[allow(unused_imports)]
pub use delta as preagg_delta_ffi;
#[allow(unused_imports)]
pub use derived_check as derived_check_ffi;
#[allow(unused_imports)]
pub use derived_demand as derived_demand_ffi;
#[allow(unused_imports)]
pub use derived_io as derived_io_ffi;
#[allow(unused_imports)]
pub use derived_io_read as derived_io_read_ffi;
#[allow(unused_imports)]
pub use derived_ledger as derived_ledger_ffi;
#[allow(unused_imports)]
pub use derived_par as derived_par_ffi;
#[allow(unused_imports)]
pub use derived_refresh as derived_refresh_ffi;
#[allow(unused_imports)]
pub use derived_sched_tail as derived_sched_tail_ffi;
#[allow(unused_imports)]
pub use derived_status as derived_status_ffi;
#[allow(unused_imports)]
pub use distinct as preagg_distinct;
#[allow(unused_imports)]
pub use distinct_write as preagg_distinct_write;
#[allow(unused_imports)]
pub use elem as preagg_elem;
#[allow(unused_imports)]
pub use elem_map as preagg_elem_map;
#[allow(unused_imports)]
pub use fold as preagg_fold_ffi;
#[allow(unused_imports)]
pub use fresh as preagg_fresh_ffi;
#[allow(unused_imports)]
pub use merge as preagg_merge_ffi;
#[allow(unused_imports)]
pub use meta as preagg_meta;
#[allow(unused_imports)]
pub use ops as preagg_ops;
#[allow(unused_imports)]
pub use overlay as preagg_overlay_ffi;
#[allow(unused_imports)]
pub use path as preagg_path;
#[allow(unused_imports)]
pub use plan as preagg_plan;
#[allow(unused_imports)]
pub use range_finish_api as preagg_range_finish_api;
#[allow(unused_imports)]
pub use sketch as preagg_sketch;
#[allow(unused_imports)]
pub use soa_pack as preagg_soa_pack;
#[allow(unused_imports)]
pub use soa_read as preagg_soa_read;
#[allow(unused_imports)]
pub use spec as preagg_spec_ffi;
#[allow(unused_imports)]
pub use v2_join as preagg_v2_join;
