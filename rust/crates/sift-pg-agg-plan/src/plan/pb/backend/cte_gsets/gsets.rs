#![cfg(feature = "host-pg")]
use super::*;
use crate::ile::safety_pred;
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::host::client::{
    fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node, pull_vars,
};
use crate::plan::host::client::{list_length, read};
use crate::plan::host::inlines::{copy_string, host_op};
use crate::plan::host::{inspect, pg};
use core::ffi::c_void;
use sift_pg_base::pg::pg_try_call;
type Ptr = *mut sift_abi::PgNode;
pub(crate) struct GroupPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub input: *mut sift_abi::HostRelOptInfo,
    pub output: *mut sift_abi::HostRelOptInfo,
    pub extra: Ptr,
    pub expressions: Ptr,
}
pub(crate) fn deparse_context(oid: u64) -> Result<Ptr, SiftError> {
    let ap = pg::relation_name(oid)?;
    unsafe { pg_try_call(|| deparse_context_for(ap.cast(), oid as u32).cast()) }
}
pub(crate) fn advice_column(b: Ptr, at: i64) -> Result<(Ptr, u64), SiftError> {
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
        return Ok((ptr::null_mut(), 0));
    }
    let an = pg::attribute_name(ho, hat, 1)?;
    let relation_attr = inspect::relation_attr(b, at);
    Ok((an, relation_attr.ty))
}
pub(crate) fn deparse_quals(
    base: Ptr,
    quals: Ptr,
    context: Ptr,
    oid: u64,
    remap: bool,
) -> Result<(Ptr, Ptr), SiftError> {
    let relation_info = inspect::relation_info(base);
    let mut r1 = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(r1, scope_catalog, u = [1], p = [base], i = [1])?;
    let mut cx = AdviceCtx {
        natts: relation_info.natts as i64,
        indkeys: r1.object.cast(),
        remap,
        valid: true,
    };
    let exp = pg::ast_ands_explicit(quals)?;
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let an = unsafe { advice_qual_mut(exp.cast(), (&raw mut cx).cast(), &mut st, &mut eb) };
    let dp = if cx.valid
        && (remap
            || unsafe { pg_try_call(|| u64::from(sift_derived_predicate_ok(quals.cast(), true))) }?
                != 0)
    {
        unsafe {
            pg_try_call(|| {
                (deparse_expression(an.cast(), context.cast(), false, false))
                    .cast::<sift_abi::PgNode>()
            })
        }?
    } else {
        ptr::null_mut()
    };
    let mut vn = ptr::null_mut();
    if !remap && !dp.is_null() {
        let vs = pull_vars(quals, 0)?;
        for i in 0..list_length(vs.cast()) as i64 {
            let v = list_node(vs.cast(), i);
            let an_a = pg::attribute_name(oid, read::var_attno(v) as i64, 1)?;
            if !an_a.is_null() {
                vn = an_a;
                break;
            }
        }
    }
    Ok((dp, vn))
}
pub(crate) fn scope_advice(p: Ptr, dm: Ptr, fa: i64, mb: i64) -> Result<(), SiftError> {
    unsafe {
        let rt = fd_ptr(p, FD_AGGPLAN_ROOT);
        let rl = fd_ptr(p, FD_AGGPLAN_REL);
        let dm_id = fd_get(dm, FD_RELOPTINFO_RELID);
        let bri = fd_ptr(dm, FD_RELOPTINFO_BASERESTRICTINFO);
        let dm_rte = pg::planner_rte(rt.cast(), dm_id)?;
        let rtb = pg::planner_rte(rt.cast(), read::relopt_relid(rl))?;
        let tb = fd_get(rtb.cast_const().cast(), FD_RANGETBLENTRY_RELID);
        let mut ky = 0i64;
        let key_ok = |vt: u64, vc: u64| -> Result<bool, SiftError> {
            Ok(
                pg_try_call(|| u64::from(sift_scope_word_type((vt) as u32)))? != 0
                    || pg_try_call(|| {
                        (sift_keymap_column_refusal((vt) as u32, (vc) as u32))
                            .cast::<sift_abi::PgNode>()
                    })?
                    .is_null(),
            )
        };
        for i in 0..list_length(bri.cast()) as i64 {
            let cl = field_pointer(list_node(bri.cast(), i).cast(), FD_RESTRICTINFO_CLAUSE);
            if node_tags(cl, false).1 != 9 {
                continue;
            }
            let args = fd_ptr(cl, FD_OPEXPR_ARGS);
            let on = fd_get(cl, FD_OPEXPR_OPNO);
            if list_length(args.cast()) != 2 {
                continue;
            }
            let (l, r) = (
                list_node(args.cast(), 0).cast(),
                list_node(args.cast(), 1).cast(),
            );
            let (v, vl) = if node_tags(l, false).1 == 6 {
                (l, r)
            } else if node_tags(r, false).1 == 6 {
                (r, l)
            } else {
                continue;
            };
            if node_tags(vl, false).1 != 7 || read::const_isnull(vl) != 0 {
                continue;
            }
            let vn = fd_get(v, FD_VAR_VARNO);
            let va = fd_get(v, FD_VAR_VARATTNO);
            let vt = fd_get(v, FD_VAR_VARTYPE);
            let vc = fd_get(v, FD_VAR_VARCOLLID);
            if vn == dm_id && (va as i64) > 0 && (va as i64) != mb && key_ok(vt, vc)? {
                let of = pg::btree_family(vt as u32)?;
                let st = pg::operator_strategy(on, of)?;
                if st == 3 {
                    ky = va as i64;
                    break;
                }
            }
        }
        if ky <= 0 {
            let parse = fd_ptr(rt, FD_PLANNERINFO_PARSE);
            let ptl = fd_ptr(rt, FD_PLANNERINFO_PROCESSED_TLIST);
            let gc = field_pointer(parse, FD_QUERY_GROUPCLAUSE);
            for i in 0..list_length(gc.cast()) as i64 {
                let ga = pg::sort_expression(list_node(gc.cast(), i).cast(), ptl)?;
                let v = ast_helpers::plain_var_impl(ga);
                if v.is_null() {
                    continue;
                }
                let vn = fd_get(v, FD_VAR_VARNO);
                let va = fd_get(v, FD_VAR_VARATTNO);
                let vt = fd_get(v, FD_VAR_VARTYPE);
                let vc = fd_get(v, FD_VAR_VARCOLLID);
                if vn == dm_id && (va as i64) > 0 && (va as i64) != mb && key_ok(vt, vc)? {
                    ky = va as i64;
                    break;
                }
            }
        }
        if dm_rte.is_null() || read::rte_kind(dm_rte) != 0 || fa <= 0 || mb <= 0 || ky <= 0 {
            return Ok(());
        }
        let dm_oid = read::rte_relid(dm_rte);
        let at = pg::attribute_layout(dm_oid, mb)?;
        if !key_ok(at.ty, at.collation)? {
            return Ok(());
        }
        let qid = |oid: u64| -> Result<String, SiftError> {
            let x = pg::qualified_name(oid)?;
            Ok(CStr::from_ptr(x.cast()).to_str().unwrap_or("").to_owned())
        };
        let qatt = |oid: u64, att: i64| -> Result<String, SiftError> {
            let x = pg::attribute_name(oid, att, 0)?;
            let name = pg::quote_name(x)?;
            Ok(CStr::from_ptr(name.cast())
                .to_str()
                .unwrap_or("")
                .to_owned())
        };
        let pairs = format!(
            "{}({}, {})",
            qid(dm_oid)?,
            qatt(dm_oid, mb)?,
            qatt(dm_oid, ky)?
        );
        let ql = pg::literal(pairs.as_ptr().cast_mut().cast(), pairs.len() as u64)?;
        let qls = CStr::from_ptr(ql.cast()).to_str().unwrap_or("");
        let sql = format!(
            "CREATE INDEX ON {} USING sift_scope ({}) WITH (pairs = {})\0",
            qid(tb)?,
            qatt(tb, fa)?,
            qls
        );
        let sql_p = copy_string(sql.as_ptr().cast_mut().cast())?;
        let rows = f64::from_bits(read::relopt_rows(rl)) as i64;
        pg_try_call(|| {
            sift_stats_index_advice(
                (tb) as u32,
                c"scope_join_missing".as_ptr().cast_mut().cast(),
                (rows as u64) as i64,
                sql_p.cast(),
            );
        })?;
        Ok(())
    }
}
pub(crate) fn factor_sum(
    sum: Ptr,
    product: Ptr,
    column: Ptr,
    factor: Ptr,
    left: bool,
) -> Result<Ptr, SiftError> {
    let sm = pg::ast_copy(sum)?;
    let pr = pg::ast_copy(product)?;
    let c2 = pg::ast_copy(column)?;
    let c3 = pg::ast_copy(factor)?;
    let te0 = list_node(read::agg_args(sm).cast(), 0).cast();
    fd_set_ptr(te0, FD_TARGETENTRY_EXPR, c2);
    let args = if left {
        pg::list2(sm, c3)?
    } else {
        pg::list2(c3, sm)?
    };
    fd_set_ptr(pr, FD_OPEXPR_ARGS, args);
    Ok(pr)
}
pub(crate) fn open_source(source: Ptr) -> Result<Ptr, SiftError> {
    let oid = fd_get(source, FD_SIFTAGGRELSOURCE_RELOID);
    let it = fd_get(source, FD_SIFTAGGRELSOURCE_IS_TABLE);
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_source_open((oid) as u32, (it) != 0, (1) as i32, core::ptr::null_mut()))
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub(crate) fn compile_path(
    group: &GroupPlan,
    members: bool,
    source: Ptr,
    relation: Ptr,
) -> Result<(Ptr, u64), SiftError> {
    let p = new_plan(
        group,
        members,
        FD_AGGPLAN_BATCH_OK,
        FD_AGGPLAN_NUMERIC_PATHS,
    )?;
    if unsafe { sift_agg_plan_bind(p.cast(), (source).cast_const().cast(), relation.cast()) }
        .map(u64::from)?
        == 0
    {
        return Ok((p, 0));
    }
    let ops = field_pointer(p, FD_AGGPLAN_OPS);
    let features = inspect::features(ops);
    fd_set(
        p,
        FD_AGGPLAN_CHECK_PATH_AVG,
        u64::from(fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0 && (features.json & (1 << 13)) != 0),
    );
    let ok =
        crate::plan::rewrites::plan::compile_on_impl(p.cast(), group.extra, group.expressions)?;
    Ok((p, members_flags(p, ok)?))
}
pub(crate) fn add_path(
    group: &GroupPlan,
    plan: Ptr,
    source: Ptr,
    relation: Ptr,
    parallel: bool,
) -> Result<(), SiftError> {
    let hv = if !group.extra.is_null() {
        field_pointer(group.extra, FD_GROUPPATHEXTRADATA_HAVINGQUAL)
    } else {
        ptr::null_mut()
    };
    crate::plan::host::invoke::void_ptr_ptr_ptr_ptr(
        sift_agg_add_group_path as *mut sift_abi::PgNode,
        plan,
        group.output.cast(),
        group.expressions,
        hv,
    )?;
    if parallel
        && crate::plan::host::invoke::bool_ptr_ptr(
            sift_agg_outputs_as_written as *mut sift_abi::PgNode,
            plan,
            hv,
        )? == 0
    {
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
        if unsafe { sift_agg_plan_bind(pp.cast(), (source).cast_const().cast(), relation.cast()) }
            .map(u64::from)?
            != 0
        {
            fd_set(pp, FD_AGGPLAN_CHECK_PATH_AVG, cpa);
            if crate::plan::rewrites::plan::compile_on_impl(
                pp.cast(),
                group.extra,
                group.expressions,
            )? {
                crate::plan::host::invoke::void_ptr_ptr_ptr_ptr(
                    sift_agg_add_group_path as *mut sift_abi::PgNode,
                    pp,
                    group.output.cast(),
                    group.expressions,
                    hv,
                )?;
            }
        }
    }
    Ok(())
}
pub(crate) fn close_source(relation: Ptr, source: Ptr) -> Result<(), SiftError> {
    let it = fd_get(source, FD_SIFTAGGRELSOURCE_IS_TABLE);
    unsafe {
        pg_try_call(|| {
            sift_agg_source_close(relation.cast(), (it) != 0, (0) as i32);
        })
    }?;
    Ok(())
}
pub(crate) fn compile_head(
    group: &GroupPlan,
    members: bool,
    index: Ptr,
    index_rel: Ptr,
    schema: Ptr,
) -> Result<(Ptr, u64), SiftError> {
    let p = new_plan(group, members, FD_AGGPLAN_SCORE_OK, FD_AGGPLAN_NO_REWRITE)?;
    if !schema.is_null() {
        let ra = pg::planner_rte(
            group.root.cast(),
            fd_get(group.input.cast(), FD_RELOPTINFO_RELID),
        )?;
        let rid = fd_get(ra.cast_const().cast(), FD_RANGETBLENTRY_RELID);
        let ops = unsafe {
            pg_try_call(|| {
                (sift_store_ops_for_oid((rid) as u32, true))
                    .cast_mut()
                    .cast::<sift_abi::PgNode>()
            })
        }?;
        fd_set(p, FD_AGGPLAN_RELID, rid);
        fd_set_ptr(p, FD_AGGPLAN_OPS, ops);
        fd_set(p, FD_AGGPLAN_IS_TABLE, 1);
        unsafe {
            ptr::copy_nonoverlapping(
                schema.cast::<u8>(),
                fd_addr(p, FD_AGGPLAN_SCH).cast::<u8>(),
                struct_size(SZ_SIFTSTORESCHEMA) as usize,
            )
        };
    } else {
        fd_set_batch(
            p,
            [
                (FD_AGGPLAN_RELID, fd_get(index, FD_INDEXOPTINFO_INDEXOID)),
                (FD_AGGPLAN_INDEX, (index) as usize as u64),
            ],
        );
        cols_api::plan_index_rs(p, index_rel)?;
    }
    let ok = !fd_ptr(p, FD_AGGPLAN_OPS).is_null()
        && crate::plan::host::invoke::bool_ptr_ptr_ptr(
            sift_agg_compile_head as *mut sift_abi::PgNode,
            p,
            group.extra,
            group.expressions,
        )? != 0;
    Ok((p, if ok { members_flags(p, true)? } else { 0 }))
}
pub(crate) fn write_spec(plan: Ptr, spec: Ptr, targets: Ptr) -> Result<(), SiftError> {
    unsafe {
        ptr::copy_nonoverlapping(
            fd_addr(plan, FD_AGGPLAN_SPEC).cast::<u8>(),
            spec.cast::<u8>(),
            struct_size(SZ_SIFTAGGSPEC) as usize,
        );
        *targets.cast::<Ptr>() = fd_ptr(plan, FD_AGGPLAN_SCAN_TLIST);
    }
    Ok(())
}
pub(crate) fn text_qual(p: Ptr, restriction: Ptr, limit: i64) -> Result<bool, SiftError> {
    let rl = fd_ptr(p, FD_AGGPLAN_REL);
    let txt = fd_ptr(p, FD_AGGPLAN_TEXT);
    let tqs = fd_ptr(p, FD_AGGPLAN_TEXT_QUERIES);
    let tql = fd_ptr(p, FD_AGGPLAN_TEXT_QUALS);
    let mut br = ptr::null_mut::<sift_abi::PgList>();
    let ix = if fd_get(rl, FD_RELOPTINFO_RELOPTKIND) == 0 {
        unsafe {
            pg_try_call(|| {
                (sift_agg_text_match(rl.cast(), restriction.cast(), (&raw mut br).cast()))
                    .cast::<sift_abi::PgNode>()
            })
        }?
    } else {
        ptr::null_mut()
    };
    if ix.is_null()
        || (!txt.is_null() && ix != txt)
        || list_length(tqs.cast()).max(1) * list_length(br) > limit as u64
    {
        return Ok(false);
    }
    let base = if !txt.is_null() {
        tqs
    } else {
        pg::list1(ptr::null_mut())?
    };
    let mut ar = ptr::null_mut();
    for i in 0..list_length(base.cast()) as i64 {
        let am = list_node(base.cast(), i).cast();
        for j in 0..list_length(br) as i64 {
            let q = list_node(br, j).cast();
            let cp = pg::copy_list(am)?;
            let nw = pg::append(cp, q)?;
            ar = pg::append(ar, nw)?;
        }
    }
    let ntql = pg::append(tql, restriction)?;
    fd_set_ptr(p, FD_AGGPLAN_TEXT, ix);
    fd_set_ptr(p, FD_AGGPLAN_TEXT_QUERIES, ar);
    fd_set_ptr(p, FD_AGGPLAN_TEXT_QUALS, ntql);
    Ok(true)
}
pub(crate) fn compile_text(p: Ptr) -> Result<bool, SiftError> {
    let sp = fd_addr(p, FD_AGGPLAN_SPEC);
    let txt = fd_ptr(p, FD_AGGPLAN_TEXT);
    let tqs = fd_ptr(p, FD_AGGPLAN_TEXT_QUERIES);
    let xs = fd_ptr(p, FD_AGGPLAN_XSEED);
    if (crate::plan::host::inlines::sift_agg_spec_reads_score(sp)
        && (txt.is_null() || list_length(tqs.cast()) != 1))
        || (!txt.is_null() && !xs.is_null() && fd_get(xs, FD_SIFTAGGEXT_UNNEST) != 0)
    {
        return Ok(false);
    }
    if !txt.is_null() {
        fd_set_batch(
            sp,
            [
                (
                    FD_SIFTAGGSPEC_TEXT_INDEXOID,
                    fd_get(txt, FD_INDEXOPTINFO_INDEXOID),
                ),
                (FD_SIFTAGGSPEC_TEXT_QUERIES, (tqs) as usize as u64),
            ],
        );
    }
    Ok(true)
}
pub(crate) fn score_column(plan: Ptr, expr: Ptr, column: Ptr) -> Result<u64, SiftError> {
    let sok = fd_get(plan, FD_AGGPLAN_SCORE_OK);
    let rl = fd_ptr(plan, FD_AGGPLAN_REL);
    let mut mx = false;
    let ok = sok != 0
        && !expr.is_null()
        && unsafe {
            pg_try_call(|| {
                u64::from(sift_is_score_expr(
                    expr.cast(),
                    (read::relopt_relid(rl)) as u32,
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
fn new_plan(
    group: &GroupPlan,
    members: bool,
    mode: u16,
    option: u16,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
    fd_set_ptr(p, FD_AGGPLAN_ROOT, group.root.cast::<c_void>());
    fd_set_ptr(p, FD_AGGPLAN_REL, group.input.cast::<c_void>());
    fd_set_ptr(p, FD_AGGPLAN_OUT, group.output.cast::<c_void>());
    fd_set(p, mode, 1);
    fd_set(p, FD_AGGPLAN_MEMBERS, u64::from(members));
    fd_set(p, option, 1);
    Ok(p)
}
pub(crate) fn can_raise(query: Ptr, aggregate: Ptr, args: Ptr) -> Result<bool, SiftError> {
    Ok(
        unsafe { pg_try_call(|| u64::from(agg_aggref_raises(aggregate.cast()))) }? != 0
            || safety_pred::query_expr_may_raise_impl(query, args)?,
    )
}
pub(crate) fn is_score(expr: Ptr, relation: u64) -> Result<bool, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            u64::from(sift_is_score_expr(
                expr.cast(),
                (relation) as u32,
                core::ptr::null_mut(),
            ))
        })
    }? != 0)
}
