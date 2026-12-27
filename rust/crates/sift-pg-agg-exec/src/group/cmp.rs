//! Live C-ABI exports for `src/agg/gen/gen.h`, replacing `src/agg/group/cmp.c` (283 LOC).
//!
//! Backed by `sift_ht::hash::hash1` and PG/worker-arena allocation (`SiftArena` or
//! `sift_host_alloc_huge`/`sift_host_realloc_huge`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_ht::hash::hash1;

use crate::c_host::{sift_host_free, sift_host_limit_get};

use crate::abi::vec::{PG_MAX_ALLOC_SIZE, host_alloc_huge, host_realloc_huge};

use crate::consts::CMP_MAX_WORDS;
use crate::consts::{CMP_NO_ID, SIFT_ARENA_ALIGN};
const CMP_ARRAY_ALIGN: usize = 8;

/// C-ABI mirror of `SiftArena` (`src/core/sift.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftArena {
    pub base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}

impl CSiftArena {
    /// Bump-allocates `n` bytes aligned to `align` (power of 2) from `self`.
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
        // SAFETY: `off + n <= self.cap` within `self.base`.
        let p = unsafe { self.base.add(off) };
        if zero && n > 0 {
            // SAFETY: `p` has `n` writable bytes.
            unsafe { ptr::write_bytes(p, 0, n) };
        }
        p.cast()
    }
}

/// C-ABI mirror of `IStr` (`src/agg/gen/gen.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIStr {
    pub hash: u64,
    pub off: u32,
    pub len: u32,
}

/// C-ABI mirror of `Intern` (`src/agg/gen/gen.h`, size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIntern {
    pub ht: *mut u32,
    pub cap: u32,
    pub n: u32,
    pub str_cap: u32,
    pub str_arr: *mut CIStr,
    pub arena: *mut c_char,
    pub used: usize,
    pub arena_cap: usize,
}

pub use crate::abi::vec::CSiftPackSpec;

/// C-ABI mirror of `SiftCompact` (`src/agg/gen/gen.h`, size 536).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompact {
    pub arena: *mut CSiftArena,
    pub cx: *mut HostMemCtx,
    pub kw: c_int,
    pub sw: c_int,
    pub nsum: c_int,
    pub sum32: bool,
    pub sum0: c_int,
    pub cnt_hi: bool,
    pub cw: c_int,
    pub cshift: c_int,
    pub cinc: u64,
    pub last_mask: u64,
    pub strm: bool,
    pub word: *mut i8,
    pub pack: CSiftPackSpec,
    pub strk: c_int,
    pub rowk: *mut u64,
    pub intern: CIntern,
    pub code_id: *mut u32,
    pub code_ent: *mut u64,
    pub code_cap: u32,
    pub map_n: u32,
    pub map_filled: u32,
    pub map_gen: u64,
    pub tab: *mut u64,
    pub cap: u64,
    pub mask: u64,
    pub count: u64,
    pub rows: u64,
    pub emit_acc: *mut c_void,
    pub null_group: [u64; CMP_MAX_WORDS],
}

#[inline]
const fn cmp_slot_words(need: i32) -> i32 {
    let v = if need < 2 { 2u32 } else { need as u32 };
    v.next_power_of_two() as i32
}

#[inline]
fn cmp_alloc_raw(c: &CSiftCompact, n: usize, align: usize, zero: bool) -> *mut c_void {
    if !c.arena.is_null() {
        // SAFETY: `c.arena` is a valid worker bump arena.
        return unsafe { (*c.arena).alloc(n, align, zero) };
    }
    // SAFETY: allocates via `SIFT_HOST_TRY` in `c.cx`.
    unsafe { host_alloc_huge(c.cx, n, align, zero, ptr::null_mut()) }.unwrap_or(ptr::null_mut())
}

#[inline]
unsafe fn cmp_free_raw(c: &CSiftCompact, p: *mut c_void) {
    if c.arena.is_null() && !p.is_null() {
        // SAFETY: `p` was allocated in `c.cx`.
        unsafe { sift_host_free(p) };
    }
}

