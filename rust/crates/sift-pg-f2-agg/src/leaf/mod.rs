//! Format 2 aggregation PostgreSQL leaf ops, bridges, and trampolines.

pub(crate) use sift_pg_f2_storage::storage::leaf_bridge as bridge;
pub mod ops;
pub mod pg_bridge_a;
pub mod pg_bridge_a2;
pub mod pg_bridge_a3;
pub mod pg_bridge_b;
pub mod pg_leaf;
pub mod pg_leaf_ext;
pub mod pg_req;
pub mod trampolines;
pub mod trampolines_ext;
