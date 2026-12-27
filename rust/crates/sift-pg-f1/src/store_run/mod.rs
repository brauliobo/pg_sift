//! Live C-ABI cutover for `src/col/f1/store_ops.c` (metadata, schema, stats, open, close).

use crate::common::host_out;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLD_LOSSY, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_OTHER,
};
use sift_abi::pg::{
    BOOLOID, BPCHAROID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID,
    NAMEOID, NUMERICOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::src::{SiftAggInputC, SiftF1SrcC};
use crate::abi::ws::{
    CASHOID, JSON_LEAF_ATTR_BASE, PG_ENUM_TYPE_KIND, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64,
    SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SCL_ARRAY, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32,
    SCV_I64, SIFT_AGG_SCORE_ATTNO, SIFT_F1_JSON_HELD, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_PRESENT,
    SIFT_F1_JSON_TYPE, SIFT_F1_JSON_VALUE, SIFT_SRC_MAX_BOUNDS, SIFT_VEC_ALIGN, SIFT_VEC_PAD,
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW, SiftF1ElemSpecC,
    SiftF1RangeC, SiftF1RelC, SiftF1ScanC, SiftF1SrcElemsC, SiftSrcBoundC, SiftStoreAttC,
    SiftStoreSchemaC, SiftStoreStatsC, SiftStrViewC, SiftVexprMaskInC, allocset_create,
    att_opfamily_try, delta_close_try, delta_open_try, expr_type_try, expr_var_attno,
    f1_close_pg_try, f1_found_leaf_try, f1_idx_reader_ptr, f1_init_source_base, f1_open_estate,
    f1_owns_rel_try, f1_rel_close_try, f1_rel_open_try, f1_tbl_reader_ptr, get_attname_try,
    get_base_type_try, get_typlenbyval_try, get_typtype_try, list_length, list_nth,
    open_reader_key_range_try, rd_elems, rd_layout_try, rd_open_try, rd_select, rd_stats_try,
    rd_super, rel_tuples, sift_r3_mcxt_switch, src_open_mid_try, src_open_post_try,
    src_open_pre_try, srcfold_bounds_try, store_ops_register, table_relation_size_try,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{err_from_buf, invariant_err};
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::reader::f1_idx_open_keys_impl;
use crate::store_run::elem::f1_elems_new_impl;
use crate::store_run::member::f1_member_new_impl;
use crate::store_run::member::sift_f1_member_bind;
use crate::store_run::member::sift_f1_member_leaf;
use crate::store_run::member::sift_f1_member_text;
use crate::store_run::prune::f1_src_prune_begin_impl;
use crate::table::col::api::{SiftColDef, SiftColSchema};

use crate::abi::consts_shared::{SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT};
const SIFT_AGG_JTYPE_VATT: c_int = SIFT_AGG_JVIRT_VATT;
use crate::abi::consts_shared::{SIFT_AGG_JHELD_VATT, SIFT_AGG_JPRES_VATT, SIFT_AGG_JTEXT_VATT};

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};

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
fn doc_leaf(lay: &SiftSrcLayoutC, att: c_int) -> *const SiftSrcLeafC {
    if att < JSON_LEAF_ATTR_BASE || vatt_is_json(att) {
        return ptr::null();
    }
    let idx = att - JSON_LEAF_ATTR_BASE;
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lay_ref = &*lay;
        if att >= JSON_LEAF_ATTR_BASE {
            let found = doc_leaf(lay_ref, att);
            if !found.is_null() && (*found).parent < 0 {
                return found;
            }
            return ptr::null();
        }
        let mut found: *const SiftSrcLeafC = ptr::null();
        for l in sift_pg_base::guard::opt_slice(lay_ref.leaf, lay_ref.nleaves as usize) {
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
}

/// Direct infallible C-ABI export of `sift_f1_att_expr`.
///
/// # Safety
/// `lay` must be a valid `SiftSrcLayout*`.
pub unsafe fn sift_f1_att_expr(lay: *const SiftSrcLayoutC, att: c_int) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let exprs = (*lay).attexprs;
        let len = list_length(exprs.cast());
        if att >= 1 && att <= len {
            list_nth(exprs.cast(), att - 1)
        } else {
            ptr::null_mut()
        }
    }
}

