//! Rust orchestration for per-table options catalog CRUD, F1/F2 option loading,
//! key-order application, and SQL option entrypoints (replacing `table_opts_bridge.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::decl::parse_scope_option_strict;

use crate::am_table_ffi::table_cost_opts::{
    sift_rs_tbl_f1_opt_find, sift_rs_tbl_f1_opt_name, sift_rs_tbl_f2_option_kind,
    sift_tbl_f2_option_names,
};
use crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_parse;
use crate::f2_storage::store::store_open_impl;
use crate::f2c_preagg_derived_ffi::preagg_decl::{SiftPreaggDecl, sift_preagg_decl_parse};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::flip4_table_f2::col_am_opts::sift_skip_index_syntax;
use crate::r3_col_ffi::kll_f2::{sift_rs_f2_kll_columns, sift_rs_f2_kll_validate};
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_parse;
use crate::r3_f2as_ffi::store_schema_ops::sift_f2_attr_lossless_str;
use crate::r3_tbl2_ffi::tbl_am_leaf::{opt_invalidate_rs, read_option_rows_rs, sift_cat_oid_rs};
use crate::r3_tbl2_ffi::tbl_ddl::sift_rs_tbl_f2_define_leaves;
use crate::r3_tbl2_ffi::tbl_f2_api_aux::{sift_tbl_f2_paths_changed, sift_tbl_f2_paths_check_opt};
use crate::r3_tbl2_ffi::tbl_leaf::{
    F1_OPT_META, OP_CAT_DELETE_TUP, OP_CAT_INSERT_OPT, OP_CFG_SCAN_BEGIN, OP_CFG_SCAN_END,
    OP_CFG_SCAN_NEXT, OP_CHECK_REQ, OP_CSTR_TO_TEXT_DATUM, OP_DERIVED, OP_OPS_CALL,
    OP_OPT_ATT_INFO, OP_OPT_NAMES_ARR, OP_OPT_PARSE, OP_OPT_SRF, OP_TRG_READ, Q_OPT_F1_STR_GUC,
    Q_OPT_F2_GUCS, Q_OPT_IS_BIN_UPGRADE, Q_REL_NAME, Q_REL_OID, pfree, syscat, syscat_ptr,
    tbl_call, tbl_q, tbl_q_bool, tbl_q_cstr, tbl_q_ptr,
};
use crate::r3_tbl2_ffi::tbl_opts_orch::{
    COptsOp, f1_opt_require_rs, sift_tbl_opt_stored_rs, sift_tbl_reset_option_rs,
    sift_tbl_set_option_rs,
};
use crate::r3_tbl2_ffi::{
    INVALID_OID, R3_ERR_FEATURE_NOT_SUPPORTED, R3_ERR_INVALID_PARAM, R3_ERR_UNDEFINED_COLUMN,
    cstr_str, pg_alloc_in, pg_strdup_in, raise_pg_err, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};

const SIFT_TBLOPT_N: usize = 17;
const SIFT_TBL_F2_OPTIONS: usize = 13;
const ACCESS_SHARE_LOCK: i64 = 1;
const ROW_EXCL_LOCK: i64 = 3;
const GUC_UNIT_KB: i64 = 1;
const GUC_UNIT_MB: i64 = 2;

#[repr(C)]
struct CScopeDecl {
    _spec: *const c_void,
    member_leaf: c_int,
    time_leaf: c_int,
}

fn validate_scope_opt(
    text: *const c_char,
    rel: *mut c_void,
) -> Result<(bool, *const c_char), SiftError> {
    let s = if text.is_null() {
        return Ok((
            false,
            pg_strdup_in(ptr::null_mut(), b"a name is expected here")?.cast(),
        ));
    } else {
        match unsafe { CStr::from_ptr(text) }.to_str() {
            Ok(s) => s,
            Err(_) => {
                return Ok((
                    false,
                    pg_strdup_in(ptr::null_mut(), b"invalid UTF-8 in scope option")?.cast(),
                ));
            }
        }
    };
    let decls = match parse_scope_option_strict(s) {
        Ok(d) => d,
        Err(pe) => {
            return Ok((
                false,
                pg_strdup_in(ptr::null_mut(), pe.message.as_bytes())?.cast(),
            ));
        }
    };
    if !rel.is_null() {
        let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
        for d in &decls {
            let fk = std::ffi::CString::new(d.fk.as_str()).unwrap_or_default();
            let info = tbl_call(
                OP_OPT_ATT_INFO,
                &[rel, fk.as_ptr().cast_mut().cast()],
                &[],
                &[0],
            )?;
            if info.i[0] <= 0 || info.u[1] == 0 {
                return Err(raise_pg_err(
                    R3_ERR_UNDEFINED_COLUMN,
                    &format!(
                        "scope of table \"{rname}\" names the column \"{}\", which it does not have",
                        d.fk
                    ),
                    None,
                    None,
                ));
            }
        }
    }
    Ok((true, ptr::null()))
}

