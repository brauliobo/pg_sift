//! Live C-ABI exports for `src/agg/par/distinct.h`, replacing `src/agg/par/distinct.c` (551 LOC).
//!
//! 100% pure Rust compute-thread parallel radix `COUNT(DISTINCT)` (phase 1, prepare, seal,
//! finish, and input/output iteration): zero PG allocations, zero `ereport`, zero C shell.

use crate::agg::exec::distinct::exact::SIFT_DIST_CACHE_BYTES;
use crate::agg::exec::distinct::exact::SIFT_DIST_CACHE_SLOTS;
use crate::agg::exec::par::group::ARENAS_ELEM_SIZE;
use crate::agg::exec::par::group::ARENAS_OFF_STATE;
use crate::agg::exec::par::group::ARENAS_OFF_W;
use crate::agg::exec::par::group::SIFT_ARENA_ALIGN;
use crate::core_runtime::shm_par::{sift_err_fill, sift_radix_init, sift_radix_publish};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::agg::SIFT_STR_NULL;

use sift_ht::hash::{du64_mix, du64_pair_hash};

use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::par::distinct_p2::{CSiftDuPair, sift_dist_phase2};
use crate::agg::exec::par::keytab::{
    CSiftKeyShape, CSiftKeyTab, CSiftTabKey, sift_key_hash, sift_keytab_init,
    sift_keytab_init_direct, sift_keytab_intern_hashed,
};
use crate::agg::exec::par::tseries::CSiftErr;

use crate::agg::exec::par::derive::CSiftStrRef;
use crate::agg::exec::par::group::{
    CSiftRadixOut, SIFT_RADIX_PARTS, radix_fits, radix_part, radix_reserve,
};
use crate::agg::exec::par::rows::CSiftParOps;

pub(crate) use crate::agg::exec::consts::SIFT_KEY_HEAD;
use crate::agg::exec::consts::SIFT_KEYTAB_NONE;
pub(crate) use crate::agg::exec::consts::SIFT_PAR_GROUP_KEY_WORDS;
pub(crate) const SIFT_PAR_DISTINCT_MM_MAX: usize = 4;
pub(crate) const SIFT_ERR_WORK_MEM: u32 = 8;

type DistFillFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u32,
    u32,
    *mut CSiftArena,
    *mut CSiftParDistinctBatch,
    *mut CSiftErr,
) -> bool;
type DistOverflowFn = unsafe extern "C" fn(*mut c_void, *const c_void, u32);
pub(crate) type EachRowFn = unsafe extern "C" fn(*mut c_void, *const CSiftParDistinctRow);
pub(crate) type EachValueFn =
    unsafe extern "C" fn(*mut c_void, *const u64, CSiftStrRef, u64, CSiftStrRef);

/// C-ABI mirror of `SiftDistCache` (`src/agg/distinct/cache.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDistCache {
    pub hash: u64,
    pub tag: u32,
    pub len1: u32,
    pub bytes: [u8; SIFT_DIST_CACHE_BYTES],
}

/// C-ABI mirror of `SiftParDistinctSpec` (`src/agg/par/distinct.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParDistinctSpec {
    pub kw: u8,
    pub kstr: bool,
    pub nsum: u8,
    pub vstr: bool,
    pub novalue: bool,
    pub nmm: u8,
    pub mm_max: u8,
    pub _pad0: u8,
    pub direct_n: u32,
    pub _pad1: u32,
    pub direct_lo: i64,
}

/// C-ABI mirror of `SiftParDistinctHooks` (`src/agg/par/distinct.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParDistinctHooks {
    pub fill: Option<DistFillFn>,
    pub overflow: Option<DistOverflowFn>,
    pub arg: *mut c_void,
}

/// C-ABI mirror of `SiftParDistinctBatch` (`src/agg/par/distinct.h`, size 848).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParDistinctBatch {
    pub n: u32,
    pub _pad: u32,
    pub key: [*const u64; SIFT_PAR_GROUP_KEY_WORDS],
    pub kstr: *const CSiftStrRef,
    pub sum: [*const u64; 64],
    pub val: *const u64,
    pub vnull: *const u8,
    pub vstr: *const CSiftStrRef,
    pub mm: [*const CSiftStrRef; SIFT_PAR_DISTINCT_MM_MAX],
}

