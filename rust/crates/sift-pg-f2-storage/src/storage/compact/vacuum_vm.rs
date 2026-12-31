use crate::c::sift_host_free;
use crate::f2::storage::common::pg_alloc_cur;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_compact::vm::{SIFT_VM_ALL_VISIBLE_BITS, SIFT_VM_BLOCKS_PER_WORD, vm_blk_bit};
use sift_pg_base::pg::frame::global as pg_global;
/// C-ABI mirror of `SiftVmDirtySet` in `src/col/granule/filter.h` (32 bytes).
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
fn add_bits(blocks: &mut [u64], nonempty: &mut [u64], w: u32, bits: u64) {
    if bits == 0 {
        return;
    }
    let wu = w as usize;
    blocks[wu] |= bits;
    nonempty[wu / 64] |= 1u64 << (wu % 64);
}
#[inline]
fn next_nonempty(nonempty: &[u64], first: u32, last: u32) -> u32 {
    if first > last {
        return last.saturating_add(1);
    }
    for w in (first / 64)..=(last / 64) {
        let lo = first.max(w * 64);
        let hi = last.min(w * 64 + 63);
        let bits = nonempty[w as usize] & range_mask(lo, hi);
        if bits != 0 {
            return w * 64 + bits.trailing_zeros();
        }
    }
    last.saturating_add(1)
}
#[inline]
fn dirty_in_word(blocks: &[u64], w: u32, lo: u32, hi: u32) -> u64 {
    blocks[w as usize] & range_mask(lo.max(w * 64), hi.min(w * 64 + 63))
}
fn overlaps_impl(ds: &CVmDirtySet, blocks: &[u64], nonempty: &[u64], lo: u32, hi: u32, bloom: u64) -> bool {
    if ds.all_dirty || hi >= ds.nheap_blocks {
        return true;
    }
    if bloom == 0 {
        return false;
    }
    let last = hi / 64;
    let mut w = next_nonempty(nonempty, lo / 64, last);
    while last >= w {
        let mut bits = dirty_in_word(blocks, w, lo, hi);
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
        w = next_nonempty(nonempty, w + 1, last);
    }
    false
}
pub unsafe fn sift_vm_dirty_init(ds: *mut CVmDirtySet, nheap_blocks: u32) {
    unsafe {
        let init = |err: &mut sift_abi::SiftErrBuf| {
            crate::guard::run_ffi(err, || {
                let nwords = vm_words(u64::from(nheap_blocks));
                let ne_words = vm_words(nwords as u64);
                let blocks = pg_alloc_cur(nwords * size_of::<u64>(), true)?.cast::<u64>();
                let nonempty = pg_alloc_cur(ne_words * size_of::<u64>(), true)?.cast::<u64>();
                ds.write(CVmDirtySet { nheap_blocks, _pad0: 0, blocks, nonempty, all_dirty: false, _pad1: [0; 7] });
                Ok(())
            })
        };
        pg_global::call(init);
    }
}
pub unsafe fn sift_vm_dirty_mark_tail(ds: *mut CVmDirtySet, from_blk: u32) {
    unsafe {
        let d = &mut *ds;
        let nwords = vm_words(u64::from(d.nheap_blocks));
        let blocks = sift_pg_base::guard::opt_slice_mut(d.blocks, nwords);
        let nonempty = sift_pg_base::guard::opt_slice_mut(d.nonempty, vm_words(nwords as u64));
        let first_w = from_blk / 64;
        for w in first_w..(nwords as u32) {
            let shift = if w == first_w { from_blk % 64 } else { 0 };
            add_bits(blocks, nonempty, w, u64::MAX << shift);
        }
    }
}
pub unsafe fn sift_vm_dirty_scan_words(ds: *mut CVmDirtySet, base: u32, words: &[u64], nwords: c_int) {
    if nwords <= 0 || words.is_empty() {
        return;
    }
    unsafe {
        let d = &mut *ds;
        let nw = vm_words(u64::from(d.nheap_blocks));
        let blocks = sift_pg_base::guard::opt_slice_mut(d.blocks, nw);
        let nonempty = sift_pg_base::guard::opt_slice_mut(d.nonempty, vm_words(nw as u64));
        for (w, &word) in words.iter().enumerate() {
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
            add_bits(blocks, nonempty, (b / 64) as u32, clear << (b % 64));
        }
    }
}
pub unsafe extern "C" fn sift_vm_dirty_free(ds: *mut CVmDirtySet) {
    unsafe {
        let d = &mut *ds;
        if !d.all_dirty {
            if !d.nonempty.is_null() {
                sift_host_free(d.nonempty);
            }
            if !d.blocks.is_null() {
                sift_host_free(d.blocks);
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
}
pub(crate) unsafe fn sift_vm_dirty_collect(
    ds: *const CVmDirtySet,
    lo: u32,
    hi: u32,
    out: *mut u32,
    max: c_int,
) -> c_int {
    unsafe {
        let d = &*ds;
        if d.all_dirty || hi >= d.nheap_blocks {
            return -1;
        }
        let nwords = vm_words(u64::from(d.nheap_blocks));
        let blocks = sift_pg_base::guard::opt_slice(d.blocks, nwords);
        let nonempty = sift_pg_base::guard::opt_slice(d.nonempty, vm_words(nwords as u64));
        let last = hi / 64;
        let mut n: c_int = 0;
        let mut w = next_nonempty(nonempty, lo / 64, last);
        while last >= w {
            let mut bits = dirty_in_word(blocks, w, lo, hi);
            while bits != 0 {
                if n == max {
                    return -1;
                }
                out.add(n as usize).write(w * 64 + bits.trailing_zeros());
                n += 1;
                bits &= bits - 1;
            }
            w = next_nonempty(nonempty, w + 1, last);
        }
        n
    }
}
pub unsafe extern "C" fn sift_vm_dirty_overlaps(ds: *const CVmDirtySet, lo: u32, hi: u32) -> bool {
    unsafe {
        let d = &*ds;
        let nwords = vm_words(u64::from(d.nheap_blocks));
        let blocks = sift_pg_base::guard::opt_slice(d.blocks, nwords);
        let nonempty = sift_pg_base::guard::opt_slice(d.nonempty, vm_words(nwords as u64));
        overlaps_impl(d, blocks, nonempty, lo, hi, u64::MAX)
    }
}
pub(crate) unsafe fn sift_vm_dirty_overlaps_bloom(ds: *const CVmDirtySet, lo: u32, hi: u32, bloom: u64) -> bool {
    unsafe {
        let d = &*ds;
        let nwords = vm_words(u64::from(d.nheap_blocks));
        let blocks = sift_pg_base::guard::opt_slice(d.blocks, nwords);
        let nonempty = sift_pg_base::guard::opt_slice(d.nonempty, vm_words(nwords as u64));
        overlaps_impl(d, blocks, nonempty, lo, hi, bloom)
    }
}
