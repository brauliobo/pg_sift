use core::mem::size_of;
use sift_agg_exec::par::kept_rows::TextMemory;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::zero_slice;
pub use sift_pg_core::sys::runtime::shm_par::CShmArena as CSiftArena;
/// Room of an arena for texts, cleared only as far as they reach.
#[repr(C)]
#[derive(Debug)]
pub struct ArenaText {
    base: *mut u8,
    limit: usize,
    ready: usize,
}
impl ArenaText {
    /// Room for `limit` bytes of text.
    ///
    /// # Safety
    /// The arena is not reset, and its memory lives, as long as the result is used.
    pub unsafe fn in_arena(arena: &mut CSiftArena, limit: usize) -> Option<Self> {
        let base = unsafe { arena.alloc(limit, 1, false) }.cast::<u8>();
        (!base.is_null()).then_some(Self { base, limit, ready: 0 })
    }
}
impl TextMemory for ArenaText {
    fn limit(&self) -> usize {
        self.limit
    }
    fn bytes(&self) -> &[u8] {
        // SAFETY: `in_arena` reserved the memory, and `reach` wrote these bytes.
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
const _: () = assert!(size_of::<CSiftArena>() == 32);
