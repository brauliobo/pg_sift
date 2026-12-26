//! Live C-ABI cutover for `src/agg/explain.h` and WHERE bounds in `src/agg/vexpr.h`
//! (replaces `src/host_pg/agg_exec_explain.c`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_agg_vexpr::explain::{
    ExplainOp, build_lookup_reads_ops, explain_join_tag, format_grouping_sets_text,
    format_rows_counted,
};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg1_exec_ffi::group_sets::sift_agg_spec_fold_set;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_core_ffi::host_cb::{pg_children, pg_op};

use super::{
    CoreAArgs, SAGG_COUNT_ROWS, SAGG_SRC_ATTR, ca_op, cstring_lossy, pg_bms_next, pg_lappend,
    pg_list_len, pg_list_nth, pg_list_nth_int, pg_strdup_cx, rs_out, rs_void,
};

const SIFT_AGG_JTYPE_VATT: i16 = 3 << 13;
use crate::abi::consts::RTE_SUBQUERY;
const RTE_FUNCTION: u32 = 3;

pub(crate) fn cstr_owned(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

pub(crate) fn explain_meta(es: *mut c_void) -> Result<(bool, bool, bool, bool), SiftError> {
    let a = super::ca_call(20, 5, 0, es, ptr::null_mut())?;
    Ok((a.b[0], a.b[1], a.b[2], a.b[3]))
}

pub(crate) fn explain_text(es: *mut c_void, prop: &str, val: &str) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let v = cstring_lossy(val);
    let mut a = CoreAArgs::default();
    a.w[0] = 1;
    a.p[0] = es;
    a.p[1] = p.as_ptr().cast_mut().cast();
    a.p[2] = v.as_ptr().cast_mut().cast();
    ca_op(20, &mut a)
}

fn explain_int(es: *mut c_void, prop: &str, unit: Option<&str>, val: i64) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let u = unit.map(cstring_lossy);
    let mut a = CoreAArgs::default();
    a.w[0] = 2;
    a.p[0] = es;
    a.p[1] = p.as_ptr().cast_mut().cast();
    a.p[2] = u
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.i[0] = val;
    ca_op(20, &mut a)
}

pub(crate) fn explain_uint(
    es: *mut c_void,
    prop: &str,
    unit: Option<&str>,
    val: u64,
) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let u = unit.map(cstring_lossy);
    let mut a = CoreAArgs::default();
    a.w[0] = 2;
    a.b[0] = true;
    a.p[0] = es;
    a.p[1] = p.as_ptr().cast_mut().cast();
    a.p[2] = u
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.u[0] = val;
    ca_op(20, &mut a)
}

pub(crate) fn explain_list(
    es: *mut c_void,
    prop: &str,
    list: *mut c_void,
    nested: bool,
) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let mut a = CoreAArgs::default();
    a.w[0] = 4;
    a.b[0] = nested;
    a.p[0] = es;
    a.p[1] = p.as_ptr().cast_mut().cast();
    a.p[2] = list;
    ca_op(20, &mut a)
}

pub(crate) fn emit_explain_ops(es: *mut c_void, ops: &[ExplainOp]) -> Result<(), SiftError> {
    for op in ops {
        match op {
            ExplainOp::OpenGroup { label, labeled } => {
                let l = cstring_lossy(label);
                let _ =
                    super::ca_call_b(20, 0, 0, es, l.as_ptr().cast_mut().cast(), *labeled, false)?;
            }
            ExplainOp::CloseGroup { label, labeled } => {
                let l = cstring_lossy(label);
                let _ =
                    super::ca_call_b(20, 0, 0, es, l.as_ptr().cast_mut().cast(), *labeled, true)?;
            }
            ExplainOp::PropText { prop, val } => explain_text(es, prop, val)?,
            ExplainOp::PropInt { prop, unit, val } => explain_int(es, prop, unit.as_deref(), *val)?,
            ExplainOp::PropUInt { prop, unit, val } => {
                explain_uint(es, prop, unit.as_deref(), *val)?
            }
            ExplainOp::PropFloat {
                prop,
                unit,
                val,
                ndigits,
            } => {
                let p = cstring_lossy(prop);
                let u = unit.as_deref().map(cstring_lossy);
                let mut a = CoreAArgs::default();
                a.w[0] = 3;
                a.p[0] = es;
                a.p[1] = p.as_ptr().cast_mut().cast();
                a.p[2] = u
                    .as_ref()
                    .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
                a.f[0] = *val;
                a.s[0] = *ndigits;
                ca_op(20, &mut a)?;
            }
        }
    }
    Ok(())
}

