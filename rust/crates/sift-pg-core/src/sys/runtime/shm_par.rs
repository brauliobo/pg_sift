use core::ffi::{c_char, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_shm::morsel::atomic_raise_u64;
const LATCH_IDLE: u32 = 0;
const LATCH_WRITING: u32 = 1;
const LATCH_SET: u32 = 2;
/// C-ABI mirror of `SiftArena` in `src/core/sift.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CShmArena {
    pub(crate) base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}
#[inline]
pub(crate) unsafe fn arena_alloc_raw(arena: &mut CShmArena, n: usize, align: usize) -> *mut u8 {
    let pad = (arena.base as usize).wrapping_add(arena.used).wrapping_neg() & (align - 1);
    let need = match pad.checked_add(n) {
        Some(v) if v <= arena.cap.saturating_sub(arena.used) => v,
        _ => return ptr::null_mut(),
    };
    let off = arena.used + pad;
    arena.used += need;
    arena.high_water = arena.high_water.max(arena.used);
    unsafe { arena.base.add(off) }
}
#[inline]
pub(crate) unsafe fn arena_alloc0_raw(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    let p = unsafe { arena_alloc_raw(&mut *a, n, align) };
    if !p.is_null() && n > 0 {
        unsafe { sift_pg_base::guard::opt_slice_mut(p, n).fill(0) };
    }
    p
}
impl CShmArena {
    /// # Safety
    /// `base` points to `cap` writable bytes that live as long as the arena is used.
    #[inline]
    pub const unsafe fn from_raw(base: *mut u8, cap: usize) -> Self {
        Self { base, cap, used: 0, high_water: 0 }
    }
    #[inline]
    /// # Safety
    /// The arena bounds describe live, exclusively writable storage and alignment is a power of two.
    pub unsafe fn alloc(&mut self, n: usize, align: usize, zero: bool) -> *mut c_void {
        unsafe { if zero { arena_alloc0_raw(self, n, align) } else { arena_alloc_raw(self, n, align) }.cast() }
    }
    /// `n` zero values.
    ///
    /// # Safety
    /// The arena is not reset, and its memory lives, as long as the slice is used.
    pub unsafe fn slice<'a, T: FromZeros>(&mut self, n: usize) -> Option<&'a mut [T]> {
        let p = unsafe { self.alloc(n.checked_mul(size_of::<T>())?, align_of::<T>(), true) }.cast::<T>();
        // SAFETY: the memory is new, aligned and zero, which is a value of `T`; the caller keeps it.
        (!p.is_null()).then(|| unsafe { opt_slice_mut(p, n) })
    }
}
/// C-ABI mirror of `SiftErr` in `src/core/sift.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CShmErr {
    pub code: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub hint: *const c_char,
    pub msg: [u8; 96],
}
sift_pg_base::from_zeros!(CShmErr);
/// C-ABI mirror of `SiftErrLatch` in `src/core/sift.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CShmErrLatch {
    pub state: AtomicU32,
    pub first: CShmErr,
}
pub unsafe extern "C" fn sift_errlatch_init(latch: *mut CShmErrLatch) {
    if !latch.is_null() {
        unsafe { (&raw mut (*latch).state).write(AtomicU32::new(LATCH_IDLE)) };
    }
}
pub unsafe extern "C" fn sift_errlatch_post(latch: *mut CShmErrLatch, err: *const CShmErr) -> bool {
    if latch.is_null() || err.is_null() {
        return false;
    }
    // SAFETY: Only the winner writes the payload. Readers wait for the release store.
    unsafe {
        let state = &(*latch).state;
        if state.compare_exchange(LATCH_IDLE, LATCH_WRITING, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return false;
        }
        (&raw mut (*latch).first).write(err.read());
        state.store(LATCH_SET, Ordering::Release);
        true
    }
}
pub unsafe extern "C" fn sift_errlatch_peek(latch: *const CShmErrLatch) -> bool {
    !latch.is_null() && unsafe { (*latch).state.load(Ordering::Relaxed) != LATCH_IDLE }
}
pub unsafe extern "C" fn sift_errlatch_get(latch: *const CShmErrLatch, err: *mut CShmErr) -> bool {
    if latch.is_null() || err.is_null() {
        return false;
    }
    unsafe {
        if (*latch).state.load(Ordering::Acquire) != LATCH_SET {
            return false;
        }
        err.write((&raw const (*latch).first).read());
        true
    }
}
pub unsafe extern "C" fn sift_err_fill(err: *mut CShmErr, code: u32, arg0: u32, arg1: u32, msg: *const c_char) {
    let Some(err) = (unsafe { err.as_mut() }) else {
        return;
    };
    *err = sift_pg_base::zero::FromZeros::new_zeroed();
    err.code = code;
    err.arg0 = arg0;
    err.arg1 = arg1;
    if !msg.is_null() {
        let cap = err.msg.len() - 1;
        let mut n = 0usize;
        for idx in 0..cap {
            let b = unsafe { *msg.cast::<u8>().add(idx) };
            if b == 0 {
                break;
            }
            err.msg[idx] = b;
            n = idx + 1;
        }
        err.msg[n] = 0;
    }
}
/// C-ABI mirror of `SiftAtomicBound` in `src/core/sift.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicBound {
    pub key: AtomicU64,
}
impl CAtomicBound {
    #[inline]
    pub fn load(&self) -> u64 {
        self.key.load(Ordering::Relaxed)
    }
    /// Sets the key to `key`, unless it is larger.
    #[inline]
    pub fn raise(&self, key: u64) {
        let _ = atomic_raise_u64(&self.key, key);
    }
}
pub unsafe extern "C" fn sift_bound_init(b: *mut CAtomicBound, key: u64) {
    if let Some(b) = unsafe { b.as_ref() } {
        b.key.store(key, Ordering::Relaxed);
    }
}
pub unsafe extern "C" fn sift_bound_load(b: *const CAtomicBound) -> u64 {
    unsafe { b.as_ref() }.map_or(0, CAtomicBound::load)
}
pub unsafe extern "C" fn sift_bound_raise(b: *mut CAtomicBound, key: u64) {
    if let Some(b) = unsafe { b.as_ref() } {
        b.raise(key);
    }
}
pub extern "C" fn sift_bound_key_i64(v: i64, desc: bool) -> u64 {
    let up = (v as u64) ^ (1u64 << 63);
    if desc { up } else { !up }
}
pub fn sift_bound_i64(key: u64, desc: bool) -> i64 {
    let up = if desc { key } else { !key };
    (up ^ (1u64 << 63)) as i64
}
pub extern "C" fn sift_bound_key_f32(v: f32) -> u64 {
    let u = v.to_bits();
    let k = if (u & 0x8000_0000) != 0 { !u } else { u | 0x8000_0000 };
    u64::from(k)
}
pub extern "C" fn sift_bound_f32(key: u64) -> f32 {
    let u = key as u32;
    let bits = if (u & 0x8000_0000) != 0 { u & 0x7fff_ffff } else { !u };
    f32::from_bits(bits)
}