#[inline]
unsafe fn regrow(c: &CSiftCompact, old: *mut c_void, oldn: usize, newn: usize) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if c.arena.is_null() && !old.is_null() {
            return host_realloc_huge(old, newn, ptr::null_mut()).unwrap_or(ptr::null_mut());
        }
        let p = cmp_alloc_raw(c, newn, CMP_ARRAY_ALIGN, false);
        if !p.is_null() && !old.is_null() && oldn > 0 {
            ptr::copy_nonoverlapping(old.cast::<u8>(), p.cast::<u8>(), oldn);
        }
        p
    }
}

#[inline]
fn ht_cap_for(intern: &CIntern, n: u64) -> u32 {
    let mut cap = u64::from(intern.cap);
    while n.saturating_mul(2) > cap {
        cap = if cap == 0 {
            1024
        } else {
            cap.saturating_mul(2)
        };
    }
    if cap.saturating_mul(size_of::<u32>() as u64) > PG_MAX_ALLOC_SIZE as u64 {
        0
    } else {
        cap as u32
    }
}

#[inline]
fn str_cap_for(intern: &CIntern, n: u64) -> u32 {
    let cap = if n <= u64::from(intern.str_cap) {
        u64::from(intern.str_cap)
    } else {
        n.max(u64::from(intern.str_cap).saturating_mul(2)).max(1024)
    };
    if cap.saturating_mul(size_of::<CIStr>() as u64) > PG_MAX_ALLOC_SIZE as u64 {
        0
    } else {
        cap as u32
    }
}

#[inline]
fn arena_cap_for(intern: &CIntern, need: usize) -> usize {
    if !intern.arena.is_null() && need <= intern.arena_cap {
        return intern.arena_cap;
    }
    // SAFETY: queries optional testing limit.
    let limit =
        unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) }
            as usize;
    if need > limit {
        0
    } else {
        intern
            .arena_cap
            .saturating_mul(2)
            .max(need)
            .max(4096)
            .min(limit)
    }
}

#[inline]
fn cmp_intern_bytes(intern: &CIntern) -> usize {
    (intern.cap as usize) * size_of::<u32>()
        + (intern.str_cap as usize) * size_of::<CIStr>()
        + intern.arena_cap
}

/// Computes slot layout of `SiftCompact` (`cmp_layout`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_layout(
    c: *mut CSiftCompact,
    key1_u32: bool,
    max_words: c_int,
) -> bool {
    // SAFETY: `c` is valid.
    let t = unsafe { &mut *c };
    let mut need = t.kw + 1 + t.nsum;
    if t.kw < 1 || t.nsum < 0 {
        return false;
    }
    t.strm = t.strk == 0 && t.kw == 1 && t.nsum == 0;
    t.cnt_hi = t.strm
        || (key1_u32 && t.kw == 2 && t.strk < 0 && cmp_slot_words(need - 1) < cmp_slot_words(need));
    need -= i32::from(t.cnt_hi);
    if need > max_words {
        return false;
    }
    t.sw = cmp_slot_words(need);
    t.sum0 = if t.cnt_hi { t.kw } else { t.kw + 1 };
    t.cw = if t.cnt_hi { 1 } else { t.kw };
    t.cshift = if t.cnt_hi { 32 } else { 0 };
    t.cinc = 1u64 << t.cshift;
    t.last_mask = if t.cnt_hi && !t.strm {
        u64::from(u32::MAX)
    } else {
        u64::MAX
    };
    true
}

/// Initializes empty `SiftCompact` table of `cap` slots (`cmp_init`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_init(c: *mut CSiftCompact, cap: u64) -> bool {
    // SAFETY: `c` is valid.
    let t = unsafe { &mut *c };
    t.cap = cap;
    t.mask = cap.wrapping_sub(1);
    t.count = 0;
    let bytes = (cap as usize) * (t.sw as usize) * size_of::<u64>();
    t.tab = cmp_alloc_raw(t, bytes, SIFT_ARENA_ALIGN, true).cast::<u64>();
    !t.tab.is_null()
}

