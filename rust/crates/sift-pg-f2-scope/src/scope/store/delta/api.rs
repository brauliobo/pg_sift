//! Direct C-ABI entrypoints for F2 scope overlay, DV, added rows, and delta serving
//! (replaces the C-to-Rust trampolines of `src/col/f2/scope/f2b_pg_hooks6_ext.c`).

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use crate::f2::cube::abi::SiftScopeRowsFullC;

use crate::scope::store::added_rows::sift_rs_f2b_added_keyset;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::map_cells::CMapDispatch;
use crate::scope::store::map_cells::CSiftScopeMapMeasure;
use crate::scope::store::map_cells::sift_rs_f2b_map_accum_cells;
use crate::scope::store::map_cells::sift_rs_f2b_map_part_code;
use crate::scope::store::map_cells::sift_rs_f2b_map_strings;
use crate::scope::store::over::core::CSiftF2sSink;
use crate::scope::store::over::core::CSiftPendDelIndex;
use crate::scope::store::over::core::sift_rs_f2b_keys_mask;
use crate::scope::store::over::core::sift_rs_f2b_px_may_hit;
use crate::scope::store::over::core::sift_rs_f2b_rowset_index;
use crate::scope::store::over::core::sift_rs_f2b_rowset_run_sink;
use crate::scope::store::over::core::sift_rs_f2b_rowset_sink;
use crate::scope::store::over::core::sift_rs_f2b_sink_add;
use crate::scope::store::over::core::sift_rs_f2b_slot_pending;
use crate::scope::store::over::dv::sift_rs_f2b_decode_dv_granules;
use crate::scope::store::over::dv::sift_rs_f2b_dv_entry_rows;
use crate::scope::store::over::dv::sift_rs_f2b_gone_cube;
use crate::scope::store::over::dv::sift_rs_f2b_slot_dirty;

use crate::f2::scope::store::common::parts_rel;

/// Indexes a scope rowset (`sift_f2s_rowset_index`).
///
/// # Safety
/// `p` and `a` must be valid.
pub(crate) unsafe fn sift_f2s_rowset_index(p: *mut c_void, a: *mut c_void) {
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_rowset_index(p, a)
        })
    };
}

/// Creates a single-cube overlay sink (`sift_f2s_sink_one`).
///
/// # Safety
/// `o` and `s` must be valid.
pub(crate) unsafe fn sift_f2s_sink_one(o: *mut c_void, s: *const c_void) -> CSiftF2sSink {
    let mut sink = MaybeUninit::uninit();
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sink.write(CSiftF2sSink::single(o, s.cast())?);
            Ok(())
        });
        sink.assume_init()
    }
}

/// Adds one row to a scope overlay sink (`sift_f2s_sink_add`).
///
/// # Safety
/// `k` and `r` must be valid.
pub(crate) unsafe fn sift_f2s_sink_add(k: *mut CSiftF2sSink, r: *const c_void, i: u32, t: i64) {
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_sink_add(k, r, i, t)) };
}

/// Sinks a single rowset run (`sift_f2s_rowset_run_sink`).
///
/// # Safety
/// `a` and `k` must be valid.
pub(crate) unsafe fn sift_f2s_rowset_run_sink(
    a: *const c_void,
    r: u32,
    sp: CSiftScopeSpan,
    k: *mut CSiftF2sSink,
) {
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe { crate::pg_result(ptr::null_mut(), || sift_rs_f2b_rowset_run_sink(a, r, sp, k)) };
}

/// Sinks all rowset runs for a scope key (`sift_f2s_rowset_sink`).
///
/// # Safety
/// `p`, `a`, and `sk` must be valid.
pub(crate) unsafe fn sift_f2s_rowset_sink(
    p: *mut crate::scope::store::structs::CScopeParts,
    a: *mut c_void,
    k: i64,
    sp: CSiftScopeSpan,
    sk: &mut CSiftF2sSink,
) {
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_rowset_sink(p, a, k, sp, sk)
        });
    }
}

/// Returns pending-delete index for a scope slot (`sift_f2s_slot_pending`).
///
/// # Safety
/// `p` and `s` must be valid.
pub(crate) unsafe fn sift_f2s_slot_pending(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *const c_void,
    pd: *const CSiftPendDelIndex,
) -> *const CSiftPendDelIndex {
    let mut r = ptr::null();
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_slot_pending(p, s, pd, &mut r)
        });
    }
    r
}