#[inline]
pub(crate) unsafe fn spec_part_oid(spec: &CSiftAggSpec, k: usize) -> u32 {
    if spec.nparts > 0 {
        // SAFETY: `spec.part_index` covers `spec.nparts` entries.
        unsafe { *spec.part_index.add(k) }
    } else {
        spec.relid
    }
}

#[inline]
pub(crate) unsafe fn spec_part_is_table(spec: &CSiftAggSpec, k: usize) -> bool {
    if spec.nparts > 0 {
        // SAFETY: `spec.part_is_table` covers `spec.nparts` entries.
        unsafe { *spec.part_is_table.add(k) }
    } else {
        spec.is_table
    }
}

fn reads_json_type(node: *const c_void) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let mut stack = vec![node as usize as u64];
    while let Some(cur) = stack.pop() {
        if cur == 0 {
            continue;
        }
        if pg_op(9, cur, 0, 0)? == 1 {
            let vp = pg_op(10, cur, 0, 0)?;
            let attno = ((vp >> 16) & 0xffff) as i16;
            if attno >= SIFT_AGG_JTYPE_VATT {
                return Ok(true);
            }
            continue;
        }
        for ch in pg_children(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

pub(crate) fn explain_col_name(
    relid: u32,
    is_table: bool,
    c: &CSiftAggCol,
    quoted: bool,
) -> Result<Option<String>, SiftError> {
    if c.src != SAGG_SRC_ATTR || c.attno <= 0 || c.jleaf != 0 || c.derive != 0 {
        return Ok(None);
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 0;
    a.w[1] = relid;
    a.s[0] = i32::from(c.attno);
    a.b[0] = is_table;
    a.b[1] = quoted;
    ca_op(17, &mut a)?;
    let ptr = if quoted { a.p[1] } else { a.p[0] };
    if ptr.is_null() {
        Ok(None)
    } else {
        Ok(Some(cstr_owned(ptr.cast::<c_char>())))
    }
}

fn deparse_expr(
    node: *mut c_void,
    dpctx: *mut c_void,
    forceprefix: bool,
    as_written_index: Option<*mut c_void>,
) -> Result<String, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 2;
    a.p[0] = node;
    a.p[1] = dpctx;
    a.b[0] = forceprefix;
    if let Some(ix) = as_written_index {
        a.b[1] = true;
        a.w[1] = 1;
        a.p[2] = ix;
    }
    ca_op(21, &mut a)?;
    Ok(cstr_owned(a.p[3].cast::<c_char>()))
}

fn explain_computed_key(e: *mut c_void, dpctx: *mut c_void) -> Result<String, SiftError> {
    let a = super::ca_call(21, 5, 0, e, ptr::null_mut())?;
    let first_var = a.p[1];
    let step_txt = if a.i[0] > 0 && !a.p[2].is_null() {
        cstr_owned(a.p[2].cast::<c_char>())
    } else {
        String::new()
    };
    let expr_s = deparse_expr(e, dpctx, true, None)?;
    if !first_var.is_null() {
        let var_s = deparse_expr(first_var, dpctx, false, None)?;
        Ok(format!("{var_s}: {expr_s}{step_txt}"))
    } else {
        Ok(format!("{expr_s}{step_txt}"))
    }
}

/// Deparses expression `e` against planning rtable (`sift_agg_deparse_planning`).
///
/// # Safety
/// `root` and `e` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_deparse_planning(
    root: *mut c_void,
    e: *mut c_void,
    prefix: bool,
) -> *mut c_char {
    rs_out(|| {
        let a = super::ca_call_b(21, 0, 0, root, e, prefix, false)?;
        Ok(a.p[2].cast::<c_char>())
    })
}

/// Emits pushed filter, scope marker/route, and BM25 search condition (`sift_agg_explain_reads`).
///
/// # Safety
/// `spec`, `heap`, and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_reads(
    spec_ptr: *const CSiftAggSpec,
    heap: *mut c_void,
    index: *mut c_void,
    es: *mut c_void,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let dp = super::ca_call(21, 1, 0, heap, ptr::null_mut())?;
        let dpctx = dp.p[2];
        // Read `spec->marker->qual` (offset 40 in `SiftAggMarker`: int+int+ptr+ptr+ptr = 32 -> qual is at offset 32).
        // Let's represent the prefix of `SiftAggMarker` cleanly.
        #[repr(C)]
        struct MarkerPrefix {
            _ord: i32,
            _member_col: i32,
            _keys: *mut c_void,
            _why: *const c_char,
            _left: *const c_char,
            qual: *mut c_void,
        }
        let mqual = if spec.marker.is_null() {
            ptr::null_mut()
        } else {
            // SAFETY: `spec.marker` points to `SiftAggMarker`.
            unsafe { (*spec.marker.cast::<MarkerPrefix>()).qual }
        };
        let mut buf = String::new();
        for (list, is_vqual) in [(spec.indexqual, false), (spec.vqual, true)] {
            let n = pg_list_len(list)?;
            for i in 0..n {
                let q = pg_list_nth(list, i)?;
                if reads_json_type(q)? || (!mqual.is_null() && q == mqual) {
                    continue;
                }
                let step_txt = if is_vqual {
                    let sa = super::ca_call_b(21, 5, 0, q, ptr::null_mut(), true, false)?;
                    if sa.i[0] > 0 && !sa.p[2].is_null() {
                        cstr_owned(sa.p[2].cast::<c_char>())
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                if !buf.is_empty() {
                    buf.push_str(" AND ");
                }
                buf.push_str(&deparse_expr(q, dpctx, false, Some(index))?);
                buf.push_str(&step_txt);
            }
        }
        if !buf.is_empty() {
            explain_text(es, "Pushed Filter", &buf)?;
        }
        let mut ma = CoreAArgs::default();
        ma.w[0] = 4;
        ma.p[0] = spec.marker;
        ma.p[1] = spec.route;
        ma.p[2] = es;
        ma.w[1] = spec.relid;
        ca_op(21, &mut ma)?;
        if spec.text_indexoid != 0 {
            let mut ra = CoreAArgs::default();
            ra.w[0] = 1;
            ra.w[1] = spec.text_indexoid;
            ca_op(17, &mut ra)?;
            let idx = cstr_owned(ra.p[0].cast::<c_char>());
            let narms = pg_list_len(spec.text_queries)?;
            let nested = narms > 1;
            let mut sb = String::new();
            for i in 0..narms {
                let arm = pg_list_nth(spec.text_queries, i)?;
                let nq = pg_list_len(arm)?;
                let paren = nested && nq > 1;
                if !sb.is_empty() {
                    sb.push_str(" OR ");
                }
                if paren {
                    sb.push('(');
                }
                for j in 0..nq {
                    let q = pg_list_nth(arm, j)?;
                    if j > 0 {
                        sb.push_str(" AND ");
                    }
                    let qs = deparse_expr(q, ptr::null_mut(), false, None)?;
                    sb.push_str(&idx);
                    sb.push_str(" @@> ");
                    sb.push_str(&qs);
                }
                if paren {
                    sb.push(')');
                }
            }
            explain_text(es, "Search Condition", &sb)?;
        }
        Ok(())
    });
}

