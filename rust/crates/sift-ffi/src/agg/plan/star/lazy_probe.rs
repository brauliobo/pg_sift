//! Live C-ABI cutover for `src/agg/star/lazy_probe.c` (859 LOC):
//! memo hash table, EState shared cache, string arena, key extraction/hashing,
//! sorted miss batching, range coalescing, and match scatter.

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_planner::r3_runtime::{
    lazy_grow_exceeds_budget, lazy_range_can_extend, lazy_should_reset_budget,
};

use crate::agg::plan::abi::star::{
    CSiftStarDim, CSiftStarProbe, CSiftStarRow, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR,
    star_hash_bytes64, star_mix64,
};
use crate::agg::plan::bridge::pg_common::{bit_at, host_alloc_in, host_free_ptr, host_realloc_ptr};
use crate::agg::plan::star::exec::{sift_rs_star_dim_free_buffers, sift_star_dim_init};
use crate::agg::plan::star::probe::sift_star_dict_hash;
use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec, SVEC_DICT32, SVEC_I32, SVEC_I64};
use crate::flip5_agg_exec::CSiftGranuleDict;

pub const LAZY_MEMO_INIT: u32 = 64;

pub use sift_abi::ffi::CItemPointerData;

/// C-ABI mirror of `LazyMemoKey` (`src/agg/star/lazy_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLazyMemoKey {
    pub ival: [i64; SIFT_STAR_MAX_KEYS],
    pub soff: [u32; SIFT_STAR_MAX_KEYS],
    pub slen: [u32; SIFT_STAR_MAX_KEYS],
}

/// C-ABI mirror of `LazyMemoEntry` (`src/agg/star/lazy_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLazyMemoEntry {
    pub hash: u64,
    pub row: u32,
    pub used: bool,
    pub _pad: [u8; 3],
    pub key: CLazyMemoKey,
}

const _: () = assert!(size_of::<CLazyMemoEntry>() == 144);

/// C-ABI mirror of `LazySharedEnt` (`src/agg/star/lazy_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLazySharedEnt {
    pub hash: u64,
    pub used: bool,
    pub found: bool,
    pub tid: CItemPointerData,
    pub pay_valid: u32,
    pub _pad0: u32,
    pub key: CLazyMemoKey,
    pub pay_null: [bool; SIFT_STAR_MAX_PAY],
    pub pay_i: [i64; SIFT_STAR_MAX_PAY],
    pub pay_off: [u32; SIFT_STAR_MAX_PAY],
    pub pay_len: [u32; SIFT_STAR_MAX_PAY],
}

const _: () = assert!(size_of::<CLazySharedEnt>() == 424);

/// Compact pointer view into `SiftStarLazy` + optional `LazyShared` filled by C host.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLazyProbeView {
    pub lz_raw: *mut c_void,
    pub cx: *mut HostMemCtx,
    pub dim_cx: *mut HostMemCtx,
    pub nkeys: c_int,
    pub npay: c_int,
    pub can_range: bool,
    pub key_cls: [u8; SIFT_STAR_MAX_KEYS],
    pub pay_cls: [u8; SIFT_STAR_MAX_PAY],
    pub col_to_key: [u8; SIFT_STAR_MAX_KEYS],
    pub memo: *mut *mut CLazyMemoEntry,
    pub memo_cap: *mut u32,
    pub memo_used: *mut u32,
    pub memo_arena: *mut *mut c_char,
    pub memo_arena_used: *mut u64,
    pub memo_arena_cap: *mut u64,
    pub orig_budget: u64,
    pub shared_pay_map: [i8; SIFT_STAR_MAX_PAY],
    pub shared_pay_mask: u32,
    pub sh_present: bool,
    pub _pad1: [u8; 3],
    pub sh_cx: *mut HostMemCtx,
    pub sh_ht: *mut *mut CLazySharedEnt,
    pub sh_cap: *mut u32,
    pub sh_used: *mut u32,
    pub sh_arena: *mut *mut c_char,
    pub sh_arena_used: *mut u64,
    pub sh_arena_cap: *mut u64,
    pub sh_budget: u64,
}

