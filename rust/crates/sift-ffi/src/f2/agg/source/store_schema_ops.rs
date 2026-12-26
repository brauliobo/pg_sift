//! C-ABI FFI cutover for:
//! - `src/col/f2/store/schema.c`
//! - `src/col/f2/store/ops.c`

use core::ffi::{c_int, c_void};
use core::slice;

use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::pg::{BPCHAROID, BYTEAOID, NUMERICOID, TEXTOID, UUIDOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{attr_num64_scale, store_attr_leaves};

use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2_source::pg_leaf::{
    rd_off, sift_f2as_pg_col_def_datum_ok, sift_f2as_pg_max_scale, sift_f2as_pg_store_from_oid,
};
use crate::f2_source::{err_failed, finish_out};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::table::pg_leaf::dispatch::pg_off;

// Verified offsets in `SiftF2Store` (`col/f2/store/store.h`, sizeof == 592).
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
const SIFT_F2_HOST_INDEX: u32 = 0;

// Verified offset in `FormData_pg_attribute` (same on PG 17..19); `atttypmod` varies by major.
const OFF_ATT_TYPID: usize = 68;

/// Direct Rust export of `sift_f2_attr_num64` (`store/schema.c`).
///
/// # Safety
/// `att`, `scale` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_attr_num64(att: *const c_void, scale: *mut u8) -> bool {
    let typid: u32 = unsafe { rd_off(att, OFF_ATT_TYPID) };
    let typmod: i32 = unsafe { rd_off(att, pg_off::get(pg_off::ATT_TYPMOD)) };
    let max_scale = unsafe { sift_f2as_pg_max_scale() };
    if let Some(s) = attr_num64_scale(typid == NUMERICOID, typmod, max_scale) {
        unsafe { *scale = s };
        true
    } else {
        false
    }
}

/// Direct Rust export of `sift_f2_store_attr_leaves` (`store/schema.c`).
///
/// # Safety
/// `s` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_attr_leaves(s: *const c_void, att: c_int) -> c_int {
    let ncols = unsafe { rd_off::<c_int>(s, OFF_ST_NCOLS) }.max(0) as usize;
    let att_first: *const c_int = unsafe { rd_off(s, OFF_ST_ATT_FIRST) };
    let leaf_attno: *const i16 = unsafe { rd_off(s, OFF_ST_LEAF_ATTNO) };
    let first = unsafe { *att_first.add(att as usize) };
    let la = if ncols == 0 || leaf_attno.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(leaf_attno, ncols) }
    };
    store_attr_leaves(first, la, att as i16) as c_int
}

/// Direct Rust export of `sift_f2_attr_lossless_str` (`store/schema.c`).
///
/// # Safety
/// `store`, `att` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_f2_attr_lossless_str(store: *const c_void, att: *const c_void) -> bool {
    let headerless: bool = unsafe { rd_off(store, OFF_ST_HEADERLESS) };
    if !headerless {
        return false;
    }
    let typid: u32 = unsafe { rd_off(att, OFF_ATT_TYPID) };
    let typmod: i32 = unsafe { rd_off(att, pg_off::get(pg_off::ATT_TYPMOD)) };
    let bare = matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID);
    typid == UUIDOID || (bare && (typid != BPCHAROID || typmod >= 0))
}

#[inline]
unsafe fn scalar_leaf(st: *const c_void, att: c_int) -> *const SiftColDef {
    let natts: c_int = unsafe { rd_off(st, OFF_ST_NATTS) };
    if att < 1 || att > natts || unsafe { sift_f2_store_attr_leaves(st, att) } != 1 {
        return core::ptr::null();
    }
    let schema: *const CSiftColSchema = unsafe { rd_off(st, OFF_ST_SCHEMA) };
    let att_first: *const c_int = unsafe { rd_off(st, OFF_ST_ATT_FIRST) };
    let lf = unsafe { *att_first.add(att as usize) };
    let d_ptr = unsafe { (*schema).cols.add(lf as usize).cast::<SiftColDef>() };
    let d = unsafe { &*d_ptr };
    if d.lane != 0
        || d.kind != SIFT_COLK_SCALAR
        || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0
        || (!d.path.is_null() && unsafe { *d.path } != 0)
    {
        core::ptr::null()
    } else {
        d_ptr
    }
}

#[inline]
unsafe fn datum_leaf(st: *const c_void, att: c_int) -> bool {
    let natts: c_int = unsafe { rd_off(st, OFF_ST_NATTS) };
    let n = if att < 1 || att > natts {
        0
    } else {
        unsafe { sift_f2_store_attr_leaves(st, att) }
    };
    if n <= 0 {
        return false;
    }
    let host: *const c_void = unsafe { rd_off(st, OFF_ST_HOST) };
    let host_kind: u32 = unsafe { rd_off(host, OFF_HOST_KIND) };
    if host_kind != SIFT_F2_HOST_INDEX {
        return true;
    }
    let schema: *const CSiftColSchema = unsafe { rd_off(st, OFF_ST_SCHEMA) };
    let att_first: *const c_int = unsafe { rd_off(st, OFF_ST_ATT_FIRST) };
    let lf = unsafe { *att_first.add(att as usize) };
    let d_ptr = unsafe { (*schema).cols.add(lf as usize).cast::<SiftColDef>() };
    unsafe { sift_f2as_pg_col_def_datum_ok(d_ptr, n) }
}

