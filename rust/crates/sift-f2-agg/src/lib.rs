#![forbid(unsafe_code)]
//! Format 2.0–2.5 Storage-Coupled Analytical Execution Engines (`sift-f2-agg`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `f32::mul_add`/`f64::mul_add`,
//! eliminating all historical C crash/corruption classes by construction:
//! - Exhaustive `SpineKeyKind::from_oid(typid)` (`DateI32` vs `TimestampI64`/`TimestamptzI64`)
//! - `'static` `OwnedColVec`-backed [`two_preagg::SharedDimCache`] keyed by
//!   `(part_gen, granule_id, col_idx, SharedSelId)` (no >16-partition UAF or mask aliasing)
//! - Typestate [`two_preagg::TwoPreaggBuilder`] -> [`two_preagg::TwoPreaggCtx`] with
//!   `Option<RangeDimState>` and `Option<&StarDim>`
//! - `BatchCol::ElidedByZoneProof` + RAII `FilterAllTrueGuard` in [`scan::arms_sink`]
//! - `Arc<DerivedListPart>` (`DerivedCubeBinding`) MVCC-validated sharing.

pub mod abi_consts;
pub mod agg_topn;
pub mod card_fold;
pub mod col_delta;
pub mod colstat;
pub mod core_wire_types;
pub mod f2_root;
pub mod key_buf;
pub mod map_abi_ext_wire_types;
pub mod map_preagg;
pub mod pattern_match;
pub mod preagg;
pub mod preagg_abi_types;
pub mod preagg_pred;
pub mod proj;
pub mod scan;
pub mod scope;
pub mod select;
pub mod shared_f2_agg_abi_types;
pub mod sink_slice_consts;
pub mod source_root_abi_types;
pub mod source_totals_abi_types;
pub mod stats_card_shm_wire_types;
pub mod stats_colstat_wire_types;
pub mod stats_synopsis_abi_types;
pub mod two_abi_consts;
pub mod two_abi_types;
pub mod two_preagg;
pub mod two_scope;
pub mod unnest;
pub mod unnest_run_consts;

pub use proj::{ProjPredOp, SIFT_PROJ_VET_CACHE_SZ, sort_ios_type_ok};
pub use two_preagg::SharedDimKey;

pub use pattern_match as pred_ext;
