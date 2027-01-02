use crate::leaf::pg::{sift_f2as_pg_col_def_datum_ok, sift_f2as_pg_max_scale, sift_f2as_pg_store_from_oid};
use core::ffi::{c_int, c_void};
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::pg::{BPCHAROID, BYTEAOID, NUMERICOID, TEXTOID, UUIDOID, VARCHAROID};
use sift_f2_agg::scan::{attr_num64_scale, store_attr_leaves};
use sift_pg_base::abi::consts_shared::SIFT_F2_HOST_INDEX;
use sift_pg_base::sys::pg_layout;
use sift_pg_table::types::{CColDef, CSiftF2Store};
#[repr(C)]
pub(crate) struct AttributePrefix {
    relation: u32,
    name: [u8; 64],
    pub typid: u32,
    pub len: i16,
}
pub unsafe extern "C" fn sift_f2_attr_num64(att: *const c_void, scale: &mut u8) -> bool {
    unsafe {
        let typid: u32 = (*att.cast::<AttributePrefix>()).typid;
        let typmod: i32 = att.byte_add(pg_layout().att_typmod).cast::<i32>().read();
        let max_scale = sift_f2as_pg_max_scale();
        if let Some(s) = attr_num64_scale(typid == NUMERICOID, typmod, max_scale) {
            *scale = s;
            true
        } else {
            false
        }
    }
}
use crate::preagg::core::views::StoreView;
pub unsafe extern "C" fn sift_f2_store_attr_leaves(s: *const c_void, att: c_int) -> c_int {
    unsafe { attribute(StoreView::new(&*s.cast::<CSiftF2Store>()), att).map_or(0, |a| a.count) }
}

struct StoreAttributeLeaves<'a> {
    first: c_int,
    count: c_int,
    store: StoreView<'a>,
}

fn attribute(store: StoreView<'_>, att: c_int) -> Option<StoreAttributeLeaves<'_>> {
    if att < 1 || att > store.natts || store.att_first.is_null() {
        return None;
    }
    unsafe {
        let first = sift_pg_base::guard::opt_slice(store.att_first, att as usize + 1)[att as usize];
        let leaves = sift_pg_base::guard::opt_slice(store.leaf_attno, store.ncols.max(0) as usize);
        let count = store_attr_leaves(first, leaves, att as i16) as c_int;
        if count == 0 {
            return None;
        }
        Some(StoreAttributeLeaves { first, count, store })
    }
}
pub unsafe fn sift_f2_attr_lossless_str(store: *const c_void, att: *const c_void) -> bool {
    unsafe {
        let headerless: bool = (*store.cast::<CSiftF2Store>()).headerless;
        if !headerless {
            return false;
        }
        let typid: u32 = (*att.cast::<AttributePrefix>()).typid;
        let typmod: i32 = att.byte_add(pg_layout().att_typmod).cast::<i32>().read();
        let bare = matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID);
        typid == UUIDOID || (bare && (typid != BPCHAROID || typmod >= 0))
    }
}

impl StoreAttributeLeaves<'_> {
    fn column(&self) -> &CColDef {
        unsafe { &(*self.store.schema).cols()[self.first as usize] }
    }

    fn scalar(&self) -> bool {
        let d = self.column();
        self.count == 1
            && d.lane == 0
            && d.kind == SIFT_COLK_SCALAR
            && d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED) == 0
            && (d.path.is_null() || unsafe { *d.path == 0 })
    }
}

pub(crate) fn sift_r3_rs_ops_leaf_holds(
    relid: u32,
    is_table: bool,
    att: c_int,
    cls: c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut trusted = true;
        let st = crate::common::call_eb(|eb| sift_f2as_pg_store_from_oid(relid, is_table, false, &mut trusted, eb))?;
        if st.is_null() {
            return Ok(false);
        }
        let st = &*st.cast::<CSiftF2Store>();
        let Some(attr) = attribute(StoreView::new(st), att) else { return Ok(false) };
        let index = (*st.host).host_kind as u32 == SIFT_F2_HOST_INDEX as u32;
        let cls = cls as u32;
        if cls == SAGG_C_DATUM {
            return Ok(!index || sift_f2as_pg_col_def_datum_ok(attr.column(), attr.count));
        }
        let d = attr.column();
        if !index && cls == SAGG_C_TEXT {
            return Ok(d.flags & SIFT_COLD_LOSSY == 0);
        }
        Ok(attr.scalar()
            && match cls {
                SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => d.store == SIFT_COLS_INT,
                SAGG_C_F64 => d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8,
                SAGG_C_TEXT => d.store == SIFT_COLS_STR,
                _ => false,
            })
    }
}

pub(crate) fn sift_r3_rs_ops_sorted_by(
    relid: u32,
    is_table: bool,
    atts: &[c_int],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut trusted = true;
        let st = crate::common::call_eb(|eb| sift_f2as_pg_store_from_oid(relid, is_table, is_table, &mut trusted, eb))?;
        if st.is_null() {
            return Ok(false);
        }
        let st = &*st.cast::<CSiftF2Store>();
        if atts.len() > st.nkey.max(0) as usize || !trusted {
            return Ok(false);
        }
        Ok(atts.iter().enumerate().all(|(i, &att)| {
            attribute(StoreView::new(st), att).is_some_and(|a| {
                a.scalar() && a.first == c_int::from(st.key_cols[i] as i16) && st.spec.sort_flags[i] == 0
            })
        }))
    }
}