#[inline]
unsafe fn arena_put_bytes(
    cx: *mut HostMemCtx,
    arena: *mut *mut c_char,
    used: *mut u64,
    cap: *mut u64,
    s: *const u8,
    len: u32,
) -> u32 {
    if len == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `arena`, `used`, `cap` are valid writable pointers.
    unsafe {
        let cur_used = *used;
        let cur_cap = *cap;
        if cur_used + u64::from(len) > cur_cap {
            let ncap = (cur_cap * 2).max(cur_used + u64::from(len));
            let np = if (*arena).is_null() {
                host_alloc_in(cx, ncap as usize, false)
            } else {
                host_realloc_ptr((*arena).cast(), ncap as usize)
            };
            *arena = np.cast();
            *cap = ncap;
        }
        let off = cur_used as u32;
        ptr::copy_nonoverlapping(s, (*arena).add(off as usize).cast::<u8>(), len as usize);
        *used = cur_used + u64::from(len);
        off
    }
}

unsafe fn grow_open_table<E: Copy>(
    cx: *mut HostMemCtx,
    table_ptr: *mut *mut E,
    cap_ptr: *mut u32,
    is_used: fn(&E) -> bool,
    hash_of: fn(&E) -> u64,
) {
    // SAFETY: `table_ptr` and `cap_ptr` point to valid power-of-two table metadata.
    unsafe {
        let old_cap = *cap_ptr;
        let ncap = old_cap * 2;
        let src = *table_ptr;
        let dst = host_alloc_in(cx, ncap as usize * size_of::<E>(), true).cast::<E>();
        let mask = ncap - 1;
        for i in 0..old_cap as usize {
            let e = *src.add(i);
            if is_used(&e) {
                let mut at = (hash_of(&e) as u32) & mask;
                for _ in 0..ncap {
                    if !is_used(&*dst.add(at as usize)) {
                        break;
                    }
                    at = (at + 1) & mask;
                }
                *dst.add(at as usize) = e;
            }
        }
        host_free_ptr(src.cast());
        *table_ptr = dst;
        *cap_ptr = ncap;
    }
}

unsafe fn memo_grow(v: &CLazyProbeView) {
    // SAFETY: `v.memo` and `v.memo_cap` are valid pointers to `SiftStarLazy` fields.
    unsafe { grow_open_table(v.cx, v.memo, v.memo_cap, |e| e.used, |e| e.hash) };
}

unsafe fn shared_grow(v: &CLazyProbeView) {
    // SAFETY: `v.sh_ht` and `v.sh_cap` are valid pointers when `v.sh_present`.
    unsafe { grow_open_table(v.sh_cx, v.sh_ht, v.sh_cap, |e| e.used, |e| e.hash) };
}

unsafe fn memo_reset(v: &CLazyProbeView, d: *mut CSiftStarDim) {
    // SAFETY: `d` and `v` pointers are valid.
    unsafe {
        let mut sh = (*d).shape;
        sh.budget = v.orig_budget;
        (*d).lazy = ptr::null_mut();
        sift_rs_star_dim_free_buffers(d);
        sift_star_dim_init(d, &sh);
        (*d).dense = false;
        (*d).unique_keys = true;
        (*d).finished = true;
        (*d).lazy = v.lz_raw;
        if *v.memo_cap > LAZY_MEMO_INIT {
            let nm = host_alloc_in(
                v.cx,
                LAZY_MEMO_INIT as usize * size_of::<CLazyMemoEntry>(),
                true,
            )
            .cast::<CLazyMemoEntry>();
            host_free_ptr((*v.memo).cast());
            *v.memo_cap = LAZY_MEMO_INIT;
            *v.memo = nm;
        } else {
            ptr::write_bytes(*v.memo, 0, *v.memo_cap as usize);
        }
        if *v.memo_arena_cap > 1024 {
            let na = host_alloc_in(v.cx, 1024, false).cast::<c_char>();
            host_free_ptr((*v.memo_arena).cast());
            *v.memo_arena_cap = 1024;
            *v.memo_arena = na;
        }
        *v.memo_used = 0;
        *v.memo_arena_used = 0;
    }
}