fn dimension_names(
    ps: *mut c_void,
    mode: u32,
    es: *mut c_void,
    mut names: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut wa = CoreAArgs::default();
    wa.w[0] = 6;
    wa.w[1] = 0;
    wa.p[0] = ps;
    ca_op(21, &mut wa)?;
    let rels = wa.p[2];
    let tag = explain_join_tag(mode);
    let mut rti = -1i32;
    loop {
        rti = pg_bms_next(rels, rti)?;
        if rti < 0 {
            break;
        }
        let ra = super::ca_call(21, 7, rti, ptr::null_mut(), es)?;
        let alias = cstr_owned(ra.p[2].cast::<c_char>());
        let label = match ra.w[1] {
            RTE_FUNCTION => format!("{alias} (function){tag}"),
            RTE_SUBQUERY => format!("{alias} (subquery){tag}"),
            _ => format!("{alias}{tag}"),
        };
        let p = pg_strdup_cx(ptr::null_mut(), &label)?;
        names = pg_lappend(names, p.cast())?;
    }
    Ok(names)
}

/// Emits Lookup Joins for child plans (`sift_agg_explain_join_names`).
///
/// # Safety
/// `es` must be a valid `ExplainState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_join_names(
    children: *mut c_void,
    mode: u32,
    es: *mut c_void,
) {
    rs_void(|| {
        let mut names = ptr::null_mut();
        let n = pg_list_len(children)?;
        for i in 0..n {
            let ps = pg_list_nth(children, i)?;
            names = dimension_names(ps, mode, es, names)?;
        }
        if !names.is_null() {
            explain_list(es, "Lookup Joins", names, false)?;
        }
        Ok(())
    });
}

