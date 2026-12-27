use crate::common::{err_failed, finish_out};
use crate::leaf::pg::{
    rd_off, sift_f2as_pg_col_def_datum_ok, sift_f2as_pg_max_scale, sift_f2as_pg_store_from_oid,
};
use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::pg::{BPCHAROID, BYTEAOID, NUMERICOID, TEXTOID, UUIDOID, VARCHAROID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{attr_num64_scale, store_attr_leaves};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_table::leaf::dispatch::pg_off;
const OFF_ST_HOST: usize = 16;
const OFF_ST_SCHEMA: usize = 136;
const OFF_ST_NCOLS: usize = 180;
const OFF_ST_NATTS: usize = 184;
const OFF_ST_ATT_FIRST: usize = 192;
const OFF_ST_LEAF_ATTNO: usize = 200;
const OFF_ST_HEADERLESS: usize = 275;
const OFF_ST_KEY_COLS: usize = 276;
const OFF_ST_NKEY: usize = 292;
const OFF_ST_SPEC_SORT_FLAGS: usize = 408 + 32; // spec.sort_flags
const OFF_HOST_KIND: usize = 0;
use sift_pg_base::abi::consts_shared::SIFT_F2_HOST_INDEX;
const OFF_ATT_TYPID: usize = 68;
pub unsafe extern "C" fn sift_f2_attr_num64(att: *const c_void, scale: *mut u8) -> bool {
    unsafe {
        let typid: u32 = rd_off(att, OFF_ATT_TYPID);
        let typmod: i32 = rd_off(att, pg_off::get(pg_off::ATT_TYPMOD));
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
    unsafe {
        let ncols = (rd_off::<c_int>(s, OFF_ST_NCOLS)).max(0) as usize;
        let att_first: *const c_int = rd_off(s, OFF_ST_ATT_FIRST);
        let leaf_attno: *const i16 = rd_off(s, OFF_ST_LEAF_ATTNO);
        let first = *att_first.add(att as usize);
        let la = if ncols == 0 || leaf_attno.is_null() {
            &[]
        } else {
            slice::from_raw_parts(leaf_attno, ncols)
        };
        store_attr_leaves(first, la, att as i16) as c_int
    }
}
pub unsafe fn sift_f2_attr_lossless_str(store: *const c_void, att: *const c_void) -> bool {
    unsafe {
        let headerless: bool = rd_off(store, OFF_ST_HEADERLESS);
        if !headerless {
            return false;
        }
        let typid: u32 = rd_off(att, OFF_ATT_TYPID);
        let typmod: i32 = rd_off(att, pg_off::get(pg_off::ATT_TYPMOD));
        let bare = matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID);
        typid == UUIDOID || (bare && (typid != BPCHAROID || typmod >= 0))
    }
}
#[inline]
unsafe fn scalar_leaf(st: *const c_void, att: c_int) -> *const SiftColDef {
    unsafe {
        let natts: c_int = rd_off(st, OFF_ST_NATTS);
        if att < 1 || att > natts || { sift_f2_store_attr_leaves(st, att) } != 1 {
            return core::ptr::null();
        }
        let schema: *const CSiftColSchema = rd_off(st, OFF_ST_SCHEMA);
        let att_first: *const c_int = rd_off(st, OFF_ST_ATT_FIRST);
        let lf = *att_first.add(att as usize);
        let d_ptr = (*schema).cols.add(lf as usize).cast::<SiftColDef>();
        let d = &*d_ptr;
        if d.lane != 0
            || d.kind != SIFT_COLK_SCALAR
            || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0
            || (!d.path.is_null() && *d.path != 0)
        {
            core::ptr::null()
        } else {
            d_ptr
        }
    }
}
#[inline]
unsafe fn datum_leaf(st: *const c_void, att: c_int) -> bool {
    unsafe {
        let natts: c_int = rd_off(st, OFF_ST_NATTS);
        let n = if att < 1 || att > natts {
            0
        } else {
            sift_f2_store_attr_leaves(st, att)
        };
        if n <= 0 {
            return false;
        }
        let host: *const c_void = rd_off(st, OFF_ST_HOST);
        let host_kind: u32 = rd_off(host, OFF_HOST_KIND);
        if host_kind != SIFT_F2_HOST_INDEX as u32 {
            return true;
        }
        let schema: *const CSiftColSchema = rd_off(st, OFF_ST_SCHEMA);
        let att_first: *const c_int = rd_off(st, OFF_ST_ATT_FIRST);
        let lf = *att_first.add(att as usize);
        let d_ptr = (*schema).cols.add(lf as usize).cast::<SiftColDef>();
        sift_f2as_pg_col_def_datum_ok(d_ptr, n)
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
            let clsu = cls as u32;
            if clsu == SAGG_C_DATUM {
                break 'body datum_leaf(st, att);
            }
            let host: *const c_void = rd_off(st, OFF_ST_HOST);
            let host_kind: u32 = rd_off(host, OFF_HOST_KIND);
            if host_kind != SIFT_F2_HOST_INDEX as u32 && clsu == SAGG_C_TEXT {
                if !datum_leaf(st, att) {
                    break 'body false;
                }
                let schema: *const CSiftColSchema = rd_off(st, OFF_ST_SCHEMA);
                let att_first: *const c_int = rd_off(st, OFF_ST_ATT_FIRST);
                let lf = *att_first.add(att as usize);
                let d = &*(*schema).cols.add(lf as usize).cast::<SiftColDef>();
                break 'body (d.flags & SIFT_COLD_LOSSY) == 0;
            }
            let d_ptr = scalar_leaf(st, att);
            if d_ptr.is_null() {
                break 'body false;
            }
            let d = &*d_ptr;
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
    atts: *const c_int,
    n: c_int,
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
            let nkey: c_int = rd_off(st, OFF_ST_NKEY);
            if n > nkey || !trusted {
                break 'body false;
            }
            let att_first: *const c_int = rd_off(st, OFF_ST_ATT_FIRST);
            let key_cols = st.byte_add(OFF_ST_KEY_COLS).cast::<i16>();
            let sort_flags = st.cast::<u8>().add(OFF_ST_SPEC_SORT_FLAGS);
            for (i, &a) in (sift_pg_base::guard::opt_slice(atts, n.max(0) as usize))
                .iter()
                .enumerate()
            {
                if scalar_leaf(st, a).is_null()
                    || { *att_first.add(a as usize) } != c_int::from(*key_cols.add(i))
                    || { *sort_flags.add(i) } != 0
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
