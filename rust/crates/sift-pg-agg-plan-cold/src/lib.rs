//! Cold maintenance, quarantine, EXPLAIN formatting, and test SQL modules split from `sift-pg-agg-plan`.
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_plan::{hooks, ile, pg};
#[cfg(feature = "host-pg")]
pub use sift_pg_base::{abi, c, ffi_catch_or, ffi_guard, guard, try_status};
#[cfg(feature = "host-pg")]
pub mod plan {
    pub use sift_pg_agg_plan::plan::{
        abi, bridge, common, consts, cte, dim, expr, fuse, group, host, hybrid, ir, join,
        maint_types, order, par, pb, qual, rewrites, s1, scope, spill, star, tail, unnest,
    };
    pub mod cost {
        pub use sift_pg_agg_plan::plan::cost::*;
        #[cfg(feature = "testing")]
        pub mod card_test;
    }
    pub mod maint;
    pub mod node {
        pub use sift_pg_agg_plan::plan::node::*;
        pub mod explain_parallel;
        pub mod explain_stats;
    }
    pub mod quarantine;
}
#[cfg(feature = "host-pg")]
mod host_callbacks;