/// Emits Lookup Joins and ANALYZE lookup reads (`sift_agg_explain_lookup_joins`).
///
/// # Safety
/// `css`, `ext`, and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_lookup_joins(
    css: *mut c_void,
    ext_ptr: *const CSiftAggExt,
    rows_shared: u64,
    es: *mut c_void,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `ext_ptr` is valid.
        let ext = unsafe { &*ext_ptr };
        let ca = super::ca_call(25, 4, 0, css, ptr::null_mut())?;
        let custom_ps = ca.p[3];
        let ndims = ext.ndims.max(0) as usize;
        let mut names = ptr::null_mut();
        let mut first_rows = 0i64;
        for d in 0..ndims {
            let child = pg_list_nth(custom_ps, d)?;
            names = dimension_names(child, ext.dim[d].mode, es, names)?;
            if ext.dim[d].first_row {
                first_rows += 1;
            }
        }
        if !names.is_null() {
            explain_list(es, "Lookup Joins", names, false)?;
        }
        let (is_text, verbose, analyze, _) = explain_meta(es)?;
        if analyze {
            let mut read = 0u64;
            let mut loaded = 0u64;
            let mut index_scans = 0u64;
            let mut probes = 0u64;
            for d in 0..ndims {
                let child = pg_list_nth(custom_ps, d)?;
                let ra = super::ca_call(21, 8, 0, child, ptr::null_mut())?;
                read += ra.u[0];
                loaded += ra.u[1];
                index_scans += ra.u[2];
                probes += ra.u[3];
                if ext.dim[d].probed {
                    let mut wa = CoreAArgs::default();
                    wa.w[0] = 6;
                    wa.w[1] = 1;
                    wa.p[0] = child;
                    ca_op(21, &mut wa)?;
                    probes += wa.u[0];
                }
            }
            let ops = build_lookup_reads_ops(
                is_text,
                verbose,
                read as i64,
                loaded as i64,
                index_scans as i64,
                rows_shared as i64,
                first_rows,
                probes as i64,
            );
            emit_explain_ops(es, &ops)?;
        }
        Ok(())
    });
}

fn explain_grouping_res(
    spec: &CSiftAggSpec,
    keys: *mut c_void,
    es: *mut c_void,
) -> Result<(), SiftError> {
    if spec.nsets == 0 {
        if !keys.is_null() {
            explain_list(es, "Group Key", keys, false)?;
        }
        return Ok(());
    }
    let (is_text, _, _, _) = explain_meta(es)?;
    let nk = pg_list_len(keys)?;
    let nsets = spec.nsets.max(0) as usize;
    if is_text {
        let mut kstrs = Vec::with_capacity(nk);
        for i in 0..nk {
            kstrs.push(cstr_owned(pg_list_nth(keys, i)?.cast::<c_char>()));
        }
        let krefs: Vec<&str> = kstrs.iter().map(String::as_str).collect();
        // SAFETY: `spec.set_mask` covers `nsets`.
        let masks = unsafe { opt_slice(spec.set_mask, nsets) };
        let txt = format_grouping_sets_text(&krefs, masks);
        return explain_text(es, "Grouping Sets", &txt);
    }
    let _ = super::ca_call(20, 0, 0, es, c"Grouping Sets".as_ptr().cast_mut().cast())?;
    for i in 0..nsets {
        let mask = unsafe { *spec.set_mask.add(i) };
        let mut set = ptr::null_mut();
        for j in 0..nk {
            if (mask & (1u32 << j)) != 0 {
                set = pg_lappend(set, pg_list_nth(keys, j)?)?;
            }
        }
        explain_list(es, "Grouping Set", set, true)?;
    }
    let _ = super::ca_call_b(
        20,
        0,
        0,
        es,
        c"Grouping Sets".as_ptr().cast_mut().cast(),
        false,
        true,
    )?;
    Ok(())
}

