use crate::cd::compact::CSiftColDeltaEntryHdr;
use crate::common::SIFT_PD_TID_MASK;
use crate::types::CPendDelRec;
use core::ffi::c_int;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::externs::sift_host_alloc_huge;
use sift_pg_base::c::{sift_host_free, sift_host_realloc};

const REALLOC_CAP: usize = 512 << 20;

#[inline]
const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

unsafe fn cx_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { sift_host_alloc_huge(cx, bytes.max(1), align, false, &mut eb) };
    if p.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast())
}

pub(super) unsafe fn cx_resize_array<T>(
    cx: *mut HostMemCtx,
    old: *mut T,
    old_len: usize,
    new_cap: usize,
) -> Result<*mut T, SiftError> {
    let new_bytes = new_cap
        .checked_mul(size_of::<T>())
        .ok_or_else(|| SiftError::oom("chain log allocation overflow", String::new()))?;
    if old.is_null() {
        return Ok(unsafe { cx_alloc_huge(cx, new_bytes, align_of::<T>())? }.cast());
    }
    if new_bytes <= REALLOC_CAP {
        let mut eb = SiftErrBuf::default();
        let p =
            unsafe { sift_host_realloc(old.cast(), ptr::null_mut(), new_bytes.max(1), &mut eb) };
        if p.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        return Ok(p.cast());
    }
    let next = unsafe { cx_alloc_huge(cx, new_bytes, align_of::<T>())? }.cast::<T>();
    if old_len > 0 {
        unsafe { sift_pg_base::guard::copy_opt(old, next, old_len) };
    }
    unsafe { sift_host_free(old) };
    Ok(next)
}

/// Compact per-slot chain log row index allocated inside the slot's PostgreSQL
/// `MemoryContext` so `sift_cache` accounting and eviction see its true footprint.
pub(super) struct PgRowIndex {
    mask: u32,
    newest: *mut i32,
    prev: *mut i32,
}

impl PgRowIndex {
    pub(super) const fn empty() -> Self {
        Self {
            mask: 0,
            newest: ptr::null_mut(),
            prev: ptr::null_mut(),
        }
    }

    #[inline]
    pub(super) unsafe fn add(&mut self, key: u64, rec: i32) {
        let bucket = (fmix64(key) as u32 & self.mask) as usize;
        unsafe {
            *self.prev.add(rec as usize) = *self.newest.add(bucket);
            *self.newest.add(bucket) = rec;
        }
    }

    #[inline]
    pub(super) unsafe fn set_skipped(&mut self, rec: i32) {
        unsafe { *self.prev.add(rec as usize) = -1 };
    }

    pub(super) unsafe fn reserve_cd(
        &mut self,
        cx: *mut HostMemCtx,
        headers: *const CSiftColDeltaEntryHdr,
        n: usize,
        room: usize,
    ) -> Result<(), SiftError> {
        let cap = room.max(16).next_power_of_two();
        self.prev = unsafe { cx_resize_array(cx, self.prev, n, room)? };
        if !self.newest.is_null() {
            unsafe { sift_host_free(self.newest) };
            self.newest = ptr::null_mut();
        }
        self.newest =
            unsafe { cx_alloc_huge(cx, cap * size_of::<i32>(), align_of::<i32>())? }.cast();
        unsafe {
            sift_pg_base::guard::opt_slice_mut(self.newest.cast::<u8>(), cap * size_of::<i32>())
                .fill(0xff)
        };
        self.mask = (cap - 1) as u32;
        for i in 0..n {
            let key = unsafe { (*headers.add(i)).tid() & SIFT_PD_TID_MASK };
            unsafe { self.add(key, i as i32) };
        }
        Ok(())
    }

    pub(super) unsafe fn reserve_pd(
        &mut self,
        cx: *mut HostMemCtx,
        n: usize,
    ) -> Result<(), SiftError> {
        let cap = n.max(16).next_power_of_two();
        self.prev = unsafe { cx_resize_array(cx, self.prev, 0, n.max(1))? };
        if !self.newest.is_null() {
            unsafe { sift_host_free(self.newest) };
            self.newest = ptr::null_mut();
        }
        self.newest =
            unsafe { cx_alloc_huge(cx, cap * size_of::<i32>(), align_of::<i32>())? }.cast();
        unsafe {
            sift_pg_base::guard::opt_slice_mut(self.newest.cast::<u8>(), cap * size_of::<i32>())
                .fill(0xff)
        };
        self.mask = (cap - 1) as u32;
        Ok(())
    }

    #[inline]
    pub(super) unsafe fn newest_cd(
        &self,
        headers: *const CSiftColDeltaEntryHdr,
        key: u64,
    ) -> c_int {
        if self.newest.is_null() {
            return -1;
        }
        let mut i = unsafe { *self.newest.add((fmix64(key) as u32 & self.mask) as usize) };
        while i >= 0 && unsafe { (*headers.add(i as usize)).tid() & SIFT_PD_TID_MASK } != key {
            i = unsafe { *self.prev.add(i as usize) };
        }
        i
    }

    #[inline]
    pub(super) unsafe fn prev_cd(
        &self,
        headers: *const CSiftColDeltaEntryHdr,
        idx: c_int,
    ) -> c_int {
        if self.prev.is_null() || idx < 0 {
            return -1;
        }
        let key = unsafe { (*headers.add(idx as usize)).tid() & SIFT_PD_TID_MASK };
        let mut i = unsafe { *self.prev.add(idx as usize) };
        while i >= 0 && unsafe { (*headers.add(i as usize)).tid() & SIFT_PD_TID_MASK } != key {
            i = unsafe { *self.prev.add(i as usize) };
        }
        i
    }

    #[inline]
    pub(super) unsafe fn newest_pd(&self, deletes: *const CPendDelRec, key: u64) -> c_int {
        if self.newest.is_null() {
            return -1;
        }
        let mut i = unsafe { *self.newest.add((fmix64(key) as u32 & self.mask) as usize) };
        while i >= 0 && unsafe { (*deletes.add(i as usize)).tid & SIFT_PD_TID_MASK } != key {
            i = unsafe { *self.prev.add(i as usize) };
        }
        i
    }

    #[inline]
    pub(super) unsafe fn prev_pd(&self, deletes: *const CPendDelRec, idx: c_int) -> c_int {
        if self.prev.is_null() || idx < 0 {
            return -1;
        }
        let key = unsafe { (*deletes.add(idx as usize)).tid & SIFT_PD_TID_MASK };
        let mut i = unsafe { *self.prev.add(idx as usize) };
        while i >= 0 && unsafe { (*deletes.add(i as usize)).tid & SIFT_PD_TID_MASK } != key {
            i = unsafe { *self.prev.add(i as usize) };
        }
        i
    }
}
