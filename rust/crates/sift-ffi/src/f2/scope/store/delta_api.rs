//! Direct C-ABI entrypoints for F2 scope overlay, DV, added rows, and delta serving
//! (replaces the C-to-Rust trampolines of `src/col/f2/scope/f2b_pg_hooks6_ext.c`).

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use crate::f2::cube::abi::SiftScopeRowsFullC;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::added_rows::sift_rs_f2b_added_keyset;
use super::caches::CSiftScopeSpan;
use super::hot_cache::CSiftScopeNeedMask;
use super::map_cells::{
    CMapDispatch, CSiftScopeMapMeasure, sift_rs_f2b_map_accum_cells, sift_rs_f2b_map_part_code,
    sift_rs_f2b_map_strings,
};
use super::over_core::{
    CSiftF2sSink, CSiftPendDelIndex, sift_rs_f2b_keys_mask, sift_rs_f2b_px_may_hit,
    sift_rs_f2b_rowset_index, sift_rs_f2b_rowset_run_sink, sift_rs_f2b_rowset_sink,
    sift_rs_f2b_sink_add, sift_rs_f2b_sink_one, sift_rs_f2b_slot_pending,
};
use super::over_dv::{
    sift_rs_f2b_decode_dv_granules, sift_rs_f2b_dv_entry_rows, sift_rs_f2b_gone_cube,
    sift_rs_f2b_slot_dirty,
};

use super::common::ScopePartsRelPrefix;

#[inline]
unsafe fn parts_rel(p: *const c_void) -> *mut c_void {
    if p.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `p` is a valid `SiftF2ScopeParts` whose second pointer field is `Relation rel`.
        unsafe { (*p.cast::<ScopePartsRelPrefix>()).rel }
    }
}

/// Indexes a scope rowset (`sift_f2s_rowset_index`).
///
/// # Safety
/// `p` and `a` must be valid.
pub(crate) unsafe fn sift_f2s_rowset_index(p: *mut c_void, a: *mut c_void) {
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe { pg_rs_call(parts_rel(p), |eb| sift_rs_f2b_rowset_index(p, a, eb)) };
}

/// Creates a single-cube overlay sink (`sift_f2s_sink_one`).
///
/// # Safety
/// `o` and `s` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_sink_one(
    o: *mut c_void,
    s: *const c_void,
) -> CSiftF2sSink {
    let mut r = MaybeUninit::<CSiftF2sSink>::zeroed();
    // SAFETY: initializes `r` via `sift_rs_f2b_sink_one`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_sink_one(o, s, r.as_mut_ptr(), eb)
        });
        r.assume_init()
    }
}

/// Adds one row to a scope overlay sink (`sift_f2s_sink_add`).
///
/// # Safety
/// `k` and `r` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_sink_add(
    k: *mut CSiftF2sSink,
    r: *const c_void,
    i: u32,
    t: i64,
) {
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2b_sink_add(k, r, i, t, eb)) };
}

/// Sinks a single rowset run (`sift_f2s_rowset_run_sink`).
///
/// # Safety
/// `a` and `k` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_rowset_run_sink(
    a: *const c_void,
    r: u32,
    sp: CSiftScopeSpan,
    k: *mut CSiftF2sSink,
) {
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_rowset_run_sink(a, r, sp, k, eb)
        });
    }
}

/// Sinks all rowset runs for a scope key (`sift_f2s_rowset_sink`).
///
/// # Safety
/// `p`, `a`, and `sk` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_rowset_sink(
    p: *mut c_void,
    a: *mut c_void,
    k: i64,
    sp: CSiftScopeSpan,
    sk: *mut CSiftF2sSink,
) {
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(parts_rel(p), |eb| {
            sift_rs_f2b_rowset_sink(p, a, k, sp, sk, eb)
        });
    }
}

/// Returns pending-delete index for a scope slot (`sift_f2s_slot_pending`).
///
/// # Safety
/// `p` and `s` must be valid.
pub(crate) unsafe fn sift_f2s_slot_pending(
    p: *mut c_void,
    s: *const c_void,
    pd: *const CSiftPendDelIndex,
) -> *const CSiftPendDelIndex {
    let mut r: *const CSiftPendDelIndex = ptr::null();
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(parts_rel(p), |eb| {
            sift_rs_f2b_slot_pending(p, s, pd, &mut r, eb)
        });
    }
    r
}