/// Emits Group Key / Grouping Sets (`sift_agg_explain_grouping`).
///
/// # Safety
/// `spec` and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_grouping(
    spec: *const CSiftAggSpec,
    keys: *mut c_void,
    es: *mut c_void,
) {
    // SAFETY: caller guarantees `spec` is valid.
    rs_void(|| explain_grouping_res(unsafe { &*spec }, keys, es));
}

/// Emits Strategy and Group Keys (`sift_agg_explain_group_keys`).
///
/// # Safety
/// `css`, `spec`, and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_group_keys(
    css: *mut c_void,
    ancestors: *mut c_void,
    spec_ptr: *const CSiftAggSpec,
    es: *mut c_void,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let ca = super::ca_call(25, 4, 0, css, ptr::null_mut())?;
        let tlist = ca.p[2];
        let dpctx = super::ca_call3_b(21, 1, 0, 0, true, es, css, ancestors)?.p[2];
        explain_text(
            es,
            "Strategy",
            if spec.nkeys == 0 { "Plain" } else { "Hashed" },
        )?;
        let nkeys = spec.nkeys.max(0) as usize;
        if spec.affine || pg_list_len(tlist)? < nkeys {
            return Ok(());
        }
        let oid0 = unsafe { spec_part_oid(spec, 0) };
        let tbl0 = unsafe { spec_part_is_table(spec, 0) };
        let mut keys = ptr::null_mut();
        for i in 0..nkeys {
            let tle = pg_list_nth(tlist, i)?;
            let e = pg_op(18, tle as usize as u64, 0, 0)? as usize as *mut c_void;
            // SAFETY: `spec.key` covers `nkeys`.
            let col = unsafe { &*spec.key.add(i) };
            let mut comp = col.derive > 0;
            for b in 0..(spec.nbins.max(0) as usize) {
                if !comp && spec.bin[b].key == i as i32 {
                    comp = true;
                }
            }
            let is_var = pg_op(9, e as usize as u64, 0, 0)? == 1;
            let has_vars = if comp && spec.ext.is_null() && !is_var {
                let va = super::ca_call(21, 5, 0, e, ptr::null_mut())?;
                !va.p[1].is_null()
            } else {
                false
            };
            if has_vars {
                let label = explain_computed_key(e, dpctx)?;
                let p = pg_strdup_cx(ptr::null_mut(), &label)?;
                keys = pg_lappend(keys, p.cast())?;
            } else if let Some(qname) = explain_col_name(oid0, tbl0, col, true)? {
                let p = pg_strdup_cx(ptr::null_mut(), &qname)?;
                keys = pg_lappend(keys, p.cast())?;
            } else {
                return Ok(());
            }
        }
        explain_grouping_res(spec, keys, es)
    });
}

/// Emits derived grouping sets count (`sift_agg_explain_sets`).
///
/// # Safety
/// `spec` and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_sets(spec: *const CSiftAggSpec, es: *mut c_void) {
    rs_void(|| {
        let (_, _, analyze, _) = explain_meta(es)?;
        // SAFETY: `spec` is valid.
        if analyze && unsafe { sift_agg_spec_fold_set(spec.cast()) } >= 0 {
            let nsets = unsafe { (*spec).nsets };
            explain_int(
                es,
                "Grouping Sets Derived From Finer Groups",
                None,
                i64::from(nsets - 1),
            )?;
        }
        Ok(())
    });
}

