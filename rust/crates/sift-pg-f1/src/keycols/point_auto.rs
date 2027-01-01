use super::gorder_point::*;
use crate::abi::bm::SIFT_COL_FORMAT_PRESENCE;
use crate::keycols::{
    append_name, auto_list_body, is_entity_impl, list_has_str, point_key_impl, set_opt, sift_col_format_minor,
    sift_r3_kc_heap_attno, sift_r3_kc_heap_rows, sift_r3_kc_leaf_name,
};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::guard::opt_cstr;
pub fn auto_point_impl(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE) {
            return Ok(());
        }
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        let opt = cstr_or_empty(crate::col::am::tramps::sift_col_options_point_tid_columns(index.as_ptr())).to_owned();
        let ordopt = opt_cstr(crate::col::am::tramps::sift_col_options_order_array_columns(index.as_ptr()));
        let ordauto = ordopt.is_some_and(|s| auto_list_body(s).1) && rel.key_cut;
        let (_, autolist) = auto_list_body(&opt);
        if !opt.is_empty() && !autolist {
            return Ok(());
        }
        let rows = sift_r3_kc_heap_rows(heap)?;
        let mut base = sift_r3_kc_point_base_bytes(heap, index)?;
        let (mut list, ncols) = (String::new(), key_schema.ncols());
        if rows > 0.0 {
            for c in 0..ncols {
                let d = &key_schema.cols()[c];
                let Some(corr) = point_key_impl(heap, index, key_schema, d)? else {
                    continue;
                };
                let name = sift_r3_kc_leaf_name(index, d.attno);
                let in_ord_list = ordopt.is_some_and(|s| list_has_str(s, name));
                if corr >= GORD_AUTO_CORR && in_ord_list {
                    continue;
                }
                let ordered = corr >= 0.9;
                let inord = !ordered && !ordauto && in_ord_list;
                let s_val = if ordered {
                    (POINT_AUTO_FIXED + POINT_AUTO_ORDER_ROW * rows.min(POINT_AUTO_UNIT_ROWS)) / POINT_AUTO_LOOKUP
                } else if inord {
                    POINT_AUTO_ORDER_SPEEDUP
                } else {
                    (POINT_AUTO_FIXED + POINT_AUTO_ROW * rows) / POINT_AUTO_LOOKUP
                };
                let hatt = sift_r3_kc_heap_attno(index, d);
                let (attlen, rbits) = sift_r3_kc_int_range_bits(heap, hatt)?;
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
                let min_saved = if ordered { POINT_AUTO_MIN_SAVED_ORDERED } else { POINT_AUTO_MIN_SAVED };
                if s_val < 1.05 || (s_val - 1.0) * POINT_AUTO_LOOKUP < min_saved || b_val < c_val {
                    continue;
                }
                append_name(&mut list, name);
                base += dir_bytes;
            }
        }
        let rk_on = super::kc_opt_flags(index).rk_on;
        if rk_on {
            let rk = cstr_or_empty(crate::col::am::tramps::sift_col_options_row_key(index.as_ptr())).to_owned();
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
pub fn sift_rs_col_group_reason(heap: &HostRel, index: &HostRel, target: &str) -> Result<String, SiftError> {
    unsafe {
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        let ncols = key_schema.ncols();
        let mut result = String::from("hint");
        for c in 0..ncols {
            let d = &key_schema.cols()[c];
            let hatt = sift_r3_kc_heap_attno(index, d);
            if hatt == 0 || sift_r3_kc_leaf_name(index, d.attno) != target {
                continue;
            }
            if let Some(name) = sift_r3_kc_group_btree(heap, index, hatt)? {
                result = format!("b-tree {name}");
            } else if is_entity_impl(heap, hatt, target)? {
                result = String::from("entity");
            }
            break;
        }
        Ok(result)
    }
}
pub use self::auto_point_impl as sift_rs_col_auto_point;
pub(crate) use super::gorder_point::auto_gorder_impl as sift_rs_col_auto_gorder;
pub fn sift_rs_col_build_gap(heap: &HostRel, index: &HostRel) -> Result<u32, SiftError> {
    unsafe {
        let rel = crate::keycols::key_columns(index)?;
        if !rel.key_cut {
            return Ok(0);
        }
        let tuples = sift_r3_kc_heap_tuples_est(heap)?;
        if tuples < 1.0 {
            return Ok(0);
        }
        let mut row = sift_r3_kc_point_base_bytes(heap, index)?;
        let pt = opt_cstr(crate::col::am::tramps::sift_col_options_point_tid_columns(index.as_ptr()));
        let ord = opt_cstr(crate::col::am::tramps::sift_col_options_order_array_columns(index.as_ptr()));
        row += point_dir_bytes(tuples, -1.0) * (list_len(pt) as f64) + 5.0 * (list_len(ord) as f64);
        let max_blk = f64::from(u32::MAX - 1) / 2.0;
        Ok((tuples * row * 1.1 / (BLCKSZ as f64)).min(max_blk) as u32)
    }
}
