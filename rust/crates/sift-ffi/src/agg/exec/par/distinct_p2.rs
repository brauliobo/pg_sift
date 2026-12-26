//! Live C-ABI export for `src/agg/par/distinct_int.h` (`sift_dist_phase2`), replacing
//! `src/agg/par/distinct_p2.c` (265 LOC).
//!
//! Pure worker-thread radix `COUNT(DISTINCT)` phase 2 backed by `sift_ht::hash::du64_pair_hash`
//! and `par_keytab`.

use crate::agg_plan_ffi::distinct_u64::{
    sift_du64_dedup_slice, sift_du64_rehash, sift_du64g_dedup_bucket, sift_du64g_rehash,
};
use crate::core_runtime::shm_par::sift_radix_scan;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_ht::hash::du64_pair_hash;

use crate::agg::exec::abi::agg::CSiftParArenas;
use crate::agg::exec::par::distinct::{CSiftParDistinct, DistOut, DistWorker};
use crate::agg::exec::par::group::CSiftRadixOut;

use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::par::keytab::{
    CSiftKeyShape, CSiftKeyTab, CSiftTabKey, sift_keytab_init, sift_keytab_intern_hashed,
};

use crate::agg::exec::consts::SIFT_KEY_HEAD;
use crate::agg::exec::consts::{SIFT_ARENA_ALIGN, SIFT_KEYTAB_NONE};
const DIST_TILE: usize = 256;
const DIST_FIRST_CAP: u64 = 1024;
const DIST_PART_MAX: u64 = 16_384;

/// C-ABI mirror of `SiftDuPair` (`src/agg/distinct/u64.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDuPair {
    pub val: u64,
    pub gid1: u32,
    pub h32: u32,
}

type SiftRadixChunkFn = unsafe extern "C" fn(arg: *mut c_void, data: *const u8, len: u32) -> bool;

#[inline]
unsafe fn worker_ptr(d: &CSiftParDistinct, idx: usize) -> *mut DistWorker {
    // SAFETY: `idx < d.nw` is within `d.w`.
    unsafe { d.w.add(idx) }
}

#[inline]
const fn dist_pay_mm(d: &CSiftParDistinct, m: u32) -> usize {
    (1 + (d.sp.nsum as u32) + 3 * m) as usize
}

#[inline]
const fn dist_pay_last(d: &CSiftParDistinct) -> usize {
    dist_pay_mm(d, d.sp.nmm as u32)
}

#[inline]
unsafe fn keytab_at(t: &CSiftKeyTab, id: u32) -> *mut u64 {
    // SAFETY: `id < t.ecap`.
    unsafe { t.ent.add((id as usize) * (t.ew as usize)) }
}

#[inline]
unsafe fn keytab_pay(t: &CSiftKeyTab, e: *mut u64) -> *mut u64 {
    // SAFETY: `e` is a valid entry in `t`.
    unsafe { e.add(t.payoff as usize) }
}

#[inline]
unsafe fn keytab_intern_of(t: *mut CSiftKeyTab, e: *const u64) -> u32 {
    // SAFETY: `t` and `e` are valid.
    unsafe {
        let k = CSiftTabKey {
            h: *e,
            w: e.add(SIFT_KEY_HEAD),
            p: (*e.add(1)) as usize as *const u8,
            len: *e.add(2) as u32,
        };
        if (*t).direct_n != 0 {
            let at = (*k.w).wrapping_sub((*t).direct_lo);
            if at < u64::from((*t).direct_n) {
                at as u32
            } else {
                SIFT_KEYTAB_NONE
            }
        } else {
            sift_keytab_intern_hashed(t, &k)
        }
    }
}

