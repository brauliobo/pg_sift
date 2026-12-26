//! Live C-ABI cutover for `src/col/f1/store_ops.c` (metadata, schema, stats, open, close).

use crate::guard::host_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::col::SIFT_COLD_ASTEXT;
use sift_abi::col::SIFT_COLD_LOSSY;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::BPCHAROID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::JSONBOID;
use sift_abi::pg::NAMEOID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMEOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::VARCHAROID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::f1::abi::src::{SiftAggInputC, SiftF1SrcC};
use crate::f1::abi::ws::{
    CASHOID, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SCL_ARRAY,
    SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_AGG_JLEAF_VATT, SIFT_AGG_SCORE_ATTNO,
    SIFT_F1_JSON_HELD, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_PRESENT, SIFT_F1_JSON_TYPE,
    SIFT_F1_JSON_VALUE, SIFT_SRC_MAX_BOUNDS, SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVEC_BOOL, SVEC_DATUM,
    SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW, SiftF1ElemSpecC, SiftF1RangeC,
    SiftF1RelC, SiftF1ScanC, SiftF1SrcElemsC, SiftSrcBoundC, SiftStoreAttC, SiftStoreSchemaC,
    SiftStoreStatsC, SiftStrViewC, SiftVexprMaskInC, TYPTYPE_ENUM, r3_a_allocset_create,
    r3_a_att_opfamily_try, r3_a_col_type_of_oid, r3_a_delta_close_try, r3_a_delta_open_try,
    r3_a_expr_type_try, r3_a_expr_var_attno, r3_a_f1_close_pg_try, r3_a_f1_found_leaf_try,
    r3_a_f1_idx_reader_ptr, r3_a_f1_init_source_base, r3_a_f1_open_estate, r3_a_f1_owns_rel_try,
    r3_a_f1_rel_close_try, r3_a_f1_rel_open_try, r3_a_f1_tbl_reader_ptr, r3_a_get_attname_try,
    r3_a_get_base_type_try, r3_a_get_typlenbyval_try, r3_a_get_typtype_try, r3_a_list_length,
    r3_a_list_nth, r3_a_open_reader_key_range_try, r3_a_rd_elems, r3_a_rd_layout_try,
    r3_a_rd_open_try, r3_a_rd_select, r3_a_rd_stats_try, r3_a_rd_super, r3_a_rel_tuples,
    r3_a_src_open_mid_try, r3_a_src_open_post_try, r3_a_src_open_pre_try, r3_a_srcfold_bounds_try,
    r3_a_store_ops_register, r3_a_table_relation_size_try, sift_r3_mcxt_switch,
};
use crate::f1::common::err_from_buf;
use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::core::misc_state::SiftKeyRangeC;
use crate::f1::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::f1::reader::f1_idx_open_keys_impl;
use crate::f1::store_ops::elem::f1_elems_new_impl;
use crate::f1::store_ops::member::{
    f1_member_new_impl, sift_f1_member_bind, sift_f1_member_leaf, sift_f1_member_text,
};
use crate::f1::store_ops::prune::f1_src_prune_begin_impl;
use crate::ffi_guard;

const SIFT_AGG_JVIRT_VATT: c_int = 3 << 13;
const SIFT_AGG_JVIRT_SPAN: c_int = 1024;
const SIFT_AGG_JTYPE_VATT: c_int = SIFT_AGG_JVIRT_VATT;
const SIFT_AGG_JTEXT_VATT: c_int = SIFT_AGG_JVIRT_VATT + SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JPRES_VATT: c_int = SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JHELD_VATT: c_int = SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN;

use sift_abi::agg::SIFT_CELL_F8;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::agg::SIFT_CELL_STR;

#[inline]
const fn vatt_is_json(att: c_int) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}

