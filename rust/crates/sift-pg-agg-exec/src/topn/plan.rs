use crate::abi::par::{
    PG_CMD_SELECT, PG_COERCE_EXPLICIT_CALL, PG_F_INT8_INT2, PG_F_INT8_INT4, PG_F_JSONB_OBJECT_FIELD,
    PG_F_JSONB_OBJECT_FIELD_TEXT, PG_FIRST_NORMAL_OID, PG_LIMIT_COUNT, PG_LIMIT_WITH_TIES, PWT_TAG_COERCEVIAIO,
    PWT_TAG_CONST, PWT_TAG_CUSTOMPATH, PWT_TAG_FUNCEXPR, PWT_TAG_GATHERMERGEPATH, PWT_TAG_OPEXPR,
    PWT_TAG_PROJECTIONPATH, PWT_TAG_RELABEL, PWT_TAG_SORTPATH, PWT_TAG_VAR, SIFT_AGG_PARAM_ROWS, SIFT_TOURN_MAX_KEYS,
};
use crate::abi::pg_leaves::{
    ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, agg_enabled,
    alloc_null_safe_cstr, c_try, contain_volatile_functions, copyObjectImpl, exprCollation, exprType,
    get_equality_op_for_ordering_op, get_opcode, get_sortgroupclause_expr, get_sortgroupref_clause_noerr, lappend,
    list_copy_head, list_iter_ptr, list_len, list_nth_ptr, makeString, mcxt_cur, node_fields, node_tag, plan_param,
    pwt_pg_entry, sift_fast_disabled, sift_plan_init, sift_strip_relabel, u64_p,
};
use crate::abi::win_topn::{CSiftAggTopNSpec, CSiftTournKey};
use crate::common::pg_run;
use crate::consts::{INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID};
use crate::host::sift_agg_input_attno;
use crate::host::{
    agg_planned_expr_may_raise, agg_planned_rinfos_may_raise, sift_agg_deparse_planning, sift_agg_input_add_text,
    sift_agg_input_add_var, sift_agg_rel_sorted_by, sift_agg_scan_tlist, sift_agg_var_nonnull, sift_agg_vexpr_quals,
    sift_store_ops_for_oid,
};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::vexpr::host::col_order_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::JSONBOID;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs::integer;
use sift_pg_base::pg::planner::live;
use sift_pg_base::sys::pg::{Const, FuncExpr, Node, Param, ParamKind, ParamListInfoData, TargetEntry};
use sift_pg_base::zero::FromZeros;
unsafe fn sort_key_text(root: *mut sift_abi::HostPlannerInfo, e: *mut c_void) -> Result<String, SiftError> {
    let mut_e = unsafe { c_try(|| sift_plan_init(e.cast(), root))? };
    let p = unsafe { c_try(|| sift_agg_deparse_planning(root, mut_e.cast(), false))? };
    Ok(unsafe { cstr_or_empty(p) }.to_owned())
}
/// The sort keys of a query as texts for `EXPLAIN`.
///
/// # Safety
/// `root` is the running planner.
pub unsafe fn topn_desc(root: *mut sift_abi::HostPlannerInfo, nkeys: c_int) -> Result<*mut PgList, SiftError> {
    unsafe {
        let rtf = node_fields::root(live(root)?);
        let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
        let head = c_try(|| list_copy_head(u64_p(qf[3]), nkeys))?;
        let tlist: *mut c_void = u64_p(qf[2]);
        let mut keys: *mut PgList = ptr::null_mut();
        for sgc in list_iter_ptr::<u8>(head.cast()) {
            let sf = node_fields::sort(live(sgc)?);
            let mut desc = false;
            let _ = c_try(|| get_equality_op_for_ordering_op(sf[0] as u32, &raw mut desc))?;
            let nf = sf[1] != 0;
            let expr = c_try(|| get_sortgroupclause_expr(sgc.cast(), tlist.cast()))?;
            let txt = sort_key_text(root, expr.cast())?;
            let d_s = if desc { " DESC" } else { "" };
            let n_s = if nf == desc {
                ""
            } else if nf {
                " NULLS FIRST"
            } else {
                " NULLS LAST"
            };
            let cs = alloc_null_safe_cstr(&format!("{}{}{}", txt, d_s, n_s))?;
            let sn = c_try(|| makeString(cs))?;
            keys = c_try(|| lappend(keys, sn.cast()))?;
        }
        Ok(keys)
    }
}
pub unsafe fn sift_agg_topn_desc(root: *mut sift_abi::HostPlannerInfo, nkeys: c_int) -> *mut PgList {
    pg_run(ptr::null_mut(), || unsafe { topn_desc(root, nkeys) })
}
/// `LIMIT` plus `OFFSET`, or -1 when they are no constants or their sum is too large.
pub fn topn_bound(limit: Option<PgRef<'_, Node>>, offset: Option<PgRef<'_, Node>>) -> i64 {
    let rows = |n: PgRef<'_, Node>| n.cast::<Const>()?.value().map(|v| v as i64);
    limit.and_then(rows).zip(offset.map_or(Some(0), rows)).and_then(|(l, o)| l.checked_add(o)).unwrap_or(-1)
}
pub unsafe extern "C" fn sift_agg_topn_bound(limit: *const c_void, offset: *const c_void) -> i64 {
    unsafe { topn_bound(PgRef::from_raw(limit.cast()), PgRef::from_raw(offset.cast())) }
}
/// Shows the sort keys of a Top-N node and how many rows it keeps.
///
/// # Safety
/// `es` is the running `EXPLAIN`, and `keys` comes from [`topn_desc`].
pub unsafe fn topn_explain(
    es: *mut sift_abi::PgExplainState,
    keys: *const PgList,
    bound: i64,
    prefix: bool,
    ties: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut labels: *mut c_void = ptr::null_mut();
        for k in list_iter_ptr::<u8>(keys.cast()) {
            let s = sift_pg_base::sys::pg_str_value(k.cast()).cast();
            labels = c_try(|| lappend(labels.cast(), s))?.cast();
        }
        let prop = if prefix { c"Presorted Key".as_ptr() } else { c"Sort Key".as_ptr() };
        c_try(|| {
            ExplainPropertyList(prop, labels.cast(), es);
            if bound >= 0 {
                ExplainPropertyInteger(c"Row Bound".as_ptr(), ptr::null(), bound, es);
            } else if bound == -1 {
                ExplainPropertyText(c"Row Bound Source".as_ptr(), c"Query parameters".as_ptr(), es);
            }
            if ties {
                ExplainPropertyBool(c"Includes Ties".as_ptr(), true, es);
            }
        })
    }
}
pub unsafe fn sift_agg_topn_explain(
    es: *mut sift_abi::PgExplainState,
    keys: *const PgList,
    bound: i64,
    prefix: bool,
    ties: bool,
) {
    pwt_pg_entry(|| unsafe { topn_explain(es, keys, bound, prefix, ties) });
}
pub fn tournament_keys_ok(spec: &CSiftAggTopNSpec) -> bool {
    if spec.is_table {
        // SAFETY: `sift_store_ops_for_oid` returns a static ops table or null for any OID.
        let ops = unsafe { sift_store_ops_for_oid(spec.indexoid, true) }.cast::<crate::abi::win_topn::CSiftStoreOps>();
        // SAFETY: `ops.name` is a static C string.
        if ops.is_null() || unsafe { cstr_or_empty((*ops).name) } != "f2" {
            return false;
        }
    }
    let nkeys = (spec.nkeys.max(0) as usize).min(spec.key.len());
    for k in 0..nkeys {
        if !spec.keyexpr[k].is_null() || !sift_agg_exec::win::plan::topn_int_order_type(spec.key[k].typid) {
            return false;
        }
    }
    true
}
fn count_param(expr: PgRef<'_, Node>) -> Option<PgRef<'_, Param>> {
    let node = match expr.cast::<FuncExpr>() {
        Some(call) if matches!(call.funcid(), PG_F_INT8_INT4 | PG_F_INT8_INT2) => call.args().get(0)?,
        _ => expr,
    };
    node.cast::<Param>().filter(|p| p.paramkind() == ParamKind::PARAM_EXTERN)
}

fn count_ok(expr: PgRef<'_, Node>) -> bool {
    if let Some(c) = expr.cast::<Const>() {
        return c.consttype() == INT8OID;
    }
    count_param(expr).is_some_and(|p| matches!(p.paramtype(), INT8OID | INT4OID | INT2OID))
}

fn count_value(params: Option<&ParamListInfoData>, expr: Option<PgRef<'_, Node>>) -> Result<Option<i64>, SiftError> {
    let Some(node) = expr else { return Ok(None) };
    if let Some(c) = node.cast::<Const>() {
        return Ok(c.value().map(|v| v as i64));
    }
    let param = count_param(node).ok_or_else(|| SiftError::invariant("invalid Top-N count expression"))?;
    let value = plan_param(params, param.paramid())?;
    Ok((value[1] == 0).then(|| match param.paramtype() {
        INT8OID => value[0] as i64,
        INT4OID => i64::from(value[0] as i32),
        _ => i64::from(value[0] as i16),
    }))
}

impl CSiftAggTopNSpec {
    unsafe fn counts(&self) -> (Option<PgRef<'_, Node>>, Option<PgRef<'_, Node>>) {
        unsafe { (PgRef::from_raw(self.limit.cast()), PgRef::from_raw(self.offset.cast())) }
    }

    pub(super) unsafe fn evaluated_counts(
        &self,
        params: Option<&ParamListInfoData>,
    ) -> Result<(Option<i64>, i64), SiftError> {
        let (limit, offset) = unsafe { self.counts() };
        Ok((count_value(params, limit)?, count_value(params, offset)?.unwrap_or(0)))
    }

    pub(super) unsafe fn estimated_counts(&self) -> (f64, f64) {
        let (limit, offset) = unsafe { self.counts() };
        let rows = integer(limit).map_or(SIFT_AGG_PARAM_ROWS, |v| v as f64);
        (rows, rows + integer(offset).unwrap_or(0) as f64)
    }
}
unsafe fn outputs_may_raise(root: *mut sift_abi::HostPlannerInfo, q: *const c_void) -> Result<bool, SiftError> {
    unsafe {
        let qf = node_fields::query_properties(live(q)?);
        let tl: *const c_void = u64_p(qf[2]);
        let sc: *mut c_void = u64_p(qf[3]);

        for te in list_iter_ptr::<u8>(tl.cast()) {
            let tef = node_fields::target(live(te)?);
            let sref = tef[2] as u32;
            if c_try(|| get_sortgroupref_clause_noerr(sref, sc.cast()))?.is_null()
                && c_try(|| agg_planned_expr_may_raise(root, u64_p(tef[0])))?
            {
                return Ok(true);
            }
        }

        Ok(false)
    }
}
pub unsafe fn shape_ok(root: *mut sift_abi::HostPlannerInfo, spec: *mut CSiftAggTopNSpec) -> Result<bool, SiftError> {
    unsafe {
        let rtf = node_fields::root(live(root)?);
        let q: *const c_void = u64_p(rtf[0]);
        let qf = node_fields::query_properties(live(q)?);
        let fl = qf[1];
        let sc: *const c_void = u64_p(qf[3]);
        let lc: *mut c_void = u64_p(qf[6]);
        let lo: *mut c_void = u64_p(qf[7]);

        let Some(limit) = PgRef::<Node>::from_raw(lc.cast()) else { return Ok(false) };
        let offset = PgRef::<Node>::from_raw(lo.cast());
        if !agg_enabled()
            || qf[0] != PG_CMD_SELECT
            || (fl & (1 | 16 | 32 | 2 | 4 | 64 | 128 | 256)) != 0
            || sc.is_null()
            || (list_len(sc.cast::<PgList>().as_ref()) as usize) > SIFT_TOURN_MAX_KEYS
            || !count_ok(limit)
            || !offset.is_none_or(count_ok)
            || outputs_may_raise(root, q)?
        {
            return Ok(false);
        }
        if limit.cast::<Const>().is_some_and(|c| c.value().is_none_or(|v| v as i64 <= 0))
            || integer(offset).is_some_and(|v| v < 0)
        {
            return Ok(false);
        }
        let lopt = ((fl >> 16) & 0xffff) as u32;
        let spec = &mut *spec;
        spec.limit = lc.cast();
        spec.offset = lo.cast();
        spec.with_ties = lopt == PG_LIMIT_WITH_TIES;
        Ok(lopt == PG_LIMIT_COUNT || spec.with_ties)
    }
}
#[derive(Debug)]
pub struct TopNPlan<'a> {
    pub root: PgRef<'a, sift_pg_sys::pg::PlannerInfo>,
    pub rel: PgRef<'a, sift_pg_sys::pg::RelOptInfo>,
    pub out: PgRef<'a, sift_pg_sys::pg::RelOptInfo>,
    pub src: &'a CSiftAggRelSource,
    pub spec: CSiftAggTopNSpec,
    pub inp: CSiftAggInput,
    pub scan_tlist: PgListRef<'a, TargetEntry>,
    pub quals: PgListRef<'a, Node>,
    pub lead: Option<PgRef<'a, sift_pg_sys::pg::Var>>,
}
unsafe fn key_col(p: &mut TopNPlan<'_>, v: *const c_void, key: &mut CSiftAggCol) -> Result<bool, SiftError> {
    unsafe {
        let vf = node_fields::var(live(v)?);
        let vatt = vf[1] as i64 as i16;
        let vtype = vf[3] as u32;

        if p.spec.is_table {
            *key = FromZeros::new_zeroed();
            key.attno = i32::from(vatt);
            key.typid = vtype;
            return Ok(sift_agg_exec::win::plan::topn_table_key_type_ok(vtype));
        }
        let slot = if vtype == TEXTOID || vtype == VARCHAROID {
            c_try(|| sift_agg_input_add_text(&raw mut p.inp, v.cast()))?
        } else {
            c_try(|| sift_agg_input_add_var(&raw mut p.inp, v.cast()))?
        };
        if slot < 0 {
            return Ok(false);
        }
        let col = &p.inp.col[slot as usize];
        if !sift_agg_exec::win::plan::topn_index_key_type_ok(col.typid, col.r#type) {
            return Ok(false);
        }
        *key = FromZeros::new_zeroed();
        key.attno = i32::from(col.attno);
        key.typid = col.typid;
        key.scale = i32::from(col.scale);
        Ok(true)
    }
}
unsafe fn json_doc(n: *const c_void, relid: u32) -> Result<bool, SiftError> {
    unsafe {
        if node_tag(PgRef::from_raw(n.cast())) == PWT_TAG_VAR {
            let vf = node_fields::var(live(n)?);
            return Ok((vf[0] as u32) == relid
                && vf[2] == 0
                && (vf[1] as i64 as i16) > 0
                && (vf[3] as u32) == JSONBOID);
        }
        json_member(n, relid, PG_F_JSONB_OBJECT_FIELD)
    }
}
unsafe fn json_member(n: *const c_void, relid: u32, fnoid: u32) -> Result<bool, SiftError> {
    unsafe {
        if node_tag(PgRef::from_raw(n.cast())) != PWT_TAG_OPEXPR {
            return Ok(false);
        }
        let of = node_fields::operator(live(n)?);
        if c_try(|| get_opcode(of[0] as u32))? != fnoid {
            return Ok(false);
        }
        let args: *const PgList = u64_p(of[1]);
        let a1 = list_nth_ptr(args.cast::<PgList>().as_ref(), 1);
        if node_tag(PgRef::from_raw(a1.cast())) != PWT_TAG_CONST || node_fields::constant(live(a1)?)[1] != 0 {
            return Ok(false);
        }
        json_doc(list_nth_ptr(args.cast::<PgList>().as_ref(), 0).cast_const().cast(), relid)
    }
}
unsafe fn uncast(n: *const c_void) -> Result<*const c_void, SiftError> {
    unsafe {
        let tag = node_tag(PgRef::from_raw(n.cast()));
        if tag == PWT_TAG_RELABEL || tag == PWT_TAG_COERCEVIAIO {
            return uncast(u64_p(node_fields::unwrap(live(n)?)[0]));
        }
        if tag != PWT_TAG_FUNCEXPR {
            return Ok(n);
        }
        let ff = node_fields::function(live(n)?);
        if ff[1] == PG_COERCE_EXPLICIT_CALL || (ff[0] as u32) >= PG_FIRST_NORMAL_OID {
            return Ok(n);
        }
        let args: *const PgList = u64_p(ff[2]);
        for arg in list_iter_ptr::<u8>(args.cast()).skip(1) {
            if node_tag(PgRef::from_raw(arg.cast())) != PWT_TAG_CONST {
                return Ok(n);
            }
        }
        uncast(list_nth_ptr(args.cast::<PgList>().as_ref(), 0).cast_const().cast())
    }
}
unsafe fn pg_reads_in_order(out: PgRef<'_, sift_pg_sys::pg::RelOptInfo>) -> Result<bool, SiftError> {
    unsafe {
        let plist: *const c_void = u64_p(node_fields::rel_target(out)[2]);
        for path in list_iter_ptr::<u8>(plist.cast()) {
            let mut cur: *const c_void = path.cast_const().cast();
            while matches!(node_tag(PgRef::from_raw(cur.cast())), PWT_TAG_PROJECTIONPATH | PWT_TAG_GATHERMERGEPATH) {
                cur = u64_p(node_fields::path_data(live(cur)?)[3]);
            }
            if node_tag(PgRef::from_raw(path.cast())) != PWT_TAG_CUSTOMPATH
                && sift_fast_disabled(path.cast()) == 0
                && node_tag(PgRef::from_raw(cur.cast())) != PWT_TAG_SORTPATH
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn json_key(p: &mut TopNPlan<'_>, sort: *mut c_void, k: usize) -> Result<bool, SiftError> {
    unsafe {
        let relid = node_fields::relation(p.rel)[0] as u32;
        let typid = c_try(|| exprType(sort.cast()))?;
        let unc = uncast(sort)?;
        if (!json_member(unc, relid, PG_F_JSONB_OBJECT_FIELD_TEXT)?
            && !json_member(unc, relid, PG_F_JSONB_OBJECT_FIELD)?)
            || typid >= PG_FIRST_NORMAL_OID
            || c_try(|| contain_volatile_functions(sort.cast()))?
            || (c_try(|| agg_planned_expr_may_raise(p.root.as_ptr().cast(), sort.cast()))? && pg_reads_in_order(p.out)?)
        {
            return Ok(false);
        }
        p.spec.key[k] = FromZeros::new_zeroed();
        p.spec.key[k].typid = typid;
        p.spec.keyexpr[k] = c_try(|| copyObjectImpl(sort.cast()))?.cast();
        Ok(true)
    }
}
pub unsafe fn compile_keys(p: &mut TopNPlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        let rtf = node_fields::root(p.root);
        let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
        let sc: *const c_void = u64_p(qf[3]);
        let tl: *mut c_void = u64_p(qf[2]);
        let relid = node_fields::relation(p.rel)[0] as u32;

        for sgc in list_iter_ptr::<u8>(sc.cast()) {
            let sf = node_fields::sort(live(sgc)?);
            let sortop = sf[0] as u32;
            let nf = sf[1] != 0;
            let sort = c_try(|| get_sortgroupclause_expr(sgc.cast(), tl.cast()))?;
            let e = sift_strip_relabel(sort);
            let mut reverse = false;
            if c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut reverse))? == 0 {
                return Ok(false);
            }
            let nk = p.spec.nkeys as usize;
            if node_tag(PgRef::from_raw(e.cast())) == PWT_TAG_VAR {
                let st = c_try(|| exprType(sort))?;
                let et = c_try(|| exprType(e))?;
                let vno = node_fields::var(live(e)?)[0] as u32;
                let mut kc = CSiftAggCol::default();
                if st != et || vno != relid || !key_col(p, e.cast(), &mut kc)? {
                    return Ok(false);
                }
                p.spec.key[nk] = kc;
            } else if !json_key(p, sort.cast(), nk)? {
                return Ok(false);
            }
            p.spec.order[nk] = CSiftTournKey { desc: reverse, nulls_first: nf };
            p.spec.sortop[nk] = sortop;
            p.spec.collation[nk] = c_try(|| exprCollation(sort))?;
            if nk == 0 {
                p.lead = PgRef::<Node>::from_raw(e.cast()).and_then(PgRef::cast);
                if c_try(|| {
                    sift_agg_var_nonnull(
                        p.root.as_ptr().cast(),
                        p.rel.as_ptr().cast(),
                        p.lead.map_or(ptr::null_mut(), |v| v.as_ptr().cast()),
                    )
                })? {
                    p.spec.order[0].nulls_first = reverse;
                }
            }
            p.spec.nkeys += 1;
        }

        Ok(true)
    }
}
unsafe fn scan_attno(te: Option<PgRef<'_, TargetEntry>>) -> Result<i32, SiftError> {
    let te = te.ok_or_else(|| SiftError::invariant("missing scan target"))?;
    let e: *const c_void = u64_p(node_fields::target(te)[0]);
    Ok(node_fields::var(unsafe { live(e)? })[1] as i32)
}
pub unsafe fn compile_outputs(p: &mut TopNPlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        let of = node_fields::rel_target(p.out);
        let rf = node_fields::relation(p.rel);
        let inv_tag = sift_pg_base::sys::pg_layout().t_invalid as i32;

        p.scan_tlist = PgListRef::from_raw(c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, inv_tag))?.cast());
        for te in p.scan_tlist {
            if scan_attno(te)? <= 0 {
                return Ok(false);
            }
        }
        'keys: for k in 0..(p.spec.nkeys as usize) {
            if !p.spec.keyexpr[k].is_null() {
                continue;
            }
            let target = sift_agg_input_attno(&p.inp, i32::from(p.spec.key[k].attno));
            for te in p.scan_tlist {
                if scan_attno(te)? == target {
                    continue 'keys;
                }
            }
            return Ok(false);
        }
        Ok(!p.scan_tlist.is_empty())
    }
}
pub unsafe fn compile_quals(p: &mut TopNPlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        let rf = node_fields::relation(p.rel);
        let relid = rf[0] as u32;
        let bri: *mut PgList = u64_p(rf[7]);

        let mut quals = ptr::null_mut();
        for ri in list_iter_ptr::<u8>(bri.cast()) {
            let rif = node_fields::restrict(live(ri)?);
            if rif[0] != 0 {
                return Ok(false);
            }
            quals = c_try(|| lappend(quals, u64_p(rif[1])))?;
        }
        if c_try(|| agg_planned_rinfos_may_raise(p.root.as_ptr().cast(), bri))? {
            return Ok(false);
        }
        p.quals = PgListRef::from_raw(quals.cast());
        let mut probe = vec![0u8; 41616];
        let cx = mcxt_cur();
        c_try(|| sift_agg_vexpr_quals(cx, quals, relid, ptr::null_mut(), &raw mut p.inp, probe.as_mut_ptr().cast()))
    }
}
pub fn leading_key_ordered(spec: &CSiftAggTopNSpec) -> Result<bool, SiftError> {
    let att = i32::from(spec.key[0].attno);
    Ok(col_order_ok(spec.key[0].typid, spec.collation[0], true)?
        // SAFETY: `att` is a valid pointer for the call, and `c_try` catches errors.
        && unsafe { c_try(|| sift_agg_rel_sorted_by(spec.indexoid, spec.is_table, &raw const att, 1))? }
        && spec.order[0].desc == spec.order[0].nulls_first)
}
pub use crate::topn::plan_cost::*;
