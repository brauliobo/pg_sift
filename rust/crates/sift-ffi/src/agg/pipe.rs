use crate::agg::exec::abi::spec::CSiftAggPipe;
use crate::agg::plan::node::pipe::PipeBridge;
use sift_agg_vexpr::pipe::{run_finish, run_pipe, run_unmatched};
use sift_host::SiftError;
pub(crate) fn pipe_run_host(p: *mut CSiftAggPipe, fact: usize, bs: usize) -> Result<(), SiftError> {
    run_pipe(&mut PipeBridge::new(p, true), fact, bs)
}
pub(crate) fn pipe_run_host_unmatched(
    p: *mut CSiftAggPipe,
    d: usize,
    dim: usize,
) -> Result<(), SiftError> {
    run_unmatched(&mut PipeBridge::new(p, true), d, dim)
}
pub(crate) fn pipe_run_host_finish(p: *mut CSiftAggPipe) -> Result<(), SiftError> {
    run_finish(&mut PipeBridge::new(p, true))
}