#[inline]
unsafe fn strview_make(ptr_b: *const c_char, len: u32) -> CSiftStrView {
    // SAFETY: delegates to shared `unnest_pairs::strview_from_ptr`.
    unsafe { crate::agg::plan::unnest::pairs_api::strview_from_ptr(ptr_b, len) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn probe_open_slot<E>(
    ht: *mut E,
    cap: u32,
    hash: u64,
    nkeys: usize,
    kcls: &[u8; SIFT_STAR_MAX_KEYS],
    arena: *const c_char,
    iv: &[i64; SIFT_STAR_MAX_KEYS],
    sv: &[CSiftStrView; SIFT_STAR_MAX_KEYS],
    is_used: fn(&E) -> bool,
    hash_of: fn(&E) -> u64,
    key_of: fn(&E) -> &CLazyMemoKey,
) -> u32 {
    let mask = cap - 1;
    let mut at = (hash as u32) & mask;
    // SAFETY: caller guarantees `ht` holds `cap` entries and has at least one free slot.
    unsafe {
        while is_used(&*ht.add(at as usize))
            && (hash_of(&*ht.add(at as usize)) != hash
                || !lazy_key_eq(nkeys, kcls, arena, key_of(&*ht.add(at as usize)), iv, sv))
        {
            at = (at + 1) & mask;
        }
    }
    at
}

#[inline]
unsafe fn lazy_key_eq(
    nkeys: usize,
    kcls: &[u8; SIFT_STAR_MAX_KEYS],
    arena: *const c_char,
    mk: &CLazyMemoKey,
    ivals: &[i64; SIFT_STAR_MAX_KEYS],
    svals: &[CSiftStrView; SIFT_STAR_MAX_KEYS],
) -> bool {
    for k in 0..nkeys {
        if u32::from(kcls[k]) == SSC_STR {
            if mk.slen[k] != svals[k].len {
                return false;
            }
            let len = mk.slen[k] as usize;
            if len > 0 {
                // SAFETY: `arena + soff` and `svals[k]` each cover `len` readable bytes.
                let a = unsafe {
                    slice::from_raw_parts(arena.add(mk.soff[k] as usize).cast::<u8>(), len)
                };
                // SAFETY: `svals[k]` is valid for `len` bytes.
                let b = unsafe { svals[k].as_bytes() };
                if a != b {
                    return false;
                }
            }
        } else if mk.ival[k] != ivals[k] {
            return false;
        }
    }
    true
}

#[inline]
unsafe fn fill_memo_key(
    v: &CLazyProbeView,
    cx: *mut HostMemCtx,
    arena: *mut *mut c_char,
    used: *mut u64,
    cap: *mut u64,
    mk: &mut CLazyMemoKey,
    ivals: &[i64; SIFT_STAR_MAX_KEYS],
    svals: &[CSiftStrView; SIFT_STAR_MAX_KEYS],
) {
    for k in 0..v.nkeys as usize {
        if u32::from(v.key_cls[k]) == SSC_STR {
            // SAFETY: `svals[k]` is valid.
            let bytes = unsafe { svals[k].as_bytes() };
            // SAFETY: arena pointers are valid.
            mk.soff[k] =
                unsafe { arena_put_bytes(cx, arena, used, cap, bytes.as_ptr(), svals[k].len) };
            mk.slen[k] = svals[k].len;
        } else {
            mk.ival[k] = ivals[k];
        }
    }
}

#[inline]
unsafe fn vec_int_at(vec: &CSiftVec, r: usize) -> i64 {
    match vec.r#type {
        // SAFETY: `vec.data` has at least `r + 1` elements of `i32`.
        SVEC_I32 => i64::from(unsafe { *vec.data.cast::<i32>().add(r) }),
        // SAFETY: `vec.data` has at least `r + 1` elements of `i64`.
        SVEC_I64 => unsafe { *vec.data.cast::<i64>().add(r) },
        _ => 0,
    }
}

#[inline]
unsafe fn vec_str_at(vec: &CSiftVec, r: usize) -> CSiftStrView {
    if vec.r#type == SVEC_DICT32 {
        // SAFETY: `vec.dict` and `vec.data` are valid for `SVEC_DICT32`.
        unsafe {
            let gd = &*vec.dict.cast::<CSiftGranuleDict>();
            let code = *vec.data.cast::<u32>().add(r) as usize;
            let start = *gd.off.add(code);
            let end = *gd.off.add(code + 1);
            strview_make(gd.bytes.add(start as usize), end - start)
        }
    } else {
        // SAFETY: `vec.data` holds `CSiftStrView` elements.
        unsafe { *vec.data.cast::<CSiftStrView>().add(r) }
    }
}

