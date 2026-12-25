//! Format 1 build-time point-directory auto choices and keycols FFI entrypoints.

use super::gorder_point::*;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_FORMAT_PRESENCE, sift_r3_mcxt_current};
use crate::r3_f1_bm_ffi::keycols::{
    KeycolsRelInfoC, append_name, auto_list_body, cstr_to_str, get_opt_string, is_entity_impl,
    list_has_str, point_key_impl, set_opt, sift_col_format_minor, sift_r3_kc_heap_attno,
    sift_r3_kc_heap_rows, sift_r3_kc_leaf_name, sift_r3_kc_rel_info,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub(crate) unsafe fn auto_point_impl(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<(), SiftError> {
    if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
        < i32::from(SIFT_COL_FORMAT_PRESENCE)
    {
        return Ok(());
    }
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
        unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
    })?;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let opt = unsafe { get_opt_string(index, 3)? }.unwrap_or_default();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let ordopt = unsafe { get_opt_string(index, 2)? };
    let ordauto = ordopt.as_deref().is_some_and(|s| auto_list_body(s).1) && rel.key_cut;
    let (_, autolist) = auto_list_body(&opt);
    if !opt.is_empty() && !autolist {
        return Ok(());
    }
    let mut rows = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_rows`.
        unsafe { sift_r3_kc_heap_rows(heap, &mut rows, eb) }
    })?;
    let mut base = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_point_base_bytes`.
        unsafe { sift_r3_kc_point_base_bytes(heap, index, &mut base, eb) }
    })?;
    let mut list = String::new();
    // SAFETY: `rel.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*rel.schema).ncols as usize };
    if rows > 0.0 {
        for c in 0..ncols {
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_key_impl`.
            let Some(corr) = (unsafe { point_key_impl(heap, index, rel.schema, d)? }) else {
                continue;
            };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
            let in_ord_list = ordopt.as_deref().is_some_and(|s| list_has_str(s, name));
            if corr >= GORD_AUTO_CORR && in_ord_list {
                continue;
            }
            let ordered = corr >= 0.9;
            let inord = !ordered && !ordauto && in_ord_list;
            let s_val = if ordered {
                (POINT_AUTO_FIXED + POINT_AUTO_ORDER_ROW * rows.min(POINT_AUTO_UNIT_ROWS))
                    / POINT_AUTO_LOOKUP
            } else if inord {
                POINT_AUTO_ORDER_SPEEDUP
            } else {
                (POINT_AUTO_FIXED + POINT_AUTO_ROW * rows) / POINT_AUTO_LOOKUP
            };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
            let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
            let mut attlen = 0i16;
            let mut rbits = 0.0f64;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_int_range_bits`.
                unsafe { sift_r3_kc_int_range_bits(heap, hatt, &mut attlen, &mut rbits, eb) }
            })?;
            let dir_bytes = point_dir_bytes(rows, rbits);
            let g_val = 100.0 * dir_bytes / base;
            let b_val = s_val.max(1.0).log2() / 1.05f64.log2();
            let gc = if inord || ordered {
                let btree_tup = (((8 + usize::from(attlen.max(0) as u16) + 7) & !7) + 4) as f64;
                100.0 * dir_bytes / (base + btree_tup / POINT_AUTO_BTREE_FILL)
            } else {
                g_val
            };
            let c_val = gc / 3.0 + POINT_AUTO_BUILD_PCT / 5.0;
            let min_saved = if ordered {
                POINT_AUTO_MIN_SAVED_ORDERED
            } else {
                POINT_AUTO_MIN_SAVED
            };
            if s_val < 1.05 || (s_val - 1.0) * POINT_AUTO_LOOKUP < min_saved || b_val < c_val {
                continue;
            }
            append_name(&mut list, name);
            base += dir_bytes;
        }
    }
    // SAFETY: reads keycols option flags from `index`.
    let rk_on = unsafe { super::kc_opt_flags(index) }.rk_on;
    if rk_on {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let rk = unsafe { get_opt_string(index, 9)? }.unwrap_or_default();
        if !list_has_str(&list, &rk) {
            append_name(&mut list, &rk);
        }
    }
    if list.is_empty() {
        if !opt.is_empty() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
            unsafe { set_opt(index, c"point_tid_columns", Some("auto"))? };
        }
        return Ok(());
    }
    let v = format!("auto: {list}");
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
    unsafe { set_opt(index, c"point_tid_columns", Some(&v)) }
}

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_col_group_reason`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_group_reason(
    heap: *mut c_void,
    index: *mut c_void,
    name: *const c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`.
        let target = unsafe { cstr_to_str(name) };
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*rel.schema).ncols as usize };
        let mut result = String::from("hint");
        for c in 0..ncols {
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
            let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            if hatt == 0 || unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) } != target {
                continue;
            }
            let mut bt_oid = 0u32;
            let mut bt_name: *const c_char = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_group_btree`.
                unsafe { sift_r3_kc_group_btree(heap, index, hatt, &mut bt_oid, &mut bt_name, eb) }
            })?;
            if bt_oid != 0 {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`.
                result = format!("b-tree {}", unsafe { cstr_to_str(bt_name) });
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `is_entity_impl`.
            } else if unsafe { is_entity_impl(heap, hatt, target)? } {
                result = String::from("entity");
            }
            break;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cx = unsafe { sift_r3_mcxt_current() };
        let bytes = result.as_bytes();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        let dst: *mut u8 = unsafe { host_alloc(cx, bytes.len() + 1, 1, false) }.cast();
        // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            *dst.add(bytes.len()) = 0;
            *out = dst.cast();
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_auto_gorder`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_gorder(
    heap: *mut c_void,
    index: *mut c_void,
    layout: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_gorder_impl`.
    crate::ffi_guard!(err, { unsafe { auto_gorder_impl(heap, index, layout) } })
}

/// FFI entrypoint for `sift_col_auto_point`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_point(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_point_impl`.
    crate::ffi_guard!(err, { unsafe { auto_point_impl(heap, index) } })
}

/// FFI entrypoint for `sift_col_build_gap`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_build_gap(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        if !rel.key_cut {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = 0 };
            return Ok(());
        }
        let mut tuples = 0.0f64;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_tuples_est`.
            unsafe { sift_r3_kc_heap_tuples_est(heap, &mut tuples, eb) }
        })?;
        if tuples < 1.0 {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = 0 };
            return Ok(());
        }
        let mut row = 0.0f64;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_point_base_bytes`.
            unsafe { sift_r3_kc_point_base_bytes(heap, index, &mut row, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let pt = unsafe { get_opt_string(index, 3)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let ord = unsafe { get_opt_string(index, 2)? };
        row += point_dir_bytes(tuples, -1.0) * (list_len(pt.as_deref()) as f64)
            + 5.0 * (list_len(ord.as_deref()) as f64);
        let max_blk = f64::from(u32::MAX - 1) / 2.0;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = (tuples * row * 1.1 / (BLCKSZ as f64)).min(max_blk) as u32 };
        Ok(())
    })
}
