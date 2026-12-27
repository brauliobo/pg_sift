//! Format 1 build-time point-directory auto choices and keycols FFI entrypoints.

use super::gorder_point::*;
use crate::abi::bm::{SIFT_COL_FORMAT_PRESENCE, sift_r3_mcxt_current};
use crate::common::host_out;
use crate::keycols::{
    append_name, auto_list_body, cstr_to_str, get_opt_string, is_entity_impl, list_has_str,
    point_key_impl, set_opt, sift_col_format_minor, sift_r3_kc_heap_attno, sift_r3_kc_heap_rows,
    sift_r3_kc_leaf_name,
};
use crate::table::host_helpers::host_alloc;
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;

pub(crate) unsafe fn auto_point_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            < i32::from(SIFT_COL_FORMAT_PRESENCE)
        {
            return Ok(());
        }
        let rel = crate::leaf::pg::keycols_info(index)?;
        let opt = get_opt_string(crate::col::am::tramps::sift_col_options_point_tid_columns(
            index,
        ))
        .unwrap_or_default();
        let ordopt =
            get_opt_string(crate::col::am::tramps::sift_col_options_order_array_columns(index));
        let ordauto = ordopt.as_deref().is_some_and(|s| auto_list_body(s).1) && rel.key_cut;
        let (_, autolist) = auto_list_body(&opt);
        if !opt.is_empty() && !autolist {
            return Ok(());
        }
        let rows = crate::common::host_out(0.0f64, |out, eb| sift_r3_kc_heap_rows(heap, out, eb))?;
        let mut base = host_out(0.0f64, |output, eb| {
            sift_r3_kc_point_base_bytes(heap, index, output, eb)
        })?;
        let mut list = String::new();
        let ncols = (*rel.schema).ncols as usize;
        if rows > 0.0 {
            for c in 0..ncols {
                let d = &*(*rel.schema).cols.add(c);
                let Some(corr) = point_key_impl(heap, index, rel.schema, d)? else {
                    continue;
                };
                let name = cstr_to_str(sift_r3_kc_leaf_name(index, d.attno));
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
                let hatt = sift_r3_kc_heap_attno(index, d);
                let mut attlen = 0i16;
                let rbits = host_out(0.0f64, |output, eb| {
                    sift_r3_kc_int_range_bits(heap, hatt, &mut attlen, output, eb)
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
        let rk_on = super::kc_opt_flags(index).rk_on;
        if rk_on {
            let rk = get_opt_string(crate::col::am::tramps::sift_col_options_row_key(index))
                .unwrap_or_default();
            if !list_has_str(&list, &rk) {
                append_name(&mut list, &rk);
            }
        }
        if list.is_empty() {
            if !opt.is_empty() {
                set_opt(index, c"point_tid_columns", Some("auto"))?;
            }
            return Ok(());
        }
        let v = format!("auto: {list}");
        set_opt(index, c"point_tid_columns", Some(&v))
    }
}

/* ---------- FFI entrypoints ---------- */

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_group_reason(
    heap: *mut HostRel,
    index: *mut HostRel,
    name: *const c_char,
    out: *mut *const c_char,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let target = cstr_to_str(name);
            let rel = crate::leaf::pg::keycols_info(index)?;
            let ncols = (*rel.schema).ncols as usize;
            let mut result = String::from("hint");
            for c in 0..ncols {
                let d = &*(*rel.schema).cols.add(c);
                let hatt = sift_r3_kc_heap_attno(index, d);
                if hatt == 0 || cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) != target {
                    continue;
                }
                let mut bt_oid = 0u32;
                let bt_name: *const c_char = host_out(ptr::null(), |output, err| {
                    sift_r3_kc_group_btree(heap, index, hatt, &mut bt_oid, output, err)
                })?;
                if bt_oid != 0 {
                    result = format!("b-tree {}", cstr_to_str(bt_name));
                } else if is_entity_impl(heap, hatt, target)? {
                    result = String::from("entity");
                }
                break;
            }
            let cx = sift_r3_mcxt_current();
            let bytes = result.as_bytes();
            let dst: *mut u8 = host_alloc(cx, bytes.len() + 1, 1, false).cast();

            sift_pg_base::guard::write_cstr(dst, bytes.as_ref());
            *out = dst.cast();

            Ok(())
        }
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_auto_gorder(
    heap: *mut HostRel,
    index: *mut HostRel,
    layout: bool,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_gorder_impl`.
    unsafe { auto_gorder_impl(heap, index, layout) }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_auto_point(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_point_impl`.
    unsafe { auto_point_impl(heap, index) }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_build_gap(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rel = crate::leaf::pg::keycols_info(index)?;
        if !rel.key_cut {
            *out = 0;
            return Ok(());
        }
        let tuples = sift_r3_kc_heap_tuples_est(heap)?;
        if tuples < 1.0 {
            *out = 0;
            return Ok(());
        }
        let mut row = host_out(0.0f64, |output, eb| {
            sift_r3_kc_point_base_bytes(heap, index, output, eb)
        })?;
        let pt = get_opt_string(crate::col::am::tramps::sift_col_options_point_tid_columns(
            index,
        ));
        let ord =
            get_opt_string(crate::col::am::tramps::sift_col_options_order_array_columns(index));
        row += point_dir_bytes(tuples, -1.0) * (list_len(pt.as_deref()) as f64)
            + 5.0 * (list_len(ord.as_deref()) as f64);
        let max_blk = f64::from(u32::MAX - 1) / 2.0;
        *out = (tuples * row * 1.1 / (BLCKSZ as f64)).min(max_blk) as u32;
        Ok(())
    }
}
