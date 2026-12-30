use super::{host_alloc_in, host_grow_copy};
use core::mem::{align_of, size_of};
use core::ptr;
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
pub unsafe fn sift_ext_vec_add(v: *mut SiftExtVec, e: *const SiftExtent) {
    unsafe {
        if v.is_null() || e.is_null() {
            return;
        }
        let vec = &mut *v;
        if vec.n == vec.cap {
            let new_cap = (vec.cap.saturating_mul(2)).max(16);
            let old_bytes = (vec.n.max(0) as usize) * size_of::<SiftExtent>();
            let new_bytes = (new_cap as usize) * size_of::<SiftExtent>();
            let grown = host_grow_copy(
                ptr::null_mut(),
                vec.ext.cast(),
                old_bytes,
                new_bytes,
                align_of::<SiftExtent>(),
            )
            .cast::<SiftExtent>();
            if grown.is_null() {
                return;
            }
            vec.ext = grown;
            vec.cap = new_cap;
        }
        *vec.ext.add(vec.n as usize) = *e;
        vec.n += 1;
    }
}
pub unsafe fn sift_ext_append(
    ext: *mut *mut SiftExtent,
    n: *mut i32,
    src: *const SiftExtent,
    nsrc: i32,
) {
    unsafe {
        if ext.is_null() || n.is_null() || nsrc <= 0 || src.is_null() {
            return;
        }
        let (cur_n, cur_ptr) = (*n, *ext);
        let need = (cur_n as u32)
            .wrapping_add(nsrc as u32)
            .wrapping_add(1)
            .max(16);
        let cap_elems = need.next_power_of_two() as usize;
        let bytes = cap_elems * size_of::<SiftExtent>();
        let old_bytes = (cur_n.max(0) as usize) * size_of::<SiftExtent>();
        let dst = if !cur_ptr.is_null() {
            host_grow_copy(
                ptr::null_mut(),
                cur_ptr.cast(),
                old_bytes,
                bytes,
                align_of::<SiftExtent>(),
            )
        } else {
            host_alloc_in(ptr::null_mut(), bytes, align_of::<SiftExtent>(), false)
        }
        .cast::<SiftExtent>();
        if dst.is_null() {
            return;
        }
        sift_pg_base::guard::copy_opt(src, dst.add(cur_n as usize), nsrc.max(0) as usize);
        *ext = dst;
        *n = cur_n + nsrc;
    }
}
pub unsafe fn sift_ext_vec_drain(v: *mut SiftExtVec, ext: *mut *mut SiftExtent, n: *mut i32) {
    unsafe {
        if v.is_null() {
            return;
        }
        let vec = &mut *v;
        sift_ext_append(ext, n, vec.ext, vec.n);
        vec.n = 0;
    }
}