unsafe extern "C" {
    fn sift_f2s_pair_types(member: u32, key: u32) -> bool;
}

#[inline]
fn err_st(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st.is_ok() {
        Ok(())
    } else {
        Err(SiftError::from_err_buf(st, eb))
    }
}

/// F1 per-table option overrides stored in `st->cxt` (pointed to by `SiftTblRel.opts`).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct SiftTblOptsRs {
    pub set: u32,
    pub val: [c_int; SIFT_TBLOPT_N],
    pub text: [*mut c_char; SIFT_TBLOPT_N],
}

/// C-ABI `SiftKeyOrderItem` layout (`src/col/am.h`).
#[repr(C)]
#[derive(Copy, Clone)]
struct CKeyOrderItem {
    name: *mut c_char,
    flags: u8,
    _pad: [u8; 7],
}

impl Default for CKeyOrderItem {
    fn default() -> Self {
        Self {
            name: ptr::null_mut(),
            flags: 0,
            _pad: [0; 7],
        }
    }
}

fn parse_int_in(v: *const c_char, unit: i64, lo: i64, hi: i64) -> Result<bool, SiftError> {
    let a = tbl_call(OP_OPT_PARSE, &[v.cast_mut().cast()], &[], &[1, unit])?;
    let x = a.i[0];
    Ok(a.u[0] != 0 && x >= lo && x <= hi)
}

fn parse_bool_rs(v: *const c_char) -> Result<(bool, bool), SiftError> {
    let a = tbl_call(OP_OPT_PARSE, &[v.cast_mut().cast()], &[], &[0, 0])?;
    Ok((a.u[0] != 0, a.u[1] != 0))
}

fn parse_real_rs(v: *const c_char) -> Result<(bool, f64), SiftError> {
    let a = tbl_call(OP_OPT_PARSE, &[v.cast_mut().cast()], &[], &[2, 0])?;
    Ok((a.u[0] != 0, f64::from_bits(a.u[1])))
}

const RELATION_RELATION_ID: u64 = 1259;
const ACL_ANY_READ_WRITE: u64 =
    (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);

pub(crate) fn opt_rel_open(
    relid: u32,
    write_fn: Option<*const c_char>,
    lock: i64,
) -> Result<(*mut c_void, bool, bool), SiftError> {
    if let Some(fn_name) = write_fn {
        let _ = tbl_call(OP_CHECK_REQ, &[fn_name.cast_mut().cast()], &[], &[1])?;
        let id = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
        if syscat(15, &[], &[id, RELATION_RELATION_ID], 0, 0)? == 0 {
            let rk = syscat(1, &[], &[u64::from(relid)], 0, 0)?;
            let _ = tbl_call(OP_CHECK_REQ, &[], &[u64::from(relid), rk], &[4, 2])?;
        }
    }
    let id = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
    let rel = syscat_ptr(35, &[], &[id], lock)?;
    let _ = tbl_call(OP_CHECK_REQ, &[rel], &[], &[2])?;
    if write_fn.is_some() && syscat(15, &[], &[u64::from(relid), RELATION_RELATION_ID], 0, 0)? == 0
    {
        let rk = syscat(1, &[], &[u64::from(relid)], 0, 0)?;
        let rname = tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0);
        let _ = tbl_call(
            OP_CHECK_REQ,
            &[rname.cast_mut().cast()],
            &[u64::from(relid), rk],
            &[4, 2],
        )?;
    }
    let ops = syscat_ptr(22, &[rel], &[], 0)?;
    let fl = tbl_call(OP_OPS_CALL, &[ops], &[], &[9])?.u[0];
    Ok((rel, (fl & 1) != 0, (fl & 2) != 0))
}

pub(crate) fn opt_require_any_priv(rel: *mut c_void) -> Result<(), SiftError> {
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0);
    if syscat(21, &[], &[relid, ACL_ANY_READ_WRITE], 0, 0)? == 0 {
        let rk = syscat(1, &[], &[relid], 0, 0)?;
        let rname = tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0);
        let _ = tbl_call(
            OP_CHECK_REQ,
            &[rname.cast_mut().cast()],
            &[relid, rk],
            &[4, 1],
        )?;
    }
    Ok(())
}