unsafe fn cmp_miss_slots(v: &CLazyProbeView, a: u32, b: u32) -> Ordering {
    // SAFETY: `a` and `b` are valid indices into `v.memo`.
    let (ka, kb, arena) = unsafe {
        let memo = *v.memo;
        (
            &(*memo.add(a as usize)).key,
            &(*memo.add(b as usize)).key,
            *v.memo_arena,
        )
    };
    for c in 0..v.nkeys as usize {
        let k = v.col_to_key[c] as usize;
        if u32::from(v.key_cls[k]) == SSC_STR {
            let la = ka.slen[k] as usize;
            let lb = kb.slen[k] as usize;
            // SAFETY: arena offsets and lengths are valid.
            let sa =
                unsafe { slice::from_raw_parts(arena.add(ka.soff[k] as usize).cast::<u8>(), la) };
            // SAFETY: arena offsets and lengths are valid.
            let sb =
                unsafe { slice::from_raw_parts(arena.add(kb.soff[k] as usize).cast::<u8>(), lb) };
            let ord = sa.cmp(sb);
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = ka.ival[k].cmp(&kb.ival[k]);
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }
    Ordering::Equal
}

/// Checks if the lazy memo table should be reset before probing a batch.
///
/// # Safety
/// `v` and `d` must be valid pointers.
pub(crate) unsafe fn sift_rs_lazy_maybe_reset(v: *const CLazyProbeView, d: *mut CSiftStarDim) {
    // SAFETY: `v` and `d` are valid.
    let view = unsafe { &*v };
    // SAFETY: `d` and memo counters are valid.
    let reset = unsafe {
        lazy_should_reset_budget(
            (*d).bytes,
            *view.memo_cap,
            size_of::<CLazyMemoEntry>() as u64,
            *view.memo_arena_cap,
            view.orig_budget,
            u64::from(LAZY_MEMO_INIT),
        )
    };
    if reset {
        // SAFETY: `view` and `d` are valid.
        unsafe { memo_reset(view, d) };
    }
}

/// Probes one chunk `[base, base + chunk)` against the memo hash table, inserts misses,
/// and sorts `unique_slots[0..*nunique_out]` in B-tree index order.
/// Returns hits already resolved from the memo table.
///
/// # Safety
/// All pointers must be valid for their respective chunk sizes.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_lazy_probe_chunk(
    v: *const CLazyProbeView,
    d: *mut CSiftStarDim,
    p: *const CSiftStarProbe,
    base: u32,
    chunk: u32,
    match_out: *mut u32,
    pending_row: *mut u32,
    pending_slot: *mut u32,
    npending_out: *mut u32,
    unique_slots: *mut u32,
    nunique_out: *mut u32,
) -> u32 {
    // SAFETY: caller guarantees valid pointers.
    let view = unsafe { &*v };
    // SAFETY: `p` is valid.
    let probe = unsafe { &*p };
    let nkeys = view.nkeys as usize;
    let mut hits = 0u32;
    let mut npending = 0usize;
    let mut nunique = 0usize;

    // SAFETY: memo counters and `d` are valid.
    unsafe {
        if u64::from(*view.memo_used + chunk) * 10 >= u64::from(*view.memo_cap) * 7 {
            if lazy_grow_exceeds_budget(
                (*d).bytes,
                *view.memo_cap,
                size_of::<CLazyMemoEntry>() as u64,
                *view.memo_arena_cap,
                view.orig_budget,
            ) {
                memo_reset(view, d);
            }
            while u64::from(*view.memo_used + chunk) * 10 >= u64::from(*view.memo_cap) * 7 {
                memo_grow(view);
            }
        }
    }

    for i in 0..chunk {
        let r = base + i;
        // SAFETY: `match_out` covers `[0, p->n)`.
        unsafe { *match_out.add(r as usize) = 0 };
        // SAFETY: `probe.active` covers `r`.
        if !unsafe { bit_at(probe.active, r) } {
            continue;
        }
        let mut ivals = [0i64; SIFT_STAR_MAX_KEYS];
        let mut svals = [CSiftStrView::empty(); SIFT_STAR_MAX_KEYS];
        let mut hash = 0u64;
        let mut any_null = false;

        for k in 0..nkeys {
            // SAFETY: `probe.key[k]` is valid for `k < nkeys`.
            let kv = unsafe { &*probe.key[k] };
            // SAFETY: `r < probe.n`.
            if !unsafe { kv.valid_at(r as usize) } {
                any_null = true;
                break;
            }
            if u32::from(view.key_cls[k]) == SSC_STR {
                // SAFETY: `kv` is valid at `r`.
                let sv = unsafe { vec_str_at(kv, r as usize) };
                svals[k] = sv;
                let kh = if kv.r#type == SVEC_DICT32 {
                    // SAFETY: `kv.dict` and `kv.data` are valid for `SVEC_DICT32`.
                    unsafe {
                        let code = *kv.data.cast::<u32>().add(r as usize);
                        sift_star_dict_hash(kv.dict.cast(), code)
                    }
                } else {
                    // SAFETY: `sv` is valid.
                    let b = unsafe { sv.as_bytes() };
                    star_hash_bytes64(b)
                };
                hash = star_mix64(hash.wrapping_mul(31).wrapping_add(kh));
            } else {
                // SAFETY: `kv` is valid at `r`.
                let iv = unsafe { vec_int_at(kv, r as usize) };
                ivals[k] = iv;
                hash = star_mix64(hash.wrapping_mul(31).wrapping_add(star_mix64(iv as u64)));
            }
        }
        if any_null {
            continue;
        }
        // SAFETY: `view.memo` and `view.memo_cap` are valid power-of-two table.
        unsafe {
            let memo = *view.memo;
            let at = probe_open_slot(
                memo,
                *view.memo_cap,
                hash,
                nkeys,
                &view.key_cls,
                *view.memo_arena,
                &ivals,
                &svals,
                |e| e.used,
                |e| e.hash,
                |e| &e.key,
            );
            let ent = &mut *memo.add(at as usize);
            if ent.used {
                if ent.row == u32::MAX {
                    *pending_row.add(npending) = r;
                    *pending_slot.add(npending) = at;
                    npending += 1;
                } else {
                    *match_out.add(r as usize) = ent.row;
                    if ent.row != 0 {
                        hits += 1;
                    }
                }
                continue;
            }
            ent.used = true;
            ent.hash = hash;
            ent.row = u32::MAX;
            fill_memo_key(
                view,
                view.cx,
                view.memo_arena,
                view.memo_arena_used,
                view.memo_arena_cap,
                &mut ent.key,
                &ivals,
                &svals,
            );
            *view.memo_used += 1;
            *unique_slots.add(nunique) = at;
            nunique += 1;
            *pending_row.add(npending) = r;
            *pending_slot.add(npending) = at;
            npending += 1;
        }
    }

    if nunique > 1 {
        // SAFETY: `unique_slots[0..nunique]` is initialized.
        let slice_u = unsafe { slice::from_raw_parts_mut(unique_slots, nunique) };
        slice_u.sort_unstable_by(|&a, &b| {
            // SAFETY: `a` and `b` are valid memo slots.
            unsafe { cmp_miss_slots(view, a, b) }
        });
    }

    // SAFETY: out pointers are writable.
    unsafe {
        *npending_out = npending as u32;
        *nunique_out = nunique as u32;
    }
    hits
}