#[inline]
const fn vatt_leaf(att: c_int) -> c_int {
    (att - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN
}

#[inline]
const fn vatt_is_presence(att: c_int) -> bool {
    att >= SIFT_AGG_JPRES_VATT && att < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
const fn vatt_is_held(att: c_int) -> bool {
    att >= SIFT_AGG_JHELD_VATT && att < SIFT_AGG_JHELD_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
const fn vatt_is_type(att: c_int) -> bool {
    (att >= SIFT_AGG_JTYPE_VATT && att < SIFT_AGG_JTEXT_VATT) || vatt_is_presence(att)
}

#[inline]
const fn attno_found(att: c_int) -> c_int {
    if att <= -2 { -2 - att } else { -1 }
}

#[inline]
const fn vec_class(vt: c_int) -> c_int {
    (match vt as u32 {
        SVEC_BOOL => SAGG_C_BOOL,
        SVEC_I32 => SAGG_C_I32,
        SVEC_I64 | SVEC_NUM64 => SAGG_C_I64,
        SVEC_F64 => SAGG_C_F64,
        SVEC_STRVIEW => SAGG_C_TEXT,
        SVEC_DATUM => SAGG_C_DATUM,
        _ => 0,
    }) as c_int
}

#[inline]
unsafe fn doc_leaf(lay: &SiftSrcLayoutC, att: c_int) -> *const SiftSrcLeafC {
    if att < SIFT_AGG_JLEAF_VATT || vatt_is_json(att) {
        return ptr::null();
    }
    let idx = att - SIFT_AGG_JLEAF_VATT;
    if idx < 0 || idx >= lay.nleaves {
        return ptr::null();
    }
    // SAFETY: `idx` is in bounds of `lay.leaf`.
    unsafe { lay.leaf.add(idx as usize) }
}

/// Direct infallible C-ABI export of `sift_f1_att_leaf`.
///
/// # Safety
/// `lay` must be a valid `SiftSrcLayout*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_att_leaf(
    lay: *const SiftSrcLayoutC,
    att: c_int,
) -> *const SiftSrcLeafC {
    // SAFETY: `lay` is valid.
    let lay_ref = unsafe { &*lay };
    if att >= SIFT_AGG_JLEAF_VATT {
        // SAFETY: `lay_ref` is valid.
        let found = unsafe { doc_leaf(lay_ref, att) };
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        if !found.is_null() && unsafe { (*found).parent } < 0 {
            return found;
        }
        return ptr::null();
    }
    let mut found: *const SiftSrcLeafC = ptr::null();
    for i in 0..(lay_ref.nleaves as usize) {
        // SAFETY: `i < nleaves`.
        let l = unsafe { &*lay_ref.leaf.add(i) };
        if l.attno != att || l.typid == 0 || l.scope {
            continue;
        }
        if !found.is_null()
            || l.parent >= 0
            || l.kind != SCL_SCALAR
            || !l.path.is_null()
            || l.arrhead
            || l.arrlen != 0
            || l.lossy
            || l.astext
        {
            return ptr::null();
        }
        found = l;
    }
    found
}

/// Direct infallible C-ABI export of `sift_f1_att_expr`.
///
/// # Safety
/// `lay` must be a valid `SiftSrcLayout*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_att_expr(lay: *const SiftSrcLayoutC, att: c_int) -> *mut c_void {
    // SAFETY: `lay` is valid.
    let exprs = unsafe { (*lay).attexprs };
    // SAFETY: `exprs` is a valid PG List or NIL.
    let len = unsafe { r3_a_list_length(exprs) };
    if att >= 1 && att <= len {
        // SAFETY: `att - 1` is in `0..len`.
        unsafe { r3_a_list_nth(exprs, att - 1) }
    } else {
        ptr::null_mut()
    }
}

/// Direct infallible C-ABI export of `sift_f1_att_heap_column`.
///
/// # Safety
/// `lay` must be a valid `SiftSrcLayout*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_att_heap_column(lay: *const SiftSrcLayoutC, att: c_int) -> i16 {
    // SAFETY: `lay` is valid.
    let e = unsafe { sift_f1_att_expr(lay, att) };
    // SAFETY: inspects PG `NodeTag` and `Var.varattno`.
    unsafe { r3_a_expr_var_attno(e) }
}

/// Direct infallible C-ABI export of `sift_f1_reader_of`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_reader_of(is_table: bool) -> *const c_void {
    // SAFETY: returns static `SiftF1ReaderOps*`.
    unsafe {
        if is_table {
            r3_a_f1_tbl_reader_ptr()
        } else {
            r3_a_f1_idx_reader_ptr()
        }
    }
}