/// Returns resident bytes of `SiftCompact` (`cmp_bytes`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_bytes(c: *const CSiftCompact) -> u64 {
    // SAFETY: `c` is valid.
    let t = unsafe { &*c };
    let code_elem = if t.strm {
        size_of::<u64>()
    } else {
        size_of::<u32>()
    };
    t.cap * (t.sw as u64) * (size_of::<u64>() as u64)
        + (cmp_intern_bytes(&t.intern) as u64)
        + ((t.code_cap as usize) * code_elem) as u64
}

/// Computes peak bytes when adding `bytes` of strings and `n` strings (`cmp_grow_peak`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_grow_peak(c: *const CSiftCompact, bytes: usize, n: u32) -> usize {
    // SAFETY: `c` is valid.
    let t = unsafe { &*c };
    let intern = &t.intern;
    let hcap = if n == 0 {
        intern.cap
    } else {
        ht_cap_for(intern, u64::from(intern.n) + u64::from(n))
    };
    let scap = if n == 0 {
        intern.str_cap
    } else {
        str_cap_for(intern, u64::from(intern.n) + u64::from(n))
    };
    let acap = arena_cap_for(intern, intern.used.saturating_add(bytes));
    if (n > 0 && (hcap == 0 || scap == 0)) || acap == 0 {
        return usize::MAX;
    }
    // SAFETY: `c` is valid.
    let base = unsafe { cmp_bytes(c) } as usize;
    base + if hcap != intern.cap {
        (hcap as usize) * size_of::<u32>()
    } else {
        0
    } + if scap != intern.str_cap {
        (scap as usize) * size_of::<CIStr>()
    } else {
        0
    } + if acap != intern.arena_cap { acap } else { 0 }
}

fn intern_grow(c: &mut CSiftCompact) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ncap = ht_cap_for(&c.intern, u64::from(c.intern.cap) / 2 + 1);
        if ncap == 0 {
            return false;
        }
        let ht = cmp_alloc_raw(c, (ncap as usize) * size_of::<u32>(), CMP_ARRAY_ALIGN, true)
            .cast::<u32>();
        if ht.is_null() {
            return false;
        }
        let mask = ncap - 1;
        for id in 0..c.intern.n as usize {
            let h = (*c.intern.str_arr.add(id)).hash as u32;
            let mut i = h & mask;
            while *ht.add(i as usize) != 0 {
                i = (i + 1) & mask;
            }
            *ht.add(i as usize) = (id as u32) + 1;
        }
        if !c.intern.ht.is_null() {
            cmp_free_raw(c, c.intern.ht.cast());
        }
        c.intern.ht = ht;
        c.intern.cap = ncap;
        true
    }
}

unsafe fn sstr_put_ref(t: &mut CSiftCompact, p: *const c_char, len: u32) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let need = t.intern.used.saturating_add(len as usize);
        if t.intern.arena.is_null() || need > t.intern.arena_cap {
            let cap = arena_cap_for(&t.intern, need);
            if cap == 0 {
                return false;
            }
            let bytes = regrow(t, t.intern.arena.cast(), t.intern.used, cap).cast::<c_char>();
            if bytes.is_null() {
                return false;
            }
            t.intern.arena = bytes;
            t.intern.arena_cap = cap;
        }
        if !p.is_null() {
            if len > 0 {
                ptr::copy_nonoverlapping(p, t.intern.arena.add(t.intern.used), len as usize);
            }
            t.intern.used += len as usize;
        }
        true
    }
}

/// Ensures room for `len` more string bytes (and appends `p` when non-null) (`sstr_put`).
///
/// # Safety
/// `c` and `p` (when non-null and `len > 0`) must be valid pointers.
pub unsafe fn sstr_put(c: *mut CSiftCompact, p: *const c_char, len: u32) -> bool {
    // SAFETY: `c` is valid; delegates via exclusive `&mut CSiftCompact` without aliasing `c`.
    unsafe { sstr_put_ref(&mut *c, p, len) }
}

