//! Live C-ABI cutover replacing the pure dirty-set bitset engine in
//! `src/col/f2/vacuum/vm.c`, backed by `sift-f2-compact::vm`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::vm::{SIFT_VM_ALL_VISIBLE_BITS, SIFT_VM_BLOCKS_PER_WORD, vm_blk_bit};

use crate::c_host::sift_host_free;
use crate::ffi_guard;

use super::pg_alloc_cur;

/// C-ABI mirror of `SiftVmDirtySet` in `src/col/f2/vacuum/vm.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVmDirtySet {
    pub nheap_blocks: u32,
    pub _pad0: u32,
    pub blocks: *mut u64,
    pub nonempty: *mut u64,
    pub all_dirty: bool,
    pub _pad1: [u8; 7],
}

const _: () = assert!(size_of::<CVmDirtySet>() == 32);

#[inline]
const fn vm_words(n: u64) -> usize {
    (n.saturating_add(63) / 64) as usize
}

#[inline]
const fn range_mask(lo: u32, hi: u32) -> u64 {
    (u64::MAX << (lo % 64)) & (u64::MAX >> (63 - (hi % 64)))
}

#[inline]
unsafe fn add_bits(ds: &mut CVmDirtySet, w: u32, bits: u64) {
    if bits == 0 {
        return;
    }
    let wu = w as usize;
    // SAFETY: `w` is within `blocks` and `w / 64` within `nonempty` per `ds` initialization.
    unsafe {
        *ds.blocks.add(wu) |= bits;
        *ds.nonempty.add(wu / 64) |= 1u64 << (wu % 64);
    }
}

#[inline]
unsafe fn next_nonempty(ds: &CVmDirtySet, first: u32, last: u32) -> u32 {
    if first > last {
        return last.saturating_add(1);
    }
    for w in (first / 64)..=(last / 64) {
        let lo = first.max(w * 64);
        let hi = last.min(w * 64 + 63);
        // SAFETY: `w` lies within `nonempty` allocated for `nheap_blocks`.
        let bits = unsafe { *ds.nonempty.add(w as usize) } & range_mask(lo, hi);
        if bits != 0 {
            return w * 64 + bits.trailing_zeros();
        }
    }
    last.saturating_add(1)
}

#[inline]
unsafe fn dirty_in_word(ds: &CVmDirtySet, w: u32, lo: u32, hi: u32) -> u64 {
    // SAFETY: `w` lies within `blocks` allocated for `nheap_blocks`.
    let word = unsafe { *ds.blocks.add(w as usize) };
    word & range_mask(lo.max(w * 64), hi.min(w * 64 + 63))
}

unsafe fn overlaps_impl(ds: &CVmDirtySet, lo: u32, hi: u32, bloom: u64) -> bool {
    if ds.all_dirty || hi >= ds.nheap_blocks {
        return true;
    }
    if bloom == 0 {
        return false;
    }
    let last = hi / 64;
    // SAFETY: `hi < ds.nheap_blocks`, so `last` is in bounds.
    let mut w = unsafe { next_nonempty(ds, lo / 64, last) };
    while w <= last {
        // SAFETY: `w <= last` is in bounds.
        let mut bits = unsafe { dirty_in_word(ds, w, lo, hi) };
        if bloom == u64::MAX && bits != 0 {
            return true;
        }
        while bits != 0 {
            let blk = w * 64 + bits.trailing_zeros();
            if (bloom & vm_blk_bit(blk)) != 0 {
                return true;
            }
            bits &= bits - 1;
        }
        // SAFETY: `w + 1` checked against `last` inside `next_nonempty`.
        w = unsafe { next_nonempty(ds, w + 1, last) };
    }
    false
}

/// Initializes a `SiftVmDirtySet` (`sift_vm_dirty_init`).
///
/// # Safety
/// `ds` must point to writable `CVmDirtySet` storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_init(ds: *mut CVmDirtySet, nheap_blocks: u32) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        super::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_vm_dirty_init(ds, nheap_blocks, eb)
        });
    }
}

/// Initializes a `SiftVmDirtySet`.
///
/// # Safety
/// `ds` must point to writable `CVmDirtySet` storage.
pub unsafe extern "C" fn sift_rs_vm_dirty_init(
    ds: *mut CVmDirtySet,
    nheap_blocks: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nwords = vm_words(u64::from(nheap_blocks));
        let ne_words = vm_words(nwords as u64);
        let blocks = pg_alloc_cur(nwords * size_of::<u64>(), true)?.cast::<u64>();
        let nonempty = pg_alloc_cur(ne_words * size_of::<u64>(), true)?.cast::<u64>();
        // SAFETY: `ds` is valid writable storage per caller contract.
        unsafe {
            ds.write(CVmDirtySet {
                nheap_blocks,
                _pad0: 0,
                blocks,
                nonempty,
                all_dirty: false,
                _pad1: [0; 7],
            });
        }
        Ok(())
    })
}

