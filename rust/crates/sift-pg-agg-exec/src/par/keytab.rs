//! Live C-ABI exports for `src/agg/par/keytab.h`, replacing `src/agg/par/keytab.c` (147 LOC).
//!
//! Thin FFI boundary delegating key hashing, rehashing, and open-addressed probing
//! to `#![forbid(unsafe_code)]` `sift_agg_group::keytab_ops`.

use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_agg_group::keytab::KEY_HEAD_WORDS;
use sift_agg_group::keytab::STR_NULL_LEN;
use sift_agg_group::keytab::keytab_find_empty;
use sift_agg_group::keytab::keytab_hash_key;
use sift_agg_group::keytab::keytab_probe;
use sift_agg_group::keytab::keytab_rehash_slots;
use sift_agg_group::keytab::keytab_slot_of;

use crate::group::cmp::CSiftArena;

use crate::consts::{SIFT_ARENA_ALIGN, SIFT_KEYTAB_NONE};
const KEYTAB_FIRST: u32 = 32;

/// C-ABI mirror of `SiftKeyShape` (`src/agg/par/keytab.h`, size 3).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyShape {
    pub kw: u8,
    pub str_col: bool,
    pub npay: u8,
}

/// C-ABI mirror of `SiftTabKey` (`src/agg/par/keytab.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTabKey {
    pub h: u64,
    pub w: *const u64,
    pub p: *const u8,
    pub len: u32,
}

/// C-ABI mirror of `SiftKeyTab` (`src/agg/par/keytab.h`, size 64).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyTab {
    pub a: *mut CSiftArena,
    pub sh: CSiftKeyShape,
    pub borrow: bool,
    pub ew: u32,
    pub payoff: u32,
    pub count: u32,
    pub ecap: u32,
    pub scap: u32,
    pub ent: *mut u64,
    pub slot: *mut u64,
    pub direct_n: u32,
    pub direct_lo: u64,
}

/// Hashes a worker key (`sift_key_hash`).
///
/// # Safety
/// `sh`, `w` (when `sh.kw > 0`), and `p` (when `sh.str_col && len != STR_NULL_LEN && len > 0`)
/// must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_hash(
    sh: *const CSiftKeyShape,
    w: *const u64,
    p: *const u8,
    len: u32,
) -> u64 {
    // SAFETY: caller guarantees `sh`, `w[..sh.kw]`, and `p[..len]` are readable.
    let (str_col, words, str_bytes) = unsafe {
        let s = &*sh;
        let words = if s.kw == 0 || w.is_null() {
            &[]
        } else {
            slice::from_raw_parts(w, s.kw as usize)
        };
        let sb = if !s.str_col || len == STR_NULL_LEN {
            None
        } else if len == 0 || p.is_null() {
            Some(&[][..])
        } else {
            Some(slice::from_raw_parts(p, len as usize))
        };
        (s.str_col, words, sb)
    };
    keytab_hash_key(words, str_col, str_bytes)
}

fn slots_alloc(t: &mut CSiftKeyTab, scap: u32) -> bool {
    // SAFETY: `t.a` is a valid worker arena; allocates zeroed slot array and rehashes existing entries.
    unsafe {
        let s = (*t.a)
            .alloc((scap as usize) * size_of::<u64>(), SIFT_ARENA_ALIGN, true)
            .cast::<u64>();
        if s.is_null() {
            return false;
        }
        t.scap = scap;
        t.slot = s;
        let slots = slice::from_raw_parts_mut(s, scap as usize);
        let ents = if t.count == 0 {
            &[]
        } else {
            slice::from_raw_parts(t.ent, (t.count as usize) * (t.ew as usize))
        };
        keytab_rehash_slots(ents, t.ew as usize, t.count, slots);
    }
    true
}

fn ents_alloc(t: &mut CSiftKeyTab, ecap: u32) -> bool {
    let bytes = (ecap as usize) * (t.ew as usize) * size_of::<u64>();
    // SAFETY: allocates new entry array in `t.a` and copies existing entries.
    unsafe {
        let e = (*t.a).alloc(bytes, SIFT_ARENA_ALIGN, false).cast::<u64>();
        if e.is_null() {
            return false;
        }
        if t.count > 0 {
            ptr::copy_nonoverlapping(t.ent, e, (t.count as usize) * (t.ew as usize));
        }
        t.ent = e;
        t.ecap = ecap;
    }
    true
}

/// Initializes a hashed `SiftKeyTab` in `a` (`sift_keytab_init`).
///
/// # Safety
/// `t` and `a` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keytab_init(
    t: *mut CSiftKeyTab,
    a: *mut CSiftArena,
    sh: CSiftKeyShape,
    borrow: bool,
) -> bool {
    let ew = (KEY_HEAD_WORDS as u32) + u32::from(sh.kw) + u32::from(sh.npay);
    let payoff = (KEY_HEAD_WORDS as u32) + u32::from(sh.kw);
    // SAFETY: initializes `t` and allocates initial entry and slot tables in `a`.
    unsafe {
        let tab = &mut *t;
        *tab = CSiftKeyTab {
            a,
            sh,
            borrow,
            ew,
            payoff,
            count: 0,
            ecap: 0,
            scap: 0,
            ent: ptr::null_mut(),
            slot: ptr::null_mut(),
            direct_n: 0,
            direct_lo: 0,
        };
        ents_alloc(tab, KEYTAB_FIRST) && slots_alloc(tab, 2 * KEYTAB_FIRST)
    }
}

