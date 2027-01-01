use super::{
    SAGG_COUNT_ROWS, SAGG_SRC_ATTR, cstring_lossy, pg_lappend, pg_list_len, pg_list_nth_int, pg_strdup_cx, rs_out,
    rs_void,
};
use crate::abi::consts::RTE_SUBQUERY;
use crate::hooks::{pg_fields, sift_agg_spec_fold_set};
use crate::plan::consts::{RTE_FUNCTION_ID as RTE_FUNCTION, SIFT_AGG_JTYPE_VATT_ATTNO as SIFT_AGG_JTYPE_VATT};
use crate::plan::node::ca::{self, DeparseContext, Request, RewriteSrc};
use crate::plan::node::snapshot;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostRel, PgCustomScanState, PgExplainState, PgList};
use sift_agg_vexpr::explain::{
    BuildLookupReadsOpsArgs, ExplainOp, build_lookup_reads_ops, explain_join_tag, format_grouping_sets_text,
    format_rows_counted,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::tree::{any_child, finds};
use sift_pg_sys::pg::{Node, PlanState};
use sift_pg_sys::pg::{NodeTag, Var};
pub fn explain_meta(es: &PgExplainState) -> Result<(bool, bool, bool, bool), SiftError> {
    ca::explain_flags(es)
}
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_base::host_result;
use sift_pg_sys::pg::{ExplainPropertyFloat, ExplainPropertyList, ExplainPropertyListNested};
#[derive(Debug, Clone, Copy)]
pub struct Explain<'a>(pub &'a PgExplainState);
impl<'a> Explain<'a> {
    pub fn text(self, prop: &str, val: &str) -> Result<(), SiftError> {
        let p = cstring_lossy(prop);
        let v = cstring_lossy(val);
        unsafe { host_result!(crate::hooks::explain_text(self.0.as_ptr(), p.as_ptr(), v.as_ptr())) }
    }
    pub(crate) fn int(self, prop: &CStr, unit: Option<&str>, val: i64) -> Result<(), SiftError> {
        let u = unit.map(cstring_lossy);
        unsafe {
            host_result!(crate::hooks::explain_int(
                self.0.as_ptr(),
                prop.as_ptr(),
                u.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                val
            ))
        }
    }
    pub fn uint(self, prop: &str, unit: Option<&str>, val: u64) -> Result<(), SiftError> {
        let p = cstring_lossy(prop);
        let u = unit.map(cstring_lossy);
        unsafe {
            host_result!(crate::hooks::explain_uint(
                self.0.as_ptr(),
                p.as_ptr(),
                u.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                val
            ))
        }
    }
    pub fn labels(self, prop: &CStr, names: Vec<String>) -> Result<(), SiftError> {
        if names.is_empty() {
            return Ok(());
        }
        let mut labels = ptr::null_mut::<PgList>();
        for name in names {
            labels = pg_lappend(labels, pg_strdup_cx(ptr::null_mut(), &name)?.cast())?.cast();
        }
        self.list(prop, unsafe { PgListRef::from_raw(labels.cast()) }, false)
    }
    pub fn list(self, prop: &CStr, labels: PgListRef<'_, c_char>, nested: bool) -> Result<(), SiftError> {
        let emit = if nested { ExplainPropertyListNested } else { ExplainPropertyList };
        unsafe { c_try(|| emit(prop.as_ptr(), labels.as_ptr(), self.0.as_ptr().cast())) }
    }
    fn group(self, label: &CStr, labeled: bool, open: bool) -> Result<(), SiftError> {
        unsafe {
            host_result!(crate::hooks::explain_group(open, self.0.as_ptr(), label.as_ptr(), label.as_ptr(), labeled))
        }
    }
    pub fn emit(self, ops: &[ExplainOp]) -> Result<(), SiftError> {
        for op in ops {
            match op {
                ExplainOp::OpenGroup { label, labeled } => self.group(&cstring_lossy(label), *labeled, true)?,
                ExplainOp::CloseGroup { label, labeled } => self.group(&cstring_lossy(label), *labeled, false)?,
                ExplainOp::PropText { prop, val } => self.text(prop, val)?,
                ExplainOp::PropInt { prop, unit, val } => self.int(&cstring_lossy(prop), unit.as_deref(), *val)?,
                ExplainOp::PropUInt { prop, unit, val } => self.uint(prop, unit.as_deref(), *val)?,
                ExplainOp::PropFloat { prop, unit, val, ndigits } => {
                    let p = cstring_lossy(prop);
                    let u = unit.as_deref().map(cstring_lossy);
                    unsafe {
                        c_try(|| {
                            ExplainPropertyFloat(
                                p.as_ptr(),
                                u.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                                *val,
                                *ndigits,
                                self.0.as_ptr().cast(),
                            )
                        })?;
                    }
                }
            }
        }
        Ok(())
    }
}
type Expr<'a> = PgRef<'a, Node>;
fn reads_json_type(node: Expr<'_>) -> Result<bool, SiftError> {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if let Some(var) = cur.cast::<Var>() {
            if var.varattno() >= SIFT_AGG_JTYPE_VATT {
                return Ok(true);
            }
        } else {
            any_child(cur, |child| {
                stack.push(child);
                Ok(false)
            })?;
        }
    }
    Ok(false)
}
pub fn rel_name_opt(oid: u32) -> Result<Option<String>, SiftError> {
    if oid == 0 {
        return Ok(None);
    }
    let a = ca::column_op(1, oid, 0, 0, 0, 0)?;
    if a.arg0.is_null() {
        Ok(None)
    } else {
        Ok(Some(unsafe { sift_pg_base::cstr::cstr_lossy(a.arg0.cast::<c_char>()) }.into_owned()))
    }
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
    let a = ca::Column {
        oid0: 0,
        oid1: relid,
        index0: i32::from(c.attno),
        flag0: is_table,
        flag1: quoted,
        ..Default::default()
    }
    .run()?;
    let ptr = if quoted { a.arg1 } else { a.arg0 };
    if ptr.is_null() {
        Ok(None)
    } else {
        Ok(Some(unsafe { sift_pg_base::cstr::cstr_lossy(ptr.cast::<c_char>()) }.into_owned()))
    }
}
fn deparse_expr(
    node: PgRef<'_, Node>,
    dpctx: PgListRef<'_, Node>,
    forceprefix: bool,
    as_written_index: Option<&HostRel>,
) -> Result<String, SiftError> {
    let (f1, o1, src) = match as_written_index {
        Some(ix) => (true, 1, RewriteSrc::Index(Some(ix))),
        None => (false, 0, RewriteSrc::None),
    };
    let out = ca::rewrite(forceprefix, f1, false, false, node, dpctx, src, o1, 0)?;
    Ok(unsafe { sift_pg_base::cstr::cstr_lossy(out.cast::<c_char>()) }.into_owned())
}
fn explain_computed_key(e: PgRef<'_, Node>, dpctx: PgListRef<'_, Node>) -> Result<String, SiftError> {
    let (step, first_var, label) = ca::step(false, e)?;
    let step_txt = if step > 0 && !label.is_null() {
        unsafe { sift_pg_base::cstr::cstr_lossy(label) }.into_owned()
    } else {
        String::new()
    };
    let expr_s = deparse_expr(e, dpctx, true, None)?;
    if let Some(fv) = first_var {
        let var_s = deparse_expr(fv, dpctx, false, None)?;
        Ok(format!("{var_s}: {expr_s}{step_txt}"))
    } else {
        Ok(format!("{expr_s}{step_txt}"))
    }
}
pub unsafe extern "C" fn sift_agg_deparse_planning(
    root: *mut sift_abi::HostPlannerInfo,
    e: *mut sift_abi::PgNode,
    prefix: bool,
) -> *mut c_char {
    rs_out(|| unsafe {
        let root = PgRef::from_raw(root.cast()).ok_or_else(|| SiftError::invariant("missing planner root"))?;
        let e = PgRef::from_raw(e.cast()).ok_or_else(|| SiftError::invariant("missing expression"))?;
        ca::deparse(prefix, root, e)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_reads(
    spec_ptr: *const CSiftAggSpec,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let spec = &*spec_ptr;
            let (es_ref, heap_ref, idx_ref) = (&*es, &*heap, index.as_ref());
            let dpctx = ca::context(DeparseContext::Relation(es_ref, heap_ref))?;
            #[repr(C)]
            struct MarkerPrefix {
                _ord: i32,
                _member_col: i32,
                _keys: *mut c_void,
                _why: *const c_char,
                _left: *const c_char,
                qual: *mut c_void,
            }
            let mqual =
                if spec.marker.is_null() { ptr::null_mut() } else { (*spec.marker.cast::<MarkerPrefix>()).qual };
            let mut buf = String::new();
            for (list, is_vqual) in [(spec.indexqual, false), (spec.vqual, true)] {
                for q_ref in PgListRef::<Node>::from_raw(list.cast()).iter().flatten() {
                    let q = q_ref.as_ptr().cast::<c_void>();
                    if reads_json_type(q_ref)? || (!mqual.is_null() && q == mqual) {
                        continue;
                    }
                    let step_txt = if is_vqual {
                        let (step, _, label) = ca::step(true, q_ref)?;
                        if step > 0 && !label.is_null() {
                            sift_pg_base::cstr::cstr_lossy(label).into_owned()
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };
                    if !buf.is_empty() {
                        buf.push_str(" AND ");
                    }
                    let out = ca::rewrite(false, true, false, false, q_ref, dpctx, RewriteSrc::Index(idx_ref), 1, 0)?;
                    buf.push_str(&sift_pg_base::cstr::cstr_lossy(out.cast::<c_char>()));
                    buf.push_str(&step_txt);
                }
            }
            if !buf.is_empty() {
                Explain(&*es).text("Pushed Filter", &buf)?;
            }
            super::direct::explain_marker(spec.marker.cast(), spec.route.cast(), es.cast(), spec.relid)?;
            if spec.text_indexoid != 0 {
                let ra = ca::column_op(1, spec.text_indexoid, 0, 0, 0, 0)?;
                let idx = sift_pg_base::cstr::cstr_lossy(ra.arg0.cast::<c_char>()).into_owned();
                let arms = sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgList>(spec.text_queries.cast());
                let nested = arms.len() > 1;
                let mut sb = String::new();
                for arm in arms {
                    let qs = PgListRef::<Node>::from_raw(arm.cast());
                    let paren = nested && qs.len() > 1;
                    if !sb.is_empty() {
                        sb.push_str(" OR ");
                    }
                    if paren {
                        sb.push('(');
                    }
                    for (j, q) in qs.iter().flatten().enumerate() {
                        if j > 0 {
                            sb.push_str(" AND ");
                        }
                        let qs = deparse_expr(q, PgListRef::NIL, false, None)?;
                        sb.push_str(&idx);
                        sb.push_str(" @@> ");
                        sb.push_str(&qs);
                    }
                    if paren {
                        sb.push(')');
                    }
                }
                Explain(&*es).text("Search Condition", &sb)?;
            }
            Ok(())
        });
    }
}
fn dimension_names(
    ps: PgRef<'_, PlanState>,
    mode: u32,
    es: &PgExplainState,
    mut names: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (rels, _) = ca::walk(ps, 0)?;
    let tag = explain_join_tag(mode);
    for rti in crate::plan::node::pg_bms_members(rels.cast()) {
        let (alias_p, rtekind) = ca::alias_info(7, rti, es)?;
        let alias = unsafe { sift_pg_base::cstr::cstr_lossy(alias_p) }.into_owned();
        let label = match rtekind {
            RTE_FUNCTION => format!("{alias} (function){tag}"),
            RTE_SUBQUERY => format!("{alias} (subquery){tag}"),
            _ => format!("{alias}{tag}"),
        };
        let p = pg_strdup_cx(ptr::null_mut(), &label)?;
        names = pg_lappend(names.cast(), p.cast())?;
    }
    Ok(names)
}
pub(crate) fn explain_join_names(
    children: PgListRef<'_, PlanState>,
    mode: u32,
    es: &PgExplainState,
) -> Result<(), SiftError> {
    let mut names = ptr::null_mut();
    for ps in children.iter().flatten() {
        names = dimension_names(ps, mode, es, names)?;
    }
    if !names.is_null() {
        Explain(es).list(c"Lookup Joins", unsafe { PgListRef::from_raw(names.cast()) }, false)?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_lookup_joins(
    css: *mut c_void,
    ext_ptr: *const CSiftAggExt,
    rows_shared: u64,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let (ext, es_ref) = (&*ext_ptr, &*es);
            let (_, _, custom_ps) = snapshot::custom_scan(&*css.cast())?;
            let cps = PgListRef::<PlanState>::from_raw(custom_ps.cast());
            let ndims = (ext.ndims.max(0) as usize).min(ext.dim.len());
            let (mut names, mut first_rows) = (ptr::null_mut(), 0i64);
            for (dim, child) in ext.dim.iter().take(ndims).zip(cps.iter().flatten()) {
                names = dimension_names(child, dim.mode, es_ref, names)?;
                if dim.first_row {
                    first_rows += 1;
                }
            }
            if !names.is_null() {
                Explain(&*es).list(c"Lookup Joins", PgListRef::from_raw(names.cast()), false)?;
            }
            let (is_text, verbose, analyze, _) = explain_meta(es_ref)?;
            if analyze {
                let (mut read, mut loaded, mut index_scans, mut probes) = (0u64, 0u64, 0u64, 0u64);
                for (dim, child) in ext.dim.iter().take(ndims).zip(cps.iter().flatten()) {
                    let (r, l, ix, pr) = ca::lookup_reads(child)?;
                    read += r;
                    loaded += l;
                    index_scans += ix;
                    probes += pr;
                    if dim.probed {
                        probes += ca::walk(child, 1)?.1;
                    }
                }
                let ops = build_lookup_reads_ops(BuildLookupReadsOpsArgs {
                    is_text,
                    verbose,
                    read: read as i64,
                    loaded: loaded as i64,
                    index_scans: index_scans as i64,
                    rows_shared: rows_shared as i64,
                    first_rows,
                    probes: probes as i64,
                });
                Explain(es_ref).emit(&ops)?;
            }
            Ok(())
        });
    }
}
fn explain_grouping_res(
    spec: &CSiftAggSpec,
    keys: PgListRef<'_, c_char>,
    es: &PgExplainState,
) -> Result<(), SiftError> {
    if spec.sets.count() == 0 {
        if !keys.is_empty() {
            Explain(es).list(c"Group Key", keys, false)?;
        }
        return Ok(());
    }
    let (is_text, _, _, _) = explain_meta(es)?;
    let nsets = spec.sets.len();
    if is_text {
        let kstrs: Vec<String> = keys
            .iter()
            .map(|p| {
                p.map_or_else(String::new, |p| {
                    unsafe { sift_pg_base::cstr::cstr_lossy(p.as_ptr().cast()) }.into_owned()
                })
            })
            .collect();
        let krefs: Vec<&str> = kstrs.iter().map(String::as_str).collect();
        let txt = format_grouping_sets_text(&krefs, &spec.sets[..nsets]);
        return Explain(es).text("Grouping Sets", &txt);
    }
    Explain(es).group(c"Grouping Sets", false, true)?;
    for &mask in &spec.sets[..nsets] {
        let mut set = ptr::null_mut::<PgList>();
        for (j, key) in keys.iter().enumerate() {
            if (mask & (1u32 << j)) != 0 {
                set = pg_lappend(set, key.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))?.cast();
            }
        }
        Explain(es).list(c"Grouping Set", unsafe { PgListRef::from_raw(set.cast()) }, true)?;
    }
    Explain(es).group(c"Grouping Sets", false, false)
}
pub unsafe fn sift_agg_explain_grouping(
    spec: *const CSiftAggSpec,
    keys: *mut PgList,
    es: *mut sift_abi::PgExplainState,
) {
    rs_void(|| unsafe { explain_grouping_res(&*spec, PgListRef::from_raw(keys.cast()), &*es) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_group_keys(
    css: *mut c_void,
    ancestors: *mut c_void,
    spec_ptr: *const CSiftAggSpec,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let (spec, es_ref, css_ref) = (&*spec_ptr, &*es, &*css.cast::<PgCustomScanState>());
            let (_, tlist, _) = snapshot::custom_scan(css_ref)?;
            let dpctx = ca::context(DeparseContext::Plan(es_ref, css_ref, PgListRef::from_raw(ancestors.cast())))?;
            Explain(&*es).text("Strategy", if spec.keys.is_empty() { "Plain" } else { "Hashed" })?;
            if spec.affine || pg_list_len(tlist.cast())? < spec.keys.len() {
                return Ok(());
            }
            let oid0 = spec.source_relid(0);
            let tbl0 = spec.source_is_table(0);
            let mut keys = ptr::null_mut();
            let targets = list_iter_ptr::<sift_abi::PgNode>(tlist.cast());
            for (i, (col, tle)) in spec.keys.iter().zip(targets).enumerate() {
                let e = pg_fields::target_expr(tle as *const _);
                let mut comp = col.derive > 0;
                for bin in spec.bin.iter().take(spec.nbins.max(0) as usize) {
                    if !comp && bin.key == i as i32 {
                        comp = true;
                    }
                }
                let e_ref = PgRef::<Node>::from_raw(e.cast());
                let is_var = pg_fields::tag(e as *const _) == 1;
                let has_vars = if comp && spec.ext.is_null() && !is_var {
                    e_ref.map_or(Ok::<_, SiftError>(false), |er| Ok(ca::step(false, er)?.1.is_some()))?
                } else {
                    false
                };
                if has_vars {
                    let er = e_ref.ok_or_else(|| SiftError::invariant("missing key expression"))?;
                    let label = explain_computed_key(er, dpctx)?;
                    let p = pg_strdup_cx(ptr::null_mut(), &label)?;
                    keys = pg_lappend(keys, p.cast())?.cast();
                } else if let Some(qname) = explain_col_name(oid0, tbl0, col, true)? {
                    let p = pg_strdup_cx(ptr::null_mut(), &qname)?;
                    keys = pg_lappend(keys, p.cast())?.cast();
                } else {
                    return Ok(());
                }
            }
            explain_grouping_res(spec, PgListRef::from_raw(keys.cast()), es_ref)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_sets(spec: *const CSiftAggSpec, es: *mut sift_abi::PgExplainState) {
    unsafe {
        rs_void(|| {
            let (_, _, analyze, _) = explain_meta(&*es)?;
            if analyze && sift_agg_spec_fold_set(&*spec) >= 0 {
                let nsets = (&*spec).sets.count();
                Explain(&*es).int(c"Grouping Sets Derived From Finer Groups", None, i64::from(nsets - 1))?;
            }
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_rows_counted(
    spec_ptr: *const CSiftAggSpec,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let spec = &*spec_ptr;
            let oid0 = spec.source_relid(0);
            let tbl0 = spec.source_is_table(0);
            let mut names = Vec::new();
            for agg in &*spec.calls {
                if agg.kind == SAGG_COUNT_ROWS {
                    if let Some(name) = explain_col_name(oid0, tbl0, &agg.arg, false)? {
                        names.push(name);
                    }
                }
            }
            if !names.is_empty() {
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                if let Some(txt) = format_rows_counted(&refs) {
                    Explain(&*es).text("Distinct Row Key", &txt)?;
                }
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_explain_stream_keys(
    ints: *const c_void,
    keys: *const PgList,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let es_ref = &*es;
            let relid = pg_list_nth_int(ints.cast(), 0)? as u32;
            let varno = pg_list_nth_int(ints.cast(), 1)?;
            let is_table = pg_list_nth_int(ints.cast(), 2)? != 0;
            let heapoid = if is_table { relid } else { ca::column_op(1, 0, 0, 0, 0, relid)?.oid4 };
            let dpctx = ca::context(DeparseContext::Oid(es_ref, heapoid))?;
            let mut labels = ptr::null_mut::<PgList>();
            for key in PgListRef::<Node>::from_raw(keys.cast()).iter().flatten() {
                let e = ca::change_var(key, varno)?;
                let e_ref = PgRef::<Node>::from_raw(e).ok_or_else(|| SiftError::invariant("missing stream key"))?;
                let s = if pg_fields::tag(e.cast()) == 1 {
                    deparse_expr(e_ref, dpctx, false, None)?
                } else {
                    explain_computed_key(e_ref, dpctx)?
                };
                let p = pg_strdup_cx(ptr::null_mut(), &s)?;
                labels = pg_lappend(labels, p.cast())?.cast();
            }
            Explain(&*es).list(c"Group Key", PgListRef::from_raw(labels.cast()), false)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_pushed_aggs(
    css: *mut c_void,
    ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        rs_void(|| {
            let (es_ref, css_ref) = (&*es, &*css.cast::<PgCustomScanState>());
            let dpctx = ca::context(DeparseContext::Plan(es_ref, css_ref, PgListRef::from_raw(ancestors.cast())))?;
            let (rewritten, _, _) = snapshot::custom_scan(css_ref)?;
            let mut aggs = Vec::new();
            finds(PgRef::from_raw(rewritten.cast()), false, &mut |node| {
                if node.tag() == NodeTag::T_Aggref {
                    aggs.push(node);
                    return Ok(Some(false));
                }
                Ok(None)
            })?;
            let mut labels = ptr::null_mut::<PgList>();
            for agg in aggs {
                labels = pg_lappend(labels, ca::cut_agg(agg, dpctx)?.cast())?.cast();
            }
            if !labels.is_null() {
                Explain(&*es).list(c"Aggregates", PgListRef::from_raw(labels.cast()), false)?;
            }
            Ok(())
        });
    }
}
