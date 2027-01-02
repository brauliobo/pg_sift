use super::HostArray;
use core::ptr;
pub use sift_abi::ffi::CSiftExtent as SiftExtent;
use sift_host::SiftError;

/// Growable list of extents (`src/core/extent.h` `SiftExtVec`).
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftExtVec {
    pub ext: *mut SiftExtent,
    pub n: i32,
    pub cap: i32,
}

impl SiftExtVec {
    /// # Safety
    /// The vector owns its host allocation, with n initialized elements and cap slots.
    pub fn release_list(&mut self) -> ReleaseExtents<'_> {
        ReleaseExtents { data: &mut self.ext, len: &mut self.n, cap: Some(&mut self.cap) }
    }
}

/// Some release lists store only the pointer and length in their C descriptor.
#[derive(Debug)]
pub struct ReleaseExtents<'a> {
    data: &'a mut *mut SiftExtent,
    len: &'a mut i32,
    cap: Option<&'a mut i32>,
}
impl<'a> ReleaseExtents<'a> {
    /// # Safety
    /// Both slots are exclusive for 'a and describe a live host allocation or an empty list.
    pub unsafe fn from_raw(data: *mut *mut SiftExtent, len: *mut i32) -> Option<Self> {
        unsafe { Some(Self { data: data.as_mut()?, len: len.as_mut()?, cap: None }) }
    }
    /// # Safety
    /// `ext` holds `n` initialized extents, or `n` is not positive.
    pub unsafe fn append_parts(&mut self, ext: *const SiftExtent, n: i32) -> Result<(), SiftError> {
        self.append(unsafe { sift_pg_base::guard::opt_slice(ext, n.max(0) as usize) })
    }
    pub fn append(&mut self, src: &[SiftExtent]) -> Result<(), SiftError> {
        if src.is_empty() {
            return Ok(());
        }
        let Ok(old) = usize::try_from(*self.len) else {
            return Err(SiftError::invariant("negative extent count"));
        };
        let Some(total) = old.checked_add(src.len()).and_then(|n| i32::try_from(n).ok()) else {
            return Err(SiftError::range("extent count overflow"));
        };
        unsafe {
            if self.cap.as_deref().is_none_or(|&cap| cap < total) {
                let cap = (total as usize + usize::from(self.cap.is_none()))
                    .max(16)
                    .next_power_of_two()
                    .min(i32::MAX as usize);
                HostArray::borrow(ptr::null_mut(), self.data, old).grow(cap)?;
                if let Some(slot) = self.cap.as_deref_mut() {
                    *slot = cap as i32;
                }
            }
            sift_pg_base::guard::opt_slice_mut(*self.data, total as usize)[old..].copy_from_slice(src);
        }
        *self.len = total;
        Ok(())
    }
    pub fn drain(&mut self, src: ReleaseExtents<'_>) -> Result<(), SiftError> {
        unsafe { self.append_parts(*src.data, *src.len)? };
        *src.len = 0;
        Ok(())
    }
}
