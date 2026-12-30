#![forbid(unsafe_code)]
//! Control-flow-inverted vectorized execution engines (`sift-agg-exec`).
//!
//! Zero reentrant PostgreSQL `ExecProcNode` callbacks: every engine is a non-reentrant
//! pollable state machine implementing [`PollEngine`] and returning [`StepAction`].
//! Child tuples are pushed as guaranteed-deformed [`TupleBatch`]es of flat typed
//! [`sift_vec::OwnedColVec`] columns.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` / `f64::mul_add`.

pub mod test_suites_records;
pub mod test_store_records;
pub mod two_plan_bridges_wire_types;
pub mod two_bridge_wire_types;
pub mod unnest_plan_wire_types;
pub mod unnest_join_wire_types;
pub mod abi_vec_wire_types;
pub mod win_tseries_wire_types;
pub mod win_stream_wire_types;
pub mod win_plan_exports_wire_types;
pub mod win_datebin_wire_types;
pub mod filter_sip_wire_types;
pub mod filter_periodic_wire_types;
pub mod spill_rows_wire_types;
pub mod par_exec_bridges_wire_types;
pub mod f2_proj_abi_types;
pub mod shared_plan_order_bsort_abi_types;
pub mod shared_plan_ir_shape_refuse_abi_types;
pub mod abi_consts;
pub mod agg_tail;
pub mod argext;
pub mod bounds;
pub mod distinct_pack;
pub mod filter;
pub mod inset;
pub mod join_exec_driver;
pub mod open_scan;
pub mod par;
pub mod par_abi_consts;
pub mod par_abi_types;
pub mod sip;
pub mod spec_abi_types;
pub mod star_lazy_index;
pub mod sweep_plan;
pub mod topn;
pub mod topn_scan;
pub mod tseries_fast;
pub mod unnest;
pub mod win;
pub mod win_datebin_calc;
pub mod win_topn_abi_types;

pub use sip::{
    SIP_ADAPT_WARMUP_BATCHES, SIP_DISABLE_HIT_RATE, SIP_EXACT_MAX, SIP_REENABLE_HIT_RATE,
    SIP_REPROBE_GRANULES, SipFilter,
};
/// Child input identifier for multi-input plans.
pub type ChildId = u32;
pub use topn::tourn::{TOURN_MAX_K, TOURN_MAX_KEYS, TournUnitKind, f64_order_i64};
pub use tseries_fast::{DateBinStatus, datebin_row};
pub use win::datebin::numavg_exact_pg;