/// Direct C-ABI export of `sift_f1_store_ops_init`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_store_ops_init() {
    // SAFETY: registers static `f1_store_ops` during `_PG_init`.
    unsafe { r3_a_store_ops_register() };
}

unsafe fn att_typid_impl(lay: &SiftSrcLayoutC, att: c_int) -> Result<u32, SiftError> {
    // SAFETY: `lay` is valid.
    let e = unsafe { sift_f1_att_expr(lay, att) };
    // SAFETY: `lay` is valid.
    let l = unsafe { doc_leaf(lay, att) };
    if !l.is_null() {
        // SAFETY: `l` is non-null.
        return Ok(unsafe { (*l).typid });
    }
    if e.is_null() {
        return Ok(0);
    }
    let mut base = 0u32;
    let mut typmod = -1i32;
    crate::guard::host_try(|eb| {
        // SAFETY: `e` is a valid PG Expr.
        unsafe { r3_a_expr_type_try(e, &mut base, &mut typmod, eb) }
    })?;
    Ok(base)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_att_typid(
    lay: *const SiftSrcLayoutC,
    att: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let t = unsafe { att_typid_impl(&*lay, att)? };
        // SAFETY: `out` is valid.
        unsafe { *out = t };
        Ok(())
    })
}

#[inline]
fn is_text_type(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | NAMEOID)
}

#[inline]
fn elem_list(l: &SiftSrcLeafC) -> bool {
    l.parent >= 0 || (l.kind == SCL_ARRAY && l.path.is_null())
}

unsafe fn datum_head(lay: &SiftSrcLayoutC, att: c_int) -> *const SiftSrcLeafC {
    let mut found: *const SiftSrcLeafC = ptr::null();
    for i in 0..(lay.nleaves as usize) {
        // SAFETY: `i < nleaves`.
        let l = unsafe { &*lay.leaf.add(i) };
        if l.attno != att || l.typid == 0 || l.scope || l.arrlen != 0 || elem_list(l) {
            continue;
        }
        if !found.is_null()
            || l.kind != SCL_SCALAR
            || !l.path.is_null()
            || l.noimage
            || l.lossy
            || l.astext
        {
            return ptr::null();
        }
        found = l;
    }
    found
}

unsafe fn datum_by_value(l: &SiftSrcLeafC, typid: u32) -> Result<bool, SiftError> {
    let mut base = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: queries `getBaseType` via `SIFT_HOST_TRY`.
        unsafe { r3_a_get_base_type_try(typid, &mut base, eb) }
    })?;
    if base == FLOAT4OID || base == FLOAT8OID {
        return Ok(l.vtype == SCV_F64);
    }
    if base == NUMERICOID {
        return Ok(l.vtype == SCV_I64);
    }
    if is_text_type(base) {
        return Ok(l.vtype == SCV_CODE);
    }
    if l.vtype == SCV_I32 {
        let mut tt: c_char = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: queries `get_typtype` via `SIFT_HOST_TRY`.
            unsafe { r3_a_get_typtype_try(base, &mut tt, eb) }
        })?;
        if tt == TYPTYPE_ENUM {
            return Ok(true);
        }
    }
    let ok_ty = matches!(
        base,
        BOOLOID
            | INT2OID
            | INT4OID
            | INT8OID
            | DATEOID
            | TIMEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | CASHOID
    );
    Ok(ok_ty && (l.vtype == SCV_I32 || l.vtype == SCV_I64))
}