/// Extracts key values from memo slot `slot` into `ivals` and `svals`.
///
/// # Safety
/// `v`, `ivals`, and `svals` must be valid pointers.
pub(crate) unsafe fn sift_rs_lazy_extract_slot_keys(
    v: *const CLazyProbeView,
    slot: u32,
    ivals: *mut i64,
    svals: *mut CSiftStrView,
) {
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        let view = &*v;
        let ent = &*(*view.memo).add(slot as usize);
        let arena = *view.memo_arena;
        for k in 0..view.nkeys as usize {
            if u32::from(view.key_cls[k]) == SSC_STR {
                let len = ent.key.slen[k];
                let ptr_b = if len > 0 {
                    arena.add(ent.key.soff[k] as usize)
                } else {
                    c"".as_ptr()
                };
                *svals.add(k) = strview_make(ptr_b, len);
            } else {
                *ivals.add(k) = ent.key.ival[k];
            }
        }
    }
}

/// Probes the EState shared cache for `(hash, ivals, svals)`.
/// Returns:
/// - `0`: cache miss
/// - `1`: cached miss (`found == false`, caller sets `row = 0`)
/// - `2`: cached hit with all needed payloads already populated in `row_out`
/// - `3`: cached hit, missing payloads need heap fetch from `ent_out`
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_lazy_shared_probe(
    v: *const CLazyProbeView,
    hash: u64,
    ivals: *const i64,
    svals: *const CSiftStrView,
    ent_out: *mut *mut CLazySharedEnt,
    row_out: *mut CSiftStarRow,
) -> c_int {
    // SAFETY: caller guarantees valid pointers.
    let view = unsafe { &*v };
    if !view.sh_present {
        return 0;
    }
    let nkeys = view.nkeys as usize;
    // SAFETY: `ivals` and `svals` have `SIFT_STAR_MAX_KEYS` elements.
    let (iv, sv) = unsafe {
        (
            &*ivals.cast::<[i64; SIFT_STAR_MAX_KEYS]>(),
            &*svals.cast::<[CSiftStrView; SIFT_STAR_MAX_KEYS]>(),
        )
    };
    // SAFETY: shared cache pointers are valid when `sh_present`.
    unsafe {
        let cap = *view.sh_cap;
        let mask = cap - 1;
        let ht = *view.sh_ht;
        let arena = *view.sh_arena;
        let mut at = (hash as u32) & mask;
        while (*ht.add(at as usize)).used
            && ((*ht.add(at as usize)).hash != hash
                || !lazy_key_eq(
                    nkeys,
                    &view.key_cls,
                    arena,
                    &(*ht.add(at as usize)).key,
                    iv,
                    sv,
                ))
        {
            at = (at + 1) & mask;
        }
        let ent = ht.add(at as usize);
        if !(*ent).used {
            return 0;
        }
        if !(*ent).found {
            return 1;
        }
        *ent_out = ent;
        if ((*ent).pay_valid & view.shared_pay_mask) != view.shared_pay_mask {
            return 3;
        }
        ptr::write_bytes(row_out, 0, 1);
        let row = &mut *row_out;
        for k in 0..nkeys {
            row.key_null[k] = false;
            if u32::from(view.key_cls[k]) == SSC_STR {
                let b = sv[k].as_bytes();
                row.key_p[k] = b.as_ptr().cast();
                row.key_len[k] = sv[k].len;
            } else {
                row.key_i[k] = iv[k];
            }
        }
        for p in 0..view.npay as usize {
            let sp = view.shared_pay_map[p] as usize;
            row.pay_null[p] = (*ent).pay_null[sp];
            if (*ent).pay_null[sp] {
                continue;
            }
            if u32::from(view.pay_cls[p]) == SSC_STR {
                row.pay_p[p] = if (*ent).pay_len[sp] > 0 {
                    arena.add((*ent).pay_off[sp] as usize)
                } else {
                    c"".as_ptr()
                };
                row.pay_len[p] = (*ent).pay_len[sp];
            } else {
                row.pay_i[p] = (*ent).pay_i[sp];
            }
        }
        2
    }
}

