//! Hooks into `sift-ffi`'s agg side.

crate::agg_exec_hooks! {
    agg: AggHooks;
    #[cfg(feature = "host-pg")] [] safe fn nan_next_mask(op: usize) -> u8;
    #[cfg(feature = "host-pg")] [] safe fn pipe_run_host(p: *mut crate::abi::spec::CSiftAggPipe, fact: usize, bs: usize) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn pipe_run_host_finish(p: *mut crate::abi::spec::CSiftAggPipe) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn pipe_run_host_unmatched(p: *mut crate::abi::spec::CSiftAggPipe, d: usize, dim: usize) -> Result<(), sift_host::SiftError>;
}
