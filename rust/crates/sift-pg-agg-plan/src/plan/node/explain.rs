//! Live C-ABI cutover for `src/agg/ffi.h` and WHERE bounds in `src/agg/vexpr.h`
//! (replaces `src/host_pg/agg_exec_explain.c`).

use crate::plan::node::ca::{self, Request};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_agg_vexpr::explain::{
    ExplainOp, build_lookup_reads_ops, explain_join_tag, format_grouping_sets_text,
    format_rows_counted,
};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::hooks::sift_agg_spec_fold_set;
use crate::hooks::{pg_children_iter, pg_op};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use super::{
    SAGG_COUNT_ROWS, SAGG_SRC_ATTR, cstring_lossy, pg_bms_next, pg_lappend, pg_list_len,
    pg_list_nth, pg_list_nth_int, pg_strdup_cx, rs_out, rs_void,
};

use crate::abi::consts::RTE_SUBQUERY;
use crate::plan::consts::RTE_FUNCTION_ID as RTE_FUNCTION;
use crate::plan::consts::SIFT_AGG_JTYPE_VATT_ATTNO as SIFT_AGG_JTYPE_VATT;

pub fn cstr_owned(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

pub fn explain_meta(
    es: *mut sift_abi::PgExplainState,
) -> Result<(bool, bool, bool, bool), SiftError> {
    let a = ca::Explain {
        arg0: es.cast(),
        ..Default::default()
    }
    .run()?;
    Ok((a.flag0, a.flag1, a.flag2, a.flag3))
}

pub fn explain_text(
    es: *mut sift_abi::PgExplainState,
    prop: &str,
    val: &str,
) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let v = cstring_lossy(val);
    let mut a = ca::ExplainProperty::default();
    a.oid0 = 1;
    a.arg0 = es.cast();
    a.arg1 = p.as_ptr().cast_mut().cast();
    a.arg2 = v.as_ptr().cast_mut().cast();
    a.execute()
}

fn explain_int(
    es: *mut sift_abi::PgExplainState,
    prop: &str,
    unit: Option<&str>,
    val: i64,
) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let u = unit.map(cstring_lossy);
    let mut a = ca::ExplainProperty::default();
    a.oid0 = 2;
    a.arg0 = es.cast();
    a.arg1 = p.as_ptr().cast_mut().cast();
    a.arg2 = u
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.number0 = val;
    a.execute()
}

pub fn explain_uint(
    es: *mut sift_abi::PgExplainState,
    prop: &str,
    unit: Option<&str>,
    val: u64,
) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let u = unit.map(cstring_lossy);
    let mut a = ca::ExplainProperty::default();
    a.oid0 = 2;
    a.flag0 = true;
    a.arg0 = es.cast();
    a.arg1 = p.as_ptr().cast_mut().cast();
    a.arg2 = u
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.value0 = val;
    a.execute()
}

pub fn explain_list(
    es: *mut sift_abi::PgExplainState,
    prop: &str,
    list: *mut sift_abi::PgList,
    nested: bool,
) -> Result<(), SiftError> {
    let p = cstring_lossy(prop);
    let mut a = ca::ExplainProperty::default();
    a.oid0 = 4;
    a.flag0 = nested;
    a.arg0 = es.cast();
    a.arg1 = p.as_ptr().cast_mut().cast();
    a.arg2 = list.cast();
    a.execute()
}

pub fn emit_explain_ops(
    es: *mut sift_abi::PgExplainState,
    ops: &[ExplainOp],
) -> Result<(), SiftError> {
    for op in ops {
        match op {
            ExplainOp::OpenGroup { label, labeled } => {
                let l = cstring_lossy(label);
                let _ = ca::ExplainProperty {
                    arg0: es.cast(),
                    arg1: l.as_ptr().cast_mut().cast(),
                    flag0: *labeled,
                    ..Default::default()
                }
                .run()?;
            }
            ExplainOp::CloseGroup { label, labeled } => {
                let l = cstring_lossy(label);
                let _ = ca::ExplainProperty {
                    arg0: es.cast(),
                    arg1: l.as_ptr().cast_mut().cast(),
                    flag0: *labeled,
                    flag1: true,
                    ..Default::default()
                }
                .run()?;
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
                let mut a = ca::ExplainProperty::default();
                a.oid0 = 3;
                a.arg0 = es.cast();
                a.arg1 = p.as_ptr().cast_mut().cast();
                a.arg2 = u
                    .as_ref()
                    .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
                a.cost0 = *val;
                a.index0 = *ndigits;
                a.execute()?;
            }
        }
    }
    Ok(())
}