/// Direct infallible C-ABI export of `sift_f1_att_heap_column`.
///
/// # Safety
/// `lay` must be a valid `SiftSrcLayout*`.
pub unsafe fn sift_f1_att_heap_column(lay: *const SiftSrcLayoutC, att: c_int) -> i16 {
    // SAFETY: `lay` is valid.
    let e = unsafe { sift_f1_att_expr(lay, att) };
    // SAFETY: inspects PG `NodeTag` and `Var.varattno`.
    unsafe { expr_var_attno(e) }
}

/// Direct infallible C-ABI export of `sift_f1_reader_of`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_reader_of(is_table: bool) -> *const c_void {
    if is_table {
        f1_tbl_reader_ptr()
    } else {
        f1_idx_reader_ptr()
    }
}

/// Direct C-ABI export of `sift_f1_store_ops_init`.
pub fn sift_f1_store_ops_init() {
    // SAFETY: registers static `f1_store_ops` during `_PG_init`.
    unsafe { store_ops_register() };
}

fn att_typid_impl(lay: &SiftSrcLayoutC, att: c_int) -> Result<u32, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let e = sift_f1_att_expr(lay, att);
        let l = doc_leaf(lay, att);
        if !l.is_null() {
            return Ok((*l).typid);
        }
        if e.is_null() {
            return Ok(0);
        }
        let mut base = 0u32;
        host_out(-1i32, |output, err| {
            expr_type_try(e, &mut base, output, err)
        })?;
        Ok(base)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_f1_att_typid(
    lay: *const SiftSrcLayoutC,
    att: c_int,
    out: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let t = unsafe { att_typid_impl(&*lay, att)? };
    // SAFETY: `out` is valid.
    unsafe { *out = t };
    Ok(())
}

#[inline]
fn is_text_type(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | NAMEOID)
}

#[inline]
fn elem_list(l: &SiftSrcLeafC) -> bool {
    l.parent >= 0 || (l.kind == SCL_ARRAY && l.path.is_null())
}

