//! C-ABI FFI cutover for `src/col/f2/scan/chunk_filter.c` (`col/f2/scan/int.h`):
//! - `sift_f2_cfilt_apply_res`
//! - `sift_f2_colview_decoded_bytes`
//! - `sift_f2_scan_decode_pred_views`
//! - `sift_f2_scan_decode_payload_views`
//!
//! (`sift_f2_granule_filter_ops` and `sift_f2_filter_chunks` stay in thin C glue in `f2e_soa_hooks.c`.)

pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_decode_keyp, sift_f2e_pg_decode_payloads, sift_f2e_pg_decode_view,
    sift_f2e_pg_f2scan_decode_view,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::slice;

use crate::source::pred::CColView;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_SHAPE};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred};
use sift_pg_table::col::api::SiftColSchema;

use sift_pg_f2_storage::storage::abi::consts::SIFT_CFILT_WORDS;

// SiftCfiltResult (`src/col/granule/filter.h`)

use sift_pg_f2_storage::consts::SIFT_CFILT_ALL_FALSE;

use sift_pg_f2_storage::consts::SIFT_CFILT_BITS;

use sift_pg_f2_storage::consts::SIFT_CFILT_UNSUPPORTED;

/// Extracted view of `F2Scan` decode fields.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2ScanDecodeView {
    pub preds: *const SiftColPred,
    pub npreds: c_int,
    pub has_sink: bool,
    pub nret: c_int,
    pub ret_leaf: *const c_int,
    pub sink_leaves: *const c_int,
    pub nsink_leaves: c_int,
    pub sink_dict: *const bool,
    pub bytes_decoded: *mut u64,
}

/// Applies compressed chunk-filter result `res` to active bitmap `active`
/// (`sift_f2_cfilt_apply_res`).
///
/// # Safety
/// `active`, `nactive`, and `decided` must be valid; `mask` and `recheck` must cover `nrows` bits
/// when `res == SIFT_CFILT_BITS`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_cfilt_apply_res(
    res: u32,
    mask: *mut u64,
    recheck: *const u64,
    has_recheck: bool,
    nrows: u32,
    active: *mut u64,
    nactive: *mut u32,
    decided: *mut bool,
) -> bool {
    if res == SIFT_CFILT_UNSUPPORTED as u32 {
        return false;
    }
    if res == SIFT_CFILT_ALL_FALSE as u32 {
        // SAFETY: `active` holds `SIFT_CFILT_WORDS` writable `u64` words.
        unsafe {
            core::ptr::write_bytes(active, 0, SIFT_CFILT_WORDS);
            *nactive = 0;
            *decided = true;
        }
        return true;
    }
    if res == SIFT_CFILT_BITS as u32 {
        let nw = (nrows as usize).div_ceil(64);
        // SAFETY: `active` and `mask` cover `nw` words.
        let act_sl = unsafe { slice::from_raw_parts_mut(active, nw) };
        // SAFETY: `mask` covers `nw` words.
        let msk_sl = unsafe { slice::from_raw_parts_mut(mask, nw) };
        let mut count = 0u32;
        if has_recheck && !recheck.is_null() {
            // SAFETY: `recheck` covers `nw` words.
            let rc_sl = unsafe { slice::from_raw_parts(recheck, nw) };
            let mut any_rc = 0u64;
            for w in 0..nw {
                msk_sl[w] |= rc_sl[w];
                act_sl[w] &= msk_sl[w];
                if w + 1 == nw && (nrows & 63) != 0 {
                    act_sl[w] &= (1u64 << (nrows & 63)) - 1;
                }
                count += act_sl[w].count_ones();
                any_rc |= act_sl[w] & rc_sl[w];
            }
            // SAFETY: output pointers are valid.
            unsafe {
                *nactive = count;
                *decided = count == 0 || any_rc == 0;
            }
        } else {
            for w in 0..nw {
                act_sl[w] &= msk_sl[w];
                if w + 1 == nw && (nrows & 63) != 0 {
                    act_sl[w] &= (1u64 << (nrows & 63)) - 1;
                }
                count += act_sl[w].count_ones();
            }
            // SAFETY: output pointers are valid.
            unsafe {
                *nactive = count;
                *decided = true;
            }
        }
        return true;
    }
    // SAFETY: `decided` is valid.
    unsafe { *decided = true };
    true
}