/// Fills remaining cached payloads from `ent` into `row` (skipping bits in `filled_mask`) and keys.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_lazy_shared_finish_row(
    v: *const CLazyProbeView,
    ent: *const CLazySharedEnt,
    ivals: *const i64,
    svals: *const CSiftStrView,
    filled_mask: u32,
    row_out: *mut CSiftStarRow,
) {
    // SAFETY: all pointers are valid.
    unsafe {
        let view = &*v;
        let e = &*ent;
        let row = &mut *row_out;
        let arena = *view.sh_arena;
        for k in 0..view.nkeys as usize {
            row.key_null[k] = false;
            if u32::from(view.key_cls[k]) == SSC_STR {
                let sv = *svals.add(k);
                row.key_p[k] = sv.as_bytes().as_ptr().cast();
                row.key_len[k] = sv.len;
            } else {
                row.key_i[k] = *ivals.add(k);
            }
        }
        for p in 0..view.npay as usize {
            if ((filled_mask >> p) & 1) != 0 {
                continue;
            }
            let sp = view.shared_pay_map[p] as usize;
            row.pay_null[p] = e.pay_null[sp];
            if e.pay_null[sp] {
                continue;
            }
            if u32::from(view.pay_cls[p]) == SSC_STR {
                row.pay_p[p] = if e.pay_len[sp] > 0 {
                    arena.add(e.pay_off[sp] as usize)
                } else {
                    c"".as_ptr()
                };
                row.pay_len[p] = e.pay_len[sp];
            } else {
                row.pay_i[p] = e.pay_i[sp];
            }
        }
    }
}

