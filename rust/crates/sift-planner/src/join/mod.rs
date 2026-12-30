//! Fact + up to 16 dimension star-join decomposition, key pushdown, non-fanout
//! & uniqueness proofs, ASOF / Grace / period / series / batch-agg join planning,
//! and raising-eval-order preservation (`src/agg/join/*`, `src/agg/star/*`).

pub mod asof_exec;
pub mod batch_agg;
pub mod empty_reads;
pub mod exec;
pub mod order_plan;
pub mod pair_period;
pub mod shape_cost;
pub mod shape_plan;
pub mod shared_dim;