/// Opens `sift.table_option_values`, deletes matching row(s) for `(relid, name)`.
/// Returns `(cfg_rel, found_any)` leaving `cfg_rel` open with `RowExclusiveLock` when `keep_open`.
fn config_delete_rs(
    relid: u32,
    name: *const c_char,
    keep_open: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    let cid = sift_cat_oid_rs(c"table_option_values")?;
    if cid == INVALID_OID {
        let _ = tbl_call(OP_CHECK_REQ, &[], &[], &[7])?;
    }
    let cfg = syscat_ptr(36, &[], &[u64::from(cid)], ROW_EXCL_LOCK)?;
    let scan = tbl_call(OP_CFG_SCAN_BEGIN, &[cfg], &[u64::from(relid), 0], &[])?.u[0] as usize
        as *mut c_void;
    let target = if name.is_null() {
        None
    } else {
        // SAFETY: caller passes valid NUL-terminated C string.
        Some(unsafe { cstr_str(name) })
    };
    let mut found = false;
    let mut res = Ok(());
    loop {
        match tbl_call(OP_CFG_SCAN_NEXT, &[cfg, scan], &[], &[]) {
            Ok(step) => {
                if step.p[0].is_null() {
                    break;
                }
                if let Some(t) = target {
                    // SAFETY: `step.p[1]` is a valid C string from `TextDatumGetCString`.
                    if unsafe { cstr_str(step.p[1].cast()) } != t {
                        continue;
                    }
                }
                if let Err(e) = tbl_call(OP_CAT_DELETE_TUP, &[cfg, step.p[0]], &[], &[]) {
                    res = Err(e);
                    break;
                }
                found = true;
            }
            Err(e) => {
                res = Err(e);
                break;
            }
        }
    }
    let _ = tbl_call(OP_CFG_SCAN_END, &[scan], &[], &[]);
    if !(keep_open && res.is_ok()) {
        let _ = syscat(41, &[cfg], &[], 0, 0);
    }
    res?;
    Ok((cfg, found))
}

/// Looks up one stored option value for `(relid, name)`.
pub(crate) fn config_get_rs(relid: u32, name: *const c_char) -> Result<*mut c_char, SiftError> {
    // SAFETY: `name` is a valid C string.
    let target = unsafe { cstr_str(name) };
    let mut found: *mut c_char = ptr::null_mut();
    read_option_rows_rs(relid, false, |n, v| {
        if found.is_null() && unsafe { cstr_str(n) } == target {
            found = v.cast_mut();
        }
        Ok(())
    })?;
    Ok(found)
}

/// Direct Rust implementation replacing `sift_pg_opts_op` (`table_opts_bridge.c`).
fn parse_key_order_opt(
    cp0: *const c_char,
    items: &mut [CKeyOrderItem; SIFT_KEY_ORDER_MAX],
) -> Result<Result<usize, *const c_char>, SiftError> {
    let a = tbl_call(
        OP_DERIVED,
        &[
            cp0.cast_mut().cast(),
            ptr::null_mut(),
            items.as_mut_ptr().cast(),
        ],
        &[],
        &[16],
    )?;
    if !a.p[1].is_null() {
        Ok(Err(a.p[1].cast()))
    } else {
        Ok(Ok(a.i[0].max(0) as usize))
    }
}

