#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::plan::host::client::pull_vars;
use crate::plan::host::client::{list_length, list_ptr, read};
use crate::plan::host::inlines::{
    alloc_bytes, copy_string, host_op, read_fields, scalar_op, unary_ast,
};

pub fn op_gsets(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            a.u[0] = u64::from(
                tfn(0, agg_aggref_raises as *mut c_void, &[p2u(a.p[1])])? != 0
                    || crate::ile::safety_pred::query_expr_may_raise_impl(a.p[0], a.p[2])?,
            )
        }
        1 => {
            host_op!(ap, 103, u = [14, a.u[1]])?;
            a.p[0] = u2p(tfn(
                26,
                deparse_context_for as *mut c_void,
                &[p2u(ap.p[0]), a.u[1]],
            )?);
        }
        2 => {
            let b = a.p[0];
            let at = a.i[0];
            let mut td = SiftApArgs::default();
            td.u[0] = 10;
            td.p[0] = b;
            ap_q(11, &mut td);
            let mut r1 = SiftApArgs::default();
            host_op!(r1, 304, u = [1], p = [b], i = [1])?;
            let is_ix = !r1.p[0].is_null();
            let ho = if is_ix { r1.u[3] } else { td.u[4] };
            let hat = if at <= 0 || at > td.u[0] as i64 {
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
            let mut an = SiftApArgs::default();
            host_op!(an, 103, u = [13, ho, 1], i = [hat])?;
            let mut ta = SiftApArgs::default();
            ta.u[0] = 10;
            ta.p[0] = b;
            ta.i[0] = at;
            ap_q(11, &mut ta);
            a.p[0] = an.p[0];
            a.u[1] = ta.u[0];
        }
        3 | 4 => {
            let is3 = a.u[0] == 3;
            let mut td = SiftApArgs::default();
            td.u[0] = 10;
            td.p[0] = a.p[0];
            ap_q(11, &mut td);
            let mut r1 = SiftApArgs::default();
            host_op!(r1, 304, u = [1], p = [a.p[0]], i = [1])?;
            let mut cx = AdviceCtx {
                base: a.p[0],
                natts: td.u[0] as i64,
                indkeys: r1.p[0],
                remap: is3,
                valid: true,
            };
            let exp = unary_ast(24, a.p[1], 0)?.p[0];
            let mut st = SiftStatus::Ok;
            let mut eb = SiftErrBuf::default();
            // SAFETY: `advice_qual_mut` runs through `ap_op(5, ...)` (`SIFT_HOST_TRY`).
            let an = unsafe { advice_qual_mut(exp, (&raw mut cx).cast(), &mut st, &mut eb) };
            let dp = if cx.valid
                && (is3
                    || tfn(
                        12,
                        sift_derived_predicate_ok as *mut c_void,
                        &[p2u(a.p[1]), 1],
                    )? != 0)
            {
                u2p(tfn(
                    226,
                    deparse_expression as *mut c_void,
                    &[p2u(an), p2u(a.p[2]), 0, 0],
                )?)
            } else {
                ptr::null_mut()
            };
            let mut vn = ptr::null_mut();
            if !is3 && !dp.is_null() {
                let vs = pull_vars(a.p[1], 0)?;
                for i in 0..list_length(vs) as i64 {
                    let v = u2p(list_ptr(vs, i));
                    let mut an_a = SiftApArgs::default();
                    host_op!(
                        an_a,
                        103,
                        u = [13, a.u[1], 1],
                        i = [read::var_attno(v as u64) as i64]
                    )?;
                    if !an_a.p[0].is_null() {
                        vn = an_a.p[0];
                        break;
                    }
                }
            }
            a.p[0] = dp;
            a.p[1] = vn;
        }
        5 => {
            host_op!(ap, 104, u = [6, a.u[1]], i = [2])?;
            a.p[0] = ap.p[0];
        }
        6 => {
            ap.u[0] = 6;
            ap.p[0] = a.p[0];
            ap.u[2] = a.u[1];
            ap.i[0] = 3;
            ap_op(104, &mut ap)?;
            a.p[0] = ap.p[0];
        }
        7 => {
            let [p, dm] = [a.p[0], a.p[1]];
            let [rt, rl] = fd_batch(p, [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL]);
            let [dm_id, bri] = fd_batch(dm, [FD_RELOPTINFO_RELID, FD_RELOPTINFO_BASERESTRICTINFO]);
            let mut rta = SiftApArgs::default();
            host_op!(rta, 201, u = [3, dm_id], p = [u2p(rt)])?;
            let dm_rte = rta.p[0];
            let mut rtb = SiftApArgs::default();
            host_op!(rtb, 201, u = [3, read::relopt_relid(rl)], p = [u2p(rt)])?;
            let tb = fd_get(rtb.p[0], FD_RANGETBLENTRY_RELID);
            let (fa, mb) = (a.i[0], a.i[1]);
            let mut ky = 0i64;
            let key_ok = |vt: u64, vc: u64| -> Result<bool, SiftError> {
                Ok(tfn(5, sift_scope_word_type as *mut c_void, &[vt])? != 0
                    || tfn(214, sift_keymap_column_refusal as *mut c_void, &[vt, vc])? == 0)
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
                    let of = scalar_op(101, &[7, vt])?;
                    let st = scalar_op(102, &[8, on, of.u[0]])?;
                    if st.u[0] == 3 {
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
                    let mut ga = SiftApArgs::default();
                    host_op!(ga, 201, u = [12], p = [u2p(list_ptr(gc, i)), u2p(ptl)])?;
                    let v = u2p(crate::plan::bridge::ast_helpers::plain_var_impl(p2u(
                        ga.p[0]
                    )));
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
            let mut at = SiftApArgs::default();
            host_op!(at, 103, u = [0, dm_oid], i = [mb])?;
            if !key_ok(at.u[0], at.u[1])? {
                return Ok(());
            }
            let qid = |oid: u64| -> Result<String, SiftError> {
                let mut x = SiftApArgs::default();
                host_op!(x, 104, u = [6, oid], i = [2])?;
                Ok(unsafe { CStr::from_ptr(x.p[0].cast()) }
                    .to_str()
                    .unwrap_or("")
                    .to_owned())
            };
            let qatt = |oid: u64, att: i64| -> Result<String, SiftError> {
                let mut x = SiftApArgs::default();
                host_op!(x, 103, u = [13, oid], i = [att])?;
                let mut q = SiftApArgs::default();
                host_op!(q, 7, u = [4], p = [x.p[0]])?;
                Ok(unsafe { CStr::from_ptr(q.p[0].cast()) }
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
            let mut ql = SiftApArgs::default();
            ql.u[0] = 6;
            ql.p[0] = pairs.as_ptr().cast_mut().cast();
            ql.u[2] = pairs.len() as u64;
            ql.i[0] = 3;
            ap_op(104, &mut ql)?;
            let qls = unsafe { CStr::from_ptr(ql.p[0].cast()) }
                .to_str()
                .unwrap_or("");
            let sql = format!(
                "CREATE INDEX ON {} USING sift_scope ({}) WITH (pairs = {})\0",
                qid(tb)?,
                qatt(tb, fa)?,
                qls
            );
            let sql_p = copy_string(sql.as_ptr().cast_mut().cast())?;
            let rows = f64::from_bits(read::relopt_rows(rl)) as i64;
            tfn(
                227,
                sift_stats_index_advice as *mut c_void,
                &[
                    tb,
                    p2u(c"scope_join_missing".as_ptr().cast()),
                    rows as u64,
                    p2u(sql_p),
                ],
            )?;
        }
        8 => a.u[0] = u64::from(crate::ile::safety_pred::query_one_row_impl(a.p[0])?),
        9 => a.u[0] = u64::from(crate::ile::safety_pred::node_may_raise_impl(a.p[0])?),
        10 => {
            let sm = unary_ast(20, a.p[0], 0)?.p[0];
            let pr = unary_ast(20, a.p[1], 0)?.p[0];
            let c2 = unary_ast(20, a.p[2], 0)?.p[0];
            let c3 = unary_ast(20, a.p[3], 0)?.p[0];
            let te0 = u2p(list_q(
                1,
                u2p(read::agg_args(sm as u64)),
                0,
                ptr::null_mut(),
                0,
            ));
            fd_set(te0, FD_TARGETENTRY_EXPR, p2u(c2));
            let args = if a.u[1] != 0 {
                list_op(6, sm, c3, 0, 0)?.p[0]
            } else {
                list_op(6, c3, sm, 0, 0)?.p[0]
            };
            fd_set(pr, FD_OPEXPR_ARGS, p2u(args));
            a.p[0] = pr;
        }
        11 => {
            a.u[0] = tfn(
                15,
                sift_is_score_expr as *mut c_void,
                &[p2u(a.p[0]), a.u[1], 0],
            )?
        }
        12 => {
            let [oid, it] = fd_batch(
                a.p[0],
                [FD_SIFTAGGRELSOURCE_RELOID, FD_SIFTAGGRELSOURCE_IS_TABLE],
            );
            a.p[0] = u2p(tfn(
                228,
                sift_agg_source_open as *mut c_void,
                &[oid, it, 1, 0],
            )?);
        }
        13 => {
            let p = new_plan(a, FD_AGGPLAN_BATCH_OK, FD_AGGPLAN_NUMERIC_PATHS)?;
            if tfn(
                3,
                sift_agg_plan_bind as *mut c_void,
                &[p2u(p), p2u(a.p[3]), p2u(a.p[4])],
            )? == 0
            {
                a.u[0] = 0;
                a.p[0] = p;
                return Ok(());
            }
            let ops = u2p(fd_get(p, FD_AGGPLAN_OPS));
            let mut oa = SiftApArgs::default();
            oa.u[0] = 11;
            oa.p[0] = ops;
            ap_q(11, &mut oa);
            fd_set(
                p,
                FD_AGGPLAN_CHECK_PATH_AVG,
                u64::from(fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0 && (oa.u[2] & (1 << 13)) != 0),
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
            tfn(
                34,
                sift_agg_add_group_path as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(hv)],
            )?;
            if a.u[1] != 0
                && tfn(
                    1,
                    sift_agg_outputs_as_written as *mut c_void,
                    &[p2u(a.p[0]), p2u(hv)],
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
                let pp = alloc_bytes(1, struct_size(SZ_AGGPLAN))?;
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
                if tfn(
                    3,
                    sift_agg_plan_bind as *mut c_void,
                    &[p2u(pp), p2u(a.p[4]), p2u(a.p[5])],
                )? != 0
                {
                    fd_set(pp, FD_AGGPLAN_CHECK_PATH_AVG, cpa);
                    if crate::plan::rewrites::plan_core::compile_on_impl(
                        pp.cast(),
                        p2u(a.p[3]),
                        p2u(a.p[2]),
                    )? {
                        tfn(
                            34,
                            sift_agg_add_group_path as *mut c_void,
                            &[p2u(pp), p2u(a.p[1]), p2u(a.p[2]), p2u(hv)],
                        )?;
                    }
                }
            }
        }
        15 => {
            let it = fd_get(a.p[1], FD_SIFTAGGRELSOURCE_IS_TABLE);
            tfn(
                229,
                sift_agg_source_close as *mut c_void,
                &[p2u(a.p[0]), it, 0],
            )?;
        }
        16 => {
            let p = new_plan(a, FD_AGGPLAN_SCORE_OK, FD_AGGPLAN_NO_REWRITE)?;
            if !a.p[5].is_null() {
                let mut ra = SiftApArgs::default();
                host_op!(
                    ra,
                    201,
                    u = [3, fd_get(a.p[1], FD_RELOPTINFO_RELID)],
                    p = [a.p[0]]
                )?;
                let rid = fd_get(ra.p[0], FD_RANGETBLENTRY_RELID);
                let ops = tfn(27, sift_store_ops_for_oid as *mut c_void, &[rid, 1])?;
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
                && tfn(
                    3,
                    sift_agg_compile_head as *mut c_void,
                    &[p2u(p), p2u(a.p[6]), p2u(a.p[7])],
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
                u2p(tfn(
                    25,
                    sift_agg_text_match as *mut c_void,
                    &[rl, p2u(a.p[1]), p2u((&mut br as *mut *mut c_void).cast())],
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
                list_op(5, ptr::null_mut(), ptr::null_mut(), 0, 0)?.p[0]
            };
            let mut ar = ptr::null_mut();
            for i in 0..list_length(base) as i64 {
                let am = u2p(list_ptr(base, i));
                for j in 0..list_length(br) as i64 {
                    let q = u2p(list_ptr(br, j));
                    let cp = list_op(12, am, ptr::null_mut(), 0, 0)?.p[0];
                    let nw = list_op(0, cp, q, 0, 0)?.p[0];
                    ar = list_op(0, ar, nw, 0, 0)?.p[0];
                }
            }
            let ntql = list_op(0, u2p(tql), a.p[1], 0, 0)?.p[0];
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
                && tfn(
                    15,
                    sift_is_score_expr as *mut c_void,
                    &[
                        p2u(a.p[1]),
                        read::relopt_relid(rl),
                        p2u((&mut mx as *mut bool).cast()),
                    ],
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
    let p = alloc_bytes(1, struct_size(SZ_AGGPLAN))?;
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