/// C-ABI mirror of `SiftParDistinctRow` (`src/agg/par/distinct.h`, size 872).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParDistinctRow {
    pub key: [u64; SIFT_PAR_GROUP_KEY_WORDS],
    pub str_p: *const u8,
    pub len: u32,
    pub _pad: u32,
    pub rows: u64,
    pub sum: [u64; 64],
    pub distinct: u64,
    pub mm: [CSiftStrRef; SIFT_PAR_DISTINCT_MM_MAX],
}

#[repr(C)]
pub(crate) struct DistOut {
    pub(crate) next: *mut DistOut,
    pub(crate) n: u32,
    pub(crate) _pad: u32,
    pub(crate) ent: [u64; 0],
}

/// Exact binary layout of `DistWorker` (`src/agg/par/distinct_int.h`, size 11776, align 64).
#[repr(C, align(64))]
pub(crate) struct DistWorker {
    pub(crate) cache: *mut CSiftDistCache,
    pub(crate) keys: CSiftKeyTab,
    pub(crate) vals: CSiftKeyTab,
    pub(crate) _pad0: [u8; 56],
    pub(crate) raw: CSiftRadixOut,
    pub(crate) agg: CSiftRadixOut,
    pub(crate) out: *mut DistOut,
    pub(crate) out_tail: *mut DistOut,
    pub(crate) cnt: u64,
}

/// Exact binary layout of `SiftParDistinct` (`src/agg/par/distinct_int.h`, size 80).
#[repr(C)]
pub(crate) struct CSiftParDistinct {
    pub(crate) sp: CSiftParDistinctSpec,
    pub(crate) hooks: CSiftParDistinctHooks,
    pub(crate) ar: *mut u8,
    pub(crate) nw: c_int,
    pub(crate) grouped: bool,
    pub(crate) direct: bool,
    pub(crate) ks: CSiftKeyShape,
    pub(crate) vs: CSiftKeyShape,
    pub(crate) w: *mut DistWorker,
}

#[inline]
pub(crate) const fn dist_pay_mm(d: &CSiftParDistinct, m: usize) -> usize {
    1 + (d.sp.nsum as usize) + 3 * m
}

#[inline]
pub(crate) const fn dist_pay_last(d: &CSiftParDistinct) -> usize {
    dist_pay_mm(d, d.sp.nmm as usize)
}

#[inline]
pub(crate) const fn rec_bytes(d: &CSiftParDistinct) -> usize {
    if d.grouped {
        size_of::<CSiftDuPair>()
    } else {
        size_of::<u64>()
    }
}

#[inline]
fn fail_mem(err: *mut CSiftErr, msg: &'static core::ffi::CStr) -> bool {
    // SAFETY: fills `SiftErr`.
    unsafe { sift_err_fill(err.cast(), SIFT_ERR_WORK_MEM, 0, 0, msg.as_ptr()) };
    false
}

#[inline]
pub(crate) unsafe fn keytab_at(t: &CSiftKeyTab, id: u32) -> *mut u64 {
    // SAFETY: `id < t.count` or `t.ecap`.
    unsafe { t.ent.add((id as usize) * (t.ew as usize)) }
}

#[inline]
pub(crate) unsafe fn keytab_pay(t: &CSiftKeyTab, e: *mut u64) -> *mut u64 {
    // SAFETY: `t.payoff < t.ew`.
    unsafe { e.add(t.payoff as usize) }
}

#[inline]
pub(crate) unsafe fn keytab_key(e: *const u64) -> CSiftTabKey {
    // SAFETY: `e` has at least `SIFT_KEY_HEAD` words.
    unsafe {
        CSiftTabKey {
            h: *e,
            w: e.add(SIFT_KEY_HEAD),
            p: (*e.add(1) as usize) as *const u8,
            len: *e.add(2) as u32,
        }
    }
}

