use super::host_grow_copy;
use core::mem::{align_of, size_of};
use core::ptr;
pub use sift_abi::ffi::CSiftExtent as SiftExtent;

/// Growable list of extents (`src/core/extent.h` `SiftExtVec`).
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftExtVec {
    pub ext: *mut SiftExtent,
    pub n: i32,
    pub cap: i32,
}

impl SiftExtVec {
    /// The vector must exclusively own its host allocation and describe its initialized prefix.
    pub unsafe fn push(&mut self, e: SiftExtent) {
        if self.n == self.cap {
            let cap = self.cap.saturating_mul(2).max(16);
            if cap <= self.n {
                return;
            }
            let grown = unsafe {
                host_grow_copy(
                    ptr::null_mut(),
                    self.ext.cast(),
                    self.n as usize * size_of::<SiftExtent>(),
                    cap as usize * size_of::<SiftExtent>(),
                    align_of::<SiftExtent>(),
                )
            };
            if grown.is_null() {
                return;
            }
            self.ext = grown.cast();
            self.cap = cap;
        }
        unsafe { self.ext.add(self.n as usize).write(e) };
        self.n += 1;
    }
}

/// A host-owned release list whose C descriptor stores no capacity.
#[derive(Debug)]
pub struct ReleaseExtents<'a> {
    data: &'a mut *mut SiftExtent,
    len: &'a mut i32,
}
impl<'a> ReleaseExtents<'a> {
    /// Both slots must be exclusive for 'a and describe a live host allocation or an empty list.
    pub unsafe fn from_raw(data: *mut *mut SiftExtent, len: *mut i32) -> Option<Self> {
        unsafe { Some(Self { data: data.as_mut()?, len: len.as_mut()? }) }
    }
    pub fn append(&mut self, src: &[SiftExtent]) {
        if src.is_empty() {
            return;
        }
        let Ok(old) = usize::try_from(*self.len) else { return };
        let Some(total) = old.checked_add(src.len()).and_then(|n| i32::try_from(n).ok()) else { return };
        let cap = (total as usize + 1).max(16).next_power_of_two();
        unsafe {
            let dst = host_grow_copy(
                ptr::null_mut(),
                self.data.cast(),
                old * size_of::<SiftExtent>(),
                cap * size_of::<SiftExtent>(),
                align_of::<SiftExtent>(),
            )
            .cast::<SiftExtent>();
            if dst.is_null() {
                return;
            }
            sift_pg_base::guard::write_slice(dst.add(old), src);
            *self.data = dst;
            *self.len = total;
        }
    }
    /// The vector must have a live initialized prefix separate from the destination.
    pub unsafe fn drain(&mut self, v: &mut SiftExtVec) {
        self.append(unsafe { sift_pg_base::guard::opt_slice(v.ext, v.n.max(0) as usize) });
        v.n = 0;
    }
}
