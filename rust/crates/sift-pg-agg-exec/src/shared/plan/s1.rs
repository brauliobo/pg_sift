use crate::guard::run_ffi;
use core::ptr;
use sift_host::SiftError;
#[inline]
pub unsafe fn s1_pg_call<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = default;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}
/// C-ABI envelope matching `S1Io` (`src/host_pg/agg_plan_leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct S1Io {
    pub a: [u64; 6],
    pub i: [i64; 4],
    pub f: [f64; 4],
    pub out: [u64; 4],
}
