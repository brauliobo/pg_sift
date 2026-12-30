//! Safe typed PostgreSQL arena / scratch allocator backed by `MCXT_ALLOC_NO_OOM`.
//!
//! Allocations never trigger PostgreSQL `ereport(ERROR)` longjmp; failures are
//! returned as `Err(SiftError)`.

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::zero::FromZeros;

use super::gateway::palloc_aligned_in_checked;

/// Allocates a zero-initialized mutable slice of `len` elements of `T` inside
/// PostgreSQL `MemoryContext` `cx` (or `CurrentMemoryContext` when `cx` is null).
///
/// Returns `Ok(&mut [])` without allocating when `len == 0`. Checks for byte-size
/// overflow before calling PostgreSQL and never triggers `ereport(ERROR)` longjmp.
#[inline]
pub fn alloc_slice_in<'a, T: FromZeros>(
    cx: *mut HostMemCtx,
    len: usize,
) -> Result<&'a mut [T], SiftError> {
    if len == 0 {
        return Ok(&mut []);
    }
    let elem_size = core::mem::size_of::<T>();
    if len > isize::MAX as usize {
        return Err(SiftError::oom(
            "allocation element count exceeds isize::MAX",
            "Reduce requested element count.",
        ));
    }
    let bytes = len
        .checked_mul(elem_size)
        .filter(|&b| b <= isize::MAX as usize)
        .ok_or_else(|| {
            SiftError::oom(
                "allocation byte size overflow",
                "Reduce requested element count.",
            )
        })?;
    let ptr = palloc_aligned_in_checked(cx, bytes, core::mem::align_of::<T>(), true)?;
    // SAFETY: `palloc_aligned_in_checked` returned a non-null, zero-initialized
    // allocation of at least `bytes` bytes aligned to `align_of::<T>()`, and
    // `T: FromZeros` guarantees all-zero bytes are a valid `T`.
    Ok(unsafe {
        {
            let ptr: *mut T = ptr.cast();
            crate::guard::opt_slice_mut(ptr, len)
        }
    })
}

/// Allocates a single zero-initialized `T` inside PostgreSQL `MemoryContext` `cx`
/// (or `CurrentMemoryContext` when `cx` is null).
///
/// Never triggers `ereport(ERROR)` longjmp; returns `Err(SiftError)` on OOM.
#[inline]
pub fn alloc_val_in<'a, T: FromZeros>(cx: *mut HostMemCtx) -> Result<&'a mut T, SiftError> {
    let ptr = palloc_aligned_in_checked(
        cx,
        core::mem::size_of::<T>(),
        core::mem::align_of::<T>(),
        true,
    )?;
    // SAFETY: `palloc_aligned_in_checked` returned a non-null, zero-initialized
    // allocation aligned to `align_of::<T>()`, and `T: FromZeros` guarantees
    // all-zero bytes are a valid `T`.
    unsafe { ptr.cast::<T>().as_mut() }.ok_or_else(|| {
        SiftError::oom(
            "out of memory",
            "Raise work_mem or reduce concurrent query memory.",
        )
    })
}
