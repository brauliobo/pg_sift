use core::mem::{MaybeUninit, align_of, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::externs::sift_host_alloc_huge;
use sift_pg_base::c::{sift_host_free, sift_host_realloc};
use sift_pg_base::pg::McxtRef;
use sift_table_f2::row_index::{RowChains, link};

const REALLOC_CAP: usize = 512 << 20;

pub(super) struct ChainArray<T> {
    data: *mut MaybeUninit<T>,
    capacity: usize,
}
impl<T: Copy> ChainArray<T> {
    pub(super) const fn empty() -> Self {
        Self { data: ptr::null_mut(), capacity: 0 }
    }
    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }
    pub(super) unsafe fn reserve(
        &mut self,
        cx: McxtRef<'_>,
        initialized: usize,
        count: usize,
    ) -> Result<(), SiftError> {
        if count <= self.capacity {
            return Ok(());
        }
        let bytes = count
            .checked_mul(size_of::<T>())
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or_else(|| SiftError::oom("chain log allocation overflow", String::new()))?;
        let mut eb = SiftErrBuf::default();
        let replace = self.data.is_null() || bytes > REALLOC_CAP;
        let data = if replace {
            unsafe { sift_host_alloc_huge(cx.as_ptr(), bytes, align_of::<T>(), false, &mut eb) }
                .cast::<MaybeUninit<T>>()
        } else {
            unsafe { sift_host_realloc(self.data.cast(), ptr::null_mut(), bytes, &mut eb) }.cast()
        };
        if data.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        if replace && !self.data.is_null() {
            unsafe {
                sift_pg_base::guard::copy_opt(self.data, data, initialized);
                sift_host_free(self.data);
            }
        }
        self.data = data;
        self.capacity = count;
        Ok(())
    }
    pub(super) fn slots(&mut self) -> &mut [MaybeUninit<T>] {
        unsafe { sift_pg_base::guard::opt_slice_mut(self.data, self.capacity) }
    }
    pub(super) unsafe fn prefix(&self, len: usize) -> &[T] {
        assert!(len <= self.capacity);
        unsafe { sift_pg_base::guard::opt_slice(self.data.cast(), len) }
    }
}

impl ChainArray<i32> {
    unsafe fn heads(&mut self) -> &mut [i32] {
        unsafe { sift_pg_base::guard::opt_slice_mut(self.data.cast(), self.capacity) }
    }
}

/// Compact per-slot chain log row index allocated inside the slot's PostgreSQL
/// `MemoryContext` so `sift_cache` accounting and eviction see its true footprint.
pub(super) struct PgRowIndex {
    newest: ChainArray<i32>,
    prev: ChainArray<i32>,
}

impl PgRowIndex {
    pub(super) const fn empty() -> Self {
        Self { newest: ChainArray::empty(), prev: ChainArray::empty() }
    }

    pub(super) unsafe fn reserve(
        &mut self,
        cx: McxtRef<'_>,
        room: usize,
        tids: impl Iterator<Item = Option<u64>>,
    ) -> Result<(), SiftError> {
        let cap = room.max(16).next_power_of_two();
        unsafe {
            self.prev.reserve(cx, 0, room)?;
            self.newest.reserve(cx, 0, cap)?;
        }
        self.newest.slots().fill(MaybeUninit::new(-1));
        let heads = unsafe { self.newest.heads() };
        let prev = self.prev.slots();
        for (i, tid) in tids.enumerate() {
            prev[i].write(link(heads, i as i32, tid));
        }
        Ok(())
    }

    pub(super) unsafe fn add(&mut self, tid: u64, rec: i32) {
        let heads = unsafe { self.newest.heads() };
        let older = link(heads, rec, Some(tid));
        self.prev.slots()[rec as usize].write(older);
    }

    pub(super) unsafe fn chains<'a, T>(&'a self, records: &'a [T], tid: fn(&T) -> u64) -> RowChains<'a, T> {
        RowChains {
            heads: unsafe { self.newest.prefix(self.newest.capacity()) },
            prev: unsafe { self.prev.prefix(records.len()) },
            records,
            tid,
        }
    }
}