/// Caches one fetched payload column `p` into shared entry `ent`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_lazy_shared_put_pay(
    v: *const CLazyProbeView,
    ent: *mut CLazySharedEnt,
    p: c_int,
    row: *const CSiftStarRow,
) {
    // SAFETY: all pointers are valid.
    unsafe {
        let view = &*v;
        let e = &mut *ent;
        let r = &*row;
        let pi = p as usize;
        let sp = view.shared_pay_map[pi] as usize;
        e.pay_null[sp] = r.pay_null[pi];
        if !r.pay_null[pi] {
            if u32::from(view.pay_cls[pi]) == SSC_STR {
                e.pay_off[sp] = arena_put_bytes(
                    view.sh_cx,
                    view.sh_arena,
                    view.sh_arena_used,
                    view.sh_arena_cap,
                    r.pay_p[pi].cast::<u8>(),
                    r.pay_len[pi],
                );
                e.pay_len[sp] = r.pay_len[pi];
            } else {
                e.pay_i[sp] = r.pay_i[pi];
            }
        }
        e.pay_valid |= 1u32 << sp;
    }
}

/// Inserts or updates a lookup result in the EState shared cache (`shared_store`).
///
/// # Safety
/// All non-null pointers must be valid.
pub(crate) unsafe fn sift_rs_lazy_shared_store(
    v: *const CLazyProbeView,
    hash: u64,
    ivals: *const i64,
    svals: *const CSiftStrView,
    found: bool,
    row: *const CSiftStarRow,
    tid: *const CItemPointerData,
) {
    // SAFETY: caller guarantees valid pointers.
    let view = unsafe { &*v };
    if !view.sh_present {
        return;
    }
    let nkeys = view.nkeys as usize;
    // SAFETY: `ivals` and `svals` have `SIFT_STAR_MAX_KEYS` elements.
    let (iv, sv) = unsafe {
        (
            &*ivals.cast::<[i64; SIFT_STAR_MAX_KEYS]>(),
            &*svals.cast::<[CSiftStrView; SIFT_STAR_MAX_KEYS]>(),
        )
    };
    // SAFETY: shared cache fields are valid when `sh_present`.
    unsafe {
        let cap_bytes =
            *view.sh_arena_cap + u64::from(*view.sh_cap) * size_of::<CLazySharedEnt>() as u64;
        if cap_bytes >= view.sh_budget {
            return;
        }
        if *view.sh_used * 10 >= *view.sh_cap * 7 {
            if *view.sh_arena_cap + u64::from(*view.sh_cap) * 2 * size_of::<CLazySharedEnt>() as u64
                > view.sh_budget
            {
                return;
            }
            shared_grow(view);
        }
        let ht = *view.sh_ht;
        let at = probe_open_slot(
            ht,
            *view.sh_cap,
            hash,
            nkeys,
            &view.key_cls,
            *view.sh_arena,
            iv,
            sv,
            |e| e.used,
            |e| e.hash,
            |e| &e.key,
        );
        let ent = &mut *ht.add(at as usize);
        if !ent.used {
            ent.used = true;
            ent.hash = hash;
            ent.found = found;
            ent.pay_valid = 0;
            ent.tid = CItemPointerData::INVALID;
            fill_memo_key(
                view,
                view.sh_cx,
                view.sh_arena,
                view.sh_arena_used,
                view.sh_arena_cap,
                &mut ent.key,
                iv,
                sv,
            );
            *view.sh_used += 1;
        }
        if found {
            if !tid.is_null() && (*tid).is_valid() {
                ent.tid = *tid;
            }
            for p in 0..view.npay as usize {
                let sp = view.shared_pay_map[p] as usize;
                if ((ent.pay_valid >> sp) & 1) == 0 {
                    sift_rs_lazy_shared_put_pay(v, ent, p as c_int, row);
                }
            }
        }
    }
}

