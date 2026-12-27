use core::sync::atomic::AtomicPtr;
use sift_pg_core::sys::simd::col_kern::{COLK_SCALAR_TABLE, SiftColKernels};
#[unsafe(no_mangle)]
pub static sift_col_kernels_scalar: SiftColKernels = COLK_SCALAR_TABLE;
#[unsafe(export_name = "sift_colk")]
pub static SIFT_COLK_STORAGE: AtomicPtr<SiftColKernels> =
    AtomicPtr::new((&raw const sift_col_kernels_scalar).cast_mut());