/// Computes decoded byte count of `cv` for `rows[0..nrows]` (or all `n` rows)
/// (`sift_f2_colview_decoded_bytes`).
///
/// # Safety
/// `cv` must be valid; when `rows` is non-null it holds `nrows` row indices `< n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_colview_decoded_bytes(
    cv: *const CColView,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
) -> u64 {
    if cv.is_null() {
        return 0;
    }
    // SAFETY: `cv` is non-null.
    let cvr = unsafe { &*cv };
    let cnt = if rows.is_null() {
        n.max(0) as u64
    } else {
        nrows.max(0) as u64
    };
    let mut bytes = cnt;
    if cvr.kind == SIFT_CELL_INT {
        bytes += cnt * (size_of::<i64>() as u64);
    } else if cvr.kind == SIFT_CELL_F8 {
        bytes += cnt * (size_of::<f64>() as u64);
    } else if !cvr.dcode.is_null() {
        bytes += cnt * (size_of::<u32>() as u64);
    } else if !cvr.slen.is_null() {
        bytes += cnt * (size_of::<u32>() as u64);
        if !rows.is_null() {
            // SAFETY: `rows` holds `nrows` indices within `cvr.slen`.
            let rs = unsafe { slice::from_raw_parts(rows, nrows.max(0) as usize) };
            for &r in rs {
                // SAFETY: `r < n` within `cvr.slen`.
                bytes += u64::from(unsafe { *cvr.slen.add(usize::from(r)) });
            }
        } else {
            // SAFETY: `cvr.slen` holds `n` entries.
            let sl = unsafe { slice::from_raw_parts(cvr.slen, n.max(0) as usize) };
            for &l in sl {
                bytes += u64::from(l);
            }
        }
    }
    bytes
}