/// Marks every block in `[from_blk, ds.nheap_blocks)` as dirty when VM pages are absent.
///
/// # Safety
/// `ds` must be initialized by `sift_vm_dirty_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_mark_tail(ds: *mut CVmDirtySet, from_blk: u32) {
    // SAFETY: `ds` is valid per caller contract.
    let d = unsafe { &mut *ds };
    let total_words = vm_words(u64::from(d.nheap_blocks)) as u32;
    let first_w = from_blk / 64;
    for w in first_w..total_words {
        let shift = if w == first_w { from_blk % 64 } else { 0 };
        // SAFETY: `w < total_words` is in bounds.
        unsafe { add_bits(d, w, u64::MAX << shift) };
    }
}

/// Scans `nwords` 64-bit visibility-map words starting at `base`.
///
/// # Safety
/// `ds` must be initialized; `words` must hold `nwords` readable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_scan_words(
    ds: *mut CVmDirtySet,
    base: u32,
    words: *const u64,
    nwords: c_int,
) {
    if nwords <= 0 || words.is_null() {
        return;
    }
    // SAFETY: `ds` is valid and `words` holds `nwords` entries.
    let (d, ws) = unsafe { (&mut *ds, slice::from_raw_parts(words, nwords as usize)) };
    for (w, &word) in ws.iter().enumerate() {
        let b = u64::from(base) + (w as u64) * u64::from(SIFT_VM_BLOCKS_PER_WORD);
        if b >= u64::from(d.nheap_blocks) {
            break;
        }
        let mut clear = (!word) & SIFT_VM_ALL_VISIBLE_BITS;
        clear = (clear | (clear >> 1)) & 0x3333_3333_3333_3333;
        clear = (clear | (clear >> 2)) & 0x0F0F_0F0F_0F0F_0F0F;
        clear = (clear | (clear >> 4)) & 0x00FF_00FF_00FF_00FF;
        clear = (clear | (clear >> 8)) & 0x0000_FFFF_0000_FFFF;
        clear = (clear | (clear >> 16)) & 0xFFFF_FFFF;
        // SAFETY: `b < d.nheap_blocks`, so `b / 64` is in bounds.
        unsafe { add_bits(d, (b / 64) as u32, clear << (b % 64)) };
    }
}

/// Frees the bitset buffers of `ds` and zeroes it.
///
/// # Safety
/// `ds` must point to a valid `CVmDirtySet`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_free(ds: *mut CVmDirtySet) {
    // SAFETY: `ds` is valid per caller contract.
    let d = unsafe { &mut *ds };
    if !d.all_dirty {
        if !d.nonempty.is_null() {
            // SAFETY: `nonempty` was allocated in PG memory context.
            unsafe { sift_host_free(d.nonempty.cast()) };
        }
        if !d.blocks.is_null() {
            // SAFETY: `blocks` was allocated in PG memory context.
            unsafe { sift_host_free(d.blocks.cast()) };
        }
    }
    *d = CVmDirtySet {
        nheap_blocks: 0,
        _pad0: 0,
        blocks: ptr::null_mut(),
        nonempty: ptr::null_mut(),
        all_dirty: false,
        _pad1: [0; 7],
    };
}

/// Collects dirty heap blocks in `[lo, hi]` into `out[..max]`, or returns `-1` on overflow/all_dirty.
///
/// # Safety
/// `ds` must be valid; `out` must hold `max` writable `u32` elements when `max > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_collect(
    ds: *const CVmDirtySet,
    lo: u32,
    hi: u32,
    out: *mut u32,
    max: c_int,
) -> c_int {
    // SAFETY: `ds` is valid per caller contract.
    let d = unsafe { &*ds };
    if d.all_dirty || hi >= d.nheap_blocks {
        return -1;
    }
    let last = hi / 64;
    let mut n: c_int = 0;
    // SAFETY: `hi < d.nheap_blocks`, so `last` is in bounds.
    let mut w = unsafe { next_nonempty(d, lo / 64, last) };
    while w <= last {
        // SAFETY: `w <= last` is in bounds.
        let mut bits = unsafe { dirty_in_word(d, w, lo, hi) };
        while bits != 0 {
            if n == max {
                return -1;
            }
            // SAFETY: `n < max` within `out`.
            unsafe { out.add(n as usize).write(w * 64 + bits.trailing_zeros()) };
            n += 1;
            bits &= bits - 1;
        }
        // SAFETY: `next_nonempty` checks `w + 1 <= last`.
        w = unsafe { next_nonempty(d, w + 1, last) };
    }
    n
}

/// Returns true if any block in `[lo, hi]` is dirty.
///
/// # Safety
/// `ds` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_overlaps(ds: *const CVmDirtySet, lo: u32, hi: u32) -> bool {
    // SAFETY: `ds` is valid per caller contract.
    unsafe { overlaps_impl(&*ds, lo, hi, u64::MAX) }
}

/// Returns true if any dirty block in `[lo, hi]` matches `bloom`.
///
/// # Safety
/// `ds` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_overlaps_bloom(
    ds: *const CVmDirtySet,
    lo: u32,
    hi: u32,
    bloom: u64,
) -> bool {
    // SAFETY: `ds` is valid per caller contract.
    unsafe { overlaps_impl(&*ds, lo, hi, bloom) }
}