#[inline]
unsafe fn dist_cache_seen(
    cache: *mut CSiftDistCache,
    hash: u64,
    tag: u32,
    bytes: *const u8,
    len: usize,
) -> bool {
    if len > SIFT_DIST_CACHE_BYTES {
        return false;
    }
    // SAFETY: `cache` covers `SIFT_DIST_CACHE_SLOTS`.
    let e = unsafe { &mut *cache.add((hash as usize) & (SIFT_DIST_CACHE_SLOTS - 1)) };
    if e.len1 == (len as u32) + 1 && e.hash == hash && e.tag == tag {
        if len == 0 {
            return true;
        }
        // SAFETY: `bytes` covers `len` readable bytes.
        let src = unsafe { slice::from_raw_parts(bytes, len) };
        if &e.bytes[..len] == src {
            return true;
        }
    }
    e.hash = hash;
    e.tag = tag;
    e.len1 = (len as u32) + 1;
    if len > 0 {
        // SAFETY: `bytes` covers `len` readable bytes.
        let src = unsafe { slice::from_raw_parts(bytes, len) };
        e.bytes[..len].copy_from_slice(src);
    }
    false
}

pub(crate) unsafe fn dist_mm_offer(
    s: *mut u64,
    is_max: bool,
    p: *const u8,
    len: u32,
    own: *mut CSiftArena,
) -> bool {
    // SAFETY: `s` has 3 writable words.
    let s1 = unsafe { *s.add(1) };
    if s1 != 0 {
        // SAFETY: `s[0]` points to `(s1 - 1)` readable bytes; `p` covers `len`.
        let cur = unsafe { slice::from_raw_parts((*s as usize) as *const u8, (s1 - 1) as usize) };
        // SAFETY: `p` covers `len`.
        let cand = unsafe { slice::from_raw_parts(p, len as usize) };
        let c = cand.cmp(cur);
        let better = if is_max {
            c == core::cmp::Ordering::Greater
        } else {
            c == core::cmp::Ordering::Less
        };
        if !better {
            return true;
        }
    }
    if !own.is_null() {
        // SAFETY: `s[2]` holds current capacity.
        let cur_cap = unsafe { *s.add(2) };
        if u64::from(len) > cur_cap || cur_cap == 0 {
            let cap = u64::from(len).max(32).max(cur_cap.saturating_mul(2));
            // SAFETY: `own` is a valid `CSiftArena *`.
            let copy = unsafe { (*own).alloc(cap as usize, 1, false) }.cast::<u8>();
            if copy.is_null() {
                return false;
            }
            // SAFETY: updates `s[0]` and `s[2]`.
            unsafe {
                *s = copy as usize as u64;
                *s.add(2) = cap;
            }
        }
        if len > 0 {
            // SAFETY: copies `len` bytes into owned block.
            unsafe {
                ptr::copy_nonoverlapping(p, (*s as usize) as *mut u8, len as usize);
            }
        }
    } else {
        // SAFETY: stores borrowed pointer.
        unsafe {
            *s = p as usize as u64;
            *s.add(2) = 0;
        }
    }
    // SAFETY: stores `len + 1`.
    unsafe { *s.add(1) = u64::from(len) + 1 };
    true
}

