//! Portable extent list utilities replacing `src/core/extent.c`.

use core::mem::{align_of, size_of};
use core::ptr;

use super::{host_alloc_in, host_grow_copy};

/// Contiguous run of blocks (`src/core/extent.h` `SiftExtent`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SiftExtent {
    pub start: u32,
    pub nblocks: u32,
}

/// Growable list of extents (`src/core/extent.h` `SiftExtVec`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftExtVec {
    pub ext: *mut SiftExtent,
    pub n: i32,
    pub cap: i32,
}

/// Appends one extent `e` to `v`, doubling capacity from 16 in `CurrentMemoryContext`.
///
/// # Safety
/// `v` and `e` must be valid non-null pointers; `v.ext` must be null or host-allocated
/// with capacity at least `v.cap` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ext_vec_add(v: *mut SiftExtVec, e: *const SiftExtent) {
    if v.is_null() || e.is_null() {
        return;
    }
    // SAFETY: caller guarantees `v` is valid for mutation and `e` is valid for reads.
    let vec = unsafe { &mut *v };
    if vec.n == vec.cap {
        let new_cap = (vec.cap.saturating_mul(2)).max(16);
        let old_bytes = (vec.n.max(0) as usize) * size_of::<SiftExtent>();
        let new_bytes = (new_cap as usize) * size_of::<SiftExtent>();
        // SAFETY: reallocates `vec.ext` in `CurrentMemoryContext` without longjmp.
        let grown = unsafe {
            host_grow_copy(
                ptr::null_mut(),
                vec.ext.cast(),
                old_bytes,
                new_bytes,
                align_of::<SiftExtent>(),
            )
        }
        .cast::<SiftExtent>();
        if grown.is_null() {
            return;
        }
        vec.ext = grown;
        vec.cap = new_cap;
    }
    // SAFETY: `vec.n < vec.cap` and `vec.ext` has room for `vec.cap` elements.
    unsafe {
        *vec.ext.add(vec.n as usize) = *e;
    }
    vec.n += 1;
}

/// Appends `nsrc` extents from `src` to `*ext` (current count `*n`), sizing `*ext`
/// to the next power of two >= `max(16, *n + nsrc + 1)`.
///
/// # Safety
/// `ext` and `n` must be valid non-null pointers; when `nsrc > 0`, `src` must point to
/// `nsrc` readable `SiftExtent` elements, and `*ext` must be null or host-allocated with
/// at least `*n` readable elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ext_append(
    ext: *mut *mut SiftExtent,
    n: *mut i32,
    src: *const SiftExtent,
    nsrc: i32,
) {
    if ext.is_null() || n.is_null() || nsrc <= 0 || src.is_null() {
        return;
    }
    // SAFETY: caller guarantees `n` and `ext` are valid pointers.
    let cur_n = unsafe { *n };
    // SAFETY: caller guarantees `ext` is readable.
    let cur_ptr = unsafe { *ext };
    let need = (cur_n as u32)
        .wrapping_add(nsrc as u32)
        .wrapping_add(1)
        .max(16);
    let cap_elems = need.next_power_of_two() as usize;
    let bytes = cap_elems * size_of::<SiftExtent>();
    let old_bytes = (cur_n.max(0) as usize) * size_of::<SiftExtent>();

    let dst = if !cur_ptr.is_null() {
        // SAFETY: grows `*ext` in `CurrentMemoryContext` without longjmp.
        unsafe {
            host_grow_copy(
                ptr::null_mut(),
                cur_ptr.cast(),
                old_bytes,
                bytes,
                align_of::<SiftExtent>(),
            )
        }
    } else {
        // SAFETY: allocates `*ext` in `CurrentMemoryContext` without longjmp.
        unsafe { host_alloc_in(ptr::null_mut(), bytes, align_of::<SiftExtent>(), false) }
    }
    .cast::<SiftExtent>();
    if dst.is_null() {
        return;
    }
    // SAFETY: `dst` holds at least `cur_n + nsrc` elements and does not overlap `src`.
    unsafe {
        ptr::copy_nonoverlapping(src, dst.add(cur_n as usize), nsrc as usize);
        *ext = dst;
        *n = cur_n + nsrc;
    }
}

/// Drains all extents from `v` into `*ext` / `*n`, resetting `v.n` to 0.
///
/// # Safety
/// `v`, `ext`, and `n` must satisfy the preconditions of `sift_ext_append`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ext_vec_drain(
    v: *mut SiftExtVec,
    ext: *mut *mut SiftExtent,
    n: *mut i32,
) {
    if v.is_null() {
        return;
    }
    // SAFETY: caller guarantees `v` is valid for mutation.
    let vec = unsafe { &mut *v };
    // SAFETY: delegates to `sift_ext_append` with valid pointers.
    unsafe { sift_ext_append(ext, n, vec.ext, vec.n) };
    vec.n = 0;
}