#[inline]
unsafe fn dist_mm_offer_borrow(s: *mut u64, is_max: bool, p: *const u8, len: u32) {
    // SAFETY: `s` has 3 words `[ptr, len+1, cap]`.
    unsafe {
        let cur_len1 = *s.add(1);
        let better = if cur_len1 == 0 {
            true
        } else {
            let cur_len = (cur_len1 - 1) as usize;
            let cur_p = (*s) as usize as *const u8;
            let a = if len == 0 {
                &[]
            } else {
                slice::from_raw_parts(p, len as usize)
            };
            let b = if cur_len == 0 {
                &[]
            } else {
                slice::from_raw_parts(cur_p, cur_len)
            };
            if is_max { a > b } else { a < b }
        };
        if better {
            *s = p as usize as u64;
            *s.add(1) = u64::from(len) + 1;
            *s.add(2) = 0;
        }
    }
}

struct P2 {
    d: *mut CSiftParDistinct,
    t: usize,
    src: *mut DistWorker,
    work: *mut CSiftArena,
    k2: CSiftKeyTab,
    v2: CSiftKeyTab,
    flat: *mut u64,
    pairs: *mut CSiftDuPair,
    cap: u64,
    count: u64,
    zero: bool,
}

impl P2 {
    unsafe fn tab_open(&mut self, part: u32) -> bool {
        // SAFETY: `self.d` points to a valid `CSiftParDistinct`.
        let d = unsafe { &*self.d };
        let mut bound = 0u64;
        for v in 0..d.nw.max(0) as usize {
            // SAFETY: reads `w->raw.st[part].nrec`.
            bound += unsafe { (*worker_ptr(d, v)).raw.st[part as usize].nrec };
        }
        let grouped = d.grouped;
        let cap_max = if grouped {
            4 * DIST_PART_MAX
        } else {
            DIST_PART_MAX
        };
        let want = (bound.min(cap_max) * 2).max(DIST_FIRST_CAP);
        self.cap = want.next_power_of_two();
        // SAFETY: allocates zeroed flat or pair table in `self.work`.
        unsafe {
            if grouped {
                self.pairs = (*self.work)
                    .alloc(
                        (self.cap as usize) * size_of::<CSiftDuPair>(),
                        SIFT_ARENA_ALIGN,
                        true,
                    )
                    .cast::<CSiftDuPair>();
                !self.pairs.is_null()
            } else {
                self.flat = (*self.work)
                    .alloc(
                        (self.cap as usize) * size_of::<u64>(),
                        SIFT_ARENA_ALIGN,
                        true,
                    )
                    .cast::<u64>();
                !self.flat.is_null()
            }
        }
    }

    unsafe fn tab_grow(&mut self) -> bool {
        let ncap = self.cap * 2;
        // SAFETY: allocates doubled table and rehashes into it.
        unsafe {
            if (*self.d).grouped {
                let n = (*self.work)
                    .alloc(
                        (ncap as usize) * size_of::<CSiftDuPair>(),
                        SIFT_ARENA_ALIGN,
                        true,
                    )
                    .cast::<CSiftDuPair>();
                if n.is_null() {
                    return false;
                }
                sift_du64g_rehash(n.cast(), ncap, self.pairs.cast(), self.cap);
                self.pairs = n;
            } else {
                let n = (*self.work)
                    .alloc((ncap as usize) * size_of::<u64>(), SIFT_ARENA_ALIGN, true)
                    .cast::<u64>();
                if n.is_null() {
                    return false;
                }
                sift_du64_rehash(n, ncap, self.flat, self.cap);
                self.flat = n;
            }
        }
        self.cap = ncap;
        true
    }

    unsafe fn tab_room(&mut self, more: u32) -> bool {
        while (self.count + u64::from(more)) * 2 > self.cap {
            // SAFETY: doubles table capacity.
            if !unsafe { self.tab_grow() } {
                return false;
            }
        }
        true
    }

