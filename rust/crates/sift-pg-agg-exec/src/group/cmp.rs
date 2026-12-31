use crate::abi::vec::{PG_MAX_ALLOC_SIZE, allocate, resize};
use crate::c::{sift_host_free, sift_host_limit_get};
use crate::consts::{CMP_MAX_WORDS, CMP_NO_ID, SIFT_ARENA_ALIGN};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_exec::par::kept_rows::TextMemory;
use sift_ht::hash::hash1;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::{FromZeros, zero_slice};
const CMP_ARRAY_ALIGN: usize = 8;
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
    pub base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}
impl CSiftArena {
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
sift_pg_base::from_zeros!(CSiftCompact);
#[inline]
const fn cmp_slot_words(need: i32) -> i32 {
    let v = if need < 2 { 2u32 } else { need as u32 };
    v.next_power_of_two() as i32
}
#[inline]
fn cmp_alloc_raw(c: &CSiftCompact, n: usize, align: usize, zero: bool) -> *mut c_void {
    unsafe {
        if !c.arena.is_null() {
            return (*c.arena).alloc(n, align, zero);
        }
        allocate(c.cx, n, align, zero).unwrap_or(ptr::null_mut()).cast()
    }
}
#[inline]
unsafe fn cmp_free_raw(c: &CSiftCompact, p: *mut c_void) {
    if c.arena.is_null() && !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
#[inline]
unsafe fn regrow(c: &CSiftCompact, old: *mut c_void, oldn: usize, newn: usize) -> *mut c_void {
    unsafe {
        if c.arena.is_null() && !old.is_null() {
            return resize(old.cast(), newn).unwrap_or(ptr::null_mut()).cast();
        }
        let p = cmp_alloc_raw(c, newn, CMP_ARRAY_ALIGN, false);
        if !p.is_null() && !old.is_null() && oldn > 0 {
            sift_pg_base::guard::copy_opt(old.cast::<u8>(), p.cast::<u8>(), oldn);
        }
        p
    }
}
#[inline]
fn ht_cap_for(intern: &CIntern, n: u64) -> u32 {
    let mut cap = u64::from(intern.cap);
    while n.saturating_mul(2) > cap {
        cap = if cap == 0 { 1024 } else { cap.saturating_mul(2) };
    }
    if cap.saturating_mul(size_of::<u32>() as u64) > PG_MAX_ALLOC_SIZE as u64 { 0 } else { cap as u32 }
}
#[inline]
fn str_cap_for(intern: &CIntern, n: u64) -> u32 {
    let cap = if n <= u64::from(intern.str_cap) {
        u64::from(intern.str_cap)
    } else {
        n.max(u64::from(intern.str_cap).saturating_mul(2)).max(1024)
    };
    if cap.saturating_mul(size_of::<CIStr>() as u64) > PG_MAX_ALLOC_SIZE as u64 { 0 } else { cap as u32 }
}
#[inline]
fn arena_cap_for(intern: &CIntern, need: usize) -> usize {
    if !intern.arena.is_null() && need <= intern.arena_cap {
        return intern.arena_cap;
    }
    let limit = unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) } as usize;
    if need > limit { 0 } else { intern.arena_cap.saturating_mul(2).max(need).max(4096).min(limit) }
}
#[inline]
fn cmp_intern_bytes(intern: &CIntern) -> usize {
    (intern.cap as usize) * size_of::<u32>() + (intern.str_cap as usize) * size_of::<CIStr>() + intern.arena_cap
}
pub fn cmp_layout(c: &mut CSiftCompact, key1_u32: bool, max_words: c_int) -> bool {
    let t = &mut *c;
    let mut need = t.kw + 1 + t.nsum;
    if t.kw < 1 || t.nsum < 0 {
        return false;
    }
    t.strm = t.strk == 0 && t.kw == 1 && t.nsum == 0;
    t.cnt_hi = t.strm || (key1_u32 && t.kw == 2 && t.strk < 0 && cmp_slot_words(need - 1) < cmp_slot_words(need));
    need -= i32::from(t.cnt_hi);
    if need > max_words {
        return false;
    }
    t.sw = cmp_slot_words(need);
    t.sum0 = if t.cnt_hi { t.kw } else { t.kw + 1 };
    t.cw = if t.cnt_hi { 1 } else { t.kw };
    t.cshift = if t.cnt_hi { 32 } else { 0 };
    t.cinc = 1u64 << t.cshift;
    t.last_mask = if t.cnt_hi && !t.strm { u64::from(u32::MAX) } else { u64::MAX };
    true
}
pub unsafe fn cmp_init(c: *mut CSiftCompact, cap: u64) -> bool {
    let t = unsafe { &mut *c };
    t.cap = cap;
    t.mask = cap.wrapping_sub(1);
    t.count = 0;
    let bytes = (cap as usize) * (t.sw as usize) * size_of::<u64>();
    t.tab = cmp_alloc_raw(t, bytes, SIFT_ARENA_ALIGN, true).cast::<u64>();
    !t.tab.is_null()
}
pub fn cmp_bytes(c: &CSiftCompact) -> u64 {
    let t = c;
    let code_elem = if t.strm { size_of::<u64>() } else { size_of::<u32>() };
    t.cap * (t.sw as u64) * (size_of::<u64>() as u64)
        + (cmp_intern_bytes(&t.intern) as u64)
        + ((t.code_cap as usize) * code_elem) as u64
}
pub unsafe fn cmp_grow_peak(c: *const CSiftCompact, bytes: usize, n: u32) -> usize {
    unsafe {
        let t = &*c;
        let intern = &t.intern;
        let hcap = if n == 0 { intern.cap } else { ht_cap_for(intern, u64::from(intern.n) + u64::from(n)) };
        let scap = if n == 0 { intern.str_cap } else { str_cap_for(intern, u64::from(intern.n) + u64::from(n)) };
        let acap = arena_cap_for(intern, intern.used.saturating_add(bytes));
        if (n > 0 && (hcap == 0 || scap == 0)) || acap == 0 {
            return usize::MAX;
        }
        let base = cmp_bytes(&*c) as usize;
        base + if hcap != intern.cap { (hcap as usize) * size_of::<u32>() } else { 0 }
            + if scap != intern.str_cap { (scap as usize) * size_of::<CIStr>() } else { 0 }
            + if acap != intern.arena_cap { acap } else { 0 }
    }
}
fn intern_grow(c: &mut CSiftCompact) -> bool {
    unsafe {
        let ncap = ht_cap_for(&c.intern, u64::from(c.intern.cap) / 2 + 1);
        if ncap == 0 {
            return false;
        }
        let ht = cmp_alloc_raw(c, (ncap as usize) * size_of::<u32>(), CMP_ARRAY_ALIGN, true).cast::<u32>();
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
                sift_pg_base::guard::copy_opt(p, t.intern.arena.add(t.intern.used), len as usize);
            }
            t.intern.used += len as usize;
        }
        true
    }
}
pub unsafe fn sstr_put(c: &mut CSiftCompact, p: *const c_char, len: u32) -> bool {
    unsafe { sstr_put_ref(c, p, len) }
}
fn cmp_intern_reserve_ref(t: &mut CSiftCompact, n: u32, bytes: usize) -> bool {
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
pub fn cmp_intern_reserve(c: &mut CSiftCompact, n: u32, bytes: usize) -> bool {
    cmp_intern_reserve_ref(c, n, bytes)
}
pub unsafe fn cmp_intern_h(c: *mut CSiftCompact, h: u64, p: *const c_char, len: u32) -> u32 {
    unsafe {
        let t = &mut *c;
        if (t.intern.n as usize + 1) * 2 > t.intern.cap as usize {
            if !intern_grow(t) {
                return CMP_NO_ID;
            }
        }
        let mask = t.intern.cap - 1;
        let probe_b = if len == 0 || p.is_null() { &[] } else { crate::guard::opt_slice(p.cast::<u8>(), len as usize) };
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
                    crate::guard::opt_slice(t.intern.arena.add(is.off as usize).cast::<u8>(), len as usize)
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
            sift_pg_base::guard::copy_opt(p, t.intern.arena.add(t.intern.used), len as usize);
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
    let key = unsafe { crate::guard::opt_slice(k, c.kw as usize) };
    let last = key.len() - 1;
    let high = if c.kw == 2 && c.strk < 0 && c.cnt_hi { u64::from(key[last] as u32) } else { key[last] };
    key[..last].iter().rev().fold(hash1(high), |h, word| hash1(word ^ h))
}
fn cmp_grow(c: &mut CSiftCompact, budget: u64) -> bool {
    unsafe {
        let (old, ocap, sw) = (c.tab, c.cap, c.sw as usize);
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
        let (cw, cshift) = (c.cw as usize, c.cshift as u32);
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
                sift_pg_base::guard::copy_opt(s, tab.add((j as usize) * 2), 2);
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
                sift_pg_base::guard::copy_opt(s, tab.add((j as usize) * sw), sw);
                c.count += 1;
            }
        }
        cmp_free_raw(c, old.cast());
        true
    }
}
pub fn cmp_reserve(t: &mut CSiftCompact, n: u64, budget: u64) -> bool {
    while t.count.saturating_add(n).saturating_mul(8) > t.cap.saturating_mul(5) {
        if !cmp_grow(t, budget) {
            return false;
        }
    }
    true
}
pub unsafe fn cmp_free_all(t: &mut CSiftCompact) {
    unsafe {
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
