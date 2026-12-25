//! C-ABI FFI exports for `GROUP BY ... LIMIT K` lock-set pruning
//! (`src/agg/group/lock.h`), replacing `src/agg/group/lock.c` and backed by
//! `sift_agg_group::lock_k::LockSet`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_agg_group::{LOCK_SET_MAX, LockSet, PACK_MAX_KEYS};
use sift_vec::VEC_LEN;

use super::CSiftVec;

/// C-ABI mirror of `SiftPackSpec` in `src/agg/group/fast.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPackSpec {
    pub nk: c_int,
    pub width: [u8; PACK_MAX_KEYS],
    pub sign: [bool; PACK_MAX_KEYS],
    pub shift: [u8; PACK_MAX_KEYS],
}

/// C-ABI mirror of `SiftAggSlot64` in `src/agg/ht/ht.h`.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSlot64 {
    pub hash64: u64,
    pub key: [u64; 2],
    pub flags: u32,
    pub ext_idx: u32,
    pub agg: [u8; 32],
}

const _: () = {
    assert!(core::mem::size_of::<CSiftAggSlot64>() == 64);
};

/// C-ABI mirror of `SiftSaltedHT` in `src/agg/ht/ht.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSaltedHt {
    pub ctrl: *mut u8,
    pub slots: *mut CSiftAggSlot64,
    pub capacity: u32,
    pub mask: u32,
    pub count: u32,
    pub grow_at: u32,
    pub lock_at: u32,
    pub ht_gen: u32,
    pub cxt: *mut HostMemCtx,
    pub key_is_wide: bool,
    pub key_is_text: bool,
    pub ext_stride: u32,
    pub ext_dist_off: u32,
    pub ext_used: u32,
    pub ext_cap: u32,
    pub ext_slab: *mut u8,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub arena: *mut c_void,
    pub inline_ext: bool,
}

/// C-ABI mirror of `SiftLockSet` in `src/agg/group/lock.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLockSet {
    pub built: bool,
    pub usable: bool,
    pub n: u8,
    pub v: [i64; LOCK_SET_MAX],
}

#[inline]
fn unpack_key0(ps: &CSiftPackSpec, key: [u64; 2]) -> Option<i64> {
    if ((key[1] >> 32) & 1) != 0 {
        return None;
    }
    let v = (u128::from(key[1] as u32) << 64) | u128::from(key[0]);
    let bits = u32::from(ps.width[0]) * 8;
    let mut u = (v >> u32::from(ps.shift[0])) as u64;
    if bits < 64 {
        let mask = (1u64 << bits) - 1;
        u &= mask;
        if ps.sign[0] && ((u >> (bits - 1)) & 1) != 0 {
            u |= !mask;
        }
    }
    Some(u as i64)
}

#[inline]
unsafe fn slot_key0(
    ht: &CSiftSaltedHt,
    slot: &CSiftAggSlot64,
    packed: bool,
    ps: Option<&CSiftPackSpec>,
) -> Option<i64> {
    if ht.key_is_wide {
        if (slot.key[1] & 1) != 0 {
            return None;
        }
        let wide_ref = slot.key[0] as *const u8;
        if wide_ref.is_null() {
            return None;
        }
        // SAFETY: `SiftWideKey` is `{ uint32 len; uint8 bytes[]; }`, so `bytes` starts at offset 4.
        let val = unsafe { ptr::read_unaligned(wide_ref.add(4).cast::<i64>()) };
        return Some(val);
    }
    if packed {
        return ps.and_then(|spec| unpack_key0(spec, slot.key));
    }
    if slot.key[1] == 0 {
        Some(slot.key[0] as i64)
    } else {
        None
    }
}

