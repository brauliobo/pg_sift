//! Format 2 aggregation PostgreSQL leaf ops, bridges, and trampolines.

pub mod ops;
pub mod pg_context;
pub use pg_context as pg_bridge_a;
pub mod index_access;
pub mod pg_leaf;
pub mod scan_api;
pub mod scan_planning;
pub mod scan_setup;
pub use scan_api as pg_leaf_ext;
pub mod pg_req;
pub mod scan_callbacks;
pub mod trampolines;
pub use scan_callbacks as trampolines_ext;
