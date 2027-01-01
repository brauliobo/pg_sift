use crate::abi::consts_shared::{SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT};
use crate::abi::src::{SiftAggInputC, SiftF1SrcC};
use crate::abi::ws::{
    CASHOID, JSON_LEAF_ATTR_BASE, PG_ENUM_TYPE_KIND, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64,
    SAGG_C_TEXT, SCL_ARRAY, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_AGG_SCORE_ATTNO, SIFT_F1_JSON_HELD,
    SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_PRESENT, SIFT_F1_JSON_TYPE, SIFT_F1_JSON_VALUE, SIFT_SRC_MAX_BOUNDS,
    SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW,
    SiftF1ElemSpecC, SiftF1RangeC, SiftF1RelC, SiftF1ScanC, SiftF1SrcElemsC, SiftSrcBoundC, SiftStoreAttC,
    SiftStoreSchemaC, SiftStoreStatsC, SiftStrViewC, SiftVexprMaskInC, att_opfamily_try, delta_close_try,
    f1_close_pg_try, f1_init_source_base, f1_rel_close_try, f1_rel_open_try, get_base_type_try, get_typlenbyval_try,
    get_typtype_try, rd_layout_try, rd_open_try, rd_stats_try, rel_tuples, src_open_mid_try, src_open_post_try,
    srcfold_bounds_try, store_ops_register, table_relation_size_try,
};
use crate::common::invariant_err;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::reader::f1_idx_open_keys_impl;
use crate::store_run::elem::f1_elems_new_impl;
use crate::store_run::prune::f1_src_prune_begin_impl;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLD_LOSSY, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_OTHER,
};
use sift_abi::pg::{
    BOOLOID, BPCHAROID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NAMEOID, NUMERICOID,
    TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::Expr;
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
    }) as i32
}
#[inline]
fn doc_leaf(lay: &SiftSrcLayoutC, att: c_int) -> Option<(c_int, &SiftSrcLeafC)> {
    if att < JSON_LEAF_ATTR_BASE || vatt_is_json(att) {
        return None;
    }
    let idx = att - JSON_LEAF_ATTR_BASE;
    let leaves = unsafe { opt_slice(lay.leaf, lay.nleaves.max(0) as usize) };
    leaves.get(idx as usize).map(|l| (idx, l))
}
pub(crate) fn indexed_leaf(lay: &SiftSrcLayoutC, att: c_int, datum: bool) -> Option<(c_int, &SiftSrcLeafC)> {
    if !datum && att >= JSON_LEAF_ATTR_BASE {
        return doc_leaf(lay, att).filter(|(_, l)| l.parent < 0);
    }
    let leaves = unsafe { opt_slice(lay.leaf, lay.nleaves.max(0) as usize) };
    let mut matches = leaves
        .iter()
        .enumerate()
        .filter(|(_, l)| l.attno == att && l.typid != 0 && !l.scope && (!datum || (l.arrlen == 0 && !elem_list(l))));
    let (index, l) = matches.next()?;
    let held = if datum { !l.noimage } else { l.parent < 0 && !l.arrhead && l.arrlen == 0 };
    (held && l.kind == SCL_SCALAR && l.path.is_null() && !l.lossy && !l.astext && matches.next().is_none())
        .then_some((index as c_int, l))
}
pub(crate) fn sift_f1_att_leaf(lay: &SiftSrcLayoutC, att: c_int) -> Option<&SiftSrcLeafC> {
    indexed_leaf(lay, att, false).map(|(_, l)| l)
}
pub(crate) fn sift_f1_att_expr(lay: &SiftSrcLayoutC, att: c_int) -> Option<PgRef<'_, Expr>> {
    if att < 1 {
        return None;
    }
    unsafe { PgListRef::from_raw(lay.attexprs.cast()).get((att - 1) as usize) }
}
pub(crate) fn sift_f1_att_heap_column(lay: &SiftSrcLayoutC, att: c_int) -> i16 {
    sift_f1_att_expr(lay, att)
        // SAFETY: the expression lives with its layout.
        .map_or(0, |e| unsafe { sift_pg_base::pg::ast::var_info(e.as_ptr().cast()).map_or(0, |v| v.varattno) })
}
impl SiftF1SrcC {
    fn reader(&self) -> &'static crate::leaf::reader_vtables::SiftF1ReaderOpsC {
        reader_for(self.r#in.is_table)
    }
}
pub(crate) fn reader_for(is_table: bool) -> &'static crate::leaf::reader_vtables::SiftF1ReaderOpsC {
    if is_table {
        // SAFETY: both immutable tables implement the same repr(C) reader ABI, with typed data pointers.
        unsafe { &*ptr::from_ref(&crate::dml::reader_io::TABLE_READER).cast() }
    } else {
        &crate::leaf::reader_vtables::sift_f1_idx_reader
    }
}
pub extern "C" fn sift_f1_reader_of(is_table: bool) -> *const sift_abi::handles::SiftF1ReaderOps {
    ptr::from_ref(reader_for(is_table)).cast()
}
pub fn sift_f1_store_ops_init() {
    store_ops_register();
}
/// The type and typmod of an expression of a layout.
fn expr_type(e: PgRef<'_, Expr>) -> Result<(u32, i32), SiftError> {
    // SAFETY: the expression is live.
    let c = crate::leaf::pg::run(|err| unsafe { crate::leaf::pg::raw::expr_type_info(e.as_ptr().cast(), err) })?;
    Ok((c.0 as u32, c.1 as i32))
}
pub(crate) fn att_typid_impl(lay: &SiftSrcLayoutC, att: c_int) -> Result<u32, SiftError> {
    if let Some((_, leaf)) = doc_leaf(lay, att) {
        return Ok(leaf.typid);
    }
    let Some(e) = sift_f1_att_expr(lay, att) else { return Ok(0) };
    Ok(expr_type(e)?.0)
}
#[inline]
fn is_text_type(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | NAMEOID)
}
#[inline]
fn elem_list(l: &SiftSrcLeafC) -> bool {
    l.parent >= 0 || (l.kind == SCL_ARRAY && l.path.is_null())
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
        BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID | CASHOID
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
fn with_f1_rel<T>(
    relid: u32,
    is_table: bool,
    f: impl FnOnce(&SiftF1RelC) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let r = f1_rel_open_try(relid, is_table)?;
        let res = f(&r);
        let close_res = f1_rel_close_try(&r);
        let val = res?;
        close_res?;
        Ok(val)
    }
}
pub(crate) unsafe fn sift_rs_f1_schema(relid: u32, is_table: bool) -> Result<SiftStoreSchemaC, SiftError> {
    unsafe {
        with_f1_rel(relid, is_table, |r| {
            let rd = reader_for(is_table);
            let lay_ptr = rd_layout_try(rd, r.rel)?;
            let lay = &*lay_ptr;
            let natts = lay.natts as usize;
            let atts = alloc_typed::<SiftStoreAttC>(natts.max(1), true)?;
            let atts_sl = sift_pg_base::guard::opt_slice_mut(atts, natts);
            let mut has_jsonb = false;
            for a in 1..=lay.natts {
                let l = sift_f1_att_leaf(lay, a);
                let e = sift_f1_att_expr(lay, a);
                let typid = att_typid_impl(lay, a)?;
                let typmod = if let Some(e) = e { expr_type(e)?.1 } else { -1i32 };
                let mut sa = SiftStoreAttC {
                    attno: a as i16,
                    typid,
                    typmod,
                    vec_type: SVEC_DATUM as i32,
                    scale: 0,
                    prec: 0,
                    is_jsonb: typid == JSONBOID,
                    is_wide: false,
                };
                if !sa.is_jsonb {
                    sa.is_wide = l.is_some_and(|l| l.wide);
                    if let Some(lr) = l.filter(|l| !l.wide) {
                        match lr.vtype {
                            SCV_I32 => {
                                sa.vec_type = (if typid == BOOLOID { SVEC_BOOL } else { SVEC_I32 }) as i32;
                            }
                            SCV_I64 => {
                                sa.vec_type = (if typid == NUMERICOID { SVEC_DATUM } else { SVEC_I64 }) as i32;
                                sa.scale = lr.scale as i16;
                                sa.prec = if typid == NUMERICOID { 18 } else { 0 };
                            }
                            SCV_F64 => sa.vec_type = SVEC_F64 as i32,
                            SCV_CODE => sa.vec_type = SVEC_STRVIEW as i32,
                            _ => {}
                        }
                    }
                }
                has_jsonb |= sa.is_jsonb;
                atts_sl[(a - 1) as usize] = sa;
            }
            let nleaves = lay.nleaves as usize;
            let sc = alloc_typed::<SiftColSchema>(1, true)?;
            let cols = alloc_typed::<SiftColDef>(nleaves.max(1), true)?;
            let (first, span, family, kinds, hints) = (
                alloc_typed::<c_int>(natts + 1, false)?,
                alloc_typed::<c_int>(natts + 1, true)?,
                alloc_typed::<u32>(natts + 1, true)?,
                alloc_typed::<c_int>(nleaves.max(1), false)?,
                alloc_typed::<u8>(nleaves.max(1), true)?,
            );
            sift_pg_base::zero::fill_bytes(first, 0xFF, natts + 1);
            *sc = SiftColSchema::from_parts(
                lay.nleaves,
                0,
                sift_pg_base::abi::shared_types::ColSchemaFlags::default(),
                cols,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            );
            let (first_sl, span_sl, family_sl, cols_sl, kinds_sl) = (
                sift_pg_base::guard::opt_slice_mut(first, natts + 1),
                sift_pg_base::guard::opt_slice_mut(span, natts + 1),
                sift_pg_base::guard::opt_slice_mut(family, natts + 1),
                sift_pg_base::guard::opt_slice_mut(cols, nleaves),
                sift_pg_base::guard::opt_slice_mut(kinds, nleaves),
            );
            for (i, l) in opt_slice(lay.leaf, nleaves).iter().enumerate() {
                let store = if l.wide {
                    SIFT_COLS_STR
                } else if l.vtype == SCV_F64 {
                    SIFT_COLS_F8
                } else if l.vtype == SCV_CODE {
                    SIFT_COLS_STR
                } else {
                    SIFT_COLS_INT
                };
                let col_type = if l.typid != 0 { crate::host::sift_col_type_of_oid(l.typid) } else { SIFT_COLT_OTHER };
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
                    kind: if l.kind == SCL_SCALAR { SIFT_COLK_SCALAR } else { SIFT_COLK_GROUP },
                    store,
                    flags: (if l.lossy { SIFT_COLD_LOSSY } else { 0 }) | (if l.astext { SIFT_COLD_ASTEXT } else { 0 }),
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
                    let nm = sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_agg_exec::abi::pg_sys::get_attname(relid, l.attno as i16, false)
                    })?;
                    cd.name = nm;
                    let ai = l.attno as usize;
                    let f = first_sl[ai];
                    let fi = if f < 0 { i as i32 } else { f };
                    first_sl[ai] = fi;
                    span_sl[ai] = (i as i32) - fi + 1;
                }
                cols_sl[i] = cd;
                kinds_sl[i] = ck as i32;
            }
            for a in 1..=natts {
                family_sl[a] = att_opfamily_try(atts_sl[a - 1].typid)?;
            }
            Ok(SiftStoreSchemaC {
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
            })
        })
    }
}
pub(crate) unsafe fn sift_rs_f1_stats(relid: u32, is_table: bool) -> Result<SiftStoreStatsC, SiftError> {
    unsafe {
        with_f1_rel(relid, is_table, |r| {
            let mut st_src: SiftSrcStatsC = FromZeros::new_zeroed();
            let rd = reader_for(is_table);
            rd_stats_try(rd, r.rel, &mut st_src)?;
            let heap = &*r.heap;
            let reltuples = rel_tuples(heap);
            let stored_bytes = if is_table { table_relation_size_try(heap)? } else { st_src.bytes as u64 };
            Ok(SiftStoreStatsC {
                live_rows: if reltuples >= 0.0 { reltuples } else { st_src.nrows },
                stored_bytes,
                allvis_frac: st_src.allvisible_frac.clamp(0.0, 1.0),
                row_frac: st_src.row_frac,
                pad_32: 0,
            })
        })
    }
}
pub unsafe fn sift_rs_f1_leaf_holds(relid: u32, is_table: bool, att: c_int, cls: c_int) -> Result<bool, SiftError> {
    unsafe {
        with_f1_rel(relid, is_table, |r| {
            let rd = reader_for(is_table);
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
            let Some((_, l)) = indexed_leaf(lay, att, cls as u32 == SAGG_C_DATUM) else { return Ok(false) };
            let typid = att_typid_impl(lay, att)?;
            if !leaf_serves(l, typid, cls)? {
                return Ok(false);
            }
            if att >= JSON_LEAF_ATTR_BASE {
                return Ok(true);
            }
            let mut st_src: SiftSrcStatsC = FromZeros::new_zeroed();
            rd_stats_try(rd, r.rel, &mut st_src)?;
            Ok(!st_src.ovf[l.id as usize])
        })
    }
}
pub mod batch;
pub mod elem;
pub mod member;
pub(crate) mod open;
pub mod par;
pub mod prune;
pub mod sel;
mod shape;
#[cfg(feature = "testing")]
pub mod test_query;
pub mod wide;
pub mod widescan;
pub mod zone;