pub(crate) fn opts_op_impl(op: c_int, io: &mut COptsOp) -> Result<(), SiftError> {
    match op {
        1 => {
            io.b0 = match io.i0 {
                5 => {
                    parse_int_in(io.cp0, 0, 2, i64::from(i32::MAX))?
                        || parse_int_in(io.cp0, 0, -1, -1)?
                }
                6 => {
                    let (ok, sc) = parse_real_rs(io.cp0)?;
                    ok && (sc == -1.0 || (0.0..=1.0).contains(&sc))
                }
                0 => !io.cp0.is_null() && unsafe { *io.cp0 != 0 },
                1 => parse_bool_rs(io.cp0)?.0,
                2 => parse_int_in(io.cp0, 0, 1, 100)?,
                _ => {
                    let unit = if io.i0 == 3 { GUC_UNIT_KB } else { GUC_UNIT_MB };
                    parse_int_in(io.cp0, unit, 0, i64::from(i32::MAX))?
                }
            };
        }
        2 => {
            io.b0 = true;
            match io.i0 {
                1 => {
                    let mut items = [CKeyOrderItem::default(); SIFT_KEY_ORDER_MAX];
                    match parse_key_order_opt(io.cp0, &mut items)? {
                        Err(why) => {
                            io.cp1 = why;
                            io.b0 = false;
                        }
                        Ok(n) => {
                            for item in items.iter().take(n) {
                                unsafe { pfree(item.name.cast()) };
                            }
                        }
                    }
                }
                5 => {
                    let (ok, why) = validate_scope_opt(io.cp0, ptr::null_mut())?;
                    io.b0 = ok;
                    io.cp1 = why;
                }
                6 => {
                    let mut why: *const c_char = ptr::null();
                    io.b0 = unsafe { !sift_conn_parse(io.cp0, &mut why).is_null() };
                    io.cp1 = why;
                }
                8 => {
                    let mut eb = SiftErrBuf::zeroed();
                    err_st(unsafe { sift_rs_f2_kll_validate(io.cp0, &mut eb) }, &eb)?;
                }
                9 => {
                    let why = unsafe { sift_epoch_parse(io.cp0, ptr::null_mut(), ptr::null_mut()) };
                    io.cp1 = why;
                    io.b0 = why.is_null();
                }
                10 => {
                    let why = unsafe { sift_skip_index_syntax(io.cp0) };
                    io.cp1 = why;
                    io.b0 = why.is_null();
                }
                _ => {}
            }
        }
        3 => {
            let rel = io.p0;
            io.b0 = true;
            // SAFETY: `io.cp0` is a valid C string.
            let vstr = unsafe { cstr_str(io.cp0) };
            if io.i0 == 1 && vstr != "off" && vstr != "auto" {
                let mut items = [CKeyOrderItem::default(); SIFT_KEY_ORDER_MAX];
                match parse_key_order_opt(io.cp0, &mut items)? {
                    Err(why) => {
                        io.cp1 = why;
                        io.b0 = false;
                    }
                    Ok(n) => check_key_order_items(rel, ptr::null_mut(), &items[..n])?,
                }
            } else if io.i0 == 5 && vstr != "off" {
                let (ok, why) = validate_scope_opt(io.cp0, rel)?;
                io.b0 = ok;
                io.cp1 = why;
            } else if io.i0 == 8 {
                let mut eb = SiftErrBuf::zeroed();
                err_st(
                    unsafe {
                        sift_rs_f2_kll_columns(rel, ptr::null(), io.cp0, ptr::null_mut(), &mut eb)
                    },
                    &eb,
                )?;
            } else if io.i0 == 7 {
                let st = store_open_impl(rel)?;
                let mut decl: SiftPreaggDecl = unsafe { zeroed() };
                let mut off = false;
                let why = unsafe {
                    sift_preagg_decl_parse(io.cp0, (*st).schema.cast(), true, &mut decl, &mut off)
                };
                io.cp1 = why;
                io.b0 = why.is_null();
            }
        }
        4 => {
            // SAFETY: delegates to direct Rust F2 paths apply.
            unsafe {
                sift_tbl_f2_paths_check_opt(io.p0, io.cp0);
                sift_tbl_f2_paths_changed(io.p0);
            }
        }
        5 => {
            if !tbl_q_bool(Q_OPT_IS_BIN_UPGRADE, ptr::null(), ptr::null(), 0) {
                let _ = tbl_call(OP_CHECK_REQ, &[io.p0, io.cp0.cast_mut().cast()], &[], &[5])?;
            }
        }
        6 => {
            let packed = tbl_q(Q_OPT_F2_GUCS, ptr::null(), ptr::null(), 0);
            io.i0 = (packed & 0xFFFF_FFFF) as i32;
            io.b0 = (packed >> 32) != 0;
        }
        7 => {
            let (kind, unit_kind, min_v, max_v) = F1_OPT_META[io.i0 as usize];
            io.i0 = kind;
            if kind == 0 {
                let (ok, b) = parse_bool_rs(io.cp0)?;
                io.b0 = ok;
                io.b1 = b;
            } else if kind == 1 {
                let unit = match unit_kind {
                    1 => GUC_UNIT_KB,
                    2 => GUC_UNIT_MB,
                    _ => 0,
                };
                let a = tbl_call(OP_OPT_PARSE, &[io.cp0.cast_mut().cast()], &[], &[1, unit])?;
                io.b0 = a.u[0] != 0;
                io.i1 = a.i[0] as c_int;
                io.cp1 = a.p[1].cast();
                io.i2 = min_v;
                io.u32_0 = max_v;
                io.p1 = unit_kind as *mut c_void;
            }
        }
        8 => {
            // SAFETY: `io.cp0` is a valid C string; duplicate in CurrentMemoryContext.
            let bytes = unsafe { CStr::from_ptr(io.cp0).to_bytes() };
            io.p0 = pg_strdup_in(ptr::null_mut(), bytes)?.cast();
        }
        9 => {
            let _ = tbl_call(OP_DERIVED, &[io.cp0.cast_mut().cast()], &[], &[18])?;
        }
        10 => {
            let id = io.i0 as usize;
            let (kind, unit_kind, _, _) = F1_OPT_META[id];
            let qarg = ((kind as i64) << 8) | (id as i64);
            io.i0 = kind;
            if kind == 0 {
                let cur = tbl_q(Q_OPT_F1_STR_GUC, ptr::null(), ptr::null(), qarg) != 0;
                let s = if cur {
                    b"on".as_slice()
                } else {
                    b"off".as_slice()
                };
                io.p0 = pg_strdup_in(ptr::null_mut(), s)?.cast();
            } else if kind == 1 {
                io.i1 = tbl_q(Q_OPT_F1_STR_GUC, ptr::null(), ptr::null(), qarg) as i32;
                io.i2 = unit_kind as c_int;
            } else {
                let cur = tbl_q_cstr(Q_OPT_F1_STR_GUC, ptr::null(), ptr::null(), qarg);
                let bytes = if cur.is_null() {
                    b"".as_slice()
                } else {
                    unsafe { CStr::from_ptr(cur).to_bytes() }
                };
                io.p0 = pg_strdup_in(ptr::null_mut(), bytes)?.cast();
            }
        }
        11 => {
            let lock: i64 = if io.b0 { 8 } else { 4 };
            let (rel, has_known, has_check) = opt_rel_open(io.u32_0, Some(io.cp0), lock)?;
            io.p0 = rel;
            io.b0 = has_known;
            io.b1 = has_check;
        }
        12 => {
            let ops = syscat_ptr(22, &[io.p0], &[], 0)?;
            let a = tbl_call(
                OP_OPS_CALL,
                &[
                    ops,
                    io.p0,
                    io.cp0.cast_mut().cast(),
                    io.cp1.cast_mut().cast(),
                    io.p1,
                ],
                &[],
                &[0],
            )?;
            io.b0 = a.u[0] != 0;
        }
        13 => {
            let a = tbl_call(OP_DERIVED, &[io.p0, io.cp0.cast_mut().cast()], &[], &[14])?;
            io.p1 = a.u[0] as usize as *mut c_void;
        }
        14 => {
            let rel = io.p0;
            let (cfg, _) = config_delete_rs(io.u32_0, io.cp0, true)?;
            let _ = tbl_call(
                OP_CAT_INSERT_OPT,
                &[cfg, io.cp0.cast_mut().cast(), io.cp1.cast_mut().cast()],
                &[u64::from(io.u32_0)],
                &[],
            )?;
            let _ = syscat(41, &[cfg], &[], 0, 0)?;
            opt_invalidate_rs(io.u32_0)?;
            let _ = syscat(28, &[], &[], 0, 0)?;
            if io.b0 {
                let _ = tbl_call(OP_DERIVED, &[rel, io.cp1.cast_mut().cast()], &[], &[15])?;
            }
            let _ = syscat(40, &[rel], &[], 0, 0)?;
        }
        15 => {
            let ops = syscat_ptr(22, &[io.p0], &[], 0)?;
            io.b0 = tbl_call(OP_OPS_CALL, &[ops, io.cp0.cast_mut().cast()], &[], &[1])?.u[0] != 0;
        }
        16 => {
            let rel = io.p0;
            if io.b0 && !config_get_rs(io.u32_0, c"paths".as_ptr())?.is_null() {
                let ops = syscat_ptr(22, &[rel], &[], 0)?;
                let _ = tbl_call(OP_OPS_CALL, &[ops, rel], &[], &[4])?;
            }
            let (_, found) = config_delete_rs(io.u32_0, io.cp0, false)?;
            if found {
                opt_invalidate_rs(io.u32_0)?;
                let _ = syscat(28, &[], &[], 0, 0)?;
            }
            let _ = syscat(40, &[rel], &[], 0, 0)?;
        }
        17 => {
            let (rel, has_known, _) = opt_rel_open(io.u32_0, None, ACCESS_SHARE_LOCK)?;
            io.i0 = 0;
            let res: Result<(), SiftError> = (|| {
                let ops = syscat_ptr(22, &[rel], &[], 0)?;
                if !has_known && unsafe { sift_rs_tbl_f1_opt_find(io.cp0) } < 0 {
                    io.i0 = 1;
                } else if has_known
                    && tbl_call(OP_OPS_CALL, &[ops, io.cp0.cast_mut().cast()], &[], &[1])?.u[0] == 0
                {
                    io.i0 = 2;
                }
                if io.i0 == 0 {
                    opt_require_any_priv(rel)?;
                    let mut t = config_get_rs(io.u32_0, io.cp0)?;
                    if t.is_null() && io.b0 {
                        let mut setting: *const c_char = ptr::null();
                        t = tbl_call(
                            OP_OPS_CALL,
                            &[ops, io.cp0.cast_mut().cast(), (&raw mut setting).cast()],
                            &[],
                            &[2],
                        )?
                        .u[0] as usize as *mut c_char;
                    }
                    io.p0 = if t.is_null() {
                        ptr::null_mut()
                    } else {
                        tbl_call(OP_OPT_SRF, &[t.cast()], &[], &[3])?.u[0] as usize as *mut c_void
                    };
                }
                Ok(())
            })();
            let _ = syscat(40, &[rel], &[], ACCESS_SHARE_LOCK, 0);
            res?;
        }
        _ => {}
    }
    Ok(())
}

