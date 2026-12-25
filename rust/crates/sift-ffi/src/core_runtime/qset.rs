//! C-ABI FFI exports for Format-2 `QuarSet` hash table and per-backend generation mirror
//! (`src/core/quarantine/set.h` -> `sift-quarantine`).

use core::cell::RefCell;
use core::slice;
use std::collections::HashSet;

use sift_shm::RelFileLocator;

#[inline]
const fn qset_slot(loc: RelFileLocator, mask: usize) -> usize {
    let x = (loc.spc_oid as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (loc.db_oid as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
        ^ (loc.rel_number as u64).wrapping_mul(0x1656_67b1_9e37_79f9);
    ((x >> 40) as usize) & mask
}

/// Linear scan of inline `RelFileLocator` array; returns index or `-1`.
///
/// # Safety
/// `inline_rel` must be valid for `n` elements when `n > 0`; `loc` must be valid.
pub unsafe extern "C" fn sift_rs_qset_inline_find(
    inline_rel: *const RelFileLocator,
    n: u32,
    loc: *const RelFileLocator,
) -> i32 {
    if inline_rel.is_null() || loc.is_null() || n == 0 {
        return -1;
    }
    // SAFETY: caller guarantees `inline_rel` holds `n` valid `RelFileLocator`s.
    unsafe {
        let arr = slice::from_raw_parts(inline_rel, n as usize);
        let needle = *loc;
        arr.iter()
            .position(|&x| x == needle)
            .map_or(-1, |idx| idx as i32)
    }
}

/// Rebuild open-addressed hash table `at[0..hcap]` over `rel[0..n]`.
///
/// # Safety
/// `rel` must hold `n` entries; `at` must hold `hcap` writable u32s (power of two `>= 2*n`).
pub unsafe extern "C" fn sift_rs_qset_hash_rebuild(
    rel: *const RelFileLocator,
    n: u32,
    at: *mut u32,
    hcap: u32,
) {
    if at.is_null() || hcap == 0 {
        return;
    }
    let hcap_u = hcap as usize;
    let mask = hcap_u - 1;
    // SAFETY: caller guarantees `at[..hcap]` and `rel[..n]` are valid.
    unsafe {
        let table = slice::from_raw_parts_mut(at, hcap_u);
        table.fill(0);
        if n == 0 || rel.is_null() {
            return;
        }
        let arr = slice::from_raw_parts(rel, n as usize);
        for (idx, &loc) in arr.iter().enumerate() {
            let mut p = qset_slot(loc, mask);
            while table[p] != 0 {
                p = (p + 1) & mask;
            }
            table[p] = (idx + 1) as u32;
        }
    }
}

fn qset_hash_find_inner(
    rel: &[RelFileLocator],
    at: &[u32],
    loc: RelFileLocator,
) -> Option<(usize, usize)> {
    let mask = at.len() - 1;
    let mut p = qset_slot(loc, mask);
    while at[p] != 0 {
        let idx = (at[p] - 1) as usize;
        if idx < rel.len() && rel[idx] == loc {
            return Some((p, idx));
        }
        p = (p + 1) & mask;
    }
    None
}

/// Insert `loc` into DSA `rel`/`at` if absent. Returns `true` if inserted (caller increments `gen`).
///
/// # Safety
/// Caller holds `dsa_lock` exclusively; `rel` has capacity `> *n_ptr`; `at` has power-of-two `hcap`.
pub unsafe extern "C" fn sift_rs_qset_hash_add(
    rel: *mut RelFileLocator,
    at: *mut u32,
    n_ptr: *mut u32,
    hcap: u32,
    loc: *const RelFileLocator,
) -> bool {
    if rel.is_null() || at.is_null() || n_ptr.is_null() || loc.is_null() || hcap == 0 {
        return false;
    }
    // SAFETY: caller guarantees valid slices with spare capacity for one more element.
    unsafe {
        let n = *n_ptr as usize;
        let hcap_u = hcap as usize;
        let target = *loc;
        let rel_ro = slice::from_raw_parts(rel, n);
        let at_slice = slice::from_raw_parts_mut(at, hcap_u);
        if qset_hash_find_inner(rel_ro, at_slice, target).is_some() {
            return false;
        }
        *rel.add(n) = target;
        *n_ptr = (n + 1) as u32;
        let mask = hcap_u - 1;
        let mut p = qset_slot(target, mask);
        while at_slice[p] != 0 {
            p = (p + 1) & mask;
        }
        at_slice[p] = (n + 1) as u32;
        true
    }
}

/// Remove `loc` from DSA `rel`/`at` with backward-shift deletion. Returns `true` if removed.
///
/// # Safety
/// Caller holds `dsa_lock` exclusively; `rel[..*n_ptr]` and `at[..hcap]` valid.
pub unsafe extern "C" fn sift_rs_qset_hash_remove(
    rel: *mut RelFileLocator,
    at: *mut u32,
    n_ptr: *mut u32,
    hcap: u32,
    loc: *const RelFileLocator,
) -> bool {
    if rel.is_null() || at.is_null() || n_ptr.is_null() || loc.is_null() || hcap == 0 {
        return false;
    }
    // SAFETY: caller holds `dsa_lock` exclusively and arrays are valid.
    unsafe {
        let n = *n_ptr as usize;
        if n == 0 {
            return false;
        }
        let hcap_u = hcap as usize;
        let mask = hcap_u - 1;
        let target = *loc;
        let rel_slice = slice::from_raw_parts_mut(rel, n);
        let at_slice = slice::from_raw_parts_mut(at, hcap_u);
        let Some((pos, idx)) = qset_hash_find_inner(rel_slice, at_slice, target) else {
            return false;
        };
        let last = n - 1;
        *n_ptr = last as u32;
        if idx != last {
            let last_loc = rel_slice[last];
            if let Some((last_pos, _)) = qset_hash_find_inner(rel_slice, at_slice, last_loc) {
                at_slice[last_pos] = (idx + 1) as u32;
            }
            rel_slice[idx] = last_loc;
        }
        let mut empty = pos;
        let mut cur = empty;
        loop {
            cur = (cur + 1) & mask;
            let entry = at_slice[cur];
            if entry == 0 {
                at_slice[empty] = 0;
                break;
            }
            let home = qset_slot(rel_slice[(entry - 1) as usize], mask);
            if (cur.wrapping_sub(home) & mask) >= (cur.wrapping_sub(empty) & mask) {
                at_slice[empty] = entry;
                empty = cur;
            }
        }
        true
    }
}

struct QSetMirror {
    generation: u64,
    members: HashSet<RelFileLocator>,
}

thread_local! {
    static QSET_MIRROR: RefCell<QSetMirror> = RefCell::new(QSetMirror {
        generation: 1,
        members: HashSet::new(),
    });
}

pub extern "C" fn sift_rs_qset_mirror_gen() -> u64 {
    QSET_MIRROR.with(|m| m.borrow().generation)
}

pub extern "C" fn sift_rs_qset_mirror_count() -> i32 {
    QSET_MIRROR.with(|m| m.borrow().members.len() as i32)
}

/// Replace backend-local mirror snapshot with `rel[0..n]` at generation `generation`.
///
/// # Safety
/// When `n > 0`, `rel` must point to `n` valid `RelFileLocator`s.
pub unsafe extern "C" fn sift_rs_qset_mirror_replace(
    generation: u64,
    rel: *const RelFileLocator,
    n: u32,
) {
    let items: &[RelFileLocator] = {
        // SAFETY: caller guarantees `rel` holds `n` valid elements.
        unsafe { crate::guard::opt_slice(rel, n as usize) }
    };
    QSET_MIRROR.with(|cell| {
        let mut mirror = cell.borrow_mut();
        mirror.members.clear();
        mirror.members.extend(items.iter().copied());
        mirror.generation = generation;
    });
}

/// # Safety
/// `loc` must be a valid `RelFileLocator` pointer.
pub unsafe extern "C" fn sift_rs_qset_mirror_has(loc: *const RelFileLocator) -> bool {
    if loc.is_null() {
        return false;
    }
    // SAFETY: pointer validated.
    let target = unsafe { *loc };
    QSET_MIRROR.with(|m| m.borrow().members.contains(&target))
}
