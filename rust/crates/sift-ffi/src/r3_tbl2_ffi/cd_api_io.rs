//! Direct C-ABI entrypoints for `col_delta` point, scan, io, mapcache, and maint.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_tbl2_ffi::cd_compact::CSiftColDeltaChain;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaPrune;
use crate::r3_tbl2_ffi::cd_flush::sift_rs_col_delta_stage_event;
use crate::r3_tbl2_ffi::cd_fold::{
    CSiftColDeltaGc, sift_rs_col_delta_fold_gens, sift_rs_col_delta_gc, sift_rs_col_delta_min_xid,
};
use crate::r3_tbl2_ffi::cd_io::{
    sift_rs_col_delta_fresh_entry, sift_rs_col_delta_head_mask, sift_rs_col_delta_load_chain,
    sift_rs_col_delta_load_map_pruned, sift_rs_col_delta_part_att_bloom, sift_rs_col_delta_plan,
    sift_rs_col_delta_read_captured_chain, sift_rs_col_delta_stage_plan,
};
use crate::r3_tbl2_ffi::cd_mapcache_ops::sift_rs_col_delta_mapcache_get;
use crate::r3_tbl2_ffi::cd_point::{
    CSiftColDeltaTarget, sift_rs_col_delta_data_head, sift_rs_col_delta_index_pages,
    sift_rs_col_delta_point,
};
use crate::r3_tbl2_ffi::cd_scan::{
    SiftColDeltaScanRs, sift_rs_col_delta_scan_attach, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_granule, sift_rs_col_delta_scan_point,
};
use crate::r3_tbl2_ffi::{INVALID_BLOCK_NUMBER, rs_out, rs_void};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaDiskReader {
    pub rel: *mut c_void,
    pub part_id: u32,
    pub snap_manifest_ver: u64,
    pub head_mask: *mut u32,
}

use crate::r3_tbl2_ffi::pg_leaf::cd_exec::{
    cd_entry_zero as sift_pg_cd_entry_zero, cds_gb_pin_gran as sift_r3_cds_gb_pin_gran,
};
use crate::r3_tbl2_ffi::pg_leaf::cd_fold::cd_phase_visit as sift_pg_cd_phase_visit;

/* =========================================================================
 * 2. Point, Scan, IO, MapCache, Maint direct C-ABI exports
 * ========================================================================= */

/// # Safety
/// `r` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_index_pages(r: *mut c_void, p: u32, h: u32, a: c_int) {
    // SAFETY: records phase visit and delegates via `rs_void`.
    unsafe {
        sift_pg_cd_phase_visit(0);
        rs_void(r, |eb| sift_rs_col_delta_index_pages(r, p, h, a, eb));
    }
}

