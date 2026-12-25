//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/tid_memo.c`
//! - `src/col/f2/scope/over_cache.c`
//! - `src/col/f2/scope/probe_cache.c`

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use std::cell::RefCell;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::hot_cache_ffi::CSiftScopeNeedMask;
use super::misc_utils::{sift_scope_xs, xs_on};
use super::{CRelFileLocator, host_palloc, status_to_err};
use crate::c_host::sift_host_alloc;
use crate::ffi_guard;
use crate::flip7_core_root::cache_slot::{
    SiftCacheSlot, SiftPinCache, sift_pin_cache_bytes, sift_pin_cache_drop,
    sift_pin_cache_drop_all, sift_pin_cache_evict_one, sift_pin_cache_fill, sift_pin_cache_oldest,
    sift_pin_cache_pin, sift_pin_cache_replace, sift_pin_cache_unpin,
};

const MEMO_SLOTS: usize = 128;
const MEMO_PAIRS_MAX: usize = 1 << 20;
const MEMO_NONE: u32 = u32::MAX;
pub(crate) const GONE_SLOTS: usize = 4;
pub(crate) const PROBE_CACHE_SLOTS: usize = 1024;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
struct MemoPair {
    tid: u64,
    gran: u32,
}

#[repr(C)]
struct MemoSlot {
    slot: SiftCacheSlot,
    locator: CRelFileLocator,
    part_gen: u64,
    n: u32,
    pair: *mut MemoPair,
}

#[repr(C)]
pub(crate) struct CacheCounts {
    pub(crate) hits: u64,
    pub(crate) misses: u64,
}

#[repr(C)]
pub(crate) struct CacheKind {
    pub(crate) name: *const c_char,
    pub(crate) oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub(crate) evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub(crate) evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    pub(crate) counts: *mut CacheCounts,
    pub(crate) bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    pub(crate) ctx: *mut c_void,
}

/// Exact C ABI layout of `SiftScopeSpan` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeSpan {
    pub all: bool,
    pub hi_open: bool,
    pub pad: [u8; 6],
    pub lo: i64,
    pub hi: i64,
}

