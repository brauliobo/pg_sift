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
pub unsafe extern "C" fn sift_f2_attr_num64(att: *const c_void, scale: *mut u8) -> bool {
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
pub unsafe extern "C" fn sift_f2_store_attr_leaves(s: *const c_void, att: c_int) -> c_int {
    unsafe { attr_leaves(&*s.cast::<CSiftF2Store>(), att) }
}
unsafe fn attr_leaves(store: &CSiftF2Store, att: c_int) -> c_int {
    if att < 1 || att > store.natts || store.att_first.is_null() {
        return 0;
    }
    unsafe {
        let first = *store.att_first.add(att as usize);
        let leaves = sift_pg_base::guard::opt_slice(store.leaf_attno, store.ncols.max(0) as usize);
        store_attr_leaves(first, leaves, att as i16) as c_int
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
#[inline]
unsafe fn first_column(store: &CSiftF2Store, att: c_int) -> &CColDef {
    unsafe {
        let leaf = *store.att_first.add(att as usize);
        &*(*store.schema).cols_ptr().add(leaf as usize)
    }
}
#[inline]
unsafe fn scalar_leaf(st: &CSiftF2Store, att: c_int) -> Option<&CColDef> {
    unsafe {
        let natts: c_int = st.natts;
        if att < 1 || att > natts || attr_leaves(st, att) != 1 {
            return None;
        }
        let d = first_column(st, att);
        if d.lane != 0
            || d.kind != SIFT_COLK_SCALAR
            || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0
            || (!d.path.is_null() && *d.path != 0)
        {
            None
        } else {
            Some(d)
        }
    }
}
#[inline]
unsafe fn datum_leaf(st: &CSiftF2Store, att: c_int) -> bool {
    unsafe {
        let natts: c_int = st.natts;
        let n = if att < 1 || att > natts { 0 } else { attr_leaves(st, att) };
        if n <= 0 {
            return false;
        }
        let host_kind = (*st.host).host_kind as u32;
        if host_kind != SIFT_F2_HOST_INDEX as u32 {
            return true;
        }
        sift_f2as_pg_col_def_datum_ok(first_column(st, att), n)
    }
}
pub(crate) unsafe fn sift_r3_rs_ops_leaf_holds(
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
        let clsu = cls as u32;
        if clsu == SAGG_C_DATUM {
            return Ok(datum_leaf(st, att));
        }
        let host_kind = (*st.host).host_kind as u32;
        if host_kind != SIFT_F2_HOST_INDEX as u32 && clsu == SAGG_C_TEXT {
            if !datum_leaf(st, att) {
                return Ok(false);
            }
            let d = first_column(st, att);
            return Ok((d.flags & SIFT_COLD_LOSSY) == 0);
        }
        let Some(d) = scalar_leaf(st, att) else {
            return Ok(false);
        };
        Ok(match clsu {
            SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => d.store == SIFT_COLS_INT,
            SAGG_C_F64 => d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8,
            SAGG_C_TEXT => d.store == SIFT_COLS_STR,
            _ => false,
        })
    }
}
pub(crate) unsafe fn sift_r3_rs_ops_sorted_by(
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
        let nkey = st.nkey;
        if atts.len() > nkey.max(0) as usize || !trusted {
            return Ok(false);
        }
        let att_first: *const c_int = st.att_first;
        for (i, &a) in atts.iter().enumerate() {
            if scalar_leaf(st, a).is_none()
                || *att_first.add(a as usize) != c_int::from(st.key_cols[i] as i16)
                || st.spec.sort_flags[i] != 0
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