    unsafe fn scan_threads(&mut self, part: u32, agg: bool, cb: SiftRadixChunkFn) -> bool {
        // SAFETY: `self.d` is valid.
        let nw = unsafe { (*self.d).nw }.max(0) as usize;
        let self_ptr: *mut c_void = (self as *mut Self).cast();
        for v in 0..nw {
            // SAFETY: `v < nw` is within `d.w`.
            let w = unsafe { worker_ptr(&*self.d, v) };
            self.src = w;
            // SAFETY: scans partition `part` of worker `v`'s radix buffer.
            let radix: *const CSiftRadixOut = unsafe {
                if agg {
                    ptr::addr_of!((*w).agg)
                } else {
                    ptr::addr_of!((*w).raw)
                }
            };
            // SAFETY: `radix` points to a valid `SiftRadixOut`.
            let ok = unsafe { sift_radix_scan(radix.cast(), part, Some(cb), self_ptr) };
            if !ok {
                return false;
            }
        }
        true
    }
}

unsafe extern "C" fn flat_chunk(arg: *mut c_void, data: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `&mut P2`.
    let p = unsafe { &mut *arg.cast::<P2>() };
    let mut off = 0usize;
    let total = len as usize;
    while off < total {
        let m = ((total - off) / 8).min(DIST_TILE);
        // SAFETY: `data + off` holds `m` aligned `u64`s.
        let vals = unsafe { data.add(off).cast::<u64>() };
        // SAFETY: ensures table headroom.
        if !unsafe { p.tab_room(m as u32) } {
            return false;
        }
        if !p.zero {
            // SAFETY: checks for zero sentinel.
            if unsafe { slice::from_raw_parts(vals, m) }.contains(&0) {
                p.zero = true;
            }
        }
        // SAFETY: deduplicates slice into `p.flat`.
        p.count += u64::from(unsafe { sift_du64_dedup_slice(p.flat, p.cap, vals, m as u32) });
        off += m * 8;
    }
    true
}

unsafe extern "C" fn text_chunk(arg: *mut c_void, data: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `&mut P2`.
    let p = unsafe { &mut *arg.cast::<P2>() };
    // SAFETY: `p.src` points to a valid `DistWorker`.
    let src_vals = unsafe { &(*p.src).vals };
    let words = (len as usize) / size_of::<u64>();
    // SAFETY: radix chunks are multiples of 8 bytes holding `u64` value codes.
    let vals = unsafe { slice::from_raw_parts(data.cast::<u64>(), words) };
    for &code in vals {
        // SAFETY: interns text value into `p.v2`.
        if unsafe { keytab_intern_of(&mut p.v2, keytab_at(src_vals, code as u32)) }
            == SIFT_KEYTAB_NONE
        {
            return false;
        }
    }
    true
}

unsafe extern "C" fn agg_chunk(arg: *mut c_void, data: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `&mut P2`.
    let p = unsafe { &mut *arg.cast::<P2>() };
    // SAFETY: `p.src` and `p.d` are valid.
    let (src_keys, d) = unsafe { (&(*p.src).keys, &*p.d) };
    let nsum = usize::from(d.sp.nsum);
    let nmm = u32::from(d.sp.nmm);
    let mm_max = u16::from(d.sp.mm_max);
    let pay_last = dist_pay_last(d);
    let words = 1 + pay_last;
    let mut off = 0usize;
    while off < len as usize {
        // SAFETY: `rec` holds `words` `u64`s.
        let rec = unsafe { data.add(off).cast::<u64>() };
        // SAFETY: `rec[0]` is key ID in `src->keys`.
        let e = unsafe { keytab_at(src_keys, (*rec) as u32) };
        // SAFETY: interns key into partition table `p.k2`.
        let id = unsafe { keytab_intern_of(&mut p.k2, e) };
        if id == SIFT_KEYTAB_NONE {
            return false;
        }
        // SAFETY: merges row count, sums, min/max text states, and stores remapped ID.
        unsafe {
            let pay = keytab_pay(&p.k2, keytab_at(&p.k2, id));
            for m in 0..=nsum {
                *pay.add(m) = (*pay.add(m)).wrapping_add(*rec.add(1 + m));
            }
            for m in 0..nmm {
                let mm_off = dist_pay_mm(d, m);
                let s = rec.add(1 + mm_off);
                if *s.add(1) != 0 {
                    dist_mm_offer_borrow(
                        pay.add(mm_off),
                        ((mm_max >> m) & 1) != 0,
                        (*s) as usize as *const u8,
                        (*s.add(1) - 1) as u32,
                    );
                }
            }
            *keytab_pay(src_keys, e).add(pay_last) = u64::from(id);
        }
        off += words * 8;
    }
    true
}

