#![forbid(unsafe_code)]

//! PostgreSQL-version-independent analytical planner intermediate
//! representation (`sift-plan-ir`).
//!
//! All IDs are dense `u32` indices into contiguous arenas inside [`QueryIr`],
//! paired with opaque [`PgNodeId`] handles resolved by the thin C host emitter.

pub mod ile_jsonb_records;
pub mod host_snapshot_records;
pub mod host_inspect_records;
pub mod pb_qual_fuse_records;
pub mod unnest_late_records;
pub mod par_coord_records;
pub mod hybrid_bitmask_wire_types;
pub mod pb_backend_sift_range_index_paths_wire_types;
pub mod pb_backend_query_node_fields_wire_types;
pub mod order_bsort_wire_types;
pub mod ir_shape_refuse_wire_types;
pub mod join_pg_wire_types;
pub mod hybrid_state_abi_types;
pub mod abi_unnest_abi_types;
pub mod unnest_host_abi_types;
pub mod join_grace_abi_types;
pub mod maint_abi_types;
pub mod agg2_time_bounds;
pub mod cte;
pub mod cte_leaf_consts;
pub mod decision;
pub mod expr;
pub mod field_descriptors;
pub mod field_ids;
pub mod flat_rewrite;
pub mod flat_rewrite_driver;
pub mod gsets_driver;
pub mod gsets_prune;
pub mod ile_pg_consts;
pub mod ir;
pub mod pb_consts;
pub mod pg_ast;
pub mod pg_ext_types;
pub mod plan_bounds;
pub mod plan_consts;
pub mod qual;
pub mod rawkey;
pub mod refusal;
pub mod refusal_tracker;
pub mod rewrite_abi_consts;
pub mod scan_quals;
pub mod shape;
pub mod store_caps;
pub mod types;
pub mod union_collapse;
pub mod union_collapse_driver;
pub mod unnest_abi_consts;

pub use decision::*;
pub use expr::*;
pub use ir::*;
pub use plan_bounds::*;
pub use qual::*;
pub use refusal::*;
pub use shape::*;
pub use store_caps::*;
pub use types::*;
