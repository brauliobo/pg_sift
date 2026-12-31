use super::*;
/// How a parallel job ended.
#[derive(Copy, Clone, Debug)]
pub enum ParEnd {
    Whole,
    /// The memory was too small, and the job did the rest with one thread.
    Drained,
    /// A thread could not go on.
    Refused(sift_pg_core::sys::runtime::shm_par::CShmErr),
}
pub use sift_pg_core::sys::runtime::par_run::*;
pub type SiftParJobFn = unsafe extern "C" fn(worker: c_int, ctx: *mut c_void);
pub type SiftParStopFn = unsafe extern "C" fn(ctx: *mut c_void);