unsafe extern "C" fn pair_chunk(arg: *mut c_void, data: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `&mut P2`.
    let p = unsafe { &mut *arg.cast::<P2>() };
    // SAFETY: `p.d` and `p.src` are valid.
    let (d, src) = unsafe { (&*p.d, &*p.src) };
    let direct = d.direct;
    let vstr = d.sp.vstr;
    let as_written = direct && !vstr;
    let pay_last = dist_pay_last(d);
    let tab: &CSiftKeyTab = if direct {
        // SAFETY: selects direct worker key table.
        unsafe { &(*worker_ptr(d, p.t)).keys }
    } else {
        &p.k2
    };
    // SAFETY: computes base pointer to per-key distinct counters.
    let distinct = unsafe { keytab_pay(tab, keytab_at(tab, 0)).add(pay_last) };
    let step = tab.ew as usize;
    let src_keys = &src.keys;
    let src_vals = &src.vals;

    let mut off = 0usize;
    let total = len as usize;
    while off < total {
        let m = ((total - off) / size_of::<CSiftDuPair>()).min(DIST_TILE);
        // SAFETY: ensures table headroom.
        if !unsafe { p.tab_room(m as u32) } {
            return false;
        }
        let mut tile = [CSiftDuPair::default(); DIST_TILE];
        // SAFETY: `rec` holds `m` `CSiftDuPair`s.
        let rec = unsafe { slice::from_raw_parts(data.add(off).cast::<CSiftDuPair>(), m) };
        if as_written {
            tile[..m].copy_from_slice(rec);
        } else {
            for (dst_p, &rp) in tile.iter_mut().zip(rec.iter()) {
                let kid = rp.gid1 - 1;
                let g = if direct {
                    kid
                } else {
                    // SAFETY: reads remapped group ID written during `agg_chunk`.
                    unsafe { *keytab_pay(src_keys, keytab_at(src_keys, kid)).add(pay_last) as u32 }
                };
                let mut v = rp.val;
                if vstr {
                    // SAFETY: interns text value in `p.v2`.
                    let vid = unsafe { keytab_intern_of(&mut p.v2, keytab_at(src_vals, v as u32)) };
                    if vid == SIFT_KEYTAB_NONE {
                        return false;
                    }
                    v = u64::from(vid);
                }
                *dst_p = CSiftDuPair {
                    val: v,
                    gid1: g + 1,
                    h32: du64_pair_hash(v, g) as u32,
                };
            }
        }
        // SAFETY: deduplicates tile into `p.pairs`.
        let fresh = unsafe {
            sift_du64g_dedup_bucket(p.pairs.cast(), p.cap, tile.as_mut_ptr().cast(), m as u32)
        };
        for item in tile.iter().take(fresh as usize) {
            let idx = (item.gid1 - 1) as usize * step;
            // SAFETY: increments per-key distinct count.
            unsafe { *distinct.add(idx) += 1 };
        }
        p.count += u64::from(fresh);
        off += m * size_of::<CSiftDuPair>();
    }
    true
}