/// Emits columns counted by rows (`sift_agg_explain_rows_counted`).
///
/// # Safety
/// `spec` and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_rows_counted(
    spec_ptr: *const CSiftAggSpec,
    es: *mut c_void,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let oid0 = unsafe { spec_part_oid(spec, 0) };
        let tbl0 = unsafe { spec_part_is_table(spec, 0) };
        let mut names = Vec::new();
        for j in 0..(spec.naggs.max(0) as usize) {
            // SAFETY: `spec.agg` covers `naggs`.
            let agg = unsafe { &*spec.agg.add(j) };
            if agg.kind == SAGG_COUNT_ROWS {
                if let Some(name) = explain_col_name(oid0, tbl0, &agg.arg, false)? {
                    names.push(name);
                }
            }
        }
        if !names.is_empty() {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            if let Some(txt) = format_rows_counted(&refs) {
                explain_text(es, "Rows Counted", &txt)?;
            }
        }
        Ok(())
    });
}

/// Emits stream aggregate Group Key (`sift_agg_explain_stream_keys`).
///
/// # Safety
/// `ints`, `keys`, and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_stream_keys(
    ints: *const c_void,
    keys: *const c_void,
    es: *mut c_void,
) {
    rs_void(|| {
        let relid = pg_list_nth_int(ints, 0)? as u32;
        let varno = pg_list_nth_int(ints, 1)?;
        let is_table = pg_list_nth_int(ints, 2)? != 0;
        let heapoid = if is_table {
            relid
        } else {
            let mut ra = CoreAArgs::default();
            ra.w[0] = 1;
            ra.w[5] = relid;
            ca_op(17, &mut ra)?;
            ra.w[4]
        };
        let mut dp = CoreAArgs::default();
        dp.w[0] = 1;
        dp.w[1] = heapoid;
        ca_op(21, &mut dp)?;
        let dpctx = dp.p[2];
        let mut labels = ptr::null_mut();
        let n = pg_list_len(keys)?;
        for i in 0..n {
            let key = pg_list_nth(keys, i)?;
            let ca = super::ca_call(25, 5, varno, key, ptr::null_mut())?;
            let e = ca.p[1];
            let s = if pg_op(9, e as usize as u64, 0, 0)? == 1 {
                deparse_expr(e, dpctx, false, None)?
            } else {
                explain_computed_key(e, dpctx)?
            };
            let p = pg_strdup_cx(ptr::null_mut(), &s)?;
            labels = pg_lappend(labels, p.cast())?;
        }
        explain_list(es, "Group Key", labels, false)
    });
}

/// Emits pushed aggregates list (`sift_agg_explain_pushed_aggs`).
///
/// # Safety
/// `css` and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_pushed_aggs(
    css: *mut c_void,
    ancestors: *mut c_void,
    es: *mut c_void,
) {
    rs_void(|| {
        let mut dp = CoreAArgs::default();
        dp.w[0] = 1;
        dp.b[0] = true;
        dp.p[0] = es;
        dp.p[1] = css;
        dp.p[2] = ancestors;
        ca_op(21, &mut dp)?;
        let dpctx = dp.p[2];
        let ca = super::ca_call(25, 4, 0, css, ptr::null_mut())?;
        let rewritten = ca.p[1];
        let mut aggs = Vec::new();
        collect_aggs_preorder(rewritten, &mut aggs)?;
        let mut labels = ptr::null_mut();
        for a_ptr in aggs {
            let da = super::ca_call(21, 3, 0, a_ptr, dpctx)?;
            labels = pg_lappend(labels, da.p[2])?;
        }
        if !labels.is_null() {
            explain_list(es, "Aggregates", labels, false)?;
        }
        Ok(())
    });
}

fn collect_aggs_preorder(node: *mut c_void, out: &mut Vec<*mut c_void>) -> Result<(), SiftError> {
    if node.is_null() {
        return Ok(());
    }
    let tag = pg_op(9, node as usize as u64, 0, 0)?;
    if tag == 12 {
        out.push(node);
        return Ok(());
    }
    for ch in pg_children(node as usize as u64, 0, 0, false)? {
        collect_aggs_preorder(ch as usize as *mut c_void, out)?;
    }
    Ok(())
}
