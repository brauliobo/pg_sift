//! Direct C-ABI entrypoints replacing `src/col/f2/f2d_pg_trampolines.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_part::granule_state::{GranuleColDigest, GranuleState};
use sift_f2_part::tid::TidHashHdr;

use crate::f2d_storage_ffi::abi::{
    CColDef, CColPred, CColPromo, CDictEnc, CDictPredCache, CExtent, CGranuleDesc, CPackItem,
    CPackedSlot, CPartBuf, CPartDesc, CPendDelRec, CRangeZone, CSecDirEntry, CSecInput,
    CVariantExcSummary, CVisStats,
};
use crate::f2d_storage_ffi::part_agg_totals_ffi::sift_rs_part_agg_totals_join;
use crate::f2d_storage_ffi::part_granule_state_ffi::{
    sift_rs_granule_state_ensure_compat, sift_rs_granule_state_read,
    sift_rs_granule_state_serialize_cols,
};
use crate::f2d_storage_ffi::part_packed_ffi::{
    sift_rs_pack_item, sift_rs_pack_read, sift_rs_pack_write,
};
use crate::f2d_storage_ffi::part_pin_scan_ffi::{
    sift_rs_f2_exc_blocks_part_pred, sift_rs_f2_exc_has_wide_blob, sift_rs_f2_pin_daymask,
    sift_rs_f2_pin_dyn, sift_rs_f2_pin_exc, sift_rs_f2_pin_point, sift_rs_f2_pin_range_zone,
    sift_rs_f2_pin_zones, sift_rs_f2_scan_pin,
};
use crate::f2d_storage_ffi::part_preferred_ffi::{
    sift_rs_part_prefer_extents, sift_rs_part_release_preferred,
};
use crate::f2d_storage_ffi::part_sec_comp_ffi::{
    CSecBlockDir, sift_rs_part_blocked_decompress_all, sift_rs_part_blocked_dir_open,
    sift_rs_part_blocked_read_slice, sift_rs_part_check_blocked_section,
    sift_rs_part_compress_sections, sift_rs_part_decoded_size, sift_rs_part_decompress_prefix,
    sift_rs_part_decompress_section, sift_rs_part_prepare_sections, sift_rs_part_publish_caps,
};
use crate::f2d_storage_ffi::part_vis_ffi::{
    sift_rs_part_count_visible, sift_rs_part_inserts_visible, sift_rs_part_try_seal,
};
use crate::f2d_storage_ffi::skip_build_ffi::sift_rs_skip_build;
use crate::f2d_storage_ffi::skip_probe_ffi::{
    CSkipQuery, CSkipReader, sift_rs_skip_check, sift_rs_skip_open, sift_rs_skip_probe_kind,
    sift_rs_skip_query,
};
use crate::f2d_storage_ffi::tid_ffi::{
    CTidHashHit, CTidHashMatchFn, CTidHashProbe, sift_rs_f2_tid_dir_granules,
    sift_rs_tid_hash_check, sift_rs_tid_hash_find, sift_rs_tid_hash_probe,
    sift_rs_tid_hash_read_header,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

const SIFT_SKIP_MAY_MATCH: c_int = 1;

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_agg_totals_join`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_join(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    total_ng: u32,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_part_agg_totals_join(rel, src, n, total_ng, len_out, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_granule_state_serialize_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_serialize_cols(
    entries: *const GranuleState,
    count: u32,
    cols: *const GranuleColDigest,
    col_count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_granule_state_serialize_cols(
                entries, count, cols, col_count, hdr_flags, len_out, out, eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_granule_state_serialize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_serialize(
    entries: *const GranuleState,
    count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: forwards to `sift_granule_state_serialize_cols` with empty cols.
    unsafe { sift_granule_state_serialize_cols(entries, count, ptr::null(), 0, hdr_flags, len_out) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_granule_state_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_read(
    rel: *mut c_void,
    part: *const c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_granule_state_read(rel, part, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_granule_state_ensure_compat`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_state_ensure_compat(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_rs_granule_state_ensure_compat(rel, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_pack_item`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pack_item(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> CPackItem {
    // SAFETY: `CPackItem` is POD C struct; `pg_rs_call_out` handles PG errors safely.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |out, eb| {
            sift_rs_pack_item(rel, d, part_id, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_pack_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pack_read(
    rel: *mut c_void,
    slot: *const CPackedSlot,
    bytes: *const c_char,
    len: *mut u32,
) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_pack_read(slot, bytes, len, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_pack_write`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pack_write(
    rel: *mut c_void,
    items: *const CPackItem,
    n: c_int,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, INVALID_BLOCK_NUMBER, |out, eb| {
            sift_rs_pack_write(rel, items, n, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_prefer_extents`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_prefer_extents(rel: *mut c_void, ext: *const CExtent, n: c_int) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_rs_part_prefer_extents(rel, ext, n, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_release_preferred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_release_preferred(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_rs_part_release_preferred(rel, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_inserts_visible`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_inserts_visible(
    rel: *mut c_void,
    part: *const c_void,
    snap: *const c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_rs_part_inserts_visible(rel, part, snap, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_try_seal`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_try_seal(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    hc: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_rs_part_try_seal(rel, part_id, d, hc, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_count_visible`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_count_visible(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
    pend: *const CPendDelRec,
    npend: c_int,
    snap: *const c_void,
    st: *mut CVisStats,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u64, |out, eb| {
            sift_rs_part_count_visible(rel, d, part_id, pend, npend, snap, st, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_pin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_pin(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_f2_scan_pin(rel, d, part_id, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_exc_blocks_part_pred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_exc_blocks_part_pred(
    rel: *mut c_void,
    part: *const c_void,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    col: c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_rs_f2_exc_blocks_part_pred(rel, part, def, pred, ex, nex, col, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_exc_has_wide_blob`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_exc_has_wide_blob(rel: *mut c_void, part: *const c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_rs_f2_exc_has_wide_blob(rel, part, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_exc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_exc(
    rel: *mut c_void,
    pin: *mut c_void,
    nexc: *mut c_int,
) -> *const CVariantExcSummary {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            sift_rs_f2_pin_exc(rel, pin, nexc, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_zones`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_zones(
    rel: *mut c_void,
    pin: *mut c_void,
    leaf: c_int,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            sift_rs_f2_pin_zones(rel, pin, leaf, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_point`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_point(rel: *mut c_void, pin: *mut c_void) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            sift_rs_f2_pin_point(rel, pin, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_range_zone`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_range_zone(
    rel: *mut c_void,
    pin: *mut c_void,
    g: u32,
    col: c_int,
    type_oid: u32,
) -> *const CRangeZone {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            sift_rs_f2_pin_range_zone(rel, pin, g, col, type_oid, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_dyn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_dyn(rel: *mut c_void, pin: *mut c_void) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            sift_rs_f2_pin_dyn(rel, pin, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_daymask`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_daymask(rel: *mut c_void, pin: *mut c_void) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            sift_rs_f2_pin_daymask(rel, pin, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_compress_sections`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_compress_sections(
    secs: *mut CSecInput,
    nsec: c_int,
    allow_blocked: bool,
) -> *mut HostMemCtx {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_part_compress_sections(secs, nsec, allow_blocked, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_blocked_dir_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_blocked_dir_open(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    cx: *mut HostMemCtx,
) -> *mut CSecBlockDir {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_part_blocked_dir_open(rel, part, sec, cx, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_blocked_read_slice`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_blocked_read_slice(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    dir: *mut CSecBlockDir,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_part_blocked_read_slice(rel, part, sec, dir, off, len, dst, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_blocked_decompress_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_blocked_decompress_all(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    dir: *mut CSecBlockDir,
    cx: *mut HostMemCtx,
    len: *mut u64,
) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_part_blocked_decompress_all(rel, part, sec, dir, cx, len, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_check_blocked_section`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_check_blocked_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_part_check_blocked_section(rel, part, sec, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_decoded_size`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_decoded_size(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u64, |out, eb| {
            sift_rs_part_decoded_size(rel, part, sec, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_decompress_section`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_decompress_section(
    rel: *mut c_void,
    _part: *const c_void,
    sec: *const CSecDirEntry,
    stored: *const c_char,
    cx: *mut HostMemCtx,
    len: *mut u64,
) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_part_decompress_section(sec, stored, cx, len, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_decompress_prefix`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_decompress_prefix(
    rel: *mut c_void,
    _part: *const c_void,
    sec: *const CSecDirEntry,
    stored: *const c_char,
    dst: *mut c_void,
    len: u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_part_decompress_prefix(sec, stored, dst, len, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_prepare_sections`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_prepare_sections(
    secs: *mut CSecInput,
    nsec: c_int,
    hdr_ver: u16,
    fmt21_flags: *mut u32,
    req_compat_out: *mut u64,
) -> *mut HostMemCtx {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_part_prepare_sections(secs, nsec, hdr_ver, fmt21_flags, req_compat_out, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_publish_caps`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_publish_caps(
    rel: *mut c_void,
    hdr_ver: u16,
    fmt21_flags: u32,
    req_compat: u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_part_publish_caps(rel, hdr_ver, fmt21_flags, req_compat, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tid_hash_read_header`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_read_header(
    rel: *mut c_void,
    part: *const c_void,
    se: *const CSecDirEntry,
    nrows: u64,
) -> TidHashHdr {
    // SAFETY: `TidHashHdr` is POD C struct; `pg_rs_call_out` handles PG errors safely.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |out, eb| {
            sift_rs_tid_hash_read_header(rel, part, se, nrows, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tid_hash_check`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_check(rel: *mut c_void, part: *const c_void, nrows: u64) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_rs_tid_hash_check(rel, part, nrows, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tid_hash_find`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_find(
    rel: *mut c_void,
    part: *const c_void,
    nrows: u64,
    tid: u64,
    cached: *mut TidHashHdr,
    hits: *mut *mut CTidHashHit,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0, |out, eb| {
            sift_rs_tid_hash_find(rel, part, nrows, tid, cached, hits, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tid_hash_probe`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_probe(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    nrows: u64,
    tid: u64,
    probe: *mut CTidHashProbe,
    match_fn: CTidHashMatchFn,
    arg: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_tid_hash_probe(rel, part, dir, nrows, tid, probe, match_fn, arg, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_tid_dir_granules`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tid_dir_granules(
    rel: *mut c_void,
    pin: *mut c_void,
    tid: u64,
    make: bool,
    gids: *mut *mut u32,
    n: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_rs_f2_tid_dir_granules(rel, pin, tid, make, gids, n, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_skip_build`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_build(
    rows: *const c_void,
    gstart: *const c_int,
    ng: c_int,
    dicts: *const *const CDictEnc,
    promos: *const CColPromo,
    aux: *const c_void,
    out_buf: *mut CPartBuf,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_skip_build(rows, gstart, ng, dicts, promos, aux, out_buf, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_skip_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_open(rel: *mut c_void, part: *const c_void) -> *mut CSkipReader {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_skip_open(rel, part, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_skip_check`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_check(rel: *mut c_void, part: *const c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_rs_skip_check(rel, part, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_skip_query`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_query(
    r: *const CSkipReader,
    def: *const c_void,
    p: *const CColPred,
    dict: *const CDictPredCache,
    ps: *mut c_void,
) -> *mut CSkipQuery {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_skip_query(r, def, p, dict, ps, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_skip_probe_kind`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_probe_kind(
    rel: *mut c_void,
    part: *const c_void,
    r: *mut CSkipReader,
    q: *const CSkipQuery,
    g: u32,
    no_nulls: bool,
    kind_out: *mut c_int,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, SIFT_SKIP_MAY_MATCH, |out, eb| {
            sift_rs_skip_probe_kind(rel, part, r, q, g, no_nulls, kind_out, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_skip_probe`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_probe(
    rel: *mut c_void,
    part: *const c_void,
    r: *mut CSkipReader,
    q: *const CSkipQuery,
    g: u32,
    no_nulls: bool,
) -> c_int {
    // SAFETY: forwards to `sift_skip_probe_kind` with null `kind_out`.
    unsafe { sift_skip_probe_kind(rel, part, r, q, g, no_nulls, ptr::null_mut()) }
}
