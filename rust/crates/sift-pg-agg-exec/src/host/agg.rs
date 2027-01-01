crate::agg_exec_hooks! {
    agg: AggHooks;
    #[cfg(feature = "host-pg")] [] safe fn pipe_run_host(input: crate::pipe::exec::PipeInput<'_>, pure: bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn pipe_run_host_finish(p: sift_pg_base::pg::borrow::PgRef<'_, crate::abi::spec::CSiftAggPipe>) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn pipe_run_host_unmatched(p: sift_pg_base::pg::borrow::PgRef<'_, crate::abi::spec::CSiftAggPipe>, d: usize, dim: sift_pg_base::pg::borrow::PgRef<'_, crate::shared::plan::abi_star::CSiftStarDim>) -> Result<(), sift_host::SiftError>;
}