/// Tests whether pending deletes may hit a granule (`sift_f2s_px_may_hit`).
///
/// # Safety
/// `p`, `s`, and `t` must be valid.
pub(crate) unsafe fn sift_f2s_px_may_hit(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    g: u32,
    t: *const c_void,
) -> bool {
    let mut r = false;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_px_may_hit(p, s, g, t, &mut r)
        });
    }
    r
}

/// Builds a scope read mask for a span (`sift_f2s_keys_mask`).
///
/// # Safety
/// `p` and `sp` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_keys_mask(
    p: *mut crate::scope::store::structs::CScopeParts,
    sp: *const CSiftScopeSpan,
) -> *const c_void {
    let mut r = ptr::null();
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_keys_mask(p, sp, &mut r)
        })
    };
    r
}

/// Builds string-map dispatch table (`sift_f2s_map_strings`).
///
/// # Safety
/// `p` must be valid.
pub unsafe fn sift_f2s_map_strings(
    p: *mut crate::scope::store::structs::CScopeParts,
) -> *const CMapDispatch {
    let mut r = ptr::null();
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_map_strings(p, &mut r)
        })
    };
    r
}

/// Resolves map key code for a part (`sift_f2s_map_part_code`).
///
/// # Safety
/// `p`, `s`, and `m` must be valid.
pub unsafe fn sift_f2s_map_part_code(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    kl: i32,
) -> i32 {
    let mut r = -1i32;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_map_part_code(p, s, m, kl, &mut r)
        });
    }
    r
}

/// Accumulates map preagg cells (`sift_f2s_map_accum_cells`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_f2s_map_accum_cells(
    rel: *mut sift_abi::HostRel,
    pp: *const c_void,
    c: i32,
    dn: u32,
    cnt: *mut u64,
    ix: &mut bool,
) -> bool {
    let mut r = false;
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_map_accum_cells(rel, pp, c, dn, cnt, ix, &mut r)
        });
    }
    r
}

/// Builds a `SiftScopeRows` view from a DV delta entry (`sift_f2s_dv_entry_rows`).
///
/// # Safety
/// `e` must be valid.
pub(crate) unsafe fn sift_f2s_dv_entry_rows(e: *const c_void) -> SiftScopeRowsFullC {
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
pub(crate) unsafe fn sift_f2s_decode_dv_granules(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    dv: *const c_void,
    nd: CSiftScopeNeedMask,
    pr: *const c_void,
    t: u32,
    o: *mut c_void,
) {
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_decode_dv_granules(p, s, dv, nd, pr, t, o)
        });
    }
}

/// Checks whether a scope slot is dirty (`sift_f2s_slot_dirty`).
///
/// # Safety
/// `p` and `s` must be valid.
pub(crate) unsafe fn sift_f2s_slot_dirty(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
) -> bool {
    let mut r = false;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_status(parts_rel(p.cast()).cast(), |eb| {
            sift_rs_f2b_slot_dirty(p, s, &mut r, eb)
        })
    };
    r
}

/// Builds gone-row cube for a key and month (`sift_f2s_gone_cube`).
///
/// # Safety
/// `arg` and `o` must be valid.
pub(crate) unsafe extern "C" fn sift_f2s_gone_cube(
    arg: *mut crate::scope::store::structs::CScopeParts,
    k: i64,
    m: i32,
    o: *mut c_void,
) -> i32 {
    let mut r = 0i32;
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_gone_cube(arg, k, m, o, &mut r)
        });
    }
    r
}

/// Builds keyset of added parts (`sift_f2s_added_keyset`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_f2s_added_keyset(
    p: *mut c_void,
    mr: *const c_void,
    f: *const c_void,
    ks: *mut c_void,
    em: &mut bool,
) -> bool {
    let mut r = false;
    // SAFETY: reads `p->rel` and invokes Rust FFI via `pg_rs_call`.
    unsafe {
        crate::pg_result(parts_rel(p.cast()).cast(), || {
            sift_rs_f2b_added_keyset(p, mr, f, ks, em, &mut r)
        });
    }
    r
}
