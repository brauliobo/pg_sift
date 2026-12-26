//! Format 2 analytical source readers, predicates, datum sinks, store planning, and totals.

pub mod check_aux;
pub mod check_aux_api;
pub mod col_delta;
pub mod datum_sink;
pub mod derived_keys_bind;
pub mod plan_injective;
pub mod pred;
pub mod predicate_sets;
pub use predicate_sets as pred_ext;
pub mod part_reads;
pub mod qual_dim;
pub mod read;
pub use sift_pg_f2_storage::storage::source_root as root;
pub mod scan_arms;
pub mod small;
pub mod store_ops_prefetch;
pub mod store_plan;
pub mod store_prune;
pub mod store_schema_ops;
pub mod table_arms;
pub mod totals;