/// # Safety
/// `d` and `tv` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_data_head(
    d: *mut CSiftColDeltaDiskReader,
    tv: *const c_void,
) -> u32 {
    // SAFETY: reads disk reader fields and delegates via `rs_out`.
    unsafe {
        let dr = &*d;
        rs_out(dr.rel, INVALID_BLOCK_NUMBER, |o, eb| {
            sift_rs_col_delta_data_head(dr.rel, dr.part_id, dr.snap_manifest_ver, tv, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_point` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_point(
    r: *mut c_void,
    p: u32,
    tv: *const c_void,
    v: u64,
    t: *mut CSiftColDeltaTarget,
    o: *const c_void,
    c: *mut c_void,
) {
    // SAFETY: records phase visit and delegates via `rs_void`.
    unsafe {
        sift_pg_cd_phase_visit(1);
        rs_void(r, |eb| sift_rs_col_delta_point(r, p, tv, v, t, o, c, eb));
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_scan_begin` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_begin(
    r: *mut c_void,
    v: *mut c_void,
    cx: *mut c_void,
    pl: bool,
) -> *mut SiftColDeltaScanRs {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, ptr::null_mut(), |o, eb| {
            sift_rs_col_delta_scan_begin(r, v, cx, pl, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_scan_granule` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_granule(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    p: *const c_void,
    g: u32,
) -> *const c_void {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |o, eb| {
            sift_rs_col_delta_scan_granule(ds, e, p, g, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_scan_point` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_point(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    gb: *const c_void,
    v: u64,
    m: *mut *const c_void,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), true, |c, eb| {
            sift_rs_col_delta_scan_point(ds, e, gb, v, m, c, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_scan_map` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_map(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    gb: *const c_void,
) -> *const c_void {
    let mut pin = ptr::null();
    let mut g = 0u32;
    // SAFETY: reads `gb->pin` and `gb->granule_id`.
    unsafe {
        sift_r3_cds_gb_pin_gran(gb, &mut pin, &mut g);
        sift_col_delta_scan_granule(ds, e, pin, g)
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_scan_attach` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_scan_attach(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    gb: *mut c_void,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_col_delta_scan_attach(ds, e, gb, eb)
        })
    };
}

/// # Safety
/// `d` and `tv` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_head_mask(
    d: *mut CSiftColDeltaDiskReader,
    tv: *const c_void,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out((*d).rel, u32::MAX, |m, eb| {
            sift_rs_col_delta_head_mask(d.cast(), tv, m, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_read_captured_chain` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_read_captured_chain(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, false, |o, eb| {
            sift_rs_col_delta_read_captured_chain(r, e, tv, smv, p, c, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_load_chain` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_load_chain(
    r: *mut c_void,
    e: *const c_void,
    smv: u64,
    c: *mut CSiftColDeltaChain,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, false, |o, eb| {
            sift_rs_col_delta_load_chain(r, e, smv, c, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_load_map_pruned` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_load_map_pruned(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    p: *const CSiftColDeltaPrune,
    ng: u32,
    v: *mut c_void,
    smv: u64,
    set: *mut bool,
) -> *mut c_void {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, ptr::null_mut(), |m, eb| {
            sift_rs_col_delta_load_map_pruned(r, e, tv, p, ng, v, smv, set, m, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_load_part_map_view` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_load_part_map_view(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    pg: u64,
    ng: u32,
    v: *mut c_void,
    smv: u64,
) -> *mut c_void {
    let p = CSiftColDeltaPrune {
        part_gen: pg,
        granule_lo: 0,
        granule_hi: 0,
        by_granule: false,
        attnum_bloom: 0,
    };
    // SAFETY: delegates to `sift_col_delta_load_map_pruned`.
    unsafe { sift_col_delta_load_map_pruned(r, e, tv, &p, ng, v, smv, ptr::null_mut()) }
}

/// # Safety
/// Pointers must match `sift_col_delta_part_att_bloom` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_att_bloom(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    p: *const c_void,
    v: *mut c_void,
    ver: u64,
    inp: u64,
) -> u64 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, 0, |b, eb| {
            sift_rs_col_delta_part_att_bloom(r, e, tv, p, v, ver, inp, b, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_plan` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_plan(
    r: *mut c_void,
    s: *mut c_void,
    l: *const c_void,
    o: *mut c_void,
    n: *mut c_void,
    p: *mut c_void,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(r, |eb| sift_rs_col_delta_plan(r, s, l, o, n, p, eb)) };
}

/// # Safety
/// Pointers must match `sift_col_delta_stage_plan` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_plan(r: *mut c_void, p: *const c_void, c: u32) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(r, |eb| sift_rs_col_delta_stage_plan(r, p, c, eb)) };
}

/// Helper for `sift_col_delta_fresh_entry` writing into caller's `SiftPartitionEntry *`.
///
/// # Safety
/// `r`, `klo`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fresh_entry_into(
    r: *mut c_void,
    pid: u64,
    klo: *const u8,
    out: *mut c_void,
) {
    // SAFETY: zeroes `out` and populates via `rs_void`.
    unsafe {
        sift_pg_cd_entry_zero(out);
        rs_void(r, |eb| sift_rs_col_delta_fresh_entry(r, pid, klo, out, eb));
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_mapcache_get` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_mapcache_get(
    r: *mut c_void,
    e: *const c_void,
    vt: *const c_void,
    ver: u64,
    pg: u64,
    ng: u32,
    g: u32,
    sc: u32,
    v: *mut c_void,
    ab: u64,
    m: *mut *mut c_void,
    set: *mut bool,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, false, |hit, eb| {
            sift_rs_col_delta_mapcache_get(r, e, vt, ver, pg, ng, g, sc, v, ab, m, set, hit, eb)
        })
    }
}

/// # Safety
/// `r` and `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_event(
    r: *mut c_void,
    st: *mut c_void,
    ev: c_int,
    sub: u32,
    par: u32,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(r, |eb| {
            sift_rs_col_delta_stage_event(r, st, ev, sub, par, eb)
        })
    };
}

/// # Safety
/// `r` and `k` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_gc(
    r: *mut c_void,
    p: u64,
    k: *const u8,
    fx: CFullTransactionId,
) -> CSiftColDeltaGc {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, CSiftColDeltaGc::default(), |o, eb| {
            sift_rs_col_delta_gc(r, p, k, fx.value, o, eb)
        })
    }
}

/// # Safety
/// `r` and `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_min_xid(
    r: *mut c_void,
    e: *const c_void,
) -> CFullTransactionId {
    // SAFETY: delegates via `rs_out`.
    let v = unsafe { rs_out(r, 0u64, |o, eb| sift_rs_col_delta_min_xid(r, e, o, eb)) };
    CFullTransactionId { value: v }
}

/// # Safety
/// Pointers must match `sift_col_delta_fold_gens` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_fold_gens(
    r: *mut c_void,
    e: *const c_void,
    p: *const c_void,
    np: c_int,
    hz: CFullTransactionId,
    fs: bool,
    g: *mut u64,
    ng: c_int,
) -> c_int {
    // SAFETY: records phase visit and delegates via `rs_out`.
    unsafe {
        sift_pg_cd_phase_visit(2);
        rs_out(r, ng, |o, eb| {
            sift_rs_col_delta_fold_gens(r, e, p, np, hz.value, fs, g, ng, o, eb)
        })
    }
}
