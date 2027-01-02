//! Memory of a group table: a memory context of the backend, or the arena of one worker thread.
use crate::abi::vec::{allocate, resize};
use crate::c::sift_host_free;
use crate::consts::SIFT_ARENA_ALIGN;
use crate::group::cmp::CSiftArena;
use core::ffi::c_void;
use core::mem::size_of;
use core::ops::{Deref, DerefMut};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TableMem {
    arena: *mut CSiftArena,
    cx: *mut HostMemCtx,
}
sift_pg_base::from_zeros!(TableMem);
impl TableMem {
    /// # Safety
    /// The context lives as long as every buffer that is made from this value.
    pub const unsafe fn context(cx: *mut HostMemCtx) -> Self {
        Self { arena: ptr::null_mut(), cx }
    }
    /// # Safety
    /// The arena lives and is not reset as long as a buffer from this value is used, and only one thread uses it.
    pub const unsafe fn arena(arena: *mut CSiftArena) -> Self {
        Self { arena, cx: ptr::null_mut() }
    }
    crate::pg_safe_fns! {
        alloc(self, bytes: usize, align: usize, zero: bool) -> *mut c_void => {
        // SAFETY: the constructors were promised live memory.
        match { self.arena.as_mut() } {
            Some(arena) => arena.alloc(bytes, align, zero),
            None => sift_pg_base::kept::ok_or_keep_non_oom(allocate(self.cx, bytes, align, zero))
                .unwrap_or(ptr::null_mut())
                .cast(),
        }
    };
    }
}
/// A growable array. Its owner frees it: the memory outlives an error only until its context goes.
#[repr(C)]
#[derive(Debug)]
pub struct TableBuf<T> {
    mem: TableMem,
    ptr: *mut T,
    len: usize,
    cap: usize,
}
// SAFETY: zero is an empty array.
unsafe impl<T> FromZeros for TableBuf<T> {}
impl<T: Copy + FromZeros> TableBuf<T> {
    pub const fn new(mem: TableMem) -> Self {
        Self { mem, ptr: ptr::null_mut(), len: 0, cap: 0 }
    }
    /// `len` zero values, `None` when the memory is used up.
    pub fn zeroed(mem: TableMem, len: usize) -> Option<Self> {
        let ptr = mem.alloc(len.checked_mul(size_of::<T>())?, SIFT_ARENA_ALIGN, true).cast::<T>();
        (!ptr.is_null()).then_some(Self { mem, ptr, len, cap: len })
    }
    pub(super) const fn mem(&self) -> TableMem {
        self.mem
    }
    pub const fn cap(&self) -> usize {
        self.cap
    }
    crate::pg_safe_fns! {
    /// Makes room for `cap` values in all. `false`: the memory is used up, and nothing changed.
        pub grow_to(&mut self, cap: usize) -> bool => {
        if cap <= self.cap {
            return true;
        }
        let Some(bytes) = cap.checked_mul(size_of::<T>()) else { return false };
        // SAFETY: the old memory belongs to this value and holds `len` values.
        {
            let ptr = if self.mem.arena.is_null() && !self.ptr.is_null() {
                sift_pg_base::kept::ok_or_keep_non_oom(resize(self.ptr.cast(), bytes))
                    .unwrap_or(ptr::null_mut())
                    .cast::<T>()
            } else {
                let new = self.mem.alloc(bytes, align_of::<T>(), false).cast::<T>();
                if !new.is_null() {
                    copy_opt(self.ptr.cast_const(), new, self.len);
                }
                new
            };
            if ptr.is_null() {
                return false;
            }
            self.ptr = ptr;
        }
        self.cap = cap;
        true
    };
    /// Adds values behind the others. The caller made room with [`grow_to`](Self::grow_to).
        pub extend(&mut self, values: &[T]) => {
        assert!(values.len() <= self.cap - self.len, "values without room");
        // SAFETY: the room behind the values belongs to this value.
        { copy_opt(values.as_ptr(), self.ptr.add(self.len), values.len()) };
        self.len += values.len();
    };
    /// Forgets the values and holds `len` times `value`.
        pub reset(&mut self, len: usize, value: T) -> bool => {
        self.len = 0;
        if len > self.cap {
            self.free();
            if !self.grow_to(len) {
                return false;
            }
        }
        for at in 0..len {
            // SAFETY: `at` is below the capacity.
            { self.ptr.add(at).write(value) };
        }
        self.len = len;
        true
    };
        pub free(&mut self) => {
        if self.mem.arena.is_null() && !self.ptr.is_null() {
            // SAFETY: the memory came from `allocate`, and nothing refers to it.
            { sift_host_free(self.ptr) };
        }
        *self = Self::new(self.mem);
    };
    }
}
impl<T> Deref for TableBuf<T> {
    type Target = [T];
    crate::pg_safe_fns! {
    #[inline(always)]
        deref(&self) -> &[T] => { opt_slice(self.ptr, self.len) };
    }
}
impl<T> DerefMut for TableBuf<T> {
    crate::pg_safe_fns! {
    #[inline(always)]
        deref_mut(&mut self) -> &mut [T] => { opt_slice_mut(self.ptr, self.len) };
    }
}
