#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    let p0 = a.p[0];
    let p1 = a.p[1];
    let u0 = a.u[0];
    let i0 = a.i[0];
    let mut ap = SiftApArgs::default();
    match op {
        33 => {
            let t = node_tags(p0, false).1;
            if t == 9 {
                let [args, on, fnid, coll] = fd_batch(
                    p0,
                    [
                        FD_OPEXPR_ARGS,
                        FD_OPEXPR_OPNO,
                        FD_OPEXPR_OPFUNCID,
                        FD_OPEXPR_INPUTCOLLID,
                    ],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(args),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [on, fnid, coll, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else if t == 10 {
                let [args, rt, fid] = fd_batch(
                    p0,
                    [
                        FD_FUNCEXPR_ARGS,
                        FD_FUNCEXPR_FUNCRESULTTYPE,
                        FD_FUNCEXPR_FUNCID,
                    ],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(args),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [rt, fid, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                let [args, on, fnid, coll, uo] = fd_batch(
                    p0,
                    [
                        FD_SCALARARRAYOPEXPR_ARGS,
                        FD_SCALARARRAYOPEXPR_OPNO,
                        FD_SCALARARRAYOPEXPR_OPFUNCID,
                        FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                        FD_SCALARARRAYOPEXPR_USEOR,
                    ],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(args),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [on, fnid, coll, uo, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            0
        }
        34 => {
            let [args, ao, ad, af, aat, ada, fnid, ak] = fd_batch(
                p0,
                [
                    FD_AGGREF_ARGS,
                    FD_AGGREF_AGGORDER,
                    FD_AGGREF_AGGDISTINCT,
                    FD_AGGREF_AGGFILTER,
                    FD_AGGREF_AGGARGTYPES,
                    FD_AGGREF_AGGDIRECTARGS,
                    FD_AGGREF_AGGFNOID,
                    FD_AGGREF_AGGKIND,
                ],
            );
            let [al, at, ast, av, ap_, loc] = fd_batch(
                p0,
                [
                    FD_AGGREF_AGGLEVELSUP,
                    FD_AGGREF_AGGTYPE,
                    FD_AGGREF_AGGSTAR,
                    FD_AGGREF_AGGVARIADIC,
                    FD_AGGREF_AGGPRESORTED,
                    FD_AGGREF_LOCATION,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(args),
                    u2p(ao),
                    u2p(ad),
                    u2p(af),
                    u2p(aat),
                    u2p(ada),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [
                    fnid,
                    ak & 0xFF,
                    al,
                    at,
                    ast | (av << 1) | (ap_ << 2),
                    0,
                    0,
                    0,
                ],
                i: [loc as i64, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        35 => {
            fd_set(p0, FD_AGGREF_LOCATION, i0 as u64);
            0
        }
        36 => {
            let [re, ra, ru, rl] = fd_batch(
                p0,
                [
                    FD_SUBSCRIPTINGREF_REFEXPR,
                    FD_SUBSCRIPTINGREF_REFASSGNEXPR,
                    FD_SUBSCRIPTINGREF_REFUPPERINDEXPR,
                    FD_SUBSCRIPTINGREF_REFLOWERINDEXPR,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(re),
                    u2p(ra),
                    u2p(ru),
                    u2p(rl),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
            0
        }
        37 => {
            let [ex, sgr, rj, rno] = fd_batch(
                p0,
                [
                    FD_TARGETENTRY_EXPR,
                    FD_TARGETENTRY_RESSORTGROUPREF,
                    FD_TARGETENTRY_RESJUNK,
                    FD_TARGETENTRY_RESNO,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(ex),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [sgr, rj, 0, 0, 0, 0, 0, 0],
                i: [rno as i64, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        38 => {
            let [sgr, eo, so] = fd_batch(
                p0,
                [
                    FD_SORTGROUPCLAUSE_TLESORTGROUPREF,
                    FD_SORTGROUPCLAUSE_EQOP,
                    FD_SORTGROUPCLAUSE_SORTOP,
                ],
            );
            *a = SiftPbLeafArgs {
                u: [sgr, eo, so, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        39 => {
            let [par, pi, pt, pa, pw, rw, sc, tc] = fd_batch(
                p0,
                [
                    FD_PATH_PARENT,
                    FD_PATH_PARAM_INFO,
                    FD_PATH_PATHTYPE,
                    FD_PATH_PARALLEL_AWARE,
                    FD_PATH_PARALLEL_WORKERS,
                    FD_PATH_ROWS,
                    FD_PATH_STARTUP_COST,
                    FD_PATH_TOTAL_COST,
                ],
            );
            // Note: `pt` is a NodeTag enum value; decode via node_tags on a dummy Node { type: pt }? No — map_pb_tag on stack NodeTag!
            let fake_tag: u32 = pt as u32;
            let mapped = map_pb_tag((&fake_tag as *const u32).cast());
            *a = SiftPbLeafArgs {
                p: [
                    u2p(par),
                    u2p(pi),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [mapped, pa, 0, 0, 0, 0, 0, 0],
                i: [pw as i64, 0, 0, 0],
                d: [
                    f64::from_bits(rw),
                    f64::from_bits(sc),
                    f64::from_bits(tc),
                    0.0,
                    0.0,
                    0.0,
                ],
            };
            0
        }
        40 => {
            let pt = node_tags(p0, false).3;
            a.p[0] = u2p(match pt {
                22 => fd_get(p0, FD_PROJECTIONPATH_SUBPATH),
                20 => fd_get(p0, FD_GATHERPATH_SUBPATH),
                21 => fd_get(p0, FD_GATHERMERGEPATH_SUBPATH),
                36 => fd_get(p0, FD_LIMITPATH_SUBPATH),
                8 => fd_get(p0, FD_SUBQUERYSCANPATH_SUBPATH),
                24 => fd_get(p0, FD_SORTPATH_SUBPATH),
                25 => fd_get(p0, FD_INCREMENTALSORTPATH_SPATH_SUBPATH),
                18 => fd_get(p0, FD_MEMOIZEPATH_SUBPATH),
                28 => fd_get(p0, FD_AGGPATH_SUBPATH),
                19 => fd_get(p0, FD_UNIQUEPATH_SUBPATH),
                17 => fd_get(p0, FD_MATERIALPATH_SUBPATH),
                3 => fd_get(p0, FD_BITMAPHEAPPATH_BITMAPQUAL),
                2 => fd_get(p0, FD_INDEXPATH_INDEXINFO),
                10 => fd_get(p0, FD_CUSTOMPATH_CUSTOM_PATHS),
                11..=13 => fd_get(p0, FD_JOINPATH_OUTERJOINPATH),
                _ => 0,
            });
            a.p[1] = u2p(if pt == 2 {
                fd_get(p0, FD_INDEXPATH_INDEXCLAUSES)
            } else if (11..=13).contains(&pt) {
                fd_get(p0, FD_JOINPATH_INNERJOINPATH)
            } else {
                0
            });
            0
        }
        41 => {
            let [lt, rt, tl, q, ip, ep, pa, pr] = fd_batch(
                p0,
                [
                    FD_PLAN_LEFTTREE,
                    FD_PLAN_RIGHTTREE,
                    FD_PLAN_TARGETLIST,
                    FD_PLAN_QUAL,
                    FD_PLAN_INITPLAN,
                    FD_PLAN_EXTPARAM,
                    FD_PLAN_PARALLEL_AWARE,
                    FD_PLAN_PLAN_ROWS,
                ],
            );
            let tc = fd_get(p0, FD_PLAN_TOTAL_COST);
            *a = SiftPbLeafArgs {
                p: [
                    u2p(lt),
                    u2p(rt),
                    u2p(tl),
                    u2p(q),
                    u2p(ip),
                    u2p(ep),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [pa, 0, 0, 0, 0, 0, 0, 0],
                d: [f64::from_bits(pr), f64::from_bits(tc), 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
            0
        }
        42 => {
            let pt = node_tags(p0, false).2;
            match pt {
                18 | 19 => {
                    let iq = fd_get(
                        p0,
                        if pt == 18 {
                            FD_INDEXSCAN_INDEXQUAL
                        } else {
                            FD_INDEXONLYSCAN_INDEXQUAL
                        },
                    );
                    let id = fd_get(
                        p0,
                        if pt == 18 {
                            FD_INDEXSCAN_INDEXID
                        } else {
                            FD_INDEXONLYSCAN_INDEXID
                        },
                    );
                    let sr = fd_get(p0, FD_SCAN_SCANRELID);
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(iq),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [id, sr, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                }
                1 | 2 => {
                    let cl = fd_get(
                        p0,
                        if pt == 1 {
                            FD_HASHJOIN_HASHCLAUSES
                        } else {
                            FD_MERGEJOIN_MERGECLAUSES
                        },
                    );
                    let [jq, jt] = fd_batch(p0, [FD_JOIN_JOINQUAL, FD_JOIN_JOINTYPE]);
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(cl),
                            u2p(jq),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [jt, 0, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                }
                28 => {
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(fd_get(p0, FD_FUNCTIONSCAN_FUNCTIONS)),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [0, fd_get(p0, FD_SCAN_SCANRELID), 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    }
                }
                9 => a.i[0] = fd_get(p0, FD_CTESCAN_CTEPLANID) as i64,
                33 => a.u[0] = fd_get(p0, FD_BITMAPINDEXSCAN_INDEXID),
                25 => a.u[1] = fd_get(p0, FD_SCAN_SCANRELID),
                _ => {
                    a.p[0] = u2p(match pt {
                        20 => fd_get(p0, FD_CUSTOMSCAN_CUSTOM_PLANS),
                        7 => fd_get(p0, FD_SUBQUERYSCAN_SUBPLAN),
                        21 => fd_get(p0, FD_APPEND_APPENDPLANS),
                        22 => fd_get(p0, FD_MERGEAPPEND_MERGEPLANS),
                        23 => fd_get(p0, FD_BITMAPAND_BITMAPPLANS),
                        24 => fd_get(p0, FD_BITMAPOR_BITMAPPLANS),
                        3 => fd_get(p0, FD_NESTLOOP_NESTPARAMS),
                        _ => 0,
                    });
                }
            }
            0
        }
        43 => {
            let [pt, sp, rt, ct] = fd_batch(
                p0,
                [
                    FD_PLANNEDSTMT_PLANTREE,
                    FD_PLANNEDSTMT_SUBPLANS,
                    FD_PLANNEDSTMT_RTABLE,
                    FD_PLANNEDSTMT_COMMANDTYPE,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(pt),
                    u2p(sp),
                    u2p(rt),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [ct, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        _ => return super::tail2::dispatch_part(op, a),
    }
}