/// Direct C-ABI entrypoint `sift_tbl_option_names_array`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_option_names_array(
    names: *const *const c_char,
    n: c_int,
) -> usize {
    // SAFETY: constructs PG text[] array inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let count = n.max(0) as usize;
            let mut datums: Vec<u64> = Vec::with_capacity(count.max(1));
            for i in 0..count {
                let d = tbl_call(
                    OP_CSTR_TO_TEXT_DATUM,
                    &[(*names.add(i)).cast_mut().cast()],
                    &[],
                    &[],
                )?
                .u[0];
                datums.push(d);
            }
            if datums.is_empty() {
                datums.push(0);
            }
            let a = tbl_call(
                OP_OPT_NAMES_ARR,
                &[datums.as_mut_ptr().cast()],
                &[],
                &[i64::from(n)],
            )?;
            Ok(a.u[0] as usize)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_option_names_array` (called by `table_f2_aux_pg.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f2_option_names_array() -> usize {
    // SAFETY: `sift_tbl_f2_option_names` has `SIFT_TBL_F2_OPTIONS` static C string entries.
    unsafe {
        sift_tbl_option_names_array(
            sift_tbl_f2_option_names.as_ptr().cast(),
            SIFT_TBL_F2_OPTIONS as c_int,
        )
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f1_option_names` (called by `f1_pg_eng.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f1_option_names() -> usize {
    let mut names = [ptr::null::<c_char>(); SIFT_TBLOPT_N];
    for (i, slot) in names.iter_mut().enumerate() {
        *slot = sift_rs_tbl_f1_opt_name(i as c_int);
    }
    // SAFETY: `names` has `SIFT_TBLOPT_N` static C string entries.
    unsafe { sift_tbl_option_names_array(names.as_ptr(), SIFT_TBLOPT_N as c_int) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_load_options` (called by `table_f2_aux_pg.c`).
///
/// # Safety
/// `rel`, `store`, and `cx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_load_options(
    rel: *mut c_void,
    store: *mut c_void,
    cx: *mut HostMemCtx,
) {
    // SAFETY: loads option catalog rows and populates `CSiftF2StoreOpts` directly in Rust.
    unsafe {
        tbl_pg_void(rel, || {
            let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
            let st = &mut *store.cast::<CSiftF2Store>();
            let empty = pg_strdup_in(cx, b"")?;
            st.opts.key_order = empty;
            st.opts.paths = empty;
            st.opts.compression = empty;
            st.opts.scope = empty;
            st.opts.connect = empty;
            st.opts.preagg = empty;
            st.opts.sketches = empty;
            st.opts.skip_index = empty;
            st.opts.time_slice = empty;
            st.opts.compact_l0_threshold = -1;
            st.opts.dead_scale_factor = -1.0;
            st.opts.auto_maint = true;
            st.opts.vacuum_truncate = true;
            st.opts.track_changes = true;
            read_option_rows_rs(relid, true, |name, val| {
                let idx = sift_rs_tbl_f2_option_kind(name);
                if !(0..SIFT_TBL_F2_OPTIONS as c_int).contains(&idx) {
                    return Ok(());
                }
                match idx {
                    3 | 11 => {
                        let a = tbl_call(OP_OPT_PARSE, &[val.cast_mut().cast()], &[], &[1, 0])?;
                        if a.u[0] != 0 {
                            if idx == 3 {
                                st.opts.dead_rewrite_pct = a.i[0] as c_int;
                            } else {
                                st.opts.compact_l0_threshold = a.i[0] as c_int;
                            }
                        }
                    }
                    12 => {
                        let (ok, f) = parse_real_rs(val)?;
                        if ok {
                            st.opts.dead_scale_factor = f;
                        }
                    }
                    4 => {
                        let (ok, b) = parse_bool_rs(val)?;
                        if ok {
                            st.opts.auto_maint = b;
                        }
                    }
                    _ => {
                        let dup = pg_strdup_in(cx, CStr::from_ptr(val).to_bytes())?;
                        match idx {
                            0 => st.opts.compression = dup,
                            1 => st.opts.key_order = dup,
                            2 => st.opts.paths = dup,
                            5 => st.opts.scope = dup,
                            6 => st.opts.connect = dup,
                            7 => st.opts.preagg = dup,
                            8 => st.opts.sketches = dup,
                            9 => st.opts.time_slice = dup,
                            10 => st.opts.skip_index = dup,
                            _ => {}
                        }
                    }
                }
                Ok(())
            })?;
            let mut kind = 0u32;
            let mut mult = 0u32;
            if sift_epoch_parse(st.opts.time_slice, &mut kind, &mut mult).is_null() {
                st.epoch_kind = kind as c_int;
                st.epoch_mult = mult;
            } else {
                st.epoch_kind = 0;
            }
            let mut eb = SiftErrBuf::zeroed();
            err_st(sift_rs_tbl_f2_define_leaves(rel, store, &mut eb), &eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_apply_key_order` (called by `table_f2_ddl_pg.c`).
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_apply_key_order(rel: *mut c_void, store: *mut c_void) {
    // SAFETY: parses and applies `store->opts.key_order` directly in Rust.
    unsafe {
        tbl_pg_void(rel, || {
            let st = &mut *store.cast::<CSiftF2Store>();
            st.nkey = 0;
            let spec_ptr = st.opts.key_order;
            if spec_ptr.is_null() {
                return Ok(());
            }
            let spec = cstr_str(spec_ptr);
            if spec == "off" {
                return Ok(());
            }
            if spec.is_empty() || spec == "auto" {
                if st.nscopes > 0 {
                    let sc = &*st.scopes.cast::<CScopeDecl>();
                    let attno = i64::from(*st.leaf_attno.add(sc.member_leaf as usize));
                    let ai = tbl_call(OP_OPT_ATT_INFO, &[rel], &[], &[1, attno])?;
                    if sift_f2s_pair_types(ai.u[0] as u32, INT8OID)
                        && (*st.kinds.add(sc.member_leaf as usize) == SIFT_CELL_INT as i32
                            || sift_f2_attr_lossless_str(store, ai.p[0]))
                    {
                        st.spec.sort_flags[st.nkey as usize] = 0;
                        st.key_cols[st.nkey as usize] = sc.member_leaf as u16;
                        st.nkey += 1;
                        if sc.time_leaf >= 0 && sc.time_leaf != sc.member_leaf {
                            st.spec.sort_flags[st.nkey as usize] = 0;
                            st.key_cols[st.nkey as usize] = sc.time_leaf as u16;
                            st.nkey += 1;
                        }
                        return Ok(());
                    }
                }
                let pk = tbl_call(OP_OPT_ATT_INFO, &[rel], &[], &[2])?;
                let first_pk = pk.i[0];
                if first_pk > 0 {
                    let ai = tbl_call(OP_OPT_ATT_INFO, &[rel], &[], &[1, first_pk])?;
                    let typ = ai.u[0] as u32;
                    if ai.u[1] != 0 && ai.u[2] != 0 && typ != FLOAT4OID && typ != FLOAT8OID {
                        st.spec.sort_flags[st.nkey as usize] = 0;
                        st.key_cols[st.nkey as usize] = *st.att_first.add(first_pk as usize) as u16;
                        st.nkey += 1;
                        return Ok(());
                    }
                }
                let natts = pk.i[1];
                for c in 1..=natts {
                    let ai = tbl_call(OP_OPT_ATT_INFO, &[rel], &[], &[1, c])?;
                    let t = ai.u[0] as u32;
                    if ai.u[1] != 0 && (t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID) {
                        st.spec.sort_flags[st.nkey as usize] = 0;
                        st.key_cols[st.nkey as usize] = *st.att_first.add(c as usize) as u16;
                        st.nkey += 1;
                        return Ok(());
                    }
                }
                return Ok(());
            }
            let mut items = [CKeyOrderItem::default(); SIFT_KEY_ORDER_MAX];
            let parsed = tbl_call(
                OP_DERIVED,
                &[spec_ptr.cast(), ptr::null_mut(), (&raw mut items).cast()],
                &[],
                &[16],
            )?;
            if !parsed.p[1].is_null() {
                let err = cstr_str(parsed.p[1].cast());
                return Err(raise_pg_err(
                    R3_ERR_INVALID_PARAM,
                    &format!("invalid value for key_order: \"{spec}\""),
                    Some(err),
                    None,
                ));
            }
            check_key_order_items(rel, store, &items[..parsed.i[0].max(0) as usize])
        });
    }
}

fn check_key_order_items(
    rel: *mut c_void,
    store: *mut c_void,
    items: &[CKeyOrderItem],
) -> Result<(), SiftError> {
    // SAFETY: reads relation name and validates each parsed `item.name`.
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
    for item in items {
        let info = tbl_call(OP_OPT_ATT_INFO, &[rel, item.name.cast()], &[], &[0])?;
        let att = info.i[0];
        let has_leaf = info.u[1] != 0;
        let is_virtual = info.u[2] != 0;
        // SAFETY: `item.name` is a NUL-terminated C string.
        let col = unsafe { cstr_str(item.name) };
        if att > 0 && is_virtual {
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                &format!(
                    "key_order names the column \"{col}\", a virtual generated column, which table \"{rname}\" does not store"
                ),
                None,
                Some("Name a stored column in key_order."),
            ));
        }
        let missing = if store.is_null() {
            att <= 0 || !has_leaf
        } else {
            att <= 0 || unsafe { *(*store.cast::<CSiftF2Store>()).att_first.add(att as usize) } < 0
        };
        if missing {
            return Err(raise_pg_err(
                R3_ERR_UNDEFINED_COLUMN,
                &format!(
                    "key_order names the column \"{col}\", which table \"{rname}\" does not have"
                ),
                None,
                None,
            ));
        }
        if !store.is_null() {
            // SAFETY: `store` is valid `CSiftF2Store *` and `att` is valid.
            unsafe {
                let st = &mut *store.cast::<CSiftF2Store>();
                st.spec.sort_flags[st.nkey as usize] = item.flags;
                st.key_cols[st.nkey as usize] = *st.att_first.add(att as usize) as u16;
                st.nkey += 1;
            }
        }
        unsafe { pfree(item.name.cast()) };
    }
    Ok(())
}

/// Rust implementation of `sift_tbl_opts_load` for F1 `SiftTblRel`.
pub(crate) fn f1_opts_load_rs(
    relid: u32,
    cxt: *mut HostMemCtx,
) -> Result<*mut SiftTblOptsRs, SiftError> {
    let opts =
        pg_alloc_in(cxt, core::mem::size_of::<SiftTblOptsRs>(), true)?.cast::<SiftTblOptsRs>();
    read_option_rows_rs(relid, false, |name, val| {
        // SAFETY: `name` and `val` are valid C strings.
        let id = unsafe { sift_rs_tbl_f1_opt_find(name) };
        let mut ok = false;
        let mut v: c_int = 0;
        if (0..SIFT_TBLOPT_N as c_int).contains(&id) {
            let (kind, unit_kind, _, _) = F1_OPT_META[id as usize];
            if kind == 0 {
                let (p_ok, b) = parse_bool_rs(val)?;
                ok = p_ok;
                v = c_int::from(b);
            } else if kind == 1 {
                let unit = match unit_kind {
                    1 => GUC_UNIT_KB,
                    2 => GUC_UNIT_MB,
                    _ => 0,
                };
                let a = tbl_call(OP_OPT_PARSE, &[val.cast_mut().cast()], &[], &[1, unit])?;
                ok = a.u[0] != 0;
                v = a.i[0] as c_int;
            } else {
                ok = true;
            }
        }
        if ok {
            let uid = id as usize;
            let bytes = unsafe { CStr::from_ptr(val).to_bytes() };
            let dup = pg_strdup_in(cxt, bytes)?;
            unsafe {
                (*opts).set |= 1u32 << uid;
                (*opts).val[uid] = v;
                (*opts).text[uid] = dup;
            }
        } else {
            let _ = tbl_call(
                OP_CHECK_REQ,
                &[name.cast_mut().cast(), val.cast_mut().cast()],
                &[u64::from(relid)],
                &[6],
            )?;
        }
        Ok(())
    })?;
    Ok(opts)
}

pub(crate) fn f1_opt_bool_rs(opts: *const SiftTblOptsRs, id: usize) -> bool {
    let o = unsafe { &*opts };
    if (o.set & (1u32 << id)) != 0 {
        o.val[id] != 0
    } else {
        tbl_q(Q_OPT_F1_STR_GUC, ptr::null(), ptr::null(), id as i64) != 0
    }
}

pub(crate) fn f1_opt_int_rs(opts: *const SiftTblOptsRs, id: usize) -> c_int {
    let o = unsafe { &*opts };
    if (o.set & (1u32 << id)) != 0 {
        o.val[id]
    } else {
        tbl_q(
            Q_OPT_F1_STR_GUC,
            ptr::null(),
            ptr::null(),
            (1 << 8) | (id as i64),
        ) as i32
    }
}

pub(crate) fn f1_opt_str_rs(opts: *const SiftTblOptsRs, id: usize) -> *const c_char {
    let o = unsafe { &*opts };
    if (o.set & (1u32 << id)) != 0 {
        o.text[id]
    } else {
        tbl_q_cstr(
            Q_OPT_F1_STR_GUC,
            ptr::null(),
            ptr::null(),
            (2 << 8) | (id as i64),
        )
    }
}

#[allow(dead_code)]
fn _keep_imports() {
    let _ = (
        f1_opt_require_rs as fn(*const c_char) -> Result<c_int, SiftError>,
        sift_tbl_set_option_rs as unsafe extern "C" fn(u32, *const c_char, *const c_char),
        sift_tbl_reset_option_rs as unsafe extern "C" fn(u32, *const c_char),
        sift_tbl_opt_stored_rs as unsafe extern "C" fn(u32, *const c_char, bool) -> *mut c_void,
    );
}
