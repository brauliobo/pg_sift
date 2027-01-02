use crate::consts::{SIFT_ARENA_ALIGN, SIFT_KEYTAB_NONE};
use crate::group::cmp::CSiftArena;
use core::mem::{offset_of, size_of};
use sift_agg_group::keytab::{
    KEY_HEAD_WORDS, STR_NULL_LEN, keytab_find_empty, keytab_hash_key, keytab_probe, keytab_rehash_slots, keytab_slot_of,
};
const KEYTAB_FIRST: u32 = 32;
/// C-ABI mirror of `SiftKeyShape` (`src/agg/par/keytab.h`, size 3).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyShape {
    pub kw: u8,
    pub str_col: bool,
    pub npay: u8,
}
sift_pg_base::from_zeros!(CSiftKeyShape);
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
    a: *mut CSiftArena,
    pub sh: CSiftKeyShape,
    pub borrow: bool,
    pub ew: u32,
    pub payoff: u32,
    pub count: u32,
    pub ecap: u32,
    pub scap: u32,
    ent: *mut u64,
    slot: *mut u64,
    pub direct_n: u32,
    pub direct_lo: u64,
}
sift_pg_base::from_zeros!(CSiftKeyTab);
impl CSiftKeyTab {
    #[inline]
    pub(crate) const fn arena_ptr(&self) -> *mut CSiftArena {
        self.a
    }
    #[inline]
    pub(crate) fn entries_words(&self) -> &[u64] {
        // SAFETY: `sift_keytab_init*` and `ents_alloc` keep `count * ew` initialized words at `ent`.
        unsafe { crate::guard::opt_slice(self.ent, (self.count as usize) * (self.ew as usize)) }
    }
    #[inline]
    pub(crate) fn entry(&self, id: u32) -> &[u64] {
        let ew = self.ew as usize;
        &self.entries_words()[(id as usize) * ew..][..ew]
    }
    #[inline]
    pub(crate) fn payload(&self, id: u32) -> &[u64] {
        &self.entry(id)[self.payoff as usize..]
    }
    #[inline]
    pub(crate) fn payload_mut(&mut self, id: u32) -> &mut [u64] {
        let (ew, payoff) = (self.ew as usize, self.payoff as usize);
        // SAFETY: as in `entries_words`, and the table is borrowed for writing.
        let all = unsafe { crate::guard::opt_slice_mut(self.ent, (self.count as usize) * ew) };
        &mut all[(id as usize) * ew..][payoff..ew]
    }
    /// # Safety
    /// `id < self.count`, and the caller must not alias another thread's mutable access to the same entry.
    #[inline]
    pub(crate) fn payload_ptr(&self, id: u32) -> *mut u64 {
        let (ew, payoff) = (self.ew as usize, self.payoff as usize);
        let idx = (id as usize) * ew + payoff;
        // SAFETY: `ent` holds `count * ew` words initialized by `sift_keytab_init*`/`ents_alloc`.
        unsafe { crate::guard::opt_slice_mut(self.ent, idx + 1)[idx..].as_mut_ptr() }
    }
}
pub(crate) fn key_hash(sh: &CSiftKeyShape, words: &[u64], str_bytes: Option<&[u8]>) -> u64 {
    keytab_hash_key(words, sh.str_col, str_bytes)
}
pub unsafe extern "C" fn sift_key_hash(sh: *const CSiftKeyShape, w: *const u64, p: *const u8, len: u32) -> u64 {
    let (s, words, str_bytes) = unsafe {
        let s = &*sh;
        let words = if s.kw == 0 || w.is_null() { &[] } else { crate::guard::opt_slice(w, s.kw as usize) };
        let sb = if !s.str_col || len == STR_NULL_LEN {
            None
        } else if len == 0 || p.is_null() {
            Some(&[][..])
        } else {
            Some(crate::guard::opt_slice(p, len as usize))
        };
        (s, words, sb)
    };
    key_hash(s, words, str_bytes)
}
fn slots_alloc(t: &mut CSiftKeyTab, scap: u32) -> bool {
    unsafe {
        let s = (*t.a).alloc((scap as usize) * size_of::<u64>(), SIFT_ARENA_ALIGN, true).cast::<u64>();
        if s.is_null() {
            return false;
        }
        t.scap = scap;
        t.slot = s;
        let slots = crate::guard::opt_slice_mut(s, scap as usize);
        let ents =
            if t.count == 0 { &[] } else { crate::guard::opt_slice(t.ent, (t.count as usize) * (t.ew as usize)) };
        keytab_rehash_slots(ents, t.ew as usize, t.count, slots);
    }
    true
}
fn ents_alloc(t: &mut CSiftKeyTab, ecap: u32) -> bool {
    let bytes = (ecap as usize) * (t.ew as usize) * size_of::<u64>();
    unsafe {
        let e = (*t.a).alloc(bytes, SIFT_ARENA_ALIGN, false).cast::<u64>();
        if e.is_null() {
            return false;
        }
        if t.count > 0 {
            sift_pg_base::guard::copy_opt(t.ent, e, (t.count as usize) * (t.ew as usize));
        }
        t.ent = e;
        t.ecap = ecap;
    }
    true
}
pub(crate) fn keytab_init(tab: &mut CSiftKeyTab, a: &mut CSiftArena, sh: CSiftKeyShape, borrow: bool) -> bool {
    let payoff = (KEY_HEAD_WORDS as u32) + u32::from(sh.kw);
    *tab = CSiftKeyTab {
        a,
        sh,
        borrow,
        ew: payoff + u32::from(sh.npay),
        payoff,
        ..sift_pg_base::zero::FromZeros::new_zeroed()
    };
    ents_alloc(tab, KEYTAB_FIRST) && slots_alloc(tab, 2 * KEYTAB_FIRST)
}
pub unsafe extern "C" fn sift_keytab_init(
    t: *mut CSiftKeyTab,
    a: *mut CSiftArena,
    sh: CSiftKeyShape,
    borrow: bool,
) -> bool {
    unsafe { keytab_init(&mut *t, &mut *a, sh, borrow) }
}
pub(crate) fn keytab_init_direct(
    tab: &mut CSiftKeyTab,
    a: &mut CSiftArena,
    sh: CSiftKeyShape,
    lo: i64,
    n: u32,
) -> bool {
    *tab = CSiftKeyTab {
        a,
        sh,
        ew: u32::from(sh.npay),
        direct_n: n,
        direct_lo: lo as u64,
        ..sift_pg_base::zero::FromZeros::new_zeroed()
    };
    if !ents_alloc(tab, n) {
        return false;
    }
    let words = (n as usize) * (tab.ew as usize);
    if words > 0 {
        unsafe { sift_pg_base::guard::opt_slice_mut(tab.ent, words) }.fill(0);
    }
    tab.count = n;
    true
}
pub unsafe extern "C" fn sift_keytab_init_direct(
    t: *mut CSiftKeyTab,
    a: *mut CSiftArena,
    sh: CSiftKeyShape,
    lo: i64,
    n: u32,
) -> bool {
    unsafe { keytab_init_direct(&mut *t, &mut *a, sh, lo, n) }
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
fn append(t: &mut CSiftKeyTab, k: &CSiftTabKey) -> u32 {
    unsafe {
        let mut p = k.p;
        if !t.borrow && k.len > 0 && k.len != STR_NULL_LEN {
            let copy = (*t.a).alloc(k.len as usize, 1, false).cast::<u8>();
            if copy.is_null() {
                return SIFT_KEYTAB_NONE;
            }
            sift_pg_base::guard::copy_opt(k.p, copy, k.len as usize);
            p = copy;
        }
        if !grow(t) {
            return SIFT_KEYTAB_NONE;
        }
        let id = t.count;
        let ew = t.ew as usize;
        let off = (id as usize) * ew;
        let e = &mut sift_pg_base::guard::opt_slice_mut(t.ent, (t.ecap as usize) * ew)[off..off + ew];
        e.fill(0);
        e[0] = k.h;
        e[1] = p as usize as u64;
        e[2] = u64::from(k.len);
        let kw = t.sh.kw as usize;
        if kw > 0 {
            e[KEY_HEAD_WORDS..KEY_HEAD_WORDS + kw].copy_from_slice(crate::guard::opt_slice(k.w, kw));
        }
        let slots = crate::guard::opt_slice_mut(t.slot, t.scap as usize);
        let pos = keytab_find_empty(slots, k.h);
        slots[pos] = keytab_slot_of(k.h, id);
        t.count += 1;
        id
    }
}
pub(crate) fn keytab_intern_hashed(tab: &mut CSiftKeyTab, key: &CSiftTabKey) -> u32 {
    unsafe {
        let slots = crate::guard::opt_slice(tab.slot, tab.scap as usize);
        let ents = crate::guard::opt_slice(tab.ent, (tab.count as usize) * (tab.ew as usize));
        let kw =
            if tab.sh.kw == 0 || key.w.is_null() { &[] } else { crate::guard::opt_slice(key.w, tab.sh.kw as usize) };
        let kbytes = if key.len == 0 || key.len == STR_NULL_LEN || key.p.is_null() {
            &[]
        } else {
            crate::guard::opt_slice(key.p, key.len as usize)
        };
        if let Some(id) = keytab_probe(slots, ents, tab.ew as usize, key.h, kw, key.len, |ep_u64| {
            let ep = crate::abi::pg_leaves::u64_p::<u8>(ep_u64).cast_const();
            crate::guard::opt_slice(ep, kbytes.len()) == kbytes
        }) {
            return id;
        }
        append(tab, key)
    }
}
pub unsafe extern "C" fn sift_keytab_intern_hashed(t: *mut CSiftKeyTab, k: *const CSiftTabKey) -> u32 {
    unsafe { keytab_intern_hashed(&mut *t, &*k) }
}
const _: () = {
    assert!(size_of::<CSiftKeyShape>() == 3);
    assert!(size_of::<CSiftTabKey>() == 32);
    assert!(size_of::<CSiftKeyTab>() == 64);
    assert!(offset_of!(CSiftKeyTab, ent) == 32);
    assert!(offset_of!(CSiftKeyTab, direct_lo) == 56);
};
