#![cfg(feature = "host-pg")]
use super::*;
use crate::ile::safety;
use crate::pg::NodeOpt;
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::client::{list_length, read};
use crate::plan::host::inlines::host_op;
use crate::plan::host::{inspect, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;
type RelOpt<'a> = Option<PgRef<'a, sys::RelOptInfo>>;

pub(crate) struct GroupPlan<'a> {
    pub root: RootOpt<'a>,
    pub input: RelOpt<'a>,
    pub output: RelOpt<'a>,
    pub extra: NodeOpt<'a>,
    pub expressions: PgListRef<'a, sys::Node>,
}
pub(crate) fn deparse_context<'a>(oid: u64) -> Result<NodeOpt<'a>, SiftError> {
    let ap = pg::relation_name(oid)?;
    // SAFETY: `deparse_context_for` returns a live deparse context list.
    unsafe { Ok(PgRef::from_raw(pg_try_call(|| deparse_context_for(ap.cast(), oid as u32).cast())?)) }
}
pub(crate) fn advice_column<'a>(b: NodeOpt<'a>, at: i64) -> Result<(NodeOpt<'a>, u64), SiftError> {
    let b = b.as_ptr();
    let relation_info = inspect::relation_info(b);
    let mut r1 = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(r1, scope_catalog, u = [1], p = [b], i = [1])?;
    let is_ix = !r1.object.is_null();
    let ho = if is_ix { r1.type_id } else { relation_info.oid };
    let hat = if at <= 0 || at > relation_info.natts as i64 {
        0
    } else if is_ix {
        arr_rw(r1.object.cast(), 2, (at - 1) as u64, false, 1) as i64
    } else {
        at
    };
    if hat <= 0 {
        return Ok((None, 0));
    }
    let an = pg::attribute_name(ho, hat, 1)?;
    let relation_attr = inspect::relation_attr(b, at);
    // SAFETY: `an` is null or a live palloc'd C string.
    Ok((unsafe { PgRef::from_raw(an) }, relation_attr.ty))
}
pub(crate) fn deparse_quals<'a>(
    base: NodeOpt<'a>,
    quals: NodeOpt<'a>,
    context: NodeOpt<'a>,
    oid: u64,
    remap: bool,
) -> Result<(NodeOpt<'a>, NodeOpt<'a>), SiftError> {
    let (base, quals, context) = (base.as_ptr(), quals.as_ptr(), context.as_ptr());
    let relation_info = inspect::relation_info(base);
    let mut r1 = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(r1, scope_catalog, u = [1], p = [base], i = [1])?;
    let mut cx = AdviceCtx { natts: relation_info.natts as i64, indkeys: r1.object.cast(), remap, valid: true };
    let exp = pg::ast_ands_explicit(quals)?;
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let (dp, vn) = unsafe {
        let an = advice_qual_mut(exp.cast(), (&raw mut cx).cast(), &mut st, &mut eb);
        let dp =
            if cx.valid && (remap || pg_try_call(|| u64::from(sift_derived_predicate_ok(quals.cast(), true)))? != 0) {
                pg_try_call(|| (deparse_expression(an.cast(), context.cast(), false, false)).cast::<PgNode>())?
            } else {
                ptr::null_mut()
            };
        let mut vn = ptr::null_mut();
        if !remap && !dp.is_null() {
            let vs = crate::plan::host::pg::ast_var_clause(quals, i64::from(0))?;
            for v in crate::plan::host::client::list_ptrs(vs) {
                let an_a = pg::attribute_name(oid, read::var_attno(v) as i64, 1)?;
                if !an_a.is_null() {
                    vn = an_a;
                    break;
                }
            }
        }
        (PgRef::from_raw(dp), PgRef::from_raw(vn))
    };
    Ok((dp, vn))
}
pub(crate) fn scope_advice(p: NodeOpt<'_>, dm: RelOpt<'_>, fa: i64, mb: i64) -> Result<(), SiftError> {
    let (p, Some(dm)) = (p.as_ptr(), dm) else {
        return Ok(());
    };
    unsafe {
        let Some(rt) = PgRef::<sys::PlannerInfo>::from_raw(fd_ptr(p, FD_AGGPLAN_ROOT).cast()) else {
            return Ok(());
        };
        let Some(rl) = PgRef::<sys::RelOptInfo>::from_raw(fd_ptr(p, FD_AGGPLAN_REL).cast()) else {
            return Ok(());
        };
        let dm_id = dm.relid();
        let dm_rte = rt.rte(dm_id);
        let Some(rtb) = rt.rte(rl.relid()) else {
            return Ok(());
        };
        let tb = u64::from(rtb.relid());
        let mut ky = 0i64;
        let key_ok = |vt: u32, vc: u32| -> Result<bool, SiftError> {
            Ok(pg_try_call(|| u64::from(sift_scope_word_type(vt)))? != 0
                || pg_try_call(|| sift_keymap_column_refusal(vt, vc).cast::<PgNode>())?.is_null())
        };
        for restriction in dm.baserestrictinfo().of::<sys::RestrictInfo>() {
            let Some(op) = restriction.clause().and_then(PgRef::cast::<sys::OpExpr>) else {
                continue;
            };
            let args = op.args();
            if args.len() != 2 {
                continue;
            }
            let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
                continue;
            };
            let (v, vl) = if let Some(v) = l.cast::<sys::Var>() {
                (v, r)
            } else if let Some(v) = r.cast::<sys::Var>() {
                (v, l)
            } else {
                continue;
            };
            let Some(c) = vl.cast::<sys::Const>() else {
                continue;
            };
            if c.constisnull() {
                continue;
            }
            let va = i64::from(v.varattno());
            if v.varno() as u32 == dm_id && va > 0 && va != mb && key_ok(v.vartype(), v.varcollid())? {
                let of = pg::btree_family(v.vartype())?;
                let st = pg::operator_strategy(u64::from(op.opno()), of)?;
                if st == 3 {
                    ky = va;
                    break;
                }
            }
        }
        if ky <= 0 {
            let ptl = rt.processed_tlist().as_ptr().cast();
            if let Some(parse) = rt.parse() {
                for clause in parse.group_clause().iter().flatten() {
                    let ga = pg::sort_expression(clause.as_ptr().cast(), ptl)?;
                    let Some(v) = PgRef::<sys::Node>::from_raw(ast_helpers::plain_var_impl(ga).cast())
                        .and_then(PgRef::cast::<sys::Var>)
                    else {
                        continue;
                    };
                    let va = i64::from(v.varattno());
                    if v.varno() as u32 == dm_id && va > 0 && va != mb && key_ok(v.vartype(), v.varcollid())? {
                        ky = va;
                        break;
                    }
                }
            }
        }
        let Some(dm_rte) = dm_rte else {
            return Ok(());
        };
        if dm_rte.rtekind() != sys::RTEKind::RTE_RELATION || fa <= 0 || mb <= 0 || ky <= 0 {
            return Ok(());
        }
        let dm_oid = u64::from(dm_rte.relid());
        let at = pg::attribute_layout(dm_oid, mb)?;
        if !key_ok(at.ty as u32, at.collation as u32)? {
            return Ok(());
        }
        let qid = |oid: u64| -> Result<String, SiftError> {
            let x = pg::qualified_name(oid)?;
            Ok(sift_pg_base::guard::cstr_or_empty(x.cast()).to_owned())
        };
        let qatt = |oid: u64, att: i64| -> Result<String, SiftError> {
            let x = pg::attribute_name(oid, att, 0)?;
            let name = pg::quote_name(x)?;
            Ok(sift_pg_base::guard::cstr_or_empty(name.cast()).to_owned())
        };
        let pairs = format!("{}({}, {})", qid(dm_oid)?, qatt(dm_oid, mb)?, qatt(dm_oid, ky)?);
        let ql = pg::literal(pairs.as_ptr().cast(), pairs.len() as u64)?;
        let qls = sift_pg_base::guard::cstr_or_empty(ql.cast());
        let sql = format!("CREATE INDEX ON {} USING sift_scope ({}) WITH (pairs = {})\0", qid(tb)?, qatt(tb, fa)?, qls);
        let sql_p = sift_pg_base::pg::gateway::pstrdup_checked(sql.trim_end_matches('\0'))?;
        let rows = rl.rows() as i64;
        pg_try_call(|| {
            sift_stats_index_advice(tb as u32, c"scope_join_missing".as_ptr().cast_mut(), rows, sql_p.cast());
        })?;
        Ok(())
    }
}
pub(crate) fn factor_sum<'a>(
    sum: NodeOpt<'a>,
    product: NodeOpt<'a>,
    column: NodeOpt<'a>,
    factor: NodeOpt<'a>,
    left: bool,
) -> Result<NodeOpt<'a>, SiftError> {
    let sm = pg::ast_copy(sum.as_ptr())?;
    let pr = pg::ast_copy(product.as_ptr())?;
    let c2 = pg::ast_copy(column.as_ptr())?;
    let c3 = pg::ast_copy(factor.as_ptr())?;
    let te0 = list_node(read::agg_args(crate::pg::planner_node(&sm)).cast(), 0).cast();
    fd_set_ptr(te0, FD_TARGETENTRY_EXPR, c2);
    let args = if left { pg::list2(sm, c3)? } else { pg::list2(c3, sm)? };
    fd_set_ptr(pr, FD_OPEXPR_ARGS, args);
    // SAFETY: `pr` is a newly copied live `OpExpr`.
    Ok(unsafe { PgRef::from_raw(pr) })
}
pub(crate) fn open_source<'a>(source: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let source = source.as_ptr();
    let oid = fd_get(source, FD_SIFTAGGRELSOURCE_RELOID);
    let it = fd_get(source, FD_SIFTAGGRELSOURCE_IS_TABLE);
    // SAFETY: `sift_agg_source_open` returns null or a live relation handle.
    unsafe {
        Ok(PgRef::from_raw(pg_try_call(|| {
            sift_agg_source_open(oid as u32, it != 0, 1, ptr::null_mut()).cast::<PgNode>()
        })?))
    }
}
pub(crate) fn compile_path<'a>(
    group: &GroupPlan<'a>,
    members: bool,
    source: NodeOpt<'a>,
    relation: NodeOpt<'a>,
) -> Result<(NodeOpt<'a>, u64), SiftError> {
    let p_ref = new_plan(group, members, FD_AGGPLAN_BATCH_OK, FD_AGGPLAN_NUMERIC_PATHS)?;
    let p = p_ref.as_ptr();
    if unsafe {
        sift_agg_plan_bind(
            PgRef::from_raw(p.cast()),
            source.as_ptr().cast_const().cast(),
            PgRef::from_raw(relation.as_ptr().cast()),
        )
    }
    .map(u64::from)?
        == 0
    {
        return Ok((p_ref, 0));
    }
    let ops = field_pointer(p, FD_AGGPLAN_OPS);
    let features = inspect::features(ops);
    fd_set(
        p,
        FD_AGGPLAN_CHECK_PATH_AVG,
        u64::from(fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0 && (features.json & (1 << 13)) != 0),
    );
    let (ap, extra) = unsafe { (&mut *p.cast(), PgRef::from_raw(group.extra.as_ptr().cast())) };
    let ok = crate::plan::rewrites::plan::compile_on_impl(ap, extra, group.expressions)?;
    Ok((p_ref, members_flags(p_ref, ok)?))
}
pub(crate) fn offer_group(
    group: &GroupPlan<'_>,
    plan: NodeOpt<'_>,
    source: NodeOpt<'_>,
    relation: NodeOpt<'_>,
    parallel: bool,
) -> Result<(), SiftError> {
    let plan = plan.as_ptr();
    let extra_p = group.extra.as_ptr();
    let hv =
        if !extra_p.is_null() { field_pointer(extra_p, FD_GROUPPATHEXTRADATA_HAVINGQUAL) } else { ptr::null_mut() };
    let (ap, hv_r) = unsafe { (&mut *plan.cast(), PgRef::from_raw(hv.cast())) };
    if let Some(out_r) = group.output {
        crate::plan::rewrites::plan::add_group_path_impl(ap, out_r, group.expressions, hv_r)?;
    }
    if parallel && !crate::plan::rewrites::plan::outputs_as_written_impl(ap, hv_r)? {
        let rt = fd_ptr(plan, FD_AGGPLAN_ROOT);
        let rl = fd_ptr(plan, FD_AGGPLAN_REL);
        let out = fd_ptr(plan, FD_AGGPLAN_OUT);
        let mb = fd_get(plan, FD_AGGPLAN_MEMBERS);
        let cpa = fd_get(plan, FD_AGGPLAN_CHECK_PATH_AVG);
        let pp = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
        fd_set_ptr(pp, FD_AGGPLAN_ROOT, rt);
        fd_set_ptr(pp, FD_AGGPLAN_REL, rl);
        fd_set_ptr(pp, FD_AGGPLAN_OUT, out);
        fd_set(pp, FD_AGGPLAN_BATCH_OK, 1);
        fd_set(pp, FD_AGGPLAN_MEMBERS, mb);
        fd_set(pp, FD_AGGPLAN_NUMERIC_PATHS, 1);
        fd_set(pp, FD_AGGPLAN_NO_REWRITE, 1);
        fd_set(pp, FD_AGGPLAN_PAR_ONLY, 1);
        if unsafe {
            sift_agg_plan_bind(
                PgRef::from_raw(pp.cast()),
                source.as_ptr().cast_const().cast(),
                PgRef::from_raw(relation.as_ptr().cast()),
            )
        }
        .map(u64::from)?
            != 0
        {
            fd_set(pp, FD_AGGPLAN_CHECK_PATH_AVG, cpa);
            let (pp_ap, extra, hv_r) =
                unsafe { (&mut *pp.cast(), PgRef::from_raw(extra_p.cast()), PgRef::from_raw(hv.cast())) };
            if crate::plan::rewrites::plan::compile_on_impl(pp_ap, extra, group.expressions)?
                && let Some(out_r) = group.output
            {
                crate::plan::rewrites::plan::add_group_path_impl(pp_ap, out_r, group.expressions, hv_r)?;
            }
        }
    }
    Ok(())
}
pub(crate) fn close_source(relation: NodeOpt<'_>, source: NodeOpt<'_>) -> Result<(), SiftError> {
    let it = fd_get(source.as_ptr(), FD_SIFTAGGRELSOURCE_IS_TABLE);
    unsafe {
        pg_try_call(|| {
            sift_agg_source_close(relation.as_ptr().cast(), it != 0, 0);
        })
    }?;
    Ok(())
}
pub(crate) fn compile_head<'a>(
    group: &GroupPlan<'a>,
    members: bool,
    index: NodeOpt<'a>,
    index_rel: NodeOpt<'a>,
    schema: NodeOpt<'a>,
) -> Result<(NodeOpt<'a>, u64), SiftError> {
    let p_ref = new_plan(group, members, FD_AGGPLAN_SCORE_OK, FD_AGGPLAN_NO_REWRITE)?;
    let p = p_ref.as_ptr();
    let schema_p = schema.as_ptr();
    if !schema_p.is_null() {
        let entry = group.root.zip(group.input).and_then(|(root, input)| root.rte(input.relid()));
        let rid = entry.map_or(0, |rte| u64::from(rte.relid()));
        let ops = store_ops_for_oid(rid as u32, true)?.cast_mut().cast::<PgNode>();
        fd_set(p, FD_AGGPLAN_RELID, rid);
        fd_set_ptr(p, FD_AGGPLAN_OPS, ops);
        fd_set(p, FD_AGGPLAN_IS_TABLE, 1);
        unsafe {
            sift_pg_base::guard::copy_opt(
                schema_p.cast::<u8>(),
                fd_addr(p, FD_AGGPLAN_SCH).cast::<u8>(),
                struct_size(SZ_SIFTSTORESCHEMA) as usize,
            )
        };
    } else {
        let index_p = index.as_ptr();
        fd_set_batch(
            p,
            [
                (FD_AGGPLAN_RELID, fd_get(index_p, FD_INDEXOPTINFO_INDEXOID)),
                (FD_AGGPLAN_INDEX, index_p as usize as u64),
            ],
        );
        cols_api::plan_index_rs(p, index_rel.as_ptr())?;
    }
    let ok = !fd_ptr(p, FD_AGGPLAN_OPS).is_null() && {
        let (ap, extra) = unsafe { (&mut *p.cast(), PgRef::from_raw(group.extra.as_ptr().cast())) };
        crate::plan::rewrites::plan::compile_head_impl(ap, extra, group.expressions)?
    };
    Ok((p_ref, if ok { members_flags(p_ref, true)? } else { 0 }))
}
pub(crate) fn write_spec<'a>(plan: NodeOpt<'a>, spec: NodeOpt<'a>, targets: &mut NodeOpt<'a>) -> Result<(), SiftError> {
    let (plan, spec) = (plan.as_ptr(), spec.as_ptr());
    unsafe {
        sift_pg_base::guard::copy_opt(
            fd_addr(plan, FD_AGGPLAN_SPEC).cast::<u8>(),
            spec.cast::<u8>(),
            struct_size(SZ_SIFTAGGSPEC) as usize,
        );
        *targets = PgRef::from_raw(fd_ptr(plan, FD_AGGPLAN_SCAN_TLIST));
    }
    Ok(())
}
pub(crate) fn text_qual(p: NodeOpt<'_>, restriction: NodeOpt<'_>, limit: i64) -> Result<bool, SiftError> {
    let (p, restriction) = (p.as_ptr(), restriction.as_ptr());
    let rl = fd_ptr(p, FD_AGGPLAN_REL);
    let txt = fd_ptr(p, FD_AGGPLAN_TEXT);
    let tqs = fd_ptr(p, FD_AGGPLAN_TEXT_QUERIES);
    let tql = fd_ptr(p, FD_AGGPLAN_TEXT_QUALS);
    // SAFETY: the plan owns its base relation and the restriction being compiled.
    let (rel, ri) = unsafe {
        (
            sift_pg_base::pg::planner::live::<sys::RelOptInfo, _>(rl)?,
            sift_pg_base::pg::planner::live::<sys::RestrictInfo, _>(restriction)?,
        )
    };
    if rel.reloptkind().0 != 0 {
        return Ok(false);
    }
    let Some(clause) = ri.clause() else { return Ok(false) };
    let Some((index, br)) = text_branches(rel, clause)? else { return Ok(false) };
    let ix = index.as_ptr().cast();
    if (!txt.is_null() && ix != txt) || list_length(tqs.cast()).max(1) * br.len() as u64 > limit as u64 {
        return Ok(false);
    }
    let base = if !txt.is_null() { tqs } else { pg::list1(ptr::null_mut())? };
    let mut ar = ptr::null_mut();
    for am in crate::plan::host::client::list_ptrs(base) {
        for q in &br {
            let cp = pg::copy_list(am)?;
            let nw = pg::append(cp, q.as_ptr().cast())?;
            ar = pg::append(ar, nw)?;
        }
    }
    let ntql = pg::append(tql, restriction)?;
    fd_set_ptr(p, FD_AGGPLAN_TEXT, ix);
    fd_set_ptr(p, FD_AGGPLAN_TEXT_QUERIES, ar);
    fd_set_ptr(p, FD_AGGPLAN_TEXT_QUALS, ntql);
    Ok(true)
}
pub(crate) fn compile_text(p: NodeOpt<'_>) -> Result<bool, SiftError> {
    let p = p.as_ptr();
    let sp = fd_addr(p, FD_AGGPLAN_SPEC);
    let txt = fd_ptr(p, FD_AGGPLAN_TEXT);
    let tqs = fd_ptr(p, FD_AGGPLAN_TEXT_QUERIES);
    let xs = fd_ptr(p, FD_AGGPLAN_XSEED);
    if (crate::plan::host::inlines::sift_agg_spec_reads_score(sp) && (txt.is_null() || list_length(tqs.cast()) != 1))
        || (!txt.is_null() && !xs.is_null() && fd_get(xs, FD_SIFTAGGEXT_UNNEST) != 0)
    {
        return Ok(false);
    }
    if !txt.is_null() {
        fd_set_batch(
            sp,
            [
                (FD_SIFTAGGSPEC_TEXT_INDEXOID, fd_get(txt, FD_INDEXOPTINFO_INDEXOID)),
                (FD_SIFTAGGSPEC_TEXT_QUERIES, tqs as usize as u64),
            ],
        );
    }
    Ok(true)
}
pub(crate) fn score_column(plan: NodeOpt<'_>, expr: NodeOpt<'_>, column: NodeOpt<'_>) -> Result<u64, SiftError> {
    let (plan, expr, column) = (plan.as_ptr(), expr.as_ptr(), column.as_ptr());
    let sok = fd_get(plan, FD_AGGPLAN_SCORE_OK);
    let rl = fd_ptr(plan, FD_AGGPLAN_REL);
    let mut mx = false;
    let ok = sok != 0
        && !expr.is_null()
        && unsafe {
            pg_try_call(|| {
                u64::from(sift_is_score_expr(
                    expr.cast(),
                    read::relopt_relid(crate::pg::planner_node(&rl)) as u32,
                    (&raw mut mx).cast(),
                ))
            })
        }? != 0
        && !mx;
    if ok {
        unsafe { sift_pg_base::guard::opt_slice_mut(column.cast::<u8>(), 44).fill(0) };
        fd_set(column, FD_SIFTAGGCOL_ATTNO, (-1i64) as u64);
        fd_set(column, FD_SIFTAGGCOL_TYPID, 700);
    }
    Ok(u64::from(ok))
}
fn new_plan<'a>(group: &GroupPlan<'a>, members: bool, mode: u16, option: u16) -> Result<NodeOpt<'a>, SiftError> {
    let p = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
    fd_set_ptr(p, FD_AGGPLAN_ROOT, group.root.as_ptr().cast::<c_void>());
    fd_set_ptr(p, FD_AGGPLAN_REL, group.input.as_ptr().cast::<c_void>());
    fd_set_ptr(p, FD_AGGPLAN_OUT, group.output.as_ptr().cast::<c_void>());
    fd_set(p, mode, 1);
    fd_set(p, FD_AGGPLAN_MEMBERS, u64::from(members));
    fd_set(p, option, 1);
    // SAFETY: `p` is a newly allocated live `AggPlan`.
    Ok(unsafe { PgRef::from_raw(p) })
}
pub(crate) fn can_raise(query: NodeOpt<'_>, aggregate: NodeOpt<'_>, args: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(agg_aggref_raises(aggregate.as_ptr().cast()))) }? != 0
        || safety::query_expr_may_raise_impl(
            crate::pg::required_node(&query.as_ptr().cast())?,
            crate::pg::planner_node(&args.as_ptr().cast()),
        )?)
}
pub(crate) fn is_score(expr: NodeOpt<'_>, relation: u64) -> Result<bool, SiftError> {
    Ok(unsafe {
        pg_try_call(|| u64::from(sift_is_score_expr(expr.as_ptr().cast(), relation as u32, ptr::null_mut())))
    }? != 0)
}
