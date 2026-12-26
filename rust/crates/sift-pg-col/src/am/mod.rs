//! Columnar AM host hooks, SQL entrypoints, and trampolines.

pub mod connection_api;
pub mod connection_journal;
pub mod index_api;
pub mod index_maintenance;
pub mod index_options;
pub mod orchestration;
pub mod predicate_values;
pub mod relation_access;
pub mod relation_schema;
pub mod sql;
pub mod tramps;

pub use connection_api as tramps_c;
pub use index_api as tramps_b;
pub use index_options as host_b;