unsafe fn keys_out(p: &P2) -> bool {
    if p.k2.count == 0 {
        return true;
    }
    let bytes = (p.k2.count as usize) * (p.k2.ew as usize) * size_of::<u64>();
    // SAFETY: `d->ar->w[t].state` is valid.
    let state_arena = unsafe {
        let ar = (*p.d).ar.cast::<CSiftParArenas>();
        &mut (*ar).w[p.t].state
    };
    let o_raw = state_arena.alloc(size_of::<DistOut>() + bytes, size_of::<u64>(), false);
    if o_raw.is_null() {
        return false;
    }
    let o = o_raw.cast::<DistOut>();
    // SAFETY: writes `DistOut` header, copies entries, and appends to worker output list.
    unsafe {
        (*o).next = ptr::null_mut();
        (*o).n = p.k2.count;
        ptr::copy_nonoverlapping(
            p.k2.ent.cast::<u8>(),
            o_raw.cast::<u8>().add(size_of::<DistOut>()),
            bytes,
        );
        let w = &mut *worker_ptr(&*p.d, p.t);
        if w.out.is_null() {
            w.out = o;
        } else {
            (*w.out_tail).next = o;
        }
        w.out_tail = o;
    }
    true
}

/// Phase 2 of radix parallel `COUNT(DISTINCT)` for partition `part` on worker `t` (`sift_dist_phase2`).
///
/// # Safety
/// `d_raw` and `work` must be valid pointers.
pub unsafe extern "C" fn sift_dist_phase2(
    d_raw: *mut c_void,
    t: c_int,
    part: u32,
    work: *mut CSiftArena,
) -> bool {
    let d_ptr = d_raw.cast::<CSiftParDistinct>();
    // SAFETY: caller guarantees `d_raw` points to a valid `CSiftParDistinct`.
    let d = unsafe { &*d_ptr };
    let zero_tab = CSiftKeyTab {
        a: ptr::null_mut(),
        sh: CSiftKeyShape {
            kw: 0,
            str_col: false,
            npay: 0,
        },
        borrow: false,
        ew: 0,
        payoff: 0,
        count: 0,
        ecap: 0,
        scap: 0,
        ent: ptr::null_mut(),
        slot: ptr::null_mut(),
        direct_n: 0,
        direct_lo: 0,
    };
    let mut p = P2 {
        d: d_ptr,
        t: t as usize,
        src: ptr::null_mut(),
        work,
        k2: zero_tab,
        v2: zero_tab,
        flat: ptr::null_mut(),
        pairs: ptr::null_mut(),
        cap: 0,
        count: 0,
        zero: false,
    };
    let grouped = d.grouped;
    let direct = d.direct;
    let vstr = d.sp.vstr;
    let ks = d.ks;
    let vs = d.vs;
    if grouped && !direct {
        // SAFETY: initializes partition key table `p.k2`.
        if !unsafe { sift_keytab_init(&mut p.k2, work, ks, true) } {
            return false;
        }
    }
    if vstr {
        // SAFETY: initializes partition text-value table `p.v2`.
        if !unsafe { sift_keytab_init(&mut p.v2, work, vs, true) } {
            return false;
        }
    }
    if grouped {
        // SAFETY: runs grouped phase 2 (direct or hashed).
        return unsafe {
            if direct {
                p.tab_open(part) && p.scan_threads(part, false, pair_chunk)
            } else {
                p.tab_open(part)
                    && p.scan_threads(part, true, agg_chunk)
                    && p.scan_threads(part, false, pair_chunk)
                    && keys_out(&p)
            }
        };
    }
    // SAFETY: `t < d.nw` is within `d.w`.
    let w = unsafe { &mut *worker_ptr(d, t as usize) };
    if vstr {
        // SAFETY: scans text values into `p.v2`.
        if !unsafe { p.scan_threads(part, false, text_chunk) } {
            return false;
        }
        w.cnt += u64::from(p.v2.count);
        return true;
    }
    // SAFETY: opens flat table and scans u64 values.
    if !unsafe { p.tab_open(part) && p.scan_threads(part, false, flat_chunk) } {
        return false;
    }
    w.cnt += p.count + u64::from(p.zero);
    true
}

const _: () = {
    assert!(size_of::<CSiftDuPair>() == 16);
    assert!(offset_of!(CSiftDuPair, gid1) == 8);
    assert!(size_of::<DistOut>() == 16);
};
