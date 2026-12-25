#![forbid(unsafe_code)]
//! Control-flow-inverted vectorized execution engines (`sift-agg-exec`).
//!
//! Zero reentrant PostgreSQL `ExecProcNode` callbacks: every engine is a non-reentrant
//! pollable state machine implementing [`PollEngine`] and returning [`StepAction`].
//! Child tuples are pushed as guaranteed-deformed [`TupleBatch`]es of flat typed
//! [`sift_vec::OwnedColVec`] columns.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` / `f64::mul_add`.

pub mod agg_node;
pub mod agg_tail;
pub mod argext;
pub mod bounds;
pub mod col_scan;
pub mod dim_cache;
pub mod explain;
pub mod filter_ops;
pub mod first;
pub mod inset;
pub mod join_exec_driver;
pub mod open_scan;
pub mod par;
pub mod pipe;
pub mod sip;
pub mod source;
pub mod star_lazy_index;
pub mod stats;
pub mod step;
pub mod stream;
pub mod sweep;
pub mod topn;
pub mod topn_scan;
pub mod topn_test_harness;
pub mod tseries_fast;
pub mod unnest_dead;
pub mod unnest_emit;
pub mod unnest_exists;
pub mod unnest_leaf;
pub mod unnest_path;
pub mod unnest_plan;
pub mod unnest_plan_exec;
pub mod unnest_test;
pub mod vet;
pub mod win;

pub use agg_node::{SiftAggEngine, SiftAggEngineSpec};
pub use col_scan::{ColScanEngine, ColScanSpec};
pub use dim_cache::{
    DimJoinKind, KeyedDimCache, StarDimTable, UnkeyedDimCache, encode_join_key, encode_single_val,
};
pub use explain::{ExplainProp, ExplainReport};
pub use first::{AggFirstEngine, FirstSpec, FirstStats};
pub use par::{
    ParCoordinator, ParDistRec, ParDsmHdr, ParDsmLayout, ParPlanInput, ParRecHdr, ParShape,
    ParStarPub, ParStrategy, ParSync, ParWinPartitioner, ParWireRecord, ParWorkerStats,
    RadixExchange, StdParSync, choose_strategy, compute_dsm_layout, radix_parts_for, two_stage_cap,
};
pub use pipe::gate::{BatchRaiseMasks, PipeGate, PipeGateOutcome, PipeRaiseSpec};
pub use pipe::payload::{JoinedPair, PayloadLayout, gather_joined_batch};
pub use pipe::{AggPipe, PipeBatchOutput, PipeDimSpec};
pub use sip::{
    SIP_ADAPT_WARMUP_BATCHES, SIP_DISABLE_HIT_RATE, SIP_EXACT_MAX, SIP_REENABLE_HIT_RATE,
    SIP_REPROBE_GRANULES, SipExecEngine, SipFilter, SipProbeState, SipStats,
};
pub use source::{
    CohortArmSpec, PartitionBound, PartitionPruneRange, PartitionSpec, RescanState, SourceSchema,
};
pub use stats::{CACHE_CLS_COUNT, ScanStats, VET_WHY_COUNT, VetWhy};
pub use step::{
    ChildId, EmitBatch, ExprId, PgExprResult, PgRaisedError, PollEngine, StepAction, TupleBatch,
    accept_awaited_batch, build_owned_col, col_vec_val_at, next_emit_batch, owned_col_val_at,
};
pub use stream::{SiftStreamEngine, SiftStreamSpec, StreamKeyBin};
pub use sweep::{SiftSweepEngine, SiftSweepSpec, SweepUnit};
pub use topn::tourn::{
    SiftTournSpec, SiftTournStats, SiftTournament, TOURN_MAX_K, TOURN_MAX_KEYS, TopNSchedTok,
    TopNWinRow, TournBound, TournKeyOrder, TournUnitKind, cmp_win_keys, f64_order_i64,
};
pub use topn::{TopNEngine, TopNEngineSpec};
pub use tseries_fast::{
    DATEBIN_MONTH_STRIDE, DateBin, DateBinStatus, NumAvgExact, TSeriesFastEngine, datebin_row,
    numavg_exact, ts_is_finite,
};
pub use vet::{HeapVisibility, MemVisibility, VetState, pack_tid, tid_block, tid_offset};
pub use win::datebin::numavg_exact_pg;
pub use win::partsort::{PartSort, WinSortKey, cmp_row_by_keys, rows_same_keys};
pub use win::{
    SiftWindowEngine, SiftWindowSpec, WinBoundKind, WinExcludeKind, WinFrame, WinFrameMode,
    WinFuncKind, WinFuncSpec, WinMode, WinTopKCond,
};
