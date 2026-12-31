use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_agg_exec::par::kept_rows::TextMemory;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::{FromZeros, zero_slice};
/// Room of an arena for texts, cleared only as far as they reach.
#[repr(C)]
#[derive(Debug)]
pub struct ArenaText {
    base: *mut u8,
    limit: usize,
    ready: usize,
}
impl TextMemory for ArenaText {
    fn limit(&self) -> usize {
        self.limit
    }
    fn bytes(&self) -> &[u8] {
        // SAFETY: `text` reserved the memory, and `reach` wrote these bytes.
        unsafe { opt_slice(self.base, self.ready) }
    }
    fn reach(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.limit, "a text ends behind its memory");
        // SAFETY: the bytes up to `limit` belong to this value, and those from `ready` on are written first.
        unsafe {
            if len > self.ready {
                zero_slice(self.base.add(self.ready), len - self.ready);
                self.ready = len;
            }
            opt_slice_mut(self.base, self.ready)
        }
    }
}
/// C-ABI mirror of `SiftArena` (`src/core/sift.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftArena {
    base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}
impl CSiftArena {
    /// # Safety
    /// `base` points to `cap` writable bytes that live as long as the arena is used.
    #[inline]
    pub const unsafe fn from_raw(base: *mut u8, cap: usize) -> Self {
        Self { base, cap, used: 0, high_water: 0 }
    }
    #[inline]
    pub fn alloc(&mut self, n: usize, align: usize, zero: bool) -> *mut c_void {
        let cur_addr = (self.base as usize).wrapping_add(self.used);
        let pad = cur_addr.wrapping_neg() & (align - 1);
        let avail = self.cap.saturating_sub(self.used);
        if pad > avail || n > avail - pad {
            return ptr::null_mut();
        }
        let off = self.used + pad;
        self.used = off + n;
        if self.used > self.high_water {
            self.high_water = self.used;
        }
        let p = unsafe { self.base.add(off) };
        if zero && n > 0 {
            unsafe { sift_pg_base::guard::opt_slice_mut(p, n).fill(0) };
        }
        p.cast()
    }
    /// Room for `limit` bytes of text.
    ///
    /// # Safety
    /// The arena is not reset, and its memory lives, as long as the result is used.
    pub unsafe fn text(&mut self, limit: usize) -> Option<ArenaText> {
        let base = self.alloc(limit, 1, false).cast::<u8>();
        (!base.is_null()).then_some(ArenaText { base, limit, ready: 0 })
    }
    /// `n` zero values.
    ///
    /// # Safety
    /// The arena is not reset, and its memory lives, as long as the slice is used.
    pub unsafe fn slice<'a, T: FromZeros>(&mut self, n: usize) -> Option<&'a mut [T]> {
        let p = self.alloc(n.checked_mul(size_of::<T>())?, align_of::<T>(), true).cast::<T>();
        // SAFETY: the memory is new, aligned and zero, which is a value of `T`; the caller keeps it.
        (!p.is_null()).then(|| unsafe { opt_slice_mut(p, n) })
    }
}
const _: () = assert!(size_of::<CSiftArena>() == 32);
