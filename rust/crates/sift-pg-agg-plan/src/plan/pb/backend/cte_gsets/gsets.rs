#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::plan::host::client::pull_vars;
use crate::plan::host::client::{list_length, list_ptr, read};
use crate::plan::host::inlines::{copy_string, host_op, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn op_gsets(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match a.u[0] {
        0 => {
            a.u[0] = u64::from(
                invoke::call!(agg_aggref_raises, bool_ptr, p2u(a.p[1]))? != 0
                    || crate::ile::safety_pred::query_expr_may_raise_impl(a.p[0], a.p[2])?,
            )
        }
        1 => {
            let ap = pg_leaf::relation_name(a.u[1])?;
            a.p[0] = u2p(invoke::call!(
                deparse_context_for,
                ptr_ptr_int,
                p2u(ap),
                a.u[1]
            )?);
        }
        2 => {
            let b = a.p[0];
            let at = a.i[0];
            let relation_info = inspect::relation_info(b);
            let mut r1 = SiftApArgs::default();
            host_op!(r1, scope_catalog, u = [1], p = [b], i = [1])?;
            let is_ix = !r1.p[0].is_null();
            let ho = if is_ix { r1.u[3] } else { relation_info.oid };
            let hat = if at <= 0 || at > relation_info.natts as i64 {
                0
            } else if is_ix {
                arr_rw(r1.p[0], 2, (at - 1) as u64, false, 1) as i64
            } else {
                at
            };
            if hat <= 0 {
                a.p[0] = ptr::null_mut();
                return Ok(());
            }
            let an = pg_leaf::attribute_name(ho, hat, 1)?;
            let relation_attr = inspect::relation_attr(b, at);
            a.p[0] = an;
            a.u[1] = relation_attr.ty;
        }
        3 | 4 => {
            let is3 = a.u[0] == 3;
            let relation_info = inspect::relation_info(a.p[0]);
            let mut r1 = SiftApArgs::default();
            host_op!(r1, scope_catalog, u = [1], p = [a.p[0]], i = [1])?;
            let mut cx = AdviceCtx {
                base: a.p[0],
                natts: relation_info.natts as i64,
                indkeys: r1.p[0],
                remap: is3,
                valid: true,
            };
            let exp = pg_leaf::ast_ands_explicit(a.p[1])?;
            let mut st = SiftStatus::Ok;
            let mut eb = SiftErrBuf::default();
            // SAFETY: the callback receives live node, context and error pointers.
            let an = unsafe { advice_qual_mut(exp, (&raw mut cx).cast(), &mut st, &mut eb) };
            let dp = if cx.valid
                && (is3
                    || invoke::call!(sift_derived_predicate_ok, bool_ptr_bool, p2u(a.p[1]), 1)?
                        != 0)
            {
                u2p(invoke::call!(
                    deparse_expression,
                    ptr_ptr_ptr_bool_bool,
                    p2u(an),
                    p2u(a.p[2]),
                    0,
                    0
                )?)
            } else {
                ptr::null_mut()
            };
            let mut vn = ptr::null_mut();
            if !is3 && !dp.is_null() {
                let vs = pull_vars(a.p[1], 0)?;
                for i in 0..list_length(vs) as i64 {
                    let v = u2p(list_ptr(vs, i));
                    let an_a =
                        pg_leaf::attribute_name(a.u[1], read::var_attno(v as u64) as i64, 1)?;
                    if !an_a.is_null() {
                        vn = an_a;
                        break;
                    }
                }
            }
            a.p[0] = dp;
            a.p[1] = vn;
        }
        5 => {
            let ap = pg_leaf::qualified_name(a.u[1])?;
            a.p[0] = ap;
        }
        6 => {
            a.p[0] = pg_leaf::literal(a.p[0], a.u[1])?;
        }
        7 => {
            let [p, dm] = [a.p[0], a.p[1]];
            let [rt, rl] = fd_batch(p, [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL]);
            let [dm_id, bri] = fd_batch(dm, [FD_RELOPTINFO_RELID, FD_RELOPTINFO_BASERESTRICTINFO]);
            let rta = pg_leaf::planner_rte(u2p(rt), dm_id)?;
            let dm_rte = rta;
            let rtb = pg_leaf::planner_rte(u2p(rt), read::relopt_relid(rl))?;
            let tb = fd_get(rtb, FD_RANGETBLENTRY_RELID);
            let (fa, mb) = (a.i[0], a.i[1]);
            let mut ky = 0i64;
            let key_ok = |vt: u64, vc: u64| -> Result<bool, SiftError> {
                Ok(invoke::call!(sift_scope_word_type, bool_u32, vt)? != 0
                    || invoke::call!(sift_keymap_column_refusal, ptr_u32_u32, vt, vc)? == 0)
            };
            for i in 0..list_length(u2p(bri)) as i64 {
                let cl = u2p(fd_get(u2p(list_ptr(u2p(bri), i)), FD_RESTRICTINFO_CLAUSE));
                if node_tags(cl, false).1 != 9 {
                    continue;
                }
                let [args, on] = fd_batch(cl, [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO]);
                if list_length(u2p(args)) != 2 {
                    continue;
                }
                let (l, r) = (u2p(list_ptr(u2p(args), 0)), u2p(list_ptr(u2p(args), 1)));
                let (v, vl) = if node_tags(l, false).1 == 6 {
                    (l, r)
                } else if node_tags(r, false).1 == 6 {
                    (r, l)
                } else {
                    continue;
                };
                if node_tags(vl, false).1 != 7 || read::const_isnull(vl as u64) != 0 {
                    continue;
                }
                read_fields!(
                    v,
                    vn = FD_VAR_VARNO,
                    va = FD_VAR_VARATTNO,
                    vt = FD_VAR_VARTYPE,
                    vc = FD_VAR_VARCOLLID
                );
                if vn == dm_id && (va as i64) > 0 && (va as i64) != mb && key_ok(vt, vc)? {
                    let of = pg_leaf::btree_family(vt as u32)?;
                    let st = pg_leaf::operator_strategy(on, of)?;
                    if st == 3 {
                        ky = va as i64;
                        break;
                    }
                }
            }
            if ky <= 0 {
                let [parse, ptl] = fd_batch(
                    u2p(rt),
                    [FD_PLANNERINFO_PARSE, FD_PLANNERINFO_PROCESSED_TLIST],
                );
                let gc = u2p(fd_get(u2p(parse), FD_QUERY_GROUPCLAUSE));
                for i in 0..list_length(gc) as i64 {
                    let ga = pg_leaf::sort_expression(u2p(list_ptr(gc, i)), u2p(ptl))?;
                    let v = u2p(crate::plan::bridge::ast_helpers::plain_var_impl(p2u(ga)));
                    if v.is_null() {
                        continue;
                    }
                    read_fields!(
                        v,
                        vn = FD_VAR_VARNO,
                        va = FD_VAR_VARATTNO,
                        vt = FD_VAR_VARTYPE,
                        vc = FD_VAR_VARCOLLID
                    );
                    if vn == dm_id && (va as i64) > 0 && (va as i64) != mb && key_ok(vt, vc)? {
                        ky = va as i64;
                        break;
                    }
                }
            }
            if dm_rte.is_null()
                || read::rte_kind(dm_rte as u64) != 0
                || fa <= 0
                || mb <= 0
                || ky <= 0
            {
                return Ok(());
            }
            let dm_oid = read::rte_relid(dm_rte as u64);
            let at = pg_leaf::attribute_layout(dm_oid, mb)?;
            if !key_ok(at.ty, at.collation)? {
                return Ok(());
            }
            let qid = |oid: u64| -> Result<String, SiftError> {
                let x = pg_leaf::qualified_name(oid)?;
                Ok(unsafe { CStr::from_ptr(x.cast()) }
                    .to_str()
                    .unwrap_or("")
                    .to_owned())
            };
            let qatt = |oid: u64, att: i64| -> Result<String, SiftError> {
                let x = pg_leaf::attribute_name(oid, att, 0)?;
                let name = pg_leaf::quote_name(x)?;
                Ok(unsafe { CStr::from_ptr(name.cast()) }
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
            let ql = pg_leaf::literal(pairs.as_ptr().cast_mut().cast(), pairs.len() as u64)?;
            let qls = unsafe { CStr::from_ptr(ql.cast()) }.to_str().unwrap_or("");
            let sql = format!(
                "CREATE INDEX ON {} USING sift_scope ({}) WITH (pairs = {})\0",
                qid(tb)?,
                qatt(tb, fa)?,
                qls
            );
            let sql_p = copy_string(sql.as_ptr().cast_mut().cast())?;
            let rows = f64::from_bits(read::relopt_rows(rl)) as i64;
            invoke::call!(
                sift_stats_index_advice,
                void_u32_ptr_i64_ptr,
                tb,
                p2u(c"scope_join_missing".as_ptr().cast()),
                rows as u64,
                p2u(sql_p)
            )?;
        }
        8 => a.u[0] = u64::from(crate::ile::safety_pred::query_one_row_impl(a.p[0])?),
        9 => a.u[0] = u64::from(crate::ile::safety_pred::node_may_raise_impl(a.p[0])?),
        10 => {
            let sm = pg_leaf::ast_copy(a.p[0])?;
            let pr = pg_leaf::ast_copy(a.p[1])?;
            let c2 = pg_leaf::ast_copy(a.p[2])?;
            let c3 = pg_leaf::ast_copy(a.p[3])?;
            let te0 = u2p(crate::plan::host::client::list_ptr(
                u2p(read::agg_args(sm as u64)),
                0,
            ));
            fd_set(te0, FD_TARGETENTRY_EXPR, p2u(c2));
            let args = if a.u[1] != 0 {
                pg_leaf::list2(sm, c3)?
            } else {
                pg_leaf::list2(c3, sm)?
            };
            fd_set(pr, FD_OPEXPR_ARGS, p2u(args));
            a.p[0] = pr;
        }
        11 => a.u[0] = invoke::call!(sift_is_score_expr, bool_ptr_u32_ptr, p2u(a.p[0]), a.u[1], 0)?,
        12 => {
            let [oid, it] = fd_batch(
                a.p[0],
                [FD_SIFTAGGRELSOURCE_RELOID, FD_SIFTAGGRELSOURCE_IS_TABLE],
            );
            a.p[0] = u2p(invoke::call!(
                sift_agg_source_open,
                ptr_u32_bool_int_ptr,
                oid,
                it,
                1,
                0
            )?);
        }
        13 => {
            let p = new_plan(a, FD_AGGPLAN_BATCH_OK, FD_AGGPLAN_NUMERIC_PATHS)?;
            if invoke::call!(
                sift_agg_plan_bind,
                bool_ptr_ptr_ptr,
                p2u(p),
                p2u(a.p[3]),
                p2u(a.p[4])
            )? == 0
            {
                a.u[0] = 0;
                a.p[0] = p;
                return Ok(());
            }
            let ops = u2p(fd_get(p, FD_AGGPLAN_OPS));
            let features = inspect::features(ops);
            fd_set(
                p,
                FD_AGGPLAN_CHECK_PATH_AVG,
                u64::from(
                    fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0 && (features.json & (1 << 13)) != 0,
                ),
            );
            let ok = crate::plan::rewrites::plan_core::compile_on_impl(
                p.cast(),
                p2u(a.p[5]),
                p2u(a.p[6]),
            )?;
            a.u[0] = members_flags(p, ok)?;
            a.p[0] = p;
        }
        14 => {
            let hv = if !a.p[3].is_null() {
                u2p(fd_get(a.p[3], FD_GROUPPATHEXTRADATA_HAVINGQUAL))
            } else {
                ptr::null_mut()
            };
            invoke::call!(
                sift_agg_add_group_path,
                void_ptr_ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1]),
                p2u(a.p[2]),
                p2u(hv)
            )?;
            if a.u[1] != 0
                && invoke::call!(
                    sift_agg_outputs_as_written,
                    bool_ptr_ptr,
                    p2u(a.p[0]),
                    p2u(hv)
                )? == 0
            {
                let p = a.p[0];
                read_fields!(
                    p,
                    rt = FD_AGGPLAN_ROOT,
                    rl = FD_AGGPLAN_REL,
                    out = FD_AGGPLAN_OUT,
                    mb = FD_AGGPLAN_MEMBERS,
                    cpa = FD_AGGPLAN_CHECK_PATH_AVG
                );
                let pp = pg_leaf::alloc_zero(struct_size(SZ_AGGPLAN))?;
                fd_set_batch(
                    pp,
                    [
                        (FD_AGGPLAN_ROOT, rt),
                        (FD_AGGPLAN_REL, rl),
                        (FD_AGGPLAN_OUT, out),
                        (FD_AGGPLAN_BATCH_OK, 1),
                    ],
                );
                fd_set_batch(
                    pp,
                    [
                        (FD_AGGPLAN_MEMBERS, mb),
                        (FD_AGGPLAN_NUMERIC_PATHS, 1),
                        (FD_AGGPLAN_NO_REWRITE, 1),
                        (FD_AGGPLAN_PAR_ONLY, 1),
                    ],
                );
                if invoke::call!(
                    sift_agg_plan_bind,
                    bool_ptr_ptr_ptr,
                    p2u(pp),
                    p2u(a.p[4]),
                    p2u(a.p[5])
                )? != 0
                {
                    fd_set(pp, FD_AGGPLAN_CHECK_PATH_AVG, cpa);
                    if crate::plan::rewrites::plan_core::compile_on_impl(
                        pp.cast(),
                        p2u(a.p[3]),
                        p2u(a.p[2]),
                    )? {
                        invoke::call!(
                            sift_agg_add_group_path,
                            void_ptr_ptr_ptr_ptr,
                            p2u(pp),
                            p2u(a.p[1]),
                            p2u(a.p[2]),
                            p2u(hv)
                        )?;
                    }
                }
            }
        }
        15 => {
            let it = fd_get(a.p[1], FD_SIFTAGGRELSOURCE_IS_TABLE);
            invoke::call!(sift_agg_source_close, void_ptr_bool_int, p2u(a.p[0]), it, 0)?;
        }
        16 => {
            let p = new_plan(a, FD_AGGPLAN_SCORE_OK, FD_AGGPLAN_NO_REWRITE)?;
            if !a.p[5].is_null() {
                let ra = pg_leaf::planner_rte(a.p[0], fd_get(a.p[1], FD_RELOPTINFO_RELID))?;
                let rid = fd_get(ra, FD_RANGETBLENTRY_RELID);
                let ops = invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, rid, 1)?;
                fd_set_batch(
                    p,
                    [
                        (FD_AGGPLAN_RELID, rid),
                        (FD_AGGPLAN_OPS, ops),
                        (FD_AGGPLAN_IS_TABLE, 1),
                    ],
                );
                // SAFETY: `a.p[5]` is a valid `*const SiftStoreSchema` copied into `p->sch`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        a.p[5].cast::<u8>(),
                        fd_addr(p, FD_AGGPLAN_SCH).cast::<u8>(),
                        struct_size(SZ_SIFTSTORESCHEMA) as usize,
                    )
                };
            } else {
                fd_set_batch(
                    p,
                    [
                        (FD_AGGPLAN_RELID, fd_get(a.p[3], FD_INDEXOPTINFO_INDEXOID)),
                        (FD_AGGPLAN_INDEX, p2u(a.p[3])),
                        (FD_AGGPLAN_INDEX, p2u(a.p[3])),
                        (FD_AGGPLAN_INDEX, p2u(a.p[3])),
                    ],
                );
                crate::plan::cte::cols_api::plan_index_rs(p2u(p), p2u(a.p[4]))?;
            }
            let ok = fd_get(p, FD_AGGPLAN_OPS) != 0
                && invoke::call!(
                    sift_agg_compile_head,
                    bool_ptr_ptr_ptr,
                    p2u(p),
                    p2u(a.p[6]),
                    p2u(a.p[7])
                )? != 0;
            a.u[0] = if ok { members_flags(p, true)? } else { 0 };
            a.p[0] = p;
        }
        17 => {
            // SAFETY: `a.p[1]` is `*mut SiftAggSpec` and `a.p[2]` is `*mut *mut List`.
            unsafe {
                ptr::copy_nonoverlapping(
                    fd_addr(a.p[0], FD_AGGPLAN_SPEC).cast::<u8>(),
                    a.p[1].cast::<u8>(),
                    struct_size(SZ_SIFTAGGSPEC) as usize,
                );
                *a.p[2].cast::<u64>() = fd_get(a.p[0], FD_AGGPLAN_SCAN_TLIST);
            }
        }
        18 => {
            let p = a.p[0];
            read_fields!(
                p,
                rl = FD_AGGPLAN_REL,
                txt = FD_AGGPLAN_TEXT,
                tqs = FD_AGGPLAN_TEXT_QUERIES,
                tql = FD_AGGPLAN_TEXT_QUALS
            );
            let mut br = ptr::null_mut();
            let ix = if fd_get(u2p(rl), FD_RELOPTINFO_RELOPTKIND) == 0 {
                u2p(invoke::call!(
                    sift_agg_text_match,
                    ptr_ptr_ptr_ptr,
                    rl,
                    p2u(a.p[1]),
                    p2u((&mut br as *mut *mut c_void).cast())
                )?)
            } else {
                ptr::null_mut()
            };
            if ix.is_null()
                || (txt != 0 && p2u(ix) != txt)
                || list_length(u2p(tqs)).max(1) * list_length(br) > a.i[0] as u64
            {
                a.u[0] = 0;
                return Ok(());
            }
            let base = if txt != 0 {
                u2p(tqs)
            } else {
                pg_leaf::list1(ptr::null_mut())?
            };
            let mut ar = ptr::null_mut();
            for i in 0..list_length(base) as i64 {
                let am = u2p(list_ptr(base, i));
                for j in 0..list_length(br) as i64 {
                    let q = u2p(list_ptr(br, j));
                    let cp = pg_leaf::copy_list(am)?;
                    let nw = pg_leaf::append(cp, q)?;
                    ar = pg_leaf::append(ar, nw)?;
                }
            }
            let ntql = pg_leaf::append(u2p(tql), a.p[1])?;
            fd_set_batch(
                p,
                [
                    (FD_AGGPLAN_TEXT, p2u(ix)),
                    (FD_AGGPLAN_TEXT_QUERIES, p2u(ar)),
                    (FD_AGGPLAN_TEXT_QUALS, p2u(ntql)),
                ],
            );
            a.u[0] = 1;
        }
        19 => {
            let p = a.p[0];
            let sp = fd_addr(p, FD_AGGPLAN_SPEC);
            read_fields!(
                p,
                txt = FD_AGGPLAN_TEXT,
                tqs = FD_AGGPLAN_TEXT_QUERIES,
                xs = FD_AGGPLAN_XSEED
            );
            if (crate::plan::host::inlines::sift_agg_spec_reads_score(sp)
                && (txt == 0 || list_length(u2p(tqs)) != 1))
                || (txt != 0 && xs != 0 && fd_get(u2p(xs), FD_SIFTAGGEXT_UNNEST) != 0)
            {
                a.u[0] = 0;
                return Ok(());
            }
            if txt != 0 {
                fd_set_batch(
                    sp,
                    [
                        (
                            FD_SIFTAGGSPEC_TEXT_INDEXOID,
                            fd_get(u2p(txt), FD_INDEXOPTINFO_INDEXOID),
                        ),
                        (FD_SIFTAGGSPEC_TEXT_QUERIES, tqs),
                    ],
                );
            }
            a.u[0] = 1;
        }
        20 => {
            let [sok, rl] = fd_batch(a.p[0], [FD_AGGPLAN_SCORE_OK, FD_AGGPLAN_REL]);
            let mut mx = false;
            let ok = sok != 0
                && !a.p[1].is_null()
                && invoke::call!(
                    sift_is_score_expr,
                    bool_ptr_u32_ptr,
                    p2u(a.p[1]),
                    read::relopt_relid(rl),
                    p2u((&mut mx as *mut bool).cast())
                )? != 0
                && !mx;
            a.u[0] = u64::from(ok);
            if ok {
                // SAFETY: `a.p[2]` is `*mut SiftAggCol` (44 bytes); zero & write attno=-1, typid=FLOAT4OID (700).
                unsafe { ptr::write_bytes(a.p[2].cast::<u8>(), 0, 44) };
                fd_set_batch(
                    a.p[2],
                    [
                        (FD_SIFTAGGCOL_ATTNO, (-1i64) as u64),
                        (FD_SIFTAGGCOL_TYPID, 700),
                    ],
                );
            }
        }
        _ => {}
    }
    Ok(())
}

fn new_plan(a: &SiftApArgs, mode: u16, option: u16) -> Result<*mut c_void, SiftError> {
    let p = pg_leaf::alloc_zero(struct_size(SZ_AGGPLAN))?;
    fd_set_batch(
        p,
        [
            (FD_AGGPLAN_ROOT, p2u(a.p[0])),
            (FD_AGGPLAN_REL, p2u(a.p[1])),
            (FD_AGGPLAN_OUT, p2u(a.p[2])),
            (mode, 1),
        ],
    );
    fd_set_batch(
        p,
        [(FD_AGGPLAN_MEMBERS, u64::from(a.u[1] != 0)), (option, 1)],
    );
    Ok(p)
}
