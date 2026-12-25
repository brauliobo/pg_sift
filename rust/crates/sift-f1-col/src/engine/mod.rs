#![forbid(unsafe_code)]

//! Unified Analytical Engine Bridge for Format 1 (`src/col/f1_engine/*`).
//!
//! - [`preagg_sinks`]: Composable `F1UnitSinkChain` (`DictCountSink` -> `RangeCountSink` ->
//!   `KtabSink` -> `CubeSink`).
//! - [`gorder`]: Multi-segment global-order Top-N cursor & tie-group walk (`GOrderCursor`, `GOrderWalk`).
//! - [`unnest`]: Shredded array/JSONB unnest execution with fused arms and overflow fallback.
//! - [`hybrid`]: BM25 `TidBridge` hybrid narrowing + `CardStatsView` cardinality statistics view.

pub mod gorder;
pub mod hybrid;
pub mod preagg_eval;
pub mod preagg_sinks;
pub mod unnest;

pub use gorder::*;
pub use hybrid::*;
pub use preagg_sinks::*;
pub use unnest::*;