/// Tests whether pending deletes may hit a granule (`sift_f2s_px_may_hit`).
///
/// # Safety
/// `p`, `s`, and `t` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_px_may_hit(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    t: *const c_void,
) -> bool {
    let mut r = false;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(parts_rel(p), |eb| {
            sift_rs_f2b_px_may_hit(p, s, g, t, &mut r, eb)
        });
    }
    r
}

/// Builds a scope read mask for a span (`sift_f2s_keys_mask`).
///
/// # Safety
/// `p` and `sp` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_keys_mask(
    p: *mut c_void,
    sp: *const CSiftScopeSpan,
) -> *const c_void {
    let mut r: *const c_void = ptr::null();
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe { pg_rs_call(parts_rel(p), |eb| sift_rs_f2b_keys_mask(p, sp, &mut r, eb)) };
    r
}

/// Builds string-map dispatch table (`sift_f2s_map_strings`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_f2s_map_strings(p: *mut c_void) -> *const CMapDispatch {
    let mut r: *const CMapDispatch = ptr::null();
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe { pg_rs_call(parts_rel(p), |eb| sift_rs_f2b_map_strings(p, &mut r, eb)) };
    r
}

/// Resolves map key code for a part (`sift_f2s_map_part_code`).
///
/// # Safety
/// `p`, `s`, and `m` must be valid.
pub unsafe extern "C" fn sift_f2s_map_part_code(
    p: *mut c_void,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    kl: i32,
) -> i32 {
    let mut r = -1i32;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(parts_rel(p), |eb| {
            sift_rs_f2b_map_part_code(p, s, m, kl, &mut r, eb)
        });
    }
    r
}

/// Accumulates map preagg cells (`sift_f2s_map_accum_cells`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_f2s_map_accum_cells(
    rel: *mut c_void,
    pp: *const c_void,
    c: i32,
    dn: u32,
    cnt: *mut u64,
    ix: *mut bool,
) -> bool {
    let mut r = false;
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_map_accum_cells(rel, pp, c, dn, cnt, ix, &mut r, eb)
        });
    }
    r
}

/// Builds a `SiftScopeRows` view from a DV delta entry (`sift_f2s_dv_entry_rows`).
///
/// # Safety
/// `e` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_dv_entry_rows(e: *const c_void) -> SiftScopeRowsFullC {
    let mut o = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: `sift_rs_f2b_dv_entry_rows` fully initializes `o`.
    unsafe {
        sift_rs_f2b_dv_entry_rows(e, o.as_mut_ptr().cast::<c_void>());
        o.assume_init()
    }
}

/// Decodes deleted granules for a DV entry (`sift_f2s_decode_dv_granules`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe extern "C" fn sift_f2s_decode_dv_granules(
    p: *mut c_void,
    s: *mut c_void,
    dv: *const c_void,
    nd: CSiftScopeNeedMask,
    pr: *const c_void,
    t: u32,
    o: *mut c_void,
) {
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(parts_rel(p), |eb| {
            sift_rs_f2b_decode_dv_granules(p, s, dv, nd, pr, t, o, eb)
        });
    }
}

/// Checks whether a scope slot is dirty (`sift_f2s_slot_dirty`).
///
/// # Safety
/// `p` and `s` must be valid.
pub(crate) unsafe fn sift_f2s_slot_dirty(p: *mut c_void, s: *mut c_void) -> bool {
    let mut r = false;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe { pg_rs_call(parts_rel(p), |eb| sift_rs_f2b_slot_dirty(p, s, &mut r, eb)) };
    r
}

/// Builds gone-row cube for a key and month (`sift_f2s_gone_cube`).
///
/// # Safety
/// `arg` and `o` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_gone_cube(
    arg: *mut c_void,
    k: i64,
    m: i32,
    o: *mut c_void,
) -> i32 {
    let mut r = 0i32;
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_gone_cube(arg, k, m, o, &mut r, eb)
        });
    }
    r
}

/// Builds keyset of added parts (`sift_f2s_added_keyset`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe extern "C" fn sift_f2s_added_keyset(
    p: *mut c_void,
    mr: *const c_void,
    f: *const c_void,
    ks: *mut c_void,
    em: *mut bool,
) -> bool {
    let mut r = false;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        pg_rs_call(parts_rel(p), |eb| {
            sift_rs_f2b_added_keyset(p, mr, f, ks, em, &mut r, eb)
        });
    }
    r
}
