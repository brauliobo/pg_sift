use crate::common::{err_failed, finish_out};
use crate::leaf::pg::{
    sift_f2as_pg_col_def_datum_ok, sift_f2as_pg_max_scale, sift_f2as_pg_store_from_oid,
};
use core::ffi::{c_int, c_void};
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::pg::{BPCHAROID, BYTEAOID, NUMERICOID, TEXTOID, UUIDOID, VARCHAROID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{attr_num64_scale, store_attr_leaves};
use sift_pg_base::abi::consts_shared::SIFT_F2_HOST_INDEX;
use sift_pg_table::leaf::dispatch::pg_off;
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
        let typmod: i32 = att
            .byte_add(pg_off::get(pg_off::ATT_TYPMOD))
            .cast::<i32>()
            .read();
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
    let first = unsafe { *store.att_first.add(att as usize) };
    let leaves =
        unsafe { sift_pg_base::guard::opt_slice(store.leaf_attno, store.ncols.max(0) as usize) };
    store_attr_leaves(first, leaves, att as i16) as c_int
}
pub unsafe fn sift_f2_attr_lossless_str(store: *const c_void, att: *const c_void) -> bool {
    unsafe {
        let headerless: bool = (*store.cast::<CSiftF2Store>()).headerless;
        if !headerless {
            return false;
        }
        let typid: u32 = (*att.cast::<AttributePrefix>()).typid;
        let typmod: i32 = {
            att.byte_add(pg_off::get(pg_off::ATT_TYPMOD))
                .cast::<i32>()
                .read()
        };
        let bare = matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID);
        typid == UUIDOID || (bare && (typid != BPCHAROID || typmod >= 0))
    }
}
#[inline]
unsafe fn first_column(store: &CSiftF2Store, att: c_int) -> &CColDef {
    unsafe {
        let leaf = *store.att_first.add(att as usize);
        &*(*store.schema).cols.add(leaf as usize)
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
        let n = if att < 1 || att > natts {
            0
        } else {
            attr_leaves(st, att)
        };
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
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = 'body: {
            let mut trusted = true;
            let st = sift_f2as_pg_store_from_oid(relid, is_table, false, &mut trusted, err);
            if err_failed(err) || st.is_null() {
                break 'body false;
            }
            let st = &*st.cast::<CSiftF2Store>();
            let clsu = cls as u32;
            if clsu == SAGG_C_DATUM {
                break 'body datum_leaf(st, att);
            }
            let host_kind = (*st.host).host_kind as u32;
            if host_kind != SIFT_F2_HOST_INDEX as u32 && clsu == SAGG_C_TEXT {
                if !datum_leaf(st, att) {
                    break 'body false;
                }
                let d = first_column(st, att);
                break 'body (d.flags & SIFT_COLD_LOSSY) == 0;
            }
            let Some(d) = scalar_leaf(st, att) else {
                break 'body false;
            };
            match clsu {
                SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => d.store == SIFT_COLS_INT,
                SAGG_C_F64 => d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8,
                SAGG_C_TEXT => d.store == SIFT_COLS_STR,
                _ => false,
            }
        };
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_ops_sorted_by(
    relid: u32,
    is_table: bool,
    atts: &[c_int],
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = 'body: {
            let mut trusted = true;
            let st = sift_f2as_pg_store_from_oid(relid, is_table, is_table, &mut trusted, err);
            if err_failed(err) || st.is_null() {
                break 'body false;
            }
            let st = &*st.cast::<CSiftF2Store>();
            let nkey = st.nkey;
            if atts.len() > nkey.max(0) as usize || !trusted {
                break 'body false;
            }
            let att_first: *const c_int = st.att_first;
            for (i, &a) in atts.iter().enumerate() {
                if scalar_leaf(st, a).is_none()
                    || *att_first.add(a as usize) != c_int::from(st.key_cols[i] as i16)
                    || st.spec.sort_flags[i] != 0
                {
                    break 'body false;
                }
            }
            true
        };
        finish_out(out, err, _res)
    }
}
use crate::proj::qual_store::{
    sift_r3_pg_proj_am_base_index, sift_r3_pg_proj_am_indexes, sift_r3_pg_proj_am_pick,
    sift_r3_pg_proj_index_advice, sift_r3_pg_store_num64_datum,
};
pub unsafe extern "C" fn sift_r3_rs_num64_datum(
    key: i64,
    scale: u8,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_store_num64_datum(key, scale, err);
        finish_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_proj_am_base_index(
    rel: *const c_void,
    heap: *mut HostRel,
    base: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = if base.is_null() || base == heap.cast() {
            core::ptr::null_mut()
        } else {
            sift_r3_pg_proj_am_base_index(rel, heap, base, err)
        };
        finish_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_proj_am_indexes(
    rel: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_proj_am_indexes(rel, err);
        finish_out(out, err, res)
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_rs_proj_am_pick(
    index: *mut HostRel,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_proj_am_pick(index, base, cols, spec, all, rest, err);
        finish_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_proj_index_advice(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    table: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_proj_index_advice(root, rel, table, err) };
    crate::common::err_status(err)
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_source_store_schema_ops: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([
        sift_f2_attr_num64 as *const ::core::ffi::c_void,
        sift_f2_store_attr_leaves as *const ::core::ffi::c_void,
    ]);