/// Computes the exclusive end index for a coalesced B-tree range probe starting at `u`
/// inside `uncached[0..nuncached]`. Returns `u + 1` if no range coalescing applies.
///
/// # Safety
/// `v` and `uncached[0..nuncached]` must be valid.
pub(crate) unsafe fn sift_rs_lazy_range_end(
    v: *const CLazyProbeView,
    uncached: *const u32,
    nuncached: u32,
    u: u32,
) -> u32 {
    // SAFETY: `v` is valid.
    let view = unsafe { &*v };
    if !view.can_range || u + 1 >= nuncached {
        return u + 1;
    }
    let nkeys = view.nkeys as usize;
    let last_k = view.col_to_key[nkeys - 1] as usize;
    // SAFETY: `uncached[u..nuncached]` hold valid memo indices.
    unsafe {
        let memo = *view.memo;
        let arena = *view.memo_arena;
        let k0 = &(*memo.add(*uncached.add(u as usize) as usize)).key;
        let start_v = k0.ival[last_k];
        let mut prev_v = start_v;
        let mut end = u;
        while end + 1 < nuncached {
            let kn = &(*memo.add(*uncached.add((end + 1) as usize) as usize)).key;
            let mut prefix_eq = true;
            for c in 0..nkeys - 1 {
                let k = view.col_to_key[c] as usize;
                if u32::from(view.key_cls[k]) == SSC_STR {
                    if k0.slen[k] != kn.slen[k] {
                        prefix_eq = false;
                        break;
                    }
                    let len = k0.slen[k] as usize;
                    if len > 0 {
                        let a =
                            slice::from_raw_parts(arena.add(k0.soff[k] as usize).cast::<u8>(), len);
                        let b =
                            slice::from_raw_parts(arena.add(kn.soff[k] as usize).cast::<u8>(), len);
                        if a != b {
                            prefix_eq = false;
                            break;
                        }
                    }
                } else if k0.ival[k] != kn.ival[k] {
                    prefix_eq = false;
                    break;
                }
            }
            let nv = kn.ival[last_k];
            if !prefix_eq || !lazy_range_can_extend(start_v, prev_v, nv) {
                break;
            }
            prev_v = nv;
            end += 1;
        }
        end + 1
    }
}

/// Scatters resolved memo rows into `match_out` for `pending_row/pending_slot[0..npending]`.
/// Returns number of non-zero matches scattered.
///
/// # Safety
/// All pointers must be valid for their respective counts.
pub(crate) unsafe fn sift_rs_lazy_probe_scatter(
    v: *const CLazyProbeView,
    pending_row: *const u32,
    pending_slot: *const u32,
    npending: u32,
    match_out: *mut u32,
) -> u32 {
    let mut hits = 0u32;
    // SAFETY: all pointers are valid.
    unsafe {
        let memo = *(*v).memo;
        for i in 0..npending as usize {
            let row_id = (*memo.add(*pending_slot.add(i) as usize)).row;
            *match_out.add(*pending_row.add(i) as usize) = row_id;
            if row_id != 0 {
                hits += 1;
            }
        }
    }
    hits
}