/// Builds a `SiftLockSet` from the occupied first keys of `ht` (`sift_lock_set_build`).
///
/// # Safety
/// `ls` and `ht` must be valid pointers; `ps` must be valid when `packed` is true.
pub unsafe extern "C" fn sift_lock_set_build(
    ls: *mut CSiftLockSet,
    ht: *const CSiftSaltedHt,
    packed: bool,
    ps: *const CSiftPackSpec,
    int_key0: bool,
) {
    if ls.is_null() || ht.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid pointers.
    let dst = unsafe { &mut *ls };
    // SAFETY: caller guarantees valid pointer.
    let table = unsafe { &*ht };
    // SAFETY: `ps` is null or points to a valid `CSiftPackSpec`.
    let pack_ref = unsafe { ps.as_ref() };

    let mut lock_set = LockSet::new();
    let mut keys = Vec::new();
    let mut ok = int_key0;
    if ok && !table.ctrl.is_null() && !table.slots.is_null() {
        let cap = table.capacity as usize;
        // SAFETY: `table.ctrl` has at least `cap` readable bytes.
        let ctrl = unsafe { slice::from_raw_parts(table.ctrl, cap) };
        // SAFETY: `table.slots` has at least `cap` readable `CSiftAggSlot64` slots.
        let slots = unsafe { slice::from_raw_parts(table.slots, cap) };
        for i in 0..cap {
            if (ctrl[i] & 0x80) == 0 {
                continue;
            }
            // SAFETY: slot `i` is occupied in `table`.
            match unsafe { slot_key0(table, &slots[i], packed, pack_ref) } {
                Some(x) => keys.push(Some(x)),
                None => {
                    ok = false;
                    break;
                }
            }
        }
    }
    if ok {
        lock_set.build_from_values(&keys);
    } else {
        lock_set.build_from_values(&[]);
    }

    dst.built = lock_set.is_built();
    dst.usable = lock_set.is_usable();
    let vals = lock_set.values();
    dst.n = vals.len() as u8;
    dst.v[..vals.len()].copy_from_slice(vals);
}

/// Filters active rows in `mask` whose `k0` value belongs to `ls` (`sift_lock_set_rows`).
///
/// # Safety
/// `ls`, `k0`, `mask`, and `out` must be valid pointers covering `n_raw` rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lock_set_rows(
    ls: *const CSiftLockSet,
    k0: *const CSiftVec,
    mask: *const u64,
    n_raw: u16,
    out: *mut u64,
) -> u16 {
    if ls.is_null() || k0.is_null() || mask.is_null() || out.is_null() || n_raw == 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid pointers.
    let set = unsafe { &*ls };
    // SAFETY: caller guarantees valid pointer.
    let vec = unsafe { &*k0 };
    let n = usize::from(n_raw).min(VEC_LEN);
    let nw = n.div_ceil(64);
    // SAFETY: `vec.data` holds `n` readable `i64`s.
    let vals = unsafe { slice::from_raw_parts(vec.data.cast::<i64>(), n) };
    // SAFETY: `mask` holds `nw` readable u64 words.
    let in_mask = unsafe { slice::from_raw_parts(mask, nw) };
    // SAFETY: `out` holds `nw` writable u64 words.
    let out_mask = unsafe { slice::from_raw_parts_mut(out, nw) };
    let valid_opt = if !vec.all_valid && !vec.valid.is_null() {
        // SAFETY: `vec.valid` holds `nw` readable u64 words.
        Some(unsafe { slice::from_raw_parts(vec.valid, nw) })
    } else {
        None
    };

    let set_vals = &set.v[..usize::from(set.n).min(LOCK_SET_MAX)];
    let mut kept = 0u16;
    for w in 0..nw {
        let mut active = in_mask[w];
        if let Some(vwords) = valid_opt {
            active &= vwords[w];
        }
        let mut word = 0u64;
        while active != 0 {
            let bit = active.trailing_zeros() as usize;
            active &= active - 1;
            let r = w * 64 + bit;
            if r < n && set_vals.contains(&vals[r]) {
                word |= 1u64 << bit;
                kept += 1;
            }
        }
        out_mask[w] = word;
    }
    kept
}

/// Compacts `(sel[k], slots[k])` to the front for all non-null slots (`sift_lock_compact`).
///
/// # Safety
/// `sel` and `slots` must be valid writable buffers of length `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lock_compact(
    sel: *mut u16,
    slots: *mut *mut CSiftAggSlot64,
    n: u16,
) -> u16 {
    if sel.is_null() || slots.is_null() || n == 0 {
        return 0;
    }
    let len = usize::from(n);
    // SAFETY: caller guarantees `sel` has `len` writable elements.
    let sel_slice = unsafe { slice::from_raw_parts_mut(sel, len) };
    // SAFETY: caller guarantees `slots` has `len` writable elements.
    let slot_slice = unsafe { slice::from_raw_parts_mut(slots, len) };
    let mut m = 0usize;
    for k in 0..len {
        if !slot_slice[k].is_null() {
            sel_slice[m] = sel_slice[k];
            slot_slice[m] = slot_slice[k];
            m += 1;
        }
    }
    m as u16
}
