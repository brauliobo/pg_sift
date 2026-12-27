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
pub mod derived;
pub mod derived_host_plan;
pub mod derived_ledger_api;
pub mod derived_maint_api;
pub mod derived_plan_api;
pub mod derived_run;
pub mod distinct;
pub mod distinct_write;
pub mod elem;
pub mod elem_map;
pub mod fold;
pub mod fresh;
pub mod lookup;
pub mod merge;
pub mod meta;
pub mod ops;
pub mod overlay;
pub mod part;
pub mod path;
pub mod pdl;
pub mod plan;
pub mod proj_build;
pub mod range_finish_api;
pub mod sketch;
pub mod soa_pack;
pub mod soa_read;
pub mod spec;
pub mod trampoline;
pub mod v2_join;

pub use common::*;

// Transitional submodule aliases for untouched sibling branches.
#[allow(unused_imports)]
pub use crate::preagg::derived::check as derived_check_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::demand as derived_demand_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::io as derived_io_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::io_read as derived_io_read_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::ledger as derived_ledger_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::par as derived_par_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::refresh as derived_refresh_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::sched_tail as derived_sched_tail_ffi;
#[allow(unused_imports)]
pub use crate::preagg::derived::status as derived_status_ffi;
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