const _: () = assert!(size_of::<CSiftScopeSpan>() == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGonePartsKey {
    pub locator: CRelFileLocator,
    pub summary: CRelFileLocator,
    pub version: u64,
    pub gen_id: u64,
    pub ord: i32,
    pub leaf: i32,
    pub path_meas: [u64; 2],
    pub need: CSiftScopeNeedMask,
    pub snap: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CProbeEnv {
    pub relid: u32,
    pub ix_oid: u32,
    pub rel_loc: CRelFileLocator,
    pub ix_loc: CRelFileLocator,
    pub rel_hash: u32,
    pub ix_hash: u32,
    pub curcid: u32,
    pub cmd_id: u32,
    pub nest_level: i32,
    pub sub_xid: u32,
    pub top_xid: u32,
    pub is_mvcc: bool,
    pub is_serializable: bool,
}

#[inline]
pub(crate) unsafe fn sift_cache_register(kind: *const CacheKind) {
    // SAFETY: `CacheKind` is ABI-identical to `CCacheKind`.
    unsafe { crate::r3_core_ffi::cachebudget_evict::sift_cache_register(kind.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_cache_room(bytes: usize) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: calls canonical Rust cachebudget entrypoint directly without C bounce.
    let st = unsafe {
        crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_room(
            bytes,
            &mut ok,
            eb.as_mut_ptr(),
        )
    };
    st == SiftStatus::Ok && ok
}

#[inline]
pub(crate) unsafe fn sift_cache_commit() -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: calls canonical Rust cachebudget entrypoint directly without C bounce.
    let st = unsafe {
        crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_commit(&mut ok, eb.as_mut_ptr())
    };
    st == SiftStatus::Ok && ok
}

#[inline]
pub(crate) unsafe fn sift_cache_tick() -> u64 {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_tick()
}

#[inline]
pub(crate) unsafe fn sift_cache_adopt(cx: *mut HostMemCtx) {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: calls canonical Rust cachebudget entrypoint directly without C bounce.
    let _ = unsafe {
        crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_adopt_in(
            cx.cast(),
            ptr::null_mut(),
            eb.as_mut_ptr(),
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: calls canonical Rust cachebudget entrypoint directly without C bounce.
    let _ = unsafe {
        crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_adopt_in(
            cx.cast(),
            parent.cast(),
            eb.as_mut_ptr(),
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_cache_delete_context(cx: *mut HostMemCtx) {
    // SAFETY: `cx` is a valid PG `MemoryContext`.
    unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(cx.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_cache_cx_bytes(cx: *mut HostMemCtx) -> usize {
    // SAFETY: `cx` is a valid PG `MemoryContext`.
    unsafe { crate::r3_core_ffi::cachebudget_evict::sift_cache_cx_bytes(cx.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_cache_limit_bytes() -> usize {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes()
}

pub(crate) use super::delta_rt::sift_f2b_hook_gone_parts_key;
pub(crate) use super::delta_rt::sift_f2b_hook_scube_bytes;
pub(crate) use super::delta_rt::sift_f2b_hook_scube_copy;
pub(crate) use super::delta_rt::sift_f2b_hook_scube_copy_in_cx;
use super::delta_rt::sift_f2b_hook_tid_resolve;
use super::delta_rt::sift_f2b_hook_tid_slot_info;
pub(crate) use super::delta_rt::sift_pg_cache_create_cx as sift_f2b_hook_cache_create_cx_in_current;
pub(crate) use super::delta_rt::sift_pg_probe_env as sift_f2b_hook_probe_env;
pub(crate) use super::delta_rt::sift_pg_probe_register_syscache as sift_f2b_hook_probe_register_syscache;
pub(crate) use super::pg_leaf::sift_host_current_mcxt as sift_f2b_hook_current_mcxt;

/* ---- 1. tid_memo.c ---- */

struct MemoState {
    registered: bool,
    counts: CacheCounts,
    slots: Box<[MemoSlot; MEMO_SLOTS]>,
    cache: Box<SiftPinCache>,
}

impl MemoState {
    fn new() -> Self {
        // SAFETY: zero-initializing `#[repr(C)]` slot array and `SiftPinCache`.
        let mut slots: Box<[MemoSlot; MEMO_SLOTS]> = unsafe { Box::new(core::mem::zeroed()) };
        // SAFETY: zero-initializing `SiftPinCache`.
        let mut cache: Box<SiftPinCache> = unsafe { Box::new(core::mem::zeroed()) };
        cache.slots = slots.as_mut_ptr().cast();
        cache.stride = size_of::<MemoSlot>();
        cache.n = MEMO_SLOTS as i32;
        Self {
            registered: false,
            counts: CacheCounts { hits: 0, misses: 0 },
            slots,
            cache,
        }
    }
}

thread_local! {
    static MEMO: RefCell<Option<Box<MemoState>>> = const { RefCell::new(None) };
}

fn with_memo<R>(f: impl FnOnce(&mut MemoState) -> R) -> R {
    MEMO.with(|cell| {
        let mut g = cell.borrow_mut();
        let st = g.get_or_insert_with(|| Box::new(MemoState::new()));
        f(st)
    })
}

fn try_with_memo<R>(f: impl FnOnce(&mut MemoState) -> R) -> Option<R> {
    MEMO.with(|cell| {
        let Ok(mut g) = cell.try_borrow_mut() else {
            return None;
        };
        let st = g.get_or_insert_with(|| Box::new(MemoState::new()));
        Some(f(st))
    })
}

unsafe extern "C" fn memo_oldest_cb(_ctx: *mut c_void) -> u64 {
    crate::ffi_catch_or!(u64::MAX, {
        try_with_memo(|st| {
            // SAFETY: `st.cache` is valid.
            unsafe { sift_pin_cache_oldest((&raw mut *st.cache).cast()) }
        })
        .unwrap_or(u64::MAX)
    })
}

unsafe extern "C" fn memo_evict_one_cb(_ctx: *mut c_void) -> bool {
    crate::ffi_catch_or!(false, {
        try_with_memo(|st| {
            // SAFETY: `st.cache` is valid.
            unsafe { sift_pin_cache_evict_one((&raw mut *st.cache).cast()) }
        })
        .unwrap_or(false)
    })
}

unsafe extern "C" fn memo_evict_all_cb(_ctx: *mut c_void) {
    crate::ffi_catch_or!((), {
        let _ = try_with_memo(|st| {
            // SAFETY: `st.cache` is valid.
            unsafe { sift_pin_cache_drop_all((&raw mut *st.cache).cast()) };
        });
    });
}

unsafe extern "C" fn memo_bytes_cb(_ctx: *mut c_void) -> usize {
    crate::ffi_catch_or!(0, {
        try_with_memo(|st| {
            // SAFETY: `st.cache` is valid.
            unsafe { sift_pin_cache_bytes((&raw mut *st.cache).cast()) }
        })
        .unwrap_or(0)
    })
}

unsafe extern "C" fn memo_invalidate_cb(_hash: u32) {
    crate::ffi_catch_or!((), {
        let _ = try_with_memo(|st| {
            // SAFETY: `st.cache` is valid.
            unsafe { sift_pin_cache_drop_all((&raw mut *st.cache).cast()) };
        });
    });
}

unsafe extern "C" fn memo_same(s: *const SiftCacheSlot, key: *const c_void) -> bool {
    // SAFETY: `s` and `key` are `MemoSlot *`.
    let (e, k) = unsafe { (&*(s.cast::<MemoSlot>()), &*(key.cast::<MemoSlot>())) };
    e.part_gen == k.part_gen && e.locator == k.locator
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn register_once(
    counts: Option<*mut c_void>,
    name: &'static core::ffi::CStr,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
    invalidate: Option<unsafe extern "C" fn(u32)>,
) {
    if let Some(counts) = counts {
        super::hot_cache_ffi::register_pin_cache_kind(
            name,
            Some(oldest),
            Some(evict_one),
            Some(evict_all),
            Some(bytes),
            counts,
            ptr::null_mut(),
            invalidate,
        );
    }
}

pub(crate) fn commit_or_drop_slot(on_reject: impl FnOnce()) {
    // SAFETY: commits cache accounting with cache mutex unborrowed.
    if !unsafe { sift_cache_commit() } {
        on_reject();
    }
}

pub(crate) unsafe fn drop_if_unchanged(
    pool: *mut crate::flip7_core_root::cache_slot::SiftPinCache,
    slot: *mut crate::flip7_core_root::cache_slot::SiftCacheSlot,
    cx: *mut HostMemCtx,
    used: u64,
) {
    // SAFETY: caller holds cache mutex and guarantees `pool` and `slot` are valid.
    unsafe {
        if (*slot).in_use && (*slot).cx == cx && (*slot).used == used {
            sift_pin_cache_drop(pool, slot);
        }
    }
}

fn memo_ensure_registered() {
    register_once(
        with_memo(|st| {
            (!st.registered).then(|| {
                st.registered = true;
                (&raw mut st.counts).cast::<c_void>()
            })
        }),
        c"scope_tid_memo",
        memo_oldest_cb,
        memo_evict_one_cb,
        memo_evict_all_cb,
        memo_bytes_cb,
        Some(memo_invalidate_cb),
    );
}

/// Replaces `sift_f2s_tid_granules` (`src/col/f2/scope/tid_memo.c`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_tid_granules(
    p: *mut c_void,
    s: *mut c_void,
    tids_ptr: *mut u64,
    n_in: u32,
    gran_out: *mut *mut u32,
    ngran_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut locator = CRelFileLocator::default();
        let mut part_gen = 0u64;
        let mut ng = 0u32;
        // SAFETY: reads slot fields cleanly.
        unsafe { sift_f2b_hook_tid_slot_info(p, s, &mut locator, &mut part_gen, &mut ng) };

        let mut tids: Vec<u64> = if n_in == 0 || tids_ptr.is_null() {
            Vec::new()
        } else {
            // SAFETY: `tids_ptr` holds `n_in` writable entries.
            let sl = unsafe { slice::from_raw_parts_mut(tids_ptr, n_in as usize) };
            sl.sort_unstable();
            let mut v = sl.to_vec();
            v.dedup();
            sl[..v.len()].copy_from_slice(&v);
            v
        };
        let _ = &mut tids;

        let (had_ptr, pin, had_pairs): (
            *const MemoSlot,
            *mut crate::flip7_core_root::cache_slot::SiftCachePin,
            Vec<MemoPair>,
        ) = with_memo(|st| {
            let mut found: *mut MemoSlot = ptr::null_mut();
            for sl in st.slots.iter_mut() {
                if sl.slot.in_use
                    && !sl.slot.stale
                    && sl.part_gen == part_gen
                    && sl.locator == locator
                {
                    found = sl as *mut MemoSlot;
                    break;
                }
            }
            if found.is_null() {
                st.counts.misses += 1;
                return (ptr::null(), ptr::null_mut(), Vec::new());
            }
            st.counts.hits += 1;
            let pool = &raw mut *st.cache;
            // SAFETY: pins `found` in `CurrentMemoryContext`.
            let pn = unsafe {
                sift_pin_cache_pin(pool, &raw mut (*found).slot, sift_f2b_hook_current_mcxt())
            };
            // SAFETY: `found` is pinned and has `(*found).n` pairs.
            let pairs = unsafe {
                if (*found).n == 0 || (*found).pair.is_null() {
                    Vec::new()
                } else {
                    slice::from_raw_parts((*found).pair, (*found).n as usize).to_vec()
                }
            };
            (found.cast_const(), pn, pairs)
        });

        let mut miss: Vec<u64> = Vec::new();
        let mut grans: Vec<u32> = Vec::new();
        for &tid in &tids {
            let mut at = had_pairs.partition_point(|mp| mp.tid < tid);
            if at == had_pairs.len() || had_pairs[at].tid != tid {
                miss.push(tid);
            } else {
                while at < had_pairs.len() && had_pairs[at].tid == tid {
                    if had_pairs[at].gran != MEMO_NONE {
                        grans.push(had_pairs[at].gran);
                    }
                    at += 1;
                }
            }
        }
        if xs_on() {
            // SAFETY: updates optional EXPLAIN counter.
            unsafe { (*sift_scope_xs.as_ptr()).pd_memo += (tids.len() - miss.len()) as u64 };
        }

        let mut named = true;
        if !miss.is_empty() {
            let mut h_tids: *mut u64 = ptr::null_mut();
            let mut h_grans: *mut u32 = ptr::null_mut();
            let mut nhits = 0u32;
            let mut resolved = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: guarded `sift_tid_hash_find` loop inside `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_f2b_hook_tid_resolve(
                    p,
                    s,
                    miss.as_ptr(),
                    miss.len() as u32,
                    &mut h_tids,
                    &mut h_grans,
                    &mut nhits,
                    &mut resolved,
                    &mut eb,
                )
            };
            if let Err(e) = status_to_err(st, &eb) {
                if !pin.is_null() {
                    // SAFETY: releases pin before unwinding error.
                    unsafe { sift_pin_cache_unpin(pin) };
                }
                return Err(e);
            }
            if resolved {
                let mut hits: Vec<MemoPair> = Vec::with_capacity(nhits as usize);
                if nhits > 0 && !h_tids.is_null() && !h_grans.is_null() {
                    // SAFETY: `h_tids`/`h_grans` hold `nhits` entries.
                    let (ts, gs) = unsafe {
                        (
                            slice::from_raw_parts(h_tids, nhits as usize),
                            slice::from_raw_parts(h_grans, nhits as usize),
                        )
                    };
                    for i in 0..(nhits as usize) {
                        hits.push(MemoPair {
                            tid: ts[i],
                            gran: gs[i],
                        });
                    }
                    // SAFETY: `h_tids` and `h_grans` came from PG `palloc`.
                    unsafe {
                        super::host_pfree(h_tids.cast());
                        super::host_pfree(h_grans.cast());
                    }
                }
                hits.sort_unstable();
                hits.dedup();
                let mut add: Vec<MemoPair> = Vec::with_capacity(hits.len() + miss.len());
                let mut j = 0usize;
                for &m in &miss {
                    if j == hits.len() || hits[j].tid != m {
                        add.push(MemoPair {
                            tid: m,
                            gran: MEMO_NONE,
                        });
                    }
                    while j < hits.len() && hits[j].tid == m {
                        if hits[j].gran != MEMO_NONE {
                            grans.push(hits[j].gran);
                        }
                        add.push(hits[j]);
                        j += 1;
                    }
                }
                // Merge `had_pairs` + `add` into cache slot
                let total = had_pairs.len() + add.len();
                if total <= MEMO_PAIRS_MAX && total > 0 {
                    let bytes = total * size_of::<MemoPair>();
                    memo_ensure_registered();
                    // SAFETY: checks cache budget room with `MEMO` unborrowed.
                    if unsafe { sift_cache_room(bytes) } {
                        let mut cx: *mut HostMemCtx = ptr::null_mut();
                        // SAFETY: creates PG cache context inside `SIFT_HOST_TRY`.
                        let cst = unsafe {
                            sift_f2b_hook_cache_create_cx_in_current(
                                c"sift cache scope tid memo".as_ptr(),
                                &mut cx,
                                &mut eb,
                            )
                        };
                        if cst == SiftStatus::Ok && !cx.is_null() {
                            // SAFETY: allocates merged pair array inside `cx`.
                            let kept = unsafe {
                                sift_host_alloc(cx, ptr::null_mut(), bytes, 8, false, &mut eb)
                            }
                            .cast::<MemoPair>();
                            if !kept.is_null() {
                                let mut i = 0usize;
                                let mut k = 0usize;
                                for out_i in 0..total {
                                    let mp = if k == add.len()
                                        || (i < had_pairs.len() && had_pairs[i] <= add[k])
                                    {
                                        let v = had_pairs[i];
                                        i += 1;
                                        v
                                    } else {
                                        let v = add[k];
                                        k += 1;
                                        v
                                    };
                                    // SAFETY: `out_i < total`.
                                    unsafe { *kept.add(out_i) = mp };
                                }
                                // SAFETY: adopts `cx` into cache hierarchy with `MEMO` unborrowed.
                                unsafe { sift_cache_adopt(cx) };
                                let claimed = with_memo(|st| {
                                    // SAFETY: zero-initialized probe key.
                                    let mut probe: MemoSlot = unsafe { core::mem::zeroed() };
                                    probe.locator = locator;
                                    probe.part_gen = part_gen;
                                    let pool = &raw mut *st.cache;
                                    // SAFETY: replaces slot inside `MEMO`.
                                    let slot = unsafe {
                                        sift_pin_cache_replace(
                                            pool,
                                            memo_same,
                                            (&raw const probe).cast(),
                                        )
                                    }
                                    .cast::<MemoSlot>();
                                    if slot.is_null() {
                                        return None;
                                    }
                                    // SAFETY: fills claimed memo slot.
                                    unsafe {
                                        sift_pin_cache_fill(pool, &raw mut (*slot).slot, cx);
                                        (*slot).locator = locator;
                                        (*slot).part_gen = part_gen;
                                        (*slot).n = total as u32;
                                        (*slot).pair = kept;
                                        Some((pool, slot, (*slot).slot.used))
                                    }
                                });
                                match claimed {
                                    None => {
                                        // SAFETY: deletes unowned `cx` when all slots are pinned.
                                        unsafe { sift_cache_delete_context(cx) };
                                    }
                                    Some((pool, slot, used)) => {
                                        commit_or_drop_slot(|| {
                                            with_memo(|_| {
                                                // SAFETY: verifies slot identity before drop.
                                                unsafe {
                                                    drop_if_unchanged(
                                                        pool,
                                                        &raw mut (*slot).slot,
                                                        cx,
                                                        used,
                                                    );
                                                }
                                            });
                                        });
                                    }
                                }
                            } else {
                                // SAFETY: frees `cx` on OOM.
                                unsafe { sift_cache_delete_context(cx) };
                            }
                        }
                    }
                }
            } else {
                named = false;
                if xs_on() {
                    // SAFETY: updates optional EXPLAIN counter.
                    unsafe { (*sift_scope_xs.as_ptr()).pd_granule += miss.len() as u64 };
                }
            }
        }
        let _ = had_ptr;
        if !pin.is_null() {
            // SAFETY: unpins memo slot.
            unsafe { sift_pin_cache_unpin(pin) };
        }
        if !named {
            // SAFETY: outputs are writable.
            unsafe {
                *gran_out = ptr::null_mut();
                *ngran_out = 0;
                *ok_out = false;
            }
            return Ok(());
        }
        grans.sort_unstable();
        grans.dedup();
        let n = grans.len();
        let gbuf = host_palloc(n.max(1) * size_of::<u32>(), false)?.cast::<u32>();
        if n > 0 {
            // SAFETY: `gbuf` covers `n` entries.
            unsafe { ptr::copy_nonoverlapping(grans.as_ptr(), gbuf, n) };
        }
        // SAFETY: outputs are writable.
        unsafe {
            *gran_out = gbuf;
            *ngran_out = n as u32;
            *ok_out = true;
        }
        Ok(())
    })
}