/// Initializes a direct-indexed `SiftKeyTab` in `a` (`sift_keytab_init_direct`).
///
/// # Safety
/// `t` and `a` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keytab_init_direct(
    t: *mut CSiftKeyTab,
    a: *mut CSiftArena,
    sh: CSiftKeyShape,
    lo: i64,
    n: u32,
) -> bool {
    // SAFETY: initializes `t`, allocates `n` direct entries, and zeroes them.
    unsafe {
        let tab = &mut *t;
        *tab = CSiftKeyTab {
            a,
            sh,
            borrow: false,
            ew: u32::from(sh.npay),
            payoff: 0,
            count: 0,
            ecap: 0,
            scap: 0,
            ent: ptr::null_mut(),
            slot: ptr::null_mut(),
            direct_n: n,
            direct_lo: lo as u64,
        };
        if !ents_alloc(tab, n) {
            return false;
        }
        let words = (n as usize) * (tab.ew as usize);
        if words > 0 {
            ptr::write_bytes(tab.ent, 0, words);
        }
        tab.count = n;
    }
    true
}

fn grow(t: &mut CSiftKeyTab) -> bool {
    if t.count == t.ecap {
        if t.ecap > u32::MAX / 2 || !ents_alloc(t, t.ecap * 2) {
            return false;
        }
    }
    if (u64::from(t.count) + 1) * 2 <= u64::from(t.scap) {
        return true;
    }
    t.scap <= u32::MAX / 2 && slots_alloc(t, t.scap * 2)
}

unsafe fn append(t: &mut CSiftKeyTab, k: &CSiftTabKey) -> u32 {
    // SAFETY: copies string if non-borrowed, grows tables if needed, and writes new entry & slot.
    unsafe {
        let mut p = k.p;
        if !t.borrow && k.len > 0 && k.len != STR_NULL_LEN {
            let copy = (*t.a).alloc(k.len as usize, 1, false).cast::<u8>();
            if copy.is_null() {
                return SIFT_KEYTAB_NONE;
            }
            ptr::copy_nonoverlapping(k.p, copy, k.len as usize);
            p = copy;
        }
        if !grow(t) {
            return SIFT_KEYTAB_NONE;
        }
        let id = t.count;
        let e = t.ent.add((id as usize) * (t.ew as usize));
        ptr::write_bytes(e, 0, t.ew as usize);
        *e = k.h;
        *e.add(1) = p as usize as u64;
        *e.add(2) = u64::from(k.len);
        if t.sh.kw > 0 {
            ptr::copy_nonoverlapping(k.w, e.add(KEY_HEAD_WORDS), t.sh.kw as usize);
        }
        let slots = slice::from_raw_parts_mut(t.slot, t.scap as usize);
        let pos = keytab_find_empty(slots, k.h);
        slots[pos] = keytab_slot_of(k.h, id);
        t.count += 1;
        id
    }
}

/// Interns a pre-hashed key into `SiftKeyTab` (`sift_keytab_intern_hashed`).
///
/// # Safety
/// `t` and `k` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keytab_intern_hashed(
    t: *mut CSiftKeyTab,
    k: *const CSiftTabKey,
) -> u32 {
    // SAFETY: `t` and `k` are valid; probes open-addressed table and appends on miss.
    unsafe {
        let tab = &mut *t;
        let key = &*k;
        let slots = slice::from_raw_parts(tab.slot, tab.scap as usize);
        let ents = slice::from_raw_parts(tab.ent, (tab.count as usize) * (tab.ew as usize));
        let kw = if tab.sh.kw == 0 || key.w.is_null() {
            &[]
        } else {
            slice::from_raw_parts(key.w, tab.sh.kw as usize)
        };
        let kbytes = if key.len == 0 || key.len == STR_NULL_LEN || key.p.is_null() {
            &[]
        } else {
            slice::from_raw_parts(key.p, key.len as usize)
        };
        if let Some(id) = keytab_probe(slots, ents, tab.ew as usize, key.h, kw, key.len, |ep_u64| {
            let ep = ep_u64 as usize as *const u8;
            slice::from_raw_parts(ep, kbytes.len()) == kbytes
        }) {
            return id;
        }
        append(tab, key)
    }
}

const _: () = {
    assert!(size_of::<CSiftKeyShape>() == 3);
    assert!(size_of::<CSiftTabKey>() == 32);
    assert!(size_of::<CSiftKeyTab>() == 64);
    assert!(offset_of!(CSiftKeyTab, ent) == 32);
    assert!(offset_of!(CSiftKeyTab, direct_lo) == 56);
};
