use core::mem::MaybeUninit;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::externs::sift_host_alloc_huge;
use sift_pg_base::c::{sift_host_free, sift_host_realloc};
use sift_table_f2::row_index::{RowChains, link};

const REALLOC_CAP: usize = 512 << 20;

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

    pub(super) unsafe fn reserve(
        &mut self,
        cx: *mut HostMemCtx,
        room: usize,
        tids: impl Iterator<Item = Option<u64>>,
    ) -> Result<(), SiftError> {
        let cap = room.max(16).next_power_of_two();
        self.prev = unsafe { cx_resize_array(cx, self.prev, 0, room.max(1))? };
        if !self.newest.is_null() {
            unsafe { sift_host_free(self.newest) };
            self.newest = ptr::null_mut();
        }
        self.newest =
            unsafe { cx_alloc_huge(cx, cap * size_of::<i32>(), align_of::<i32>())? }.cast();
        self.mask = (cap - 1) as u32;
        unsafe { self.newest.write_bytes(0xff, cap) };
        let heads = unsafe { sift_pg_base::guard::opt_slice_mut(self.newest, cap) };
        let prev = unsafe {
            sift_pg_base::guard::opt_slice_mut(self.prev.cast::<MaybeUninit<i32>>(), room)
        };
        for (i, tid) in tids.enumerate() {
            prev[i].write(link(heads, i as i32, tid));
        }
        Ok(())
    }

    pub(super) unsafe fn add(&mut self, tid: u64, rec: i32) {
        let heads =
            unsafe { sift_pg_base::guard::opt_slice_mut(self.newest, self.mask as usize + 1) };
        let older = link(heads, rec, Some(tid));
        unsafe { self.prev.add(rec as usize).write(older) };
    }

    pub(super) unsafe fn chains<'a, T>(
        &'a self,
        records: &'a [T],
        tid: fn(&T) -> u64,
    ) -> RowChains<'a, T> {
        RowChains {
            heads: unsafe { sift_pg_base::guard::opt_slice(self.newest, self.mask as usize + 1) },
            prev: unsafe { sift_pg_base::guard::opt_slice(self.prev, records.len()) },
            records,
            tid,
        }
    }
}
