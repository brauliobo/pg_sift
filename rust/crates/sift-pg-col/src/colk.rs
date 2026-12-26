//! Active column-kernel dispatch table, shared by the columnar kernels and their callers.

use core::sync::atomic::AtomicPtr;

use sift_pg_core::sys::simd::col_kern::{COLK_SCALAR_TABLE, SiftColKernels};

/// Exported scalar `SiftColKernels` table (`sift_col_kernels_scalar`).
#[unsafe(no_mangle)]
pub static sift_col_kernels_scalar: SiftColKernels = COLK_SCALAR_TABLE;

/// Active global column-kernel dispatch table pointer (`sift_colk`).
///
/// Backed by an `AtomicPtr` (identical 8-byte C pointer ABI in `.data`) so no
/// Rust-owned `static mut` exists.
#[unsafe(export_name = "sift_colk")]
pub static SIFT_COLK_STORAGE: AtomicPtr<SiftColKernels> =
    AtomicPtr::new((&raw const sift_col_kernels_scalar).cast_mut());