/// Decodes predicate column views for undecided predicates (`sift_f2_scan_decode_pred_views`).
///
/// # Safety
/// All pointers must match `sift_f2_scan_decode_pred_views`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scan_decode_pred_views(
    s: *const c_void,
    schema: *const SiftColSchema,
    v: *const c_void,
    decided: *const bool,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut CColView,
) {
    if s.is_null() || schema.is_null() || views.is_null() {
        return;
    }
    // SAFETY: non-throwing accessor.
    let dv = unsafe { load_decode_view(s) };
    // SAFETY: `schema` is valid.
    let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();

    for k in 0..dv.npreds.max(0) as usize {
        // SAFETY: `k < dv.npreds`.
        if !decided.is_null() && unsafe { *decided.add(k) } {
            continue;
        }
        // SAFETY: `k < dv.npreds`.
        let p = unsafe { &*dv.preds.add(k) };
        let col = p.col as usize;
        if p.op == SIFT_COLOP_KEY_EXISTS {
            // SAFETY: `col` indexes `views`.
            let vc = unsafe { &mut *views.add(col) };
            if vc.keyp.is_null() {
                // SAFETY: PG_TRY-guarded C hook decodes key presence flags.
                vc.keyp = unsafe {
                    sift_f2e_pg_decode_keyp(v, p.col, n, SiftErrBuf::uninit_header().as_mut_ptr())
                };
                if !dv.bytes_decoded.is_null() {
                    // SAFETY: updates counter.
                    unsafe { *dv.bytes_decoded += n.max(0) as u64 };
                }
            }
            continue;
        }
        let nleaves = if p.op == SIFT_COLOP_SHAPE {
            // SAFETY: `col` indexes `cols`.
            usize::from(unsafe { (*cols.add(col)).lanes })
        } else {
            1
        };
        for c in col..(col + nleaves) {
            // SAFETY: `c` indexes `views`.
            let vc = unsafe { views.add(c) };
            // SAFETY: `vc` is valid.
            if unsafe { (*vc).isnull }.is_null() {
                // SAFETY: decodes column view `c` and updates decoded-bytes counter.
                unsafe {
                    decode_view_and_count(
                        cols.add(c),
                        v,
                        c as c_int,
                        n,
                        false,
                        rows,
                        nrows,
                        vc,
                        dv.bytes_decoded,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn decode_view_and_count(
    def: *const SiftColDef,
    v: *const c_void,
    leaf: c_int,
    n: c_int,
    as_dict: bool,
    rows: *const u16,
    nrows: c_int,
    vc: *mut CColView,
    bytes_decoded: *mut u64,
) {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: SIFT_HOST_TRY-guarded C hook decodes column view.
    unsafe { sift_f2e_pg_decode_view(def, v, leaf, n, as_dict, rows, nrows, vc, eb.as_mut_ptr()) };
    if !bytes_decoded.is_null() {
        // SAFETY: computes decoded bytes and updates counter.
        let b = unsafe { sift_f2_colview_decoded_bytes(vc, n, rows, nrows) };
        // SAFETY: `bytes_decoded` is valid.
        unsafe { *bytes_decoded += b };
    }
}

unsafe fn load_decode_view(s: *const c_void) -> CF2ScanDecodeView {
    let mut dv = CF2ScanDecodeView {
        preds: core::ptr::null(),
        npreds: 0,
        has_sink: false,
        nret: 0,
        ret_leaf: core::ptr::null(),
        sink_leaves: core::ptr::null(),
        nsink_leaves: 0,
        sink_dict: core::ptr::null(),
        bytes_decoded: core::ptr::null_mut(),
    };
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_f2scan_decode_view(s, &mut dv) };
    dv
}

/// Decodes return / sink payload column views (`sift_f2_scan_decode_payload_views`).
///
/// # Safety
/// All pointers must match `sift_f2_scan_decode_payload_views`.
pub unsafe extern "C" fn sift_f2_scan_decode_payload_views(
    s: *const c_void,
    schema: *const SiftColSchema,
    v: *const c_void,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut CColView,
) {
    if s.is_null() || schema.is_null() || views.is_null() {
        return;
    }
    // SAFETY: non-throwing accessor.
    let dv = unsafe { load_decode_view(s) };
    // SAFETY: `schema` is valid.
    let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();

    if !dv.has_sink && !dv.ret_leaf.is_null() {
        for j in 0..dv.nret.max(0) as usize {
            // SAFETY: `j < dv.nret`.
            let leaf = unsafe { *dv.ret_leaf.add(j) };
            let lu = leaf as usize;
            // SAFETY: `lu` indexes `views`.
            let vl = unsafe { views.add(lu) };
            // SAFETY: `vl` is valid.
            if unsafe { (*vl).isnull }.is_null() {
                // SAFETY: decodes return column view and updates counter.
                unsafe {
                    decode_view_and_count(
                        cols.add(lu),
                        v,
                        leaf,
                        n,
                        false,
                        rows,
                        nrows,
                        vl,
                        dv.bytes_decoded,
                    );
                }
            }
        }
    }

    if !dv.sink_leaves.is_null() {
        for j in 0..dv.nsink_leaves.max(0) as usize {
            // SAFETY: `j < dv.nsink_leaves`.
            let leaf = unsafe { *dv.sink_leaves.add(j) };
            let lu = leaf as usize;
            // SAFETY: `lu` indexes `views`.
            let vl = unsafe { views.add(lu) };
            // SAFETY: `vl` is valid.
            if unsafe { (*vl).isnull }.is_null() {
                let as_dict = if dv.sink_dict.is_null() {
                    false
                } else {
                    // SAFETY: `j < dv.nsink_leaves`.
                    unsafe { *dv.sink_dict.add(j) }
                };
                // SAFETY: decodes sink column view and updates counter.
                unsafe {
                    decode_view_and_count(
                        cols.add(lu),
                        v,
                        leaf,
                        n,
                        as_dict,
                        rows,
                        nrows,
                        vl,
                        dv.bytes_decoded,
                    );
                }
            }
            // SAFETY: `lu` indexes `cols`.
            let path = unsafe { (*cols.add(lu)).path };
            let has_path = if path.is_null() {
                false
            } else {
                // SAFETY: `path` is NUL-terminated.
                unsafe { *path != 0 }
            };
            // SAFETY: `vl` is valid.
            if has_path && unsafe { (*vl).xpay }.is_null() {
                // SAFETY: PG_TRY-guarded C hook decodes exception payloads.
                unsafe {
                    sift_f2e_pg_decode_payloads(
                        v,
                        leaf,
                        vl,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    )
                };
            }
        }
    }
}