fn cmp_intern_reserve_ref(t: &mut CSiftCompact, n: u32, bytes: usize) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        while (t.intern.n as usize + n as usize) * 2 > t.intern.cap as usize {
            if !intern_grow(t) {
                return false;
            }
        }
        if t.intern.n + n > t.intern.str_cap {
            let cap = str_cap_for(&t.intern, u64::from(t.intern.n) + u64::from(n));
            if cap == 0 {
                return false;
            }
            let str_arr = regrow(
                t,
                t.intern.str_arr.cast(),
                (t.intern.n as usize) * size_of::<CIStr>(),
                (cap as usize) * size_of::<CIStr>(),
            )
            .cast::<CIStr>();
            if str_arr.is_null() {
                return false;
            }
            t.intern.str_arr = str_arr;
            t.intern.str_cap = cap;
        }
        sstr_put_ref(t, ptr::null(), bytes as u32)
    }
}

/// Reserves room for `n` more strings and `bytes` more arena bytes (`cmp_intern_reserve`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_intern_reserve(c: *mut CSiftCompact, n: u32, bytes: usize) -> bool {
    // SAFETY: `c` is valid; delegates via exclusive `&mut CSiftCompact`.
    unsafe { cmp_intern_reserve_ref(&mut *c, n, bytes) }
}

/// Interns a pre-hashed string into `SiftCompact` (`cmp_intern_h`).
///
/// # Safety
/// `c` and `p` (when `len > 0`) must be valid pointers.
pub unsafe extern "C" fn cmp_intern_h(
    c: *mut CSiftCompact,
    h: u64,
    p: *const c_char,
    len: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let t = &mut *c;
        if (t.intern.n as usize + 1) * 2 > t.intern.cap as usize {
            if !intern_grow(t) {
                return CMP_NO_ID;
            }
        }
        let mask = t.intern.cap - 1;
        let probe_b = if len == 0 || p.is_null() {
            &[]
        } else {
            slice::from_raw_parts(p.cast::<u8>(), len as usize)
        };
        let mut i = (h as u32) & mask;
        loop {
            let entry = *t.intern.ht.add(i as usize);
            if entry == 0 {
                break;
            }
            let is = *t.intern.str_arr.add((entry - 1) as usize);
            if is.hash == h && is.len == len {
                let cur_b = if len == 0 {
                    &[]
                } else {
                    slice::from_raw_parts(
                        t.intern.arena.add(is.off as usize).cast::<u8>(),
                        len as usize,
                    )
                };
                if cur_b == probe_b {
                    return entry - 1;
                }
            }
            i = (i + 1) & mask;
        }
        if t.intern.n == t.intern.str_cap {
            if !cmp_intern_reserve_ref(t, 1, len as usize) {
                return CMP_NO_ID;
            }
        }
        if !sstr_put_ref(t, ptr::null(), len) {
            return CMP_NO_ID;
        }
        let off = t.intern.used as u32;
        if len > 0 && !p.is_null() {
            ptr::copy_nonoverlapping(p, t.intern.arena.add(t.intern.used), len as usize);
        }
        let id = t.intern.n;
        *t.intern.str_arr.add(id as usize) = CIStr { hash: h, off, len };
        t.intern.used += len as usize;
        t.intern.n += 1;
        *t.intern.ht.add(i as usize) = t.intern.n;
        id
    }
}

#[inline]
pub unsafe fn cmp_key_hash(c: &CSiftCompact, k: *const u64) -> u64 {
    // SAFETY: `k` has `c.kw` readable `u64`s.
    unsafe {
        if c.kw == 1 {
            return hash1(*k);
        }
        if c.kw == 2 && c.strk < 0 {
            let k1 = if c.cnt_hi {
                u64::from(*k.add(1) as u32)
            } else {
                *k.add(1)
            };
            return hash1(*k ^ hash1(k1));
        }
        let mut h = hash1(*k.add((c.kw - 1) as usize));
        for i in (0..(c.kw - 1) as usize).rev() {
            h = hash1(*k.add(i) ^ h);
        }
        h
    }
}