#[inline]
pub unsafe fn spec_part_oid(spec: &CSiftAggSpec, k: usize) -> u32 {
    if spec.nparts > 0 {
        // SAFETY: `spec.part_index` covers `spec.nparts` entries.
        unsafe { *spec.part_index.add(k) }
    } else {
        spec.relid
    }
}

#[inline]
pub unsafe fn spec_part_is_table(spec: &CSiftAggSpec, k: usize) -> bool {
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
        for ch in pg_children_iter(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

pub fn explain_col_name(
    relid: u32,
    is_table: bool,
    c: &CSiftAggCol,
    quoted: bool,
) -> Result<Option<String>, SiftError> {
    if c.src != SAGG_SRC_ATTR || c.attno <= 0 || c.jleaf != 0 || c.derive != 0 {
        return Ok(None);
    }
    let mut a = ca::Column::default();
    a.oid0 = 0;
    a.oid1 = relid;
    a.index0 = i32::from(c.attno);
    a.flag0 = is_table;
    a.flag1 = quoted;
    a.execute()?;
    let ptr = if quoted { a.arg1 } else { a.arg0 };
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
    let mut a = ca::Rewrite::default();
    a.arg0 = node;
    a.arg1 = dpctx;
    a.flag0 = forceprefix;
    if let Some(ix) = as_written_index {
        a.flag1 = true;
        a.oid1 = 1;
        a.arg2 = ix;
    }
    a.execute()?;
    Ok(cstr_owned(a.arg3.cast::<c_char>()))
}

fn explain_computed_key(e: *mut c_void, dpctx: *mut c_void) -> Result<String, SiftError> {
    let a = crate::plan::node::snapshot::calendar(e)?;
    let first_var = a.var;
    let step_txt = if a.step > 0 && !a.label.is_null() {
        cstr_owned(a.label.cast::<c_char>())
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
pub unsafe extern "C" fn sift_agg_deparse_planning(
    root: *mut sift_abi::HostPlannerInfo,
    e: *mut c_void,
    prefix: bool,
) -> *mut c_char {
    rs_out(|| {
        let a = ca::Deparse {
            arg0: root.cast(),
            arg1: e,
            flag0: prefix,
            ..Default::default()
        }
        .run()?;
        Ok(a.arg2.cast::<c_char>())
    })
}

/// Emits pushed filter, scope marker/route, and BM25 search condition (`sift_agg_explain_reads`).
///
/// # Safety
/// `spec`, `heap`, and `es` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_reads(
    spec_ptr: *const CSiftAggSpec,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let dp = ca::Context {
            arg0: heap.cast(),
            ..Default::default()
        }
        .run()?;
        let dpctx = dp.arg2;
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
            let n = pg_list_len(list.cast())?;
            for i in 0..n {
                let q = pg_list_nth(list.cast(), i)?;
                if reads_json_type(q)? || (!mqual.is_null() && q == mqual) {
                    continue;
                }
                let step_txt = if is_vqual {
                    let sa = ca::Step {
                        expression: q,
                        flag0: true,
                        ..Default::default()
                    }
                    .run()?;
                    if sa.step > 0 && !sa.label.is_null() {
                        cstr_owned(sa.label.cast::<c_char>())
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                if !buf.is_empty() {
                    buf.push_str(" AND ");
                }
                buf.push_str(&deparse_expr(q, dpctx, false, Some(index.cast()))?);
                buf.push_str(&step_txt);
            }
        }
        if !buf.is_empty() {
            explain_text(es, "Pushed Filter", &buf)?;
        }
        let mut ma = ca::ExplainMarker::default();
        ma.arg0 = spec.marker;
        ma.arg1 = spec.route;
        ma.arg2 = es.cast();
        ma.oid1 = spec.relid;
        ma.execute()?;
        if spec.text_indexoid != 0 {
            let mut ra = ca::Column::default();
            ra.oid0 = 1;
            ra.oid1 = spec.text_indexoid;
            ra.execute()?;
            let idx = cstr_owned(ra.arg0.cast::<c_char>());
            let narms = pg_list_len(spec.text_queries.cast())?;
            let nested = narms > 1;
            let mut sb = String::new();
            for i in 0..narms {
                let arm = pg_list_nth(spec.text_queries.cast(), i)?;
                let nq = pg_list_len(arm.cast())?;
                let paren = nested && nq > 1;
                if !sb.is_empty() {
                    sb.push_str(" OR ");
                }
                if paren {
                    sb.push('(');
                }
                for j in 0..nq {
                    let q = pg_list_nth(arm.cast(), j)?;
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
    es: *mut sift_abi::PgExplainState,
    mut names: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let wa = crate::plan::node::snapshot::walk_state(ps, 0)?;
    let rels = wa.states;
    let tag = explain_join_tag(mode);
    let mut rti = -1i32;
    loop {
        rti = pg_bms_next(rels.cast(), rti)?;
        if rti < 0 {
            break;
        }
        let ra = ca::Alias {
            oid0: 7,
            index0: rti,
            arg1: es.cast(),
            ..Default::default()
        }
        .run()?;
        let alias = cstr_owned(ra.arg2.cast::<c_char>());
        let label = match ra.oid1 {
            RTE_FUNCTION => format!("{alias} (function){tag}"),
            RTE_SUBQUERY => format!("{alias} (subquery){tag}"),
            _ => format!("{alias}{tag}"),
        };
        let p = pg_strdup_cx(ptr::null_mut(), &label)?;
        names = pg_lappend(names.cast(), p.cast())?;
    }
    Ok(names)
}

/// Emits Lookup Joins for child plans (`sift_agg_explain_join_names`).
///
/// # Safety
/// `es` must be a valid `ExplainState` pointer.
pub unsafe extern "C" fn sift_agg_explain_join_names(
    children: *mut c_void,
    mode: u32,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        let mut names = ptr::null_mut();
        let n = pg_list_len(children.cast())?;
        for i in 0..n {
            let ps = pg_list_nth(children.cast(), i)?;
            names = dimension_names(ps, mode, es, names)?;
        }
        if !names.is_null() {
            explain_list(es, "Lookup Joins", names.cast(), false)?;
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
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `ext_ptr` is valid.
        let ext = unsafe { &*ext_ptr };
        let ca = crate::plan::node::snapshot::custom_scan(css)?;
        let custom_ps = ca.children;
        let ndims = ext.ndims.max(0) as usize;
        let mut names = ptr::null_mut();
        let mut first_rows = 0i64;
        for d in 0..ndims {
            let child = pg_list_nth(custom_ps.cast(), d)?;
            names = dimension_names(child, ext.dim[d].mode, es, names)?;
            if ext.dim[d].first_row {
                first_rows += 1;
            }
        }
        if !names.is_null() {
            explain_list(es, "Lookup Joins", names.cast(), false)?;
        }
        let (is_text, verbose, analyze, _) = explain_meta(es)?;
        if analyze {
            let mut read = 0u64;
            let mut loaded = 0u64;
            let mut index_scans = 0u64;
            let mut probes = 0u64;
            for d in 0..ndims {
                let child = pg_list_nth(custom_ps.cast(), d)?;
                let ra = crate::plan::node::snapshot::lookup_reads(child)?;
                read += ra.read;
                loaded += ra.loaded;
                index_scans += ra.index_scans;
                probes += ra.probes;
                if ext.dim[d].probed {
                    let wa = crate::plan::node::snapshot::walk_state(child, 1)?;
                    probes += wa.result;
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
    keys: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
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
    ca::ExplainProperty {
        arg0: es.cast(),
        arg1: c"Grouping Sets".as_ptr().cast_mut().cast(),
        ..Default::default()
    }
    .execute()?;
    for &mask in unsafe { opt_slice(spec.set_mask, nsets) } {
        let mut set = ptr::null_mut();
        for j in 0..nk {
            if (mask & (1u32 << j)) != 0 {
                set = pg_lappend(set, pg_list_nth(keys, j)?)?.cast();
            }
        }
        explain_list(es, "Grouping Set", set, true)?;
    }
    ca::ExplainProperty {
        arg0: es.cast(),
        arg1: c"Grouping Sets".as_ptr().cast_mut().cast(),
        flag1: true,
        ..Default::default()
    }
    .execute()?;
    Ok(())
}

/// Emits Group Key / Grouping Sets (`sift_agg_explain_grouping`).
///
/// # Safety
/// `spec` and `es` must be valid pointers.
pub unsafe extern "C" fn sift_agg_explain_grouping(
    spec: *const CSiftAggSpec,
    keys: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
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
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let ca = crate::plan::node::snapshot::custom_scan(css)?;
        let tlist = ca.targets;
        let dpctx = ca::Context {
            flag0: true,
            arg0: es.cast(),
            arg1: css,
            arg2: ancestors,
            ..Default::default()
        }
        .run()?
        .arg2;
        explain_text(
            es,
            "Strategy",
            if spec.nkeys == 0 { "Plain" } else { "Hashed" },
        )?;
        let nkeys = spec.nkeys.max(0) as usize;
        if spec.affine || pg_list_len(tlist.cast())? < nkeys {
            return Ok(());
        }
        let oid0 = unsafe { spec_part_oid(spec, 0) };
        let tbl0 = unsafe { spec_part_is_table(spec, 0) };
        let mut keys = ptr::null_mut();
        for i in 0..nkeys {
            let tle = pg_list_nth(tlist.cast(), i)?;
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
                let va = crate::plan::node::snapshot::calendar(e)?;
                !va.var.is_null()
            } else {
                false
            };
            if has_vars {
                let label = explain_computed_key(e, dpctx)?;
                let p = pg_strdup_cx(ptr::null_mut(), &label)?;
                keys = pg_lappend(keys, p.cast())?.cast();
            } else if let Some(qname) = explain_col_name(oid0, tbl0, col, true)? {
                let p = pg_strdup_cx(ptr::null_mut(), &qname)?;
                keys = pg_lappend(keys, p.cast())?.cast();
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
pub unsafe extern "C" fn sift_agg_explain_sets(
    spec: *const CSiftAggSpec,
    es: *mut sift_abi::PgExplainState,
) {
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
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let oid0 = unsafe { spec_part_oid(spec, 0) };
        let tbl0 = unsafe { spec_part_is_table(spec, 0) };
        let mut names = Vec::new();
        for agg in unsafe { opt_slice(spec.agg, spec.naggs.max(0) as usize) } {
            if agg.kind == SAGG_COUNT_ROWS {
                if let Some(name) = explain_col_name(oid0, tbl0, &agg.arg, false)? {
                    names.push(name);
                }
            }
        }
        if !names.is_empty() {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            if let Some(txt) = format_rows_counted(&refs) {
                explain_text(es, "Distinct Row Key", &txt)?;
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
    keys: *const sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        let relid = pg_list_nth_int(ints.cast(), 0)? as u32;
        let varno = pg_list_nth_int(ints.cast(), 1)?;
        let is_table = pg_list_nth_int(ints.cast(), 2)? != 0;
        let heapoid = if is_table {
            relid
        } else {
            let mut ra = ca::Column::default();
            ra.oid0 = 1;
            ra.oid5 = relid;
            ra.execute()?;
            ra.oid4
        };
        let mut dp = ca::Context::default();
        dp.oid1 = heapoid;
        dp.execute()?;
        let dpctx = dp.arg2;
        let mut labels = ptr::null_mut();
        let n = pg_list_len(keys)?;
        for i in 0..n {
            let key = pg_list_nth(keys, i)?;
            let ca = ca::ChangeVar {
                index0: varno,
                arg0: key,
                ..Default::default()
            }
            .run()?;
            let e = ca.arg1;
            let s = if pg_op(9, e as usize as u64, 0, 0)? == 1 {
                deparse_expr(e, dpctx, false, None)?
            } else {
                explain_computed_key(e, dpctx)?
            };
            let p = pg_strdup_cx(ptr::null_mut(), &s)?;
            labels = pg_lappend(labels, p.cast())?.cast();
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
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| {
        let mut dp = ca::Context::default();
        dp.flag0 = true;
        dp.arg0 = es.cast();
        dp.arg1 = css;
        dp.arg2 = ancestors;
        dp.execute()?;
        let dpctx = dp.arg2;
        let ca = crate::plan::node::snapshot::custom_scan(css)?;
        let rewritten = ca.rewritten;
        let mut aggs = Vec::new();
        collect_aggs_preorder(rewritten, &mut aggs)?;
        let mut labels = ptr::null_mut();
        for a_ptr in aggs {
            let da = ca::Cut {
                arg0: a_ptr,
                arg1: dpctx,
                ..Default::default()
            }
            .run()?;
            labels = pg_lappend(labels, da.arg2)?.cast();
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
    for ch in pg_children_iter(node as usize as u64, 0, 0, false)? {
        collect_aggs_preorder(ch as usize as *mut c_void, out)?;
    }
    Ok(())
}