/// Creates a `SiftParDistinct` state in worker 0's boot arena (`sift_par_distinct_create`).
///
/// # Safety
/// `ar_raw`, `spec`, `hooks`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_distinct_create(
    ar_raw: *mut c_void,
    spec: *const CSiftParDistinctSpec,
    hooks: *const CSiftParDistinctHooks,
    err: *mut CSiftErr,
) -> *mut c_void {
    let ar = ar_raw.cast::<u8>();
    // SAFETY: allocates `CSiftParDistinct` and worker array in worker 0's boot arena.
    let Some((d_ptr, w_ptr, nw, _)) = (unsafe {
        crate::agg::exec::par::group_p2::alloc_boot_state::<CSiftParDistinct, DistWorker>(
            ar,
            SIFT_ARENA_ALIGN,
            err,
            c"parallel distinct: no room for the state",
        )
    }) else {
        return ptr::null_mut();
    };
    // SAFETY: `d_ptr`, `spec`, `hooks` are valid.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: `spec` is valid.
    d.sp = unsafe { *spec };
    // SAFETY: `hooks` is valid.
    d.hooks = unsafe { *hooks };
    d.ar = ar;
    d.nw = nw as c_int;
    d.grouped = d.sp.kw > 0 || d.sp.kstr;
    d.direct = d.sp.direct_n > 0;
    d.ks = CSiftKeyShape {
        kw: d.sp.kw,
        str_col: d.sp.kstr,
        npay: (dist_pay_last(d) + 1) as u8,
    };
    d.vs = CSiftKeyShape {
        kw: 0,
        str_col: true,
        npay: 0,
    };
    d.w = w_ptr;

    for t in 0..nw {
        // SAFETY: `&ar->w[t].state` and `&d.w[t]`.
        let state = unsafe {
            &mut *ar
                .add(ARENAS_OFF_W + t * ARENAS_ELEM_SIZE + ARENAS_OFF_STATE)
                .cast::<CSiftArena>()
        };
        // SAFETY: `d.w` covers `t`.
        let wt = unsafe { &mut *d.w.add(t) };
        wt.cache = state
            .alloc(
                SIFT_DIST_CACHE_SLOTS * size_of::<CSiftDistCache>(),
                SIFT_ARENA_ALIGN,
                true,
            )
            .cast();
        if wt.cache.is_null() {
            fail_mem(
                err,
                c"parallel distinct: an arena is too small for the tables",
            );
            return ptr::null_mut();
        }
        // SAFETY: initializes radix streams and key tables.
        unsafe {
            sift_radix_init((&raw mut wt.raw).cast(), (state as *mut CSiftArena).cast());
            sift_radix_init((&raw mut wt.agg).cast(), (state as *mut CSiftArena).cast());
        }
        let ok_k = if d.direct {
            // SAFETY: initializes direct key table.
            unsafe {
                sift_keytab_init_direct(&mut wt.keys, state, d.ks, d.sp.direct_lo, d.sp.direct_n)
            }
        } else {
            // SAFETY: initializes hashed key table.
            unsafe { sift_keytab_init(&mut wt.keys, state, d.ks, false) }
        };
        if !ok_k {
            fail_mem(
                err,
                c"parallel distinct: an arena is too small for the tables",
            );
            return ptr::null_mut();
        }
        if d.sp.vstr
            // SAFETY: initializes string value interner.
            && !unsafe { sift_keytab_init(&mut wt.vals, state, d.vs, false) }
        {
            fail_mem(
                err,
                c"parallel distinct: an arena is too small for the tables",
            );
            return ptr::null_mut();
        }
        if !d.grouped {
            // SAFETY: hashes empty key and interns id 0.
            let h = unsafe { sift_key_hash(&d.ks, ptr::null(), ptr::null(), 0) };
            let nokey = CSiftTabKey {
                h,
                w: ptr::null(),
                p: ptr::null(),
                len: 0,
            };
            // SAFETY: interns empty group key.
            if unsafe { sift_keytab_intern_hashed(&mut wt.keys, &nokey) } != 0 {
                fail_mem(
                    err,
                    c"parallel distinct: an arena is too small for the tables",
                );
                return ptr::null_mut();
            }
        }
    }
    d_ptr.cast()
}

#[inline]
unsafe fn row_key(
    d: &CSiftParDistinct,
    b: &CSiftParDistinctBatch,
    i: usize,
    words: &mut [u64; SIFT_PAR_GROUP_KEY_WORDS],
) -> CSiftTabKey {
    for (j, slot) in words.iter_mut().enumerate().take(usize::from(d.sp.kw)) {
        // SAFETY: `b.key[j]` covers `i`.
        *slot = unsafe { *b.key[j].add(i) };
    }
    let (p, len) = if d.sp.kstr {
        // SAFETY: `b.kstr` covers `i`.
        let sr = unsafe { *b.kstr.add(i) };
        (sr.p, sr.len)
    } else {
        (ptr::null(), 0)
    };
    CSiftTabKey {
        h: 0,
        w: words.as_ptr(),
        p,
        len,
    }
}

#[inline]
unsafe fn put_value(w: &mut DistWorker, route: u64, hash: u64, rec: *const u8, len: usize) -> bool {
    // SAFETY: checks dedup cache first.
    if unsafe { dist_cache_seen(w.cache, hash, 0, rec, len) } {
        return true;
    }
    // SAFETY: reserves space in `w.raw`.
    let dst = unsafe { radix_reserve(&mut w.raw, radix_part(route), len as u32) }.cast::<u8>();
    if dst.is_null() {
        return false;
    }
    // SAFETY: copies `len` bytes into reserved line slot.
    unsafe { ptr::copy_nonoverlapping(rec, dst, len) };
    true
}

