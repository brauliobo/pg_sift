//! agg targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::AggHooks;

pub const AGG: AggHooks = AggHooks {
    #[cfg(feature = "host-pg")]
    nan_next_mask: |op| {
        crate::sys::root::nan_fold::sift_nan_next[op].load(core::sync::atomic::Ordering::Relaxed)
    },
    #[cfg(feature = "host-pg")]
    pipe_run_host: crate::agg::pipe_host::pipe_run_host,
    #[cfg(feature = "host-pg")]
    pipe_run_host_finish: crate::agg::pipe_host::pipe_run_host_finish,
    #[cfg(feature = "host-pg")]
    pipe_run_host_unmatched: crate::agg::pipe_host::pipe_run_host_unmatched,
};
