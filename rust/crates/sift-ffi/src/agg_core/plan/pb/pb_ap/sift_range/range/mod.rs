#![allow(unused_imports)]
mod tail;
use super::*;

pub(super) fn op_range(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            let [dm, rn] = [a.p[1], a.p[2]];
            let [rk, sr, bri] = fd_batch(
                dm,
                [
                    FD_RELOPTINFO_RTEKIND,
                    FD_RELOPTINFO_SUBROOT,
                    FD_RELOPTINFO_BASERESTRICTINFO,
                ],
            );
            let [rn_no, rn_att] = fd_batch(rn, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
            if rk == 1 && sr != 0 {
                let q = u2p(fd_get(u2p(sr), FD_PLANNERINFO_PARSE));
                let [ha, hwf, hts, so, lc, jt, tl, rt] = fd_batch(
                    q,
                    [
                        FD_QUERY_HASAGGS,
                        FD_QUERY_HASWINDOWFUNCS,
                        FD_QUERY_HASTARGETSRFS,
                        FD_QUERY_SETOPERATIONS,
                        FD_QUERY_LIMITCOUNT,
                        FD_QUERY_JOINTREE,
                        FD_QUERY_TARGETLIST,
                        FD_QUERY_RTABLE,
                    ],
                );
                if ha == 0
                    && hwf == 0
                    && hts == 0
                    && so == 0
                    && lc == 0
                    && jt != 0
                    && fd_get(u2p(jt), FD_FROMEXPR_QUALS) == 0
                    && list_q(
                        0,
                        u2p(fd_get(u2p(jt), FD_FROMEXPR_FROMLIST)),
                        0,
                        ptr::null_mut(),
                        0,
                    ) == 1
                {
                    let mut te = ptr::null_mut();
                    for i in 0..list_q(0, u2p(tl), 0, ptr::null_mut(), 0) as i64 {
                        let t = u2p(list_q(1, u2p(tl), i, ptr::null_mut(), 0));
                        if fd_get(t, FD_TARGETENTRY_RESNO) == rn_att
                            && fd_get(t, FD_TARGETENTRY_RESJUNK) == 0
                        {
                            te = t;
                        }
                    }
                    if !te.is_null() {
                        let (_, tg, _, _, v) =
                            node_tags(u2p(fd_get(te, FD_TARGETENTRY_EXPR)), true);
                        if tg == 6 && fd_get(v, FD_VAR_VARLEVELSUP) == 0 {
                            let [vn, va] = fd_batch(v, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
                            let rte = u2p(list_q(1, u2p(rt), vn as i64 - 1, ptr::null_mut(), 0));
                            let mut ls = ptr::null_mut();
                            if tfn(
                                221,
                                sift_agg_range_join_list_vals as *mut c_void,
                                &[
                                    sr,
                                    p2u(rte),
                                    va,
                                    1,
                                    p2u((&mut ls as *mut *mut c_void).cast()),
                                ],
                            )? != 0
                            {
                                *a = SiftPbLeafArgs {
                                    p: [
                                        ls,
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ],
                                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                                    ..Default::default()
                                };
                                return Ok(());
                            }
                        }
                    }
                }
            }
            if rk == 0 {
                for i in 0..list_q(0, u2p(bri), 0, ptr::null_mut(), 0) as i64 {
                    let cl = u2p(fd_get(
                        u2p(list_q(1, u2p(bri), i, ptr::null_mut(), 0)),
                        FD_RESTRICTINFO_CLAUSE,
                    ));
                    let tg = node_tags(cl, false).1;
                    if tg == 9 {
                        let [args, on, fnid] =
                            fd_batch(cl, [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO, FD_OPEXPR_OPFUNCID]);
                        if list_q(0, u2p(args), 0, ptr::null_mut(), 0) == 2 {
                            let na = u2p(list_q(1, u2p(args), 0, ptr::null_mut(), 0));
                            let nb = u2p(list_q(1, u2p(args), 1, ptr::null_mut(), 0));
                            let (_, mut vt, _, _, mut v) = node_tags(na, true);
                            let mut c = if node_tags(nb, false).1 == 7 {
                                nb
                            } else {
                                ptr::null_mut()
                            };
                            let mut oa = SiftApArgs::default();
                            oa.u[0] = 4;
                            oa.u[1] = on;
                            ap_op(102, &mut oa)?;
                            let eq = oa.u[4] == 101; // F_EQSEL == 101
                            // F_RANGE_CONTAINED_BY == 3861, F_RANGE_CONTAINS == 3859
                            let mut sb = fnid == 3861;
                            if (vt != 6 || fd_get(v, FD_VAR_VARLEVELSUP) != 0)
                                && node_tags(na, false).1 == 7
                            {
                                let (_, vt2, _, _, v2) = node_tags(nb, true);
                                vt = vt2;
                                v = v2;
                                c = na;
                                sb = fnid == 3859;
                            }
                            if vt == 6
                                && fd_get(v, FD_VAR_VARLEVELSUP) == 0
                                && !c.is_null()
                                && fd_get(v, FD_VAR_VARNO) == rn_no
                                && fd_get(v, FD_VAR_VARATTNO) == rn_att
                                && (eq || sb)
                            {
                                let ls = if fd_get(c, FD_CONST_CONSTISNULL) != 0 {
                                    ptr::null_mut()
                                } else {
                                    list_op(5, c, ptr::null_mut(), 0, 0)?.p[0]
                                };
                                *a = SiftPbLeafArgs {
                                    p: [
                                        ls,
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ],
                                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                                    ..Default::default()
                                };
                                return Ok(());
                            }
                        }
                    } else if tg == 14 {
                        let [args, on, uo] = fd_batch(
                            cl,
                            [
                                FD_SCALARARRAYOPEXPR_ARGS,
                                FD_SCALARARRAYOPEXPR_OPNO,
                                FD_SCALARARRAYOPEXPR_USEOR,
                            ],
                        );
                        if uo != 0 && list_q(0, u2p(args), 0, ptr::null_mut(), 0) == 2 {
                            let (_, vt, _, _, v) =
                                node_tags(u2p(list_q(1, u2p(args), 0, ptr::null_mut(), 0)), true);
                            let ar = u2p(list_q(1, u2p(args), 1, ptr::null_mut(), 0));
                            let mut oa = SiftApArgs::default();
                            oa.u[0] = 4;
                            oa.u[1] = on;
                            ap_op(102, &mut oa)?;
                            if vt == 6
                                && fd_get(v, FD_VAR_VARLEVELSUP) == 0
                                && fd_get(v, FD_VAR_VARNO) == rn_no
                                && fd_get(v, FD_VAR_VARATTNO) == rn_att
                                && oa.u[4] == 101
                                && node_tags(ar, false).1 == 7
                                && fd_get(ar, FD_CONST_CONSTISNULL) == 0
                            {
                                let mut aa = SiftApArgs::default();
                                aa.u[0] = 0;
                                aa.u[1] = fd_get(ar, FD_CONST_CONSTVALUE);
                                ap_op(107, &mut aa)?;
                                let et = aa.u[0];
                                let mut ti = SiftApArgs::default();
                                ti.u[0] = 0;
                                ti.u[1] = et;
                                ap_op(101, &mut ti)?;
                                let mut da = SiftApArgs::default();
                                da.u[0] = 1;
                                da.p[0] = aa.p[0];
                                da.u[1] = et;
                                da.i[0] = ti.i[0];
                                da.i[1] = ti.u[0] as i64;
                                da.i[2] = ti.u[1] as i64;
                                ap_op(107, &mut da)?;
                                let mut ls = ptr::null_mut();
                                for j in 0..da.i[0] as usize {
                                    if unsafe { *da.p[1].cast::<bool>().add(j) } {
                                        continue;
                                    }
                                    let val = unsafe { *da.p[0].cast::<u64>().add(j) };
                                    let mut mc = SiftApArgs::default();
                                    mc.u[0] = 2;
                                    mc.u[1] = et;
                                    mc.u[3] = val;
                                    mc.u[5] = ti.u[0];
                                    mc.i[0] = -1;
                                    mc.i[1] = ti.i[0];
                                    let c = make_node_op(&mut mc)?;
                                    ls = list_op(0, ls, c, 0, 0)?.p[0];
                                }
                                *a = SiftPbLeafArgs {
                                    p: [
                                        ls,
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ],
                                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                                    ..Default::default()
                                };
                                return Ok(());
                            }
                        }
                    }
                }
            }
            a.u[0] = 0;
        }
        1 => {
            let [rn_no, rn_att] = fd_batch(a.p[1], [FD_VAR_VARNO, FD_VAR_VARATTNO]);
            let ecs = u2p(fd_get(a.p[0], FD_PLANNERINFO_EQ_CLASSES));
            for i in 0..list_q(0, ecs, 0, ptr::null_mut(), 0) as i64 {
                let ec = u2p(list_q(1, ecs, i, ptr::null_mut(), 0));
                let [hc, br, ms] = fd_batch(
                    ec,
                    [
                        FD_EQUIVALENCECLASS_EC_HAS_CONST,
                        FD_EQUIVALENCECLASS_EC_BROKEN,
                        FD_EQUIVALENCECLASS_EC_MEMBERS,
                    ],
                );
                if hc == 0 || br != 0 {
                    continue;
                }
                let (mut hr, mut c) = (false, ptr::null_mut());
                for j in 0..list_q(0, u2p(ms), 0, ptr::null_mut(), 0) as i64 {
                    let em = u2p(list_q(1, u2p(ms), j, ptr::null_mut(), 0));
                    let [ex, ic] = fd_batch(
                        em,
                        [
                            FD_EQUIVALENCEMEMBER_EM_EXPR,
                            FD_EQUIVALENCEMEMBER_EM_IS_CONST,
                        ],
                    );
                    let (_, vt, _, _, v) = node_tags(u2p(ex), true);
                    if vt == 6
                        && fd_get(v, FD_VAR_VARLEVELSUP) == 0
                        && fd_get(v, FD_VAR_VARNO) == rn_no
                        && fd_get(v, FD_VAR_VARATTNO) == rn_att
                    {
                        hr = true;
                    } else if ic != 0 && node_tags(u2p(ex), false).1 == 7 {
                        c = u2p(ex);
                    }
                }
                if hr && !c.is_null() {
                    let ls = if fd_get(c, FD_CONST_CONSTISNULL) != 0 {
                        ptr::null_mut()
                    } else {
                        list_op(5, c, ptr::null_mut(), 0, 0)?.p[0]
                    };
                    *a = SiftPbLeafArgs {
                        p: [
                            ls,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [1, 0, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                    return Ok(());
                }
            }
            a.u[0] = 0;
        }
        _ => return tail::op_range_part(a),
    }
    Ok(())
}