/// Rust cutover for `sift_f2_ops_leaf_holds` (`store/ops.c`).
///
/// # Safety
/// `out` and `err` must be valid per C-ABI contract.
pub(crate) unsafe fn sift_r3_rs_ops_leaf_holds(
    relid: u32,
    is_table: bool,
    att: c_int,
    cls: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        let mut trusted = true;
        let st = unsafe { sift_f2as_pg_store_from_oid(relid, is_table, false, &mut trusted, err) };
        if err_failed(err) || st.is_null() {
            break 'body false;
        }
        let clsu = cls as u32;
        if clsu == SAGG_C_DATUM {
            break 'body unsafe { datum_leaf(st, att) };
        }
        let host: *const c_void = unsafe { rd_off(st, OFF_ST_HOST) };
        let host_kind: u32 = unsafe { rd_off(host, OFF_HOST_KIND) };
        if host_kind != SIFT_F2_HOST_INDEX && clsu == SAGG_C_TEXT {
            if !unsafe { datum_leaf(st, att) } {
                break 'body false;
            }
            let schema: *const CSiftColSchema = unsafe { rd_off(st, OFF_ST_SCHEMA) };
            let att_first: *const c_int = unsafe { rd_off(st, OFF_ST_ATT_FIRST) };
            let lf = unsafe { *att_first.add(att as usize) };
            let d = unsafe { &*(*schema).cols.add(lf as usize).cast::<SiftColDef>() };
            break 'body (d.flags & SIFT_COLD_LOSSY) == 0;
        }
        let d_ptr = unsafe { scalar_leaf(st, att) };
        if d_ptr.is_null() {
            break 'body false;
        }
        let d = unsafe { &*d_ptr };
        match clsu {
            SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => d.store == SIFT_COLS_INT,
            SAGG_C_F64 => d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8,
            SAGG_C_TEXT => d.store == SIFT_COLS_STR,
            _ => false,
        }
    };
    unsafe { finish_out(out, err, _res) }
}

/// Rust cutover for `sift_f2_ops_sorted_by` (`store/ops.c`).
///
/// # Safety
/// `atts`, `out`, `err` must be valid per C-ABI contract.
pub(crate) unsafe fn sift_r3_rs_ops_sorted_by(
    relid: u32,
    is_table: bool,
    atts: *const c_int,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        let mut trusted = true;
        let st =
            unsafe { sift_f2as_pg_store_from_oid(relid, is_table, is_table, &mut trusted, err) };
        if err_failed(err) || st.is_null() {
            break 'body false;
        }
        let nkey: c_int = unsafe { rd_off(st, OFF_ST_NKEY) };
        if n > nkey || !trusted {
            break 'body false;
        }
        let att_first: *const c_int = unsafe { rd_off(st, OFF_ST_ATT_FIRST) };
        let key_cols = unsafe { st.cast::<u8>().add(OFF_ST_KEY_COLS).cast::<i16>() };
        let sort_flags = unsafe { st.cast::<u8>().add(OFF_ST_SPEC_SORT_FLAGS) };
        for i in 0..(n.max(0) as usize) {
            let a = unsafe { *atts.add(i) };
            if unsafe { scalar_leaf(st, a) }.is_null()
                || unsafe { *att_first.add(a as usize) } != c_int::from(unsafe { *key_cols.add(i) })
                || unsafe { *sort_flags.add(i) } != 0
            {
                break 'body false;
            }
        }
        true
    };
    unsafe { finish_out(out, err, _res) }
}

use crate::f2::agg::compat::f2_source::qual_store::{
    sift_r3_pg_proj_am_base_index, sift_r3_pg_proj_am_indexes, sift_r3_pg_proj_am_pick,
    sift_r3_pg_proj_index_advice, sift_r3_pg_store_num64_datum,
};
pub(crate) use crate::f2::agg::compat::f2_source::qual_store::{
    sift_r3_rs_num64_exc_datum_inner as sift_r3_rs_num64_exc_datum,
    sift_r3_rs_store_hydrate_inner as sift_r3_rs_store_hydrate,
    sift_r3_rs_store_scopes_inner as sift_r3_rs_store_scopes,
};

pub unsafe extern "C" fn sift_r3_rs_num64_datum(
    key: i64,
    scale: u8,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { sift_r3_pg_store_num64_datum(key, scale, err) };
    unsafe { finish_out(out, err, res) }
}

pub unsafe extern "C" fn sift_r3_rs_proj_am_base_index(
    rel: *const c_void,
    heap: *mut c_void,
    base: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = if base.is_null() || base == heap {
        core::ptr::null_mut()
    } else {
        unsafe { sift_r3_pg_proj_am_base_index(rel, heap, base, err) }
    };
    unsafe { finish_out(out, err, res) }
}

pub unsafe extern "C" fn sift_r3_rs_proj_am_indexes(
    rel: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { sift_r3_pg_proj_am_indexes(rel, err) };
    unsafe { finish_out(out, err, res) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_proj_am_pick(
    index: *mut c_void,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { sift_r3_pg_proj_am_pick(index, base, cols, spec, all, rest, err) };
    unsafe { finish_out(out, err, res) }
}

pub unsafe extern "C" fn sift_r3_rs_proj_index_advice(
    root: *mut c_void,
    rel: *mut c_void,
    table: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_proj_index_advice(root, rel, table, err) };
    crate::f2_source::err_status(err)
}