fn datum_head(lay: &SiftSrcLayoutC, att: c_int) -> *const SiftSrcLeafC {
    let mut found: *const SiftSrcLeafC = ptr::null();
    for l in unsafe { sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves as usize) } {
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

fn datum_by_value(l: &SiftSrcLeafC, typid: u32) -> Result<bool, SiftError> {
    let base = get_base_type_try(typid)?;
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
        let tt = get_typtype_try(base)?;
        if tt == PG_ENUM_TYPE_KIND {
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

fn leaf_serves(l: &SiftSrcLeafC, typid: u32, cls: c_int) -> Result<bool, SiftError> {
    if l.wide || l.arrhead {
        return Ok((cls as u32) == SAGG_C_DATUM && !l.noimage && l.vtype == SCV_CODE);
    }
    if (cls as u32) == SAGG_C_DATUM {
        return datum_by_value(l, typid);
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
pub unsafe fn sift_rs_f1_owns_rel(
    relid: u32,
    is_table: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates catalog lookup via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| f1_owns_rel_try(relid, is_table, out, eb)) }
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
    // SAFETY: opens F1 relation via `SIFT_HOST_TRY`.
    unsafe { f1_rel_open_try(relid, is_table, &mut r) }?;
    let res = f(&r);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: always closes relation handle.
    let close_st = unsafe { f1_rel_close_try(&r, &mut eb) };
    let val = res?;
    if !close_st.is_ok() {
        return Err(err_from_buf(close_st, &eb));
    }
    Ok(val)
}

fn pg_alloc_typed<T>(n: usize, zero: bool) -> Result<*mut T, SiftError> {
    // SAFETY: allocates `n` elements in CurrentMemoryContext.
    Ok(unsafe { pg_alloc(ptr::null_mut(), n * size_of::<T>(), 8, zero)? } as *mut T)
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_schema(
    relid: u32,
    is_table: bool,
    out: *mut SiftStoreSchemaC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        with_f1_rel(relid, is_table, |r| {
            let rd = sift_f1_reader_of(is_table);
            let lay_ptr = rd_layout_try(rd, r.rel)?;
            let lay = &*lay_ptr;
            let natts = lay.natts as usize;
            let atts = pg_alloc_typed::<SiftStoreAttC>(natts.max(1), true)?;
            let mut has_jsonb = false;
            for a in 1..=lay.natts {
                let l = sift_f1_att_leaf(lay, a);
                let e = sift_f1_att_expr(lay, a);
                let typid = att_typid_impl(lay, a)?;
                let mut typmod = -1i32;
                if !e.is_null() {
                    host_out(0u32, |output, eb| expr_type_try(e, output, &mut typmod, eb))?;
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
                    if l.is_null() || (*l).wide {
                        sa.is_wide = !l.is_null();
                    } else {
                        let lr = &*l;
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
                *atts.add((a - 1) as usize) = sa;
            }
            // leaf_map
            let nleaves = lay.nleaves as usize;
            let sc = pg_alloc(ptr::null_mut(), size_of::<SiftColSchema>(), 8, true)?
                as *mut SiftColSchema;
            let cols = pg_alloc(
                ptr::null_mut(),
                nleaves.max(1) * size_of::<SiftColDef>(),
                8,
                true,
            )? as *mut SiftColDef;
            let (first, span, family, kinds, hints) = (
                pg_alloc_typed::<c_int>(natts + 1, false)?,
                pg_alloc_typed::<c_int>(natts + 1, true)?,
                pg_alloc_typed::<u32>(natts + 1, true)?,
                pg_alloc_typed::<c_int>(nleaves.max(1), false)?,
                pg_alloc_typed::<u8>(nleaves.max(1), true)?,
            );

            ptr::write_bytes(first, 0xFF, natts + 1);
            (*sc).ncols = lay.nleaves;
            (*sc).cols = cols;

            for (i, l) in sift_pg_base::guard::opt_slice(lay.leaf, nleaves)
                .iter()
                .enumerate()
            {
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
                    crate::host::sift_col_type_of_oid(l.typid)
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
                    let nm = get_attname_try(relid, l.attno as i16)?;
                    cd.name = nm;
                    let ai = l.attno as usize;

                    let f = *first.add(ai);
                    let fi = if f < 0 { i as c_int } else { f };
                    *first.add(ai) = fi;
                    *span.add(ai) = (i as c_int) - fi + 1;
                }

                *cols.add(i) = cd;
                *kinds.add(i) = ck as c_int;
            }
            for a in 1..=natts {
                let typid = (*atts.add(a - 1)).typid;
                let fam = att_opfamily_try(typid)?;
                *family.add(a) = fam;
            }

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

            Ok(())
        })?;
        *ok_out = true;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_stats(
    relid: u32,
    is_table: bool,
    out: *mut SiftStoreStatsC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        with_f1_rel(relid, is_table, |r| {
            let mut st_src: SiftSrcStatsC = core::mem::zeroed();
            let rd = sift_f1_reader_of(is_table);
            rd_stats_try(rd, r.rel, &mut st_src)?;
            let reltuples = rel_tuples(r.heap.cast());
            let stored_bytes = if is_table {
                let sz = table_relation_size_try(r.heap)?;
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

            Ok(())
        })?;
        *ok_out = true;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_f1_leaf_holds(
    relid: u32,
    is_table: bool,
    att: c_int,
    cls: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let holds = with_f1_rel(relid, is_table, |r| {
            let rd = sift_f1_reader_of(is_table);
            let lay_ptr = rd_layout_try(rd, r.rel)?;
            let lay = &*lay_ptr;
            let doc_ok = (cls as u32) == SAGG_C_DATUM
                && att >= 1
                && att <= lay.natts
                && att_typid_impl(lay, att)? == JSONBOID
                && sift_f1_att_heap_column(lay, att) != 0;
            if doc_ok {
                return Ok(true);
            }
            let l = if (cls as u32) == SAGG_C_DATUM {
                datum_head(lay, att)
            } else {
                sift_f1_att_leaf(lay, att)
            };
            if l.is_null() {
                return Ok(false);
            }
            let typid = att_typid_impl(lay, att)?;
            if !leaf_serves(&*l, typid, cls)? {
                return Ok(false);
            }
            if att >= JSON_LEAF_ATTR_BASE {
                return Ok(true);
            }
            let mut st_src: SiftSrcStatsC = core::mem::zeroed();
            rd_stats_try(rd, r.rel, &mut st_src)?;
            Ok(!st_src.ovf[(*l).id as usize])
        })?;
        *out = holds;
        Ok(())
    }
}

pub(crate) mod open;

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