unsafe fn rows_in(
    d: &CSiftParDistinct,
    w: &mut DistWorker,
    b: &CSiftParDistinctBatch,
    hs: *const u64,
    kids: *mut u32,
) -> bool {
    let n = b.n as usize;
    if !d.grouped {
        // SAFETY: increments row count for key 0.
        unsafe { *keytab_pay(&w.keys, keytab_at(&w.keys, 0)) += u64::from(b.n) };
    } else if d.direct {
        for i in 0..n {
            // SAFETY: `b.key[0]` covers `i`.
            let word = unsafe { *b.key[0].add(i) };
            let at = word.wrapping_sub(w.keys.direct_lo);
            if at >= u64::from(w.keys.direct_n) {
                return false;
            }
            let kid = at as u32;
            // SAFETY: writes `kids[i]` and increments count.
            unsafe {
                *kids.add(i) = kid;
                *keytab_pay(&w.keys, keytab_at(&w.keys, kid)) += 1;
            }
        }
    } else {
        let mut words = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
        for i in 0..n {
            // SAFETY: builds key and interns into `w.keys`.
            let mut k = unsafe { row_key(d, b, i, &mut words) };
            // SAFETY: `hs` covers `i`.
            k.h = unsafe { *hs.add(i) };
            // SAFETY: interns key.
            let kid = unsafe { sift_keytab_intern_hashed(&mut w.keys, &k) };
            if kid == SIFT_KEYTAB_NONE {
                return false;
            }
            // SAFETY: stores `kids[i]` and increments count.
            unsafe {
                *kids.add(i) = kid;
                *keytab_pay(&w.keys, keytab_at(&w.keys, kid)) += 1;
            }
        }
    }

    // Sums and text min/max.
    for m in 0..usize::from(d.sp.nsum) {
        let arg = b.sum[m];
        if kids.is_null() {
            let mut acc = 0u64;
            for i in 0..n {
                // SAFETY: `arg` covers `i`.
                acc = acc.wrapping_add(unsafe { *arg.add(i) });
            }
            // SAFETY: updates sum payload for key 0.
            unsafe {
                let p = keytab_pay(&w.keys, keytab_at(&w.keys, 0)).add(1 + m);
                *p = (*p).wrapping_add(acc);
            }
        } else {
            for i in 0..n {
                // SAFETY: updates sum payload for `kids[i]`.
                unsafe {
                    let kid = *kids.add(i);
                    let p = keytab_pay(&w.keys, keytab_at(&w.keys, kid)).add(1 + m);
                    *p = (*p).wrapping_add(*arg.add(i));
                }
            }
        }
    }
    for m in 0..usize::from(d.sp.nmm) {
        let is_max = ((d.sp.mm_max >> m) & 1) != 0;
        let off_mm = dist_pay_mm(d, m);
        for i in 0..n {
            // SAFETY: `b.mm[m]` covers `i`.
            let sr = unsafe { *b.mm[m].add(i) };
            if sr.len == SIFT_STR_NULL {
                continue;
            }
            // SAFETY: reads `kids[i]` when grouped.
            let kid = if kids.is_null() {
                0
            } else {
                // SAFETY: `kids` covers `i`.
                unsafe { *kids.add(i) }
            };
            // SAFETY: updates text min/max state.
            let ok = unsafe {
                let slot = keytab_pay(&w.keys, keytab_at(&w.keys, kid)).add(off_mm);
                dist_mm_offer(slot, is_max, sr.p, sr.len, w.keys.a)
            };
            if !ok {
                return false;
            }
        }
    }

    if d.sp.novalue {
        return true;
    }
    if d.sp.vstr {
        for i in 0..n {
            // SAFETY: `b.vstr` covers `i`.
            let sr = unsafe { *b.vstr.add(i) };
            if sr.len == SIFT_STR_NULL {
                continue;
            }
            // SAFETY: hashes string value and interns into `w.vals`.
            let kh = unsafe { sift_key_hash(&d.vs, ptr::null(), sr.p, sr.len) };
            let k = CSiftTabKey {
                h: kh,
                w: ptr::null(),
                p: sr.p,
                len: sr.len,
            };
            // SAFETY: interns value string.
            let vid = unsafe { sift_keytab_intern_hashed(&mut w.vals, &k) };
            if vid == SIFT_KEYTAB_NONE {
                return false;
            }
            let val_u64 = u64::from(vid);
            if !d.grouped {
                // SAFETY: writes ungrouped 8-byte value id.
                if !unsafe {
                    put_value(w, kh, kh, ptr::from_ref(&val_u64).cast(), size_of::<u64>())
                } {
                    return false;
                }
                continue;
            }
            // SAFETY: `kids` covers `i`.
            let kid = unsafe { *kids.add(i) };
            // SAFETY: writes pair record.
            if !unsafe { put_du_pair(d, w, hs, i, val_u64, kid, du64_pair_hash(kh, kid), false) } {
                return false;
            }
        }
        return true;
    }

    if !d.grouped {
        for i in 0..n {
            if !b.vnull.is_null()
                // SAFETY: `b.vnull` covers `i`.
                && unsafe { *b.vnull.add(i) } != 0
            {
                continue;
            }
            // SAFETY: `b.val` covers `i`.
            let v = unsafe { *b.val.add(i) };
            let h = du64_mix(v);
            // SAFETY: writes 8-byte value.
            if !unsafe { put_value(w, h, h, ptr::from_ref(&v).cast(), size_of::<u64>()) } {
                return false;
            }
        }
        return true;
    }

    for i in 0..n {
        if !b.vnull.is_null()
            // SAFETY: `b.vnull` covers `i`.
            && unsafe { *b.vnull.add(i) } != 0
        {
            continue;
        }
        // SAFETY: `b.val` and `kids` cover `i`.
        let v = unsafe { *b.val.add(i) };
        // SAFETY: `kids` covers `i`.
        let kid = unsafe { *kids.add(i) };
        // SAFETY: writes pair record.
        if !unsafe { put_du_pair(d, w, hs, i, v, kid, du64_pair_hash(v, kid), d.direct) } {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn put_du_pair(
    d: &CSiftParDistinct,
    w: &mut DistWorker,
    hs: *const u64,
    i: usize,
    val: u64,
    kid: u32,
    ph: u64,
    store_h32: bool,
) -> bool {
    let rec = CSiftDuPair {
        val,
        gid1: kid + 1,
        h32: if store_h32 { ph as u32 } else { 0 },
    };
    let route = if d.direct {
        ph
    } else {
        // SAFETY: `hs` covers `i`.
        unsafe { *hs.add(i) }
    };
    // SAFETY: writes pair record.
    unsafe {
        put_value(
            w,
            route,
            ph,
            ptr::from_ref(&rec).cast(),
            size_of::<CSiftDuPair>(),
        )
    }
}

unsafe extern "C" fn distinct_phase1(
    vd: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    done: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `vd` and `done` are valid.
    let d = unsafe { &mut *vd.cast::<CSiftParDistinct>() };
    // SAFETY: `done` is writable.
    unsafe { *done = 0 };
    let Some(fill) = d.hooks.fill else {
        return false;
    };
    // SAFETY: zeroed batch.
    let mut b: CSiftParDistinctBatch = unsafe { core::mem::zeroed() };
    // SAFETY: invokes compute-thread `fill` hook.
    if !unsafe { fill(d.hooks.arg, t, lo, hi, scratch, &mut b, err) } {
        return false;
    }
    // SAFETY: `scratch` is valid.
    let scr = unsafe { &mut *scratch };
    let kids = if d.grouped {
        scr.alloc((b.n as usize) * size_of::<u32>(), 8, false)
            .cast::<u32>()
    } else {
        ptr::null_mut()
    };
    let hs = if d.grouped && !d.direct {
        scr.alloc((b.n as usize) * size_of::<u64>(), 8, false)
            .cast::<u64>()
    } else {
        ptr::null_mut()
    };
    // SAFETY: `d.w` covers `t`.
    let wt = unsafe { &mut *d.w.add(t as usize) };
    let need_raw = u64::from(b.n) * (rec_bytes(d) as u64);
    // SAFETY: checks `wt.raw` fits batch records.
    if !unsafe { radix_fits(&wt.raw, need_raw) }
        || (d.grouped && kids.is_null())
        || (d.grouped && !d.direct && hs.is_null())
    {
        return fail_mem(
            err,
            c"parallel distinct: the arena of a thread has no room for a batch",
        );
    }
    if !hs.is_null() {
        let mut words = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
        for i in 0..(b.n as usize) {
            // SAFETY: hashes key `i`.
            let k = unsafe { row_key(d, &b, i, &mut words) };
            // SAFETY: writes `hs[i]`.
            unsafe { *hs.add(i) = sift_key_hash(&d.ks, words.as_ptr(), k.p, k.len) };
        }
    }
    // SAFETY: folds rows into worker table and radix streams.
    let ok = unsafe { rows_in(d, wt, &b, hs, kids) };
    sift_radix_publish();
    ok || fail_mem(
        err,
        c"parallel distinct: the arena of a thread has no room for the keys",
    )
}

unsafe extern "C" fn distinct_prepare(vd: *mut c_void, t: c_int, err: *mut CSiftErr) -> bool {
    // SAFETY: `vd` is valid.
    let d = unsafe { &mut *vd.cast::<CSiftParDistinct>() };
    let ok = if !d.grouped || d.direct {
        true
    } else {
        // SAFETY: `d.w` covers `t`.
        let w = unsafe { &mut *d.w.add(t as usize) };
        let words = 1 + dist_pay_last(d);
        let total = u64::from(w.keys.count) * (words as u64) * 8;
        // SAFETY: checks `w.agg` fits all keys.
        if !unsafe { radix_fits(&w.agg, total) } {
            false
        } else {
            let mut all_ok = true;
            for id in 0..w.keys.count {
                // SAFETY: writes `(id, payload...)` into `w.agg`.
                unsafe {
                    let e = keytab_at(&w.keys, id);
                    let rec =
                        radix_reserve(&mut w.agg, radix_part(*e), (words * 8) as u32).cast::<u64>();
                    if rec.is_null() {
                        all_ok = false;
                        break;
                    }
                    *rec = u64::from(id);
                    ptr::copy_nonoverlapping(keytab_pay(&w.keys, e), rec.add(1), words - 1);
                }
            }
            all_ok
        }
    };
    sift_radix_publish();
    ok || fail_mem(
        err,
        c"parallel distinct: the arena of a thread has no room for its keys",
    )
}

unsafe extern "C" fn distinct_seal(
    _vd: *mut c_void,
    nparts: *mut u32,
    _err: *mut CSiftErr,
) -> bool {
    // SAFETY: `nparts` is writable.
    unsafe { *nparts = SIFT_RADIX_PARTS as u32 };
    true
}

unsafe extern "C" fn distinct_phase2(
    vd: *mut c_void,
    t: c_int,
    part: u32,
    work: *mut CSiftArena,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: delegates to Rust `flip5_agg_exec::par_distinct_p2::sift_dist_phase2`.
    (unsafe { sift_dist_phase2(vd, t, part, work) })
        || fail_mem(err, c"parallel distinct: the arena of a partition is full")
}

unsafe extern "C" fn distinct_overflow(vd: *mut c_void, left: *const c_void, nleft: u32) {
    // SAFETY: `vd` is valid.
    let d = unsafe { &*vd.cast::<CSiftParDistinct>() };
    if let Some(ovf) = d.hooks.overflow {
        // SAFETY: invokes leader overflow hook.
        unsafe { ovf(d.hooks.arg, left, nleft) };
    }
}

/// Exported `SiftParOps` table for parallel radix distinct (`sift_par_distinct_ops`).
#[unsafe(no_mangle)]
pub static sift_par_distinct_ops: CSiftParOps = CSiftParOps {
    feed_slot: ptr::null(),
    release_slot: ptr::null(),
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: ptr::null(),
    phase1: Some(distinct_phase1),
    prepare: Some(distinct_prepare),
    seal: Some(distinct_seal),
    phase2: Some(distinct_phase2),
    finish: None,
    overflow_drain: Some(distinct_overflow),
};