unsafe fn leaf_serves(l: &SiftSrcLeafC, typid: u32, cls: c_int) -> Result<bool, SiftError> {
    if l.wide || l.arrhead {
        return Ok((cls as u32) == SAGG_C_DATUM && !l.noimage && l.vtype == SCV_CODE);
    }
    if (cls as u32) == SAGG_C_DATUM {
        // SAFETY: `l` is valid.
        return unsafe { datum_by_value(l, typid) };
    }
    Ok(match cls as u32 {
        SAGG_C_F64 => l.vtype == SCV_F64,
        SAGG_C_TEXT => l.vtype == SCV_CODE,
        SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL => l.vtype == SCV_I32 || l.vtype == SCV_I64,
        _ => false,
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_owns_rel(
    relid: u32,
    is_table: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates catalog lookup via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| r3_a_f1_owns_rel_try(relid, is_table, out, eb)) }
}

fn with_f1_rel<T>(
    relid: u32,
    is_table: bool,
    f: impl FnOnce(&SiftF1RelC) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut r = SiftF1RelC {
        rel: ptr::null_mut(),
        heap: ptr::null_mut(),
    };
    crate::guard::host_try(|eb| {
        // SAFETY: opens F1 relation via `SIFT_HOST_TRY`.
        unsafe { r3_a_f1_rel_open_try(relid, is_table, &mut r, eb) }
    })?;
    let res = f(&r);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: always closes relation handle.
    let close_st = unsafe { r3_a_f1_rel_close_try(&r, &mut eb) };
    let val = res?;
    if !close_st.is_ok() {
        return Err(err_from_buf(close_st, &eb));
    }
    Ok(val)
}

unsafe fn pg_alloc_typed<T>(n: usize, zero: bool) -> Result<*mut T, SiftError> {
    // SAFETY: allocates `n` elements in CurrentMemoryContext.
    Ok(unsafe { pg_alloc(ptr::null_mut(), n * size_of::<T>(), 8, zero)? } as *mut T)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe extern "C" fn sift_rs_f1_schema(
    relid: u32,
    is_table: bool,
    out: *mut SiftStoreSchemaC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        with_f1_rel(relid, is_table, |r| {
            let rd = sift_f1_reader_of(is_table);
            let mut lay_ptr: *const SiftSrcLayoutC = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: reads layout via `SIFT_HOST_TRY`.
                unsafe { r3_a_rd_layout_try(rd, r.rel, &mut lay_ptr, eb) }
            })?;
            // SAFETY: `lay_ptr` is non-null.
            let lay = unsafe { &*lay_ptr };
            let natts = lay.natts as usize;
            // SAFETY: allocates in CurrentMemoryContext.
            let atts = unsafe { pg_alloc_typed::<SiftStoreAttC>(natts.max(1), true)? };
            let mut has_jsonb = false;
            for a in 1..=lay.natts {
                // SAFETY: `lay` is valid.
                let l = unsafe { sift_f1_att_leaf(lay, a) };
                // SAFETY: `lay` is valid.
                let e = unsafe { sift_f1_att_expr(lay, a) };
                // SAFETY: `lay` is valid.
                let typid = unsafe { att_typid_impl(lay, a)? };
                let mut typmod = -1i32;
                if !e.is_null() {
                    let mut dummy_base = 0u32;
                    // SAFETY: queries `exprTypmod` via `SIFT_HOST_TRY`.
                    host_try(|eb| unsafe {
                        r3_a_expr_type_try(e, &mut dummy_base, &mut typmod, eb)
                    })?;
                }
                let mut sa = SiftStoreAttC {
                    attno: a as i16,
                    typid,
                    typmod,
                    vec_type: SVEC_DATUM as c_int,
                    scale: 0,
                    prec: 0,
                    is_jsonb: typid == JSONBOID,
                    is_wide: false,
                };
                if !sa.is_jsonb {
                    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                    if l.is_null() || unsafe { (*l).wide } {
                        sa.is_wide = !l.is_null();
                    } else {
                        // SAFETY: `l` is non-null.
                        let lr = unsafe { &*l };
                        match lr.vtype {
                            SCV_I32 => {
                                sa.vec_type = (if typid == BOOLOID {
                                    SVEC_BOOL
                                } else {
                                    SVEC_I32
                                }) as c_int;
                            }
                            SCV_I64 => {
                                sa.vec_type = (if typid == NUMERICOID {
                                    SVEC_DATUM
                                } else {
                                    SVEC_I64
                                }) as c_int;
                                sa.scale = lr.scale as i16;
                                sa.prec = if typid == NUMERICOID { 18 } else { 0 };
                            }
                            SCV_F64 => sa.vec_type = SVEC_F64 as c_int,
                            SCV_CODE => sa.vec_type = SVEC_STRVIEW as c_int,
                            _ => {}
                        }
                    }
                }
                has_jsonb |= sa.is_jsonb;
                // SAFETY: `a - 1 < natts`.
                unsafe { *atts.add((a - 1) as usize) = sa };
            }
            // leaf_map
            let nleaves = lay.nleaves as usize;
            // SAFETY: allocates schema arrays in CurrentMemoryContext.
            let sc = unsafe { pg_alloc(ptr::null_mut(), size_of::<SiftColSchema>(), 8, true)? }
                as *mut SiftColSchema;
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            let cols = unsafe {
                pg_alloc(
                    ptr::null_mut(),
                    nleaves.max(1) * size_of::<SiftColDef>(),
                    8,
                    true,
                )?
            } as *mut SiftColDef;
            // SAFETY: allocates arrays in CurrentMemoryContext.
            let (first, span, family, kinds, hints) = unsafe {
                (
                    pg_alloc_typed::<c_int>(natts + 1, false)?,
                    pg_alloc_typed::<c_int>(natts + 1, true)?,
                    pg_alloc_typed::<u32>(natts + 1, true)?,
                    pg_alloc_typed::<c_int>(nleaves.max(1), false)?,
                    pg_alloc_typed::<u8>(nleaves.max(1), true)?,
                )
            };
            // SAFETY: initializes `first` to `-1` and `sc`.
            unsafe {
                ptr::write_bytes(first, 0xFF, natts + 1);
                (*sc).ncols = lay.nleaves;
                (*sc).cols = cols;
            }
            for i in 0..nleaves {
                // SAFETY: `lay.leaf[i]` is valid.
                let l = unsafe { &*lay.leaf.add(i) };
                let store = if l.wide {
                    SIFT_COLS_STR
                } else if l.vtype == SCV_F64 {
                    SIFT_COLS_F8
                } else if l.vtype == SCV_CODE {
                    SIFT_COLS_STR
                } else {
                    SIFT_COLS_INT
                };
                let col_type = if l.typid != 0 {
                    // SAFETY: pure OID mapping.
                    unsafe { r3_a_col_type_of_oid(l.typid) }
                } else {
                    SIFT_COLT_OTHER
                };
                let path_ptr = if !l.colpath.is_null() {
                    l.colpath
                } else if l.arrhead {
                    c"path".as_ptr()
                } else {
                    c"".as_ptr()
                };
                let mut cd = SiftColDef {
                    id: l.id as i16,
                    parent: l.parent as i16,
                    kind: if l.kind == SCL_SCALAR {
                        SIFT_COLK_SCALAR
                    } else {
                        SIFT_COLK_GROUP
                    },
                    store,
                    flags: (if l.lossy { SIFT_COLD_LOSSY } else { 0 })
                        | (if l.astext { SIFT_COLD_ASTEXT } else { 0 }),
                    attno: l.attno as i16,
                    col_type,
                    path: path_ptr,
                    scale: l.scale as u8,
                    lanes: 0,
                    lane: 0,
                    name: ptr::null(),
                };
                let ck = if l.vtype == SCV_F64 {
                    SIFT_CELL_F8
                } else if l.vtype == SCV_CODE {
                    SIFT_CELL_STR
                } else {
                    SIFT_CELL_INT
                };
                if l.attno >= 1 && l.attno <= lay.natts && !l.scope {
                    let mut nm: *mut c_char = ptr::null_mut();
                    // SAFETY: queries `get_attname` via `SIFT_HOST_TRY`.
                    host_try(|eb| unsafe {
                        r3_a_get_attname_try(relid, l.attno as i16, &mut nm, eb)
                    })?;
                    cd.name = nm;
                    let ai = l.attno as usize;
                    // SAFETY: `ai <= natts`.
                    unsafe {
                        let f = *first.add(ai);
                        let fi = if f < 0 { i as c_int } else { f };
                        *first.add(ai) = fi;
                        *span.add(ai) = (i as c_int) - fi + 1;
                    }
                }
                // SAFETY: `i < nleaves`.
                unsafe {
                    *cols.add(i) = cd;
                    *kinds.add(i) = ck as c_int;
                }
            }
            for a in 1..=natts {
                // SAFETY: `atts[a - 1]` is valid.
                let typid = unsafe { (*atts.add(a - 1)).typid };
                let mut fam = 0u32;
                crate::guard::host_try(|eb| {
                    // SAFETY: queries default btree opfamily via `SIFT_HOST_TRY`.
                    unsafe { r3_a_att_opfamily_try(typid, &mut fam, eb) }
                })?;
                // SAFETY: `a <= natts`.
                unsafe { *family.add(a) = fam };
            }
            // SAFETY: writes `out`.
            unsafe {
                *out = SiftStoreSchemaC {
                    natts: lay.natts,
                    is_table,
                    has_jsonb,
                    atts,
                    leaves: sc,
                    att_first: first,
                    att_nleaves: span,
                    att_opfamily: family,
                    leaf_kinds: kinds,
                    leaf_hints: hints,
                };
            }
            Ok(())
        })?;
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe extern "C" fn sift_rs_f1_stats(
    relid: u32,
    is_table: bool,
    out: *mut SiftStoreStatsC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        with_f1_rel(relid, is_table, |r| {
            // SAFETY: reads F1 relation stats and writes `out`.
            unsafe {
                let mut st_src: SiftSrcStatsC = core::mem::zeroed();
                let rd = sift_f1_reader_of(is_table);
                host_try(|eb| r3_a_rd_stats_try(rd, r.rel, &mut st_src, eb))?;
                let reltuples = r3_a_rel_tuples(r.heap);
                let stored_bytes = if is_table {
                    let mut sz = 0u64;
                    host_try(|eb| r3_a_table_relation_size_try(r.heap, &mut sz, eb))?;
                    sz
                } else {
                    st_src.bytes as u64
                };
                *out = SiftStoreStatsC {
                    live_rows: if reltuples >= 0.0 {
                        reltuples
                    } else {
                        st_src.nrows
                    },
                    stored_bytes,
                    allvis_frac: st_src.allvisible_frac.clamp(0.0, 1.0),
                    row_frac: st_src.row_frac,
                    pad_32: 0,
                };
            }
            Ok(())
        })?;
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_leaf_holds(
    relid: u32,
    is_table: bool,
    att: c_int,
    cls: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let holds = with_f1_rel(relid, is_table, |r| {
            let rd = sift_f1_reader_of(is_table);
            let mut lay_ptr: *const SiftSrcLayoutC = ptr::null();
            // SAFETY: reads layout via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { r3_a_rd_layout_try(rd, r.rel, &mut lay_ptr, eb) })?;
            // SAFETY: `lay_ptr` is valid.
            let lay = unsafe { &*lay_ptr };
            let doc_ok = (cls as u32) == SAGG_C_DATUM
                && att >= 1
                && att <= lay.natts
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                && unsafe { att_typid_impl(lay, att)? } == JSONBOID
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                && unsafe { sift_f1_att_heap_column(lay, att) } != 0;
            if doc_ok {
                return Ok(true);
            }
            let l = if (cls as u32) == SAGG_C_DATUM {
                // SAFETY: `lay` is valid.
                unsafe { datum_head(lay, att) }
            } else {
                // SAFETY: `lay` is valid.
                unsafe { sift_f1_att_leaf(lay, att) }
            };
            if l.is_null() {
                return Ok(false);
            }
            // SAFETY: `lay` and `l` are valid.
            let typid = unsafe { att_typid_impl(lay, att)? };
            // SAFETY: `l` is valid.
            if !unsafe { leaf_serves(&*l, typid, cls)? } {
                return Ok(false);
            }
            if att >= SIFT_AGG_JLEAF_VATT {
                return Ok(true);
            }
            // SAFETY: zero-init `SiftSrcStatsC`.
            let mut st_src: SiftSrcStatsC = unsafe { core::mem::zeroed() };
            // SAFETY: reads stats via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { r3_a_rd_stats_try(rd, r.rel, &mut st_src, eb) })?;
            // SAFETY: `l.id` is a valid leaf index.
            Ok(!st_src.ovf[unsafe { (*l).id } as usize])
        })?;
        // SAFETY: `out` is valid.
        unsafe { *out = holds };
        Ok(())
    })
}

pub(crate) mod open;
pub use open::*;

pub mod batch;
pub mod elem;
pub mod member;
pub mod par;
pub mod prune;
pub mod sel;
#[cfg(feature = "testing")]
pub mod test_query;
pub mod wide;
pub mod widescan;
pub mod zone;