fn cmp_grow(c: &mut CSiftCompact, budget: u64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let old = c.tab;
        let ocap = c.cap;
        let sw = c.sw as usize;
        let peak = ocap
            .saturating_mul(3)
            .saturating_mul(sw as u64)
            .saturating_mul(size_of::<u64>() as u64)
            .saturating_add(cmp_intern_bytes(&c.intern) as u64);
        if peak > budget {
            return false;
        }
        let ncap = ocap * 2;
        let bytes = (ncap as usize) * sw * size_of::<u64>();
        let tab = cmp_alloc_raw(c, bytes, SIFT_ARENA_ALIGN, true).cast::<u64>();
        if tab.is_null() {
            return false;
        }
        c.cap = ncap;
        c.mask = ncap - 1;
        c.tab = tab;
        c.count = 0;
        let cw = c.cw as usize;
        let cshift = c.cshift as u32;
        if c.strm {
            for i in 0..ocap as usize {
                let s = old.add(i * 2);
                if *s.add(cw) >> cshift == 0 {
                    continue;
                }
                let mut j = u64::from((*s) as u32) & c.mask;
                while *tab.add((j as usize) * 2 + cw) >> cshift != 0 {
                    j = (j + 1) & c.mask;
                }
                ptr::copy_nonoverlapping(s, tab.add((j as usize) * 2), 2);
                c.count += 1;
            }
        } else {
            for i in 0..ocap as usize {
                let s = old.add(i * sw);
                if *s.add(cw) >> cshift == 0 {
                    continue;
                }
                let h = cmp_key_hash(c, s);
                let mut j = h & c.mask;
                while *tab.add((j as usize) * sw + cw) >> cshift != 0 {
                    j = (j + 1) & c.mask;
                }
                ptr::copy_nonoverlapping(s, tab.add((j as usize) * sw), sw);
                c.count += 1;
            }
        }
        cmp_free_raw(c, old.cast());
        true
    }
}

/// Reserves room for `n` more groups under 5/8 load factor and `budget` (`cmp_reserve`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_reserve(c: *mut CSiftCompact, n: u64, budget: u64) -> bool {
    // SAFETY: `c` is valid.
    let t = unsafe { &mut *c };
    while t.count.saturating_add(n).saturating_mul(8) > t.cap.saturating_mul(5) {
        if !cmp_grow(t, budget) {
            return false;
        }
    }
    true
}

/// Frees all backend-allocated memory of `SiftCompact` (`cmp_free_all`).
///
/// # Safety
/// `c` must be a valid `CSiftCompact` pointer.
pub unsafe extern "C" fn cmp_free_all(c: *mut CSiftCompact) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let t = &mut *c;

        if !t.intern.ht.is_null() {
            cmp_free_raw(t, t.intern.ht.cast());
        }
        if !t.intern.str_arr.is_null() {
            cmp_free_raw(t, t.intern.str_arr.cast());
        }
        if !t.intern.arena.is_null() {
            cmp_free_raw(t, t.intern.arena.cast());
        }
        cmp_free_raw(t, t.tab.cast());
    }
}

const _: () = {
    assert!(size_of::<CSiftArena>() == 32);
    assert!(size_of::<CIStr>() == 16);
    assert!(size_of::<CIntern>() == 56);
    assert!(size_of::<CSiftPackSpec>() == 40);
    assert!(size_of::<CSiftCompact>() == 536);
    assert!(offset_of!(CSiftCompact, intern) == 136);
    assert!(offset_of!(CSiftCompact, tab) == 232);
    assert!(offset_of!(CSiftCompact, null_group) == 280);
};
