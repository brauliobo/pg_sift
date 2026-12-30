//! Map/JSONB-element pre-aggregate engine (`src/col/f2/agg/map_preagg*.c`).
//!
//! Includes:
//! - Hybrid month/day range-dim splitting & stitching ([`month_day`])
//! - Safe `'static` entity-keyed & map-key LEFT JOIN dimension lookup caches.

pub mod contract_emit;
pub mod emit_cost;
pub mod fold_cover;
pub mod kmap;
