#![forbid(unsafe_code)]
//! Control-flow-inverted vectorized execution engines (`sift-agg-exec`).
//!
//! Zero reentrant PostgreSQL `ExecProcNode` callbacks: every engine is a non-reentrant
//! pollable state machine implementing [`PollEngine`] and returning [`StepAction`].
//! Child tuples are pushed as guaranteed-deformed [`TupleBatch`]es of flat typed
//! [`sift_vec::OwnedColVec`] columns.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` / `f64::mul_add`.

pub mod agg_tail;
pub mod argext;
pub mod bounds;
pub mod explain;
pub mod filter_ops;
pub mod inset;
pub mod join_exec_driver;
pub mod open_scan;
pub mod par;
pub mod sip;
pub mod star_lazy_index;
pub mod stats;
pub mod step;
pub mod stream;
pub mod topn;
pub mod topn_scan;
pub mod tseries_fast;
pub mod unnest_dead;
pub mod unnest_emit;
pub mod unnest_exists;
pub mod unnest_leaf;
pub mod unnest_path;
pub mod unnest_plan;
pub mod unnest_plan_exec;
pub mod unnest_test;
pub mod win;

pub use sip::{
    SIP_ADAPT_WARMUP_BATCHES, SIP_DISABLE_HIT_RATE, SIP_EXACT_MAX, SIP_REENABLE_HIT_RATE,
    SIP_REPROBE_GRANULES, SipFilter,
};
pub use step::{ChildId, PollEngine, StepAction, TupleBatch};
pub use stream::{SiftStreamEngine, SiftStreamSpec};
pub use topn::tourn::{TOURN_MAX_K, TOURN_MAX_KEYS, TournUnitKind, f64_order_i64};
pub use tseries_fast::{DateBinStatus, datebin_row};
pub use win::datebin::numavg_exact_pg;
