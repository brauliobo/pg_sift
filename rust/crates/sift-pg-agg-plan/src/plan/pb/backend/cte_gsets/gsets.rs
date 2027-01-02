#![cfg(feature = "host-pg")]
use super::*;
use crate::ile::safety;
use crate::pg::tagged;
use crate::pg::{NodeOpt, planner_node, required_node};
use crate::plan::abi::rewrite::{CAggPlan, CSiftStoreSchema};
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{list_length, read};
use crate::plan::host::inlines::host_op;
use crate::plan::host::{inspect, pg};
use sift_abi::PgNode;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_agg_exec::shared::ile_keys_src::CSiftAggRelSource;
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
    let sys_rel = unsafe { sift_pg_base::pg::planner::live(b)? };
    let relation_info = inspect::relation_info(sys_rel);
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
    let relation_attr = inspect::relation_attr(sys_rel, at);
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
    let relation_info = inspect::relation_info(unsafe { sift_pg_base::pg::planner::live(base)? });
    let mut r1 = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(r1, scope_catalog, u = [1], p = [base], i = [1])?;
    let mut cx = AdviceCtx { natts: relation_info.natts as i64, indkeys: r1.object.cast(), remap, valid: true };
    let exp = pg::ast_ands_explicit(quals)?;
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let (dp, vn) = unsafe {
        let an = advice_qual_mut(exp.cast(), (&raw mut cx).cast(), &mut st, &mut eb);
        let dp = if cx.valid
            && (remap
                || pg_try_call(|| {
                    u64::from(sift_derived_predicate_ok(sift_pg_base::pg::borrow::PgRef::from_raw(quals.cast()), true))
                })? != 0)
        {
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
        let inputs = (&*p.cast::<CAggPlan>()).inputs();
        let Some((rt, rl)) = inputs.planner.zip(inputs.base) else { return Ok(()) };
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
                    let Some(v) =
                        PgRef::<sys::Node>::from_raw(ast_helpers::plain_var_impl(PgRef::from_raw(ga)).as_ptr().cast())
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
    let te0 = list_node(read::agg_args(planner_node(&sm)).cast(), 0).cast();
    set_fields!(te0, TargetEntry, expr = c2.cast());
    let args = if left { pg::list2(sm, c3)? } else { pg::list2(c3, sm)? };
    set_fields!(pr, OpExpr, args = args.cast());
    // SAFETY: `pr` is a newly copied live `OpExpr`.
    Ok(unsafe { PgRef::from_raw(pr) })
}
pub(crate) fn open_source(source: &CSiftAggRelSource) -> Result<NodeOpt<'_>, SiftError> {
    // SAFETY: `sift_agg_source_open` returns null or a live relation handle.
    unsafe {
        Ok(PgRef::from_raw(pg_try_call(|| {
            sift_agg_source_open(source.reloid, source.is_table, 1, ptr::null_mut()).cast::<PgNode>()
        })?))
    }
}
pub(crate) fn compile_path<'a>(
    group: &GroupPlan<'a>,
    members: bool,
    source: &CSiftAggRelSource,
    relation: NodeOpt<'_>,
) -> Result<Option<(&'a mut CAggPlan, bool)>, SiftError> {
    let ap = new_plan(group, members)?;
    ap.batch_ok = true;
    ap.numeric_paths = true;
    if !plan_bind_impl(unsafe { PgRef::from_raw(ptr::from_mut(ap).cast()) }, source, relation)? {
        return Ok(None);
    }
    let ops = unsafe { ap.ops.cast::<CSiftStoreOps>().as_ref() };
    let features = inspect::features(ops);
    ap.check_path_avg = ops.is_some_and(|ops| !ops.zone.is_null()) && features.json & (1 << 13) != 0;
    let ok = crate::plan::rewrites::plan::compile_on_impl(ap, tagged(group.extra), group.expressions)?;
    Ok(Some((ap, ok)))
}
pub(crate) fn offer_group(
    group: &GroupPlan<'_>,
    ap: &mut CAggPlan,
    source: &CSiftAggRelSource,
    relation: NodeOpt<'_>,
    parallel: bool,
) -> Result<(), SiftError> {
    let hv_r = group.extra.and_then(crate::plan::host::rewrite::group_having);
    if let Some(out_r) = group.output {
        crate::plan::rewrites::plan::add_group_path_impl(ap, out_r, group.expressions, hv_r)?;
    }
    if parallel && !crate::plan::rewrites::plan::outputs_as_written_impl(ap, hv_r)? {
        let parallel = new_plan(group, ap.members)?;
        parallel.root = ap.root;
        parallel.rel = ap.rel;
        parallel.out = ap.out;
        parallel.batch_ok = true;
        parallel.numeric_paths = true;
        parallel.no_rewrite = true;
        parallel.par_only = true;
        if plan_bind_impl(unsafe { PgRef::from_raw(ptr::from_mut(parallel).cast()) }, source, relation)? {
            parallel.check_path_avg = ap.check_path_avg;
            if crate::plan::rewrites::plan::compile_on_impl(parallel, tagged(group.extra), group.expressions)?
                && let Some(out_r) = group.output
            {
                crate::plan::rewrites::plan::add_group_path_impl(parallel, out_r, group.expressions, hv_r)?;
            }
        }
    }
    Ok(())
}
pub(crate) fn close_source(relation: NodeOpt<'_>, source: &CSiftAggRelSource) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_agg_source_close(relation.as_ptr().cast(), source.is_table, 0);
        })
    }?;
    Ok(())
}
pub(crate) fn compile_head<'a>(
    group: &GroupPlan<'a>,
    members: bool,
    index: Option<PgRef<'a, sys::IndexOptInfo>>,
    index_rel: Option<PgRef<'a, sift_abi::HostRel>>,
    schema: Option<&CSiftStoreSchema>,
) -> Result<Option<&'a mut CAggPlan>, SiftError> {
    let plan = new_plan(group, members)?;
    plan.score_ok = true;
    plan.no_rewrite = true;
    if let Some(schema) = schema {
        let entry = group.root.zip(group.input).and_then(|(root, input)| root.rte(input.relid()));
        plan.relid = entry.map_or(0, |rte| rte.relid());
        plan.ops = store_ops_for_oid(plan.relid, true)?.cast();
        plan.is_table = true;
        plan.sch = *schema;
    } else {
        let ix = index.ok_or_else(|| SiftError::invariant("missing aggregate index"))?;
        plan.relid = ix.indexoid();
        plan.index = ix.as_ptr().cast();
        let relation = unsafe { index_rel.as_ptr().as_ref() }
            .ok_or_else(|| SiftError::invariant("missing aggregate index relation"))?;
        cols_api::plan_index_rs(plan, relation)?;
    }
    let ok = !plan.ops.is_null()
        && crate::plan::rewrites::plan::compile_head_impl(plan, tagged(group.extra), group.expressions)?;
    Ok(ok.then_some(plan))
}
pub(crate) fn text_qual(plan: &mut CAggPlan, ri: PgRef<'_, sys::RestrictInfo>, limit: i64) -> Result<bool, SiftError> {
    let txt = plan.text;
    let tqs = plan.text_queries.cast::<PgNode>();
    let rel = plan.inputs().base.ok_or_else(|| SiftError::invariant("missing text relation"))?;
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
    plan.text_quals = pg::append(plan.text_quals.cast(), ri.as_ptr().cast())?.cast();
    plan.text = ix;
    plan.text_queries = ar.cast();
    Ok(true)
}
pub fn compile_text(plan: &mut CAggPlan) -> Result<bool, SiftError> {
    let text = unsafe { PgRef::<sys::IndexOptInfo>::from_raw(plan.text.cast()) };
    let score = crate::plan::host::inlines::sift_agg_spec_reads_score(unsafe {
        PgRef::from_raw(ptr::from_mut(&mut plan.spec))
    });
    if (score && (text.is_none() || list_length(plan.text_queries.cast()) != 1))
        || (text.is_some() && plan.seed().is_some_and(|seed| seed.unnest))
    {
        return Ok(false);
    }
    if let Some(index) = text {
        plan.spec.text_indexoid = index.indexoid();
        plan.spec.text_queries = plan.text_queries.cast();
    }
    Ok(true)
}
pub fn score_column(
    plan: &CAggPlan,
    expr: Option<PgRef<'_, sys::Node>>,
    column: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let mut mx = false;
    let ok = plan.score_ok
        && expr.is_some()
        && unsafe {
            pg_try_call(|| {
                sift_is_score_expr(
                    expr.as_ptr().cast(),
                    plan.inputs().base.map_or(0, |r| r.relid()),
                    (&raw mut mx).cast(),
                )
            })?
        }
        && !mx;
    if ok {
        *column = CSiftAggCol { attno: -1, typid: 700, ..Default::default() };
    }
    Ok(ok)
}
fn new_plan<'a>(group: &GroupPlan<'a>, members: bool) -> Result<&'a mut CAggPlan, SiftError> {
    use sift_pg_base::pg::McxtOps;
    let memory = crate::plan::pb::current_mcxt();
    let plan = &mut memory.alloc_zeroed_slice::<CAggPlan>(1)?[0];
    plan.root = group.root.as_ptr().cast();
    plan.rel = group.input.as_ptr().cast();
    plan.out = group.output.as_ptr().cast();
    plan.members = members;
    Ok(plan)
}
pub(crate) fn can_raise(query: NodeOpt<'_>, aggregate: NodeOpt<'_>, args: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(pg_try_call(|| u64::from(agg_aggref_raises(planner_node(&aggregate.as_ptr().cast()))))? != 0
        || safety::query_expr_may_raise_impl(
            required_node(&query.as_ptr().cast())?,
            planner_node(&args.as_ptr().cast()),
        )?)
}
pub(crate) fn is_score(expr: NodeOpt<'_>, relation: u64) -> Result<bool, SiftError> {
    Ok(unsafe {
        pg_try_call(|| u64::from(sift_is_score_expr(expr.as_ptr().cast(), relation as u32, ptr::null_mut())))
    }? != 0)
}

use crate::plan::fields::set_fields;
