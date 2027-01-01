//! agg targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::AggHooks;

pub const AGG: AggHooks = AggHooks {
    #[cfg(feature = "host-pg")]
    pipe_run_host: crate::agg::plan::node::pipe::pipe_run_host,
    #[cfg(feature = "host-pg")]
    pipe_run_host_finish: crate::agg::plan::node::pipe::pipe_run_host_finish,
    #[cfg(feature = "host-pg")]
    pipe_run_host_unmatched: crate::agg::plan::node::pipe::pipe_run_host_unmatched,
};
