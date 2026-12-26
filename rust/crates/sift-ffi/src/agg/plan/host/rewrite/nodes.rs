#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::agg::plan::consts::{LIMIT_OPTION_COUNT, LIMIT_OPTION_WITH_TIES};

pub(crate) fn get_query_rte(op: u32, p: *const c_void, b: u64) -> [u64; 4] {
    if op == 1 {
        if b == 1 {
            return fd_batch(
                p,
                [
                    FD_QUERY_GROUPCLAUSE,
                    FD_QUERY_GROUPINGSETS,
                    FD_QUERY_HAVINGQUAL,
                    FD_QUERY_SETOPERATIONS,
                ],
            );
        }
        if b == 2 {
            return fd_batch(
                p,
                [
                    FD_QUERY_DISTINCTCLAUSE,
                    FD_QUERY_SORTCLAUSE,
                    FD_QUERY_LIMITCOUNT,
                    FD_QUERY_LIMITOFFSET,
                ],
            );
        }
        if b == 3 {
            return fd_batch(
                p,
                [
                    FD_QUERY_CTELIST,
                    FD_QUERY_WINDOWCLAUSE,
                    FD_QUERY_RTEPERMINFOS,
                    FD_QUERY_QUERYID,
                ],
            );
        }
        if b > 3 {
            let [qs, loc, len] = fd_batch(
                p,
                [
                    FD_QUERY_QUERYSOURCE,
                    FD_QUERY_STMT_LOCATION,
                    FD_QUERY_STMT_LEN,
                ],
            );
            return [qs, loc, len, 0];
        }
        let [cmd, ha, hsl, hw, hs, hdo, hmc, hrs] = fd_batch(
            p,
            [
                FD_QUERY_COMMANDTYPE,
                FD_QUERY_HASAGGS,
                FD_QUERY_HASSUBLINKS,
                FD_QUERY_HASWINDOWFUNCS,
                FD_QUERY_HASTARGETSRFS,
                FD_QUERY_HASDISTINCTON,
                FD_QUERY_HASMODIFYINGCTE,
                FD_QUERY_HASROWSECURITY,
            ],
        );
        let [so, gc, gs, hv, dc, sc, lc, lo] = fd_batch(
            p,
            [
                FD_QUERY_SETOPERATIONS,
                FD_QUERY_GROUPCLAUSE,
                FD_QUERY_GROUPINGSETS,
                FD_QUERY_HAVINGQUAL,
                FD_QUERY_DISTINCTCLAUSE,
                FD_QUERY_SORTCLAUSE,
                FD_QUERY_LIMITCOUNT,
                FD_QUERY_LIMITOFFSET,
            ],
        );
        let [ct, rm, lopt, gd, cst, pm, hgr, rt] = fd_batch(
            p,
            [
                FD_QUERY_CTELIST,
                FD_QUERY_ROWMARKS,
                FD_QUERY_LIMITOPTION,
                FD_QUERY_GROUPDISTINCT,
                FD_QUERY_CANSETTAG,
                FD_QUERY_RTEPERMINFOS,
                FD_QUERY_HASGROUPRTE,
                FD_QUERY_RTABLE,
            ],
        );
        let [jt, tl] = fd_batch(p, [FD_QUERY_JOINTREE, FD_QUERY_TARGETLIST]);
        let f = (u64::from(cmd == 1))
            | (u64::from(ha != 0) << 1)
            | (u64::from(hsl != 0) << 2)
            | (u64::from(hw != 0) << 3)
            | (u64::from(hs != 0) << 4)
            | (u64::from(hdo != 0) << 5)
            | (u64::from(hmc != 0) << 6)
            | (u64::from(hrs != 0) << 7)
            | (u64::from(so != 0) << 8)
            | (u64::from(gc != 0) << 9)
            | (u64::from(gs != 0) << 10)
            | (u64::from(hv != 0) << 11)
            | (u64::from(dc != 0) << 12)
            | (u64::from(sc != 0) << 13)
            | (u64::from(lc != 0) << 14)
            | (u64::from(lo != 0) << 15)
            | (u64::from(ct != 0) << 16)
            | (u64::from(rm != 0) << 17)
            | (u64::from(lopt == LIMIT_OPTION_COUNT) << 18)
            | (u64::from(lopt == LIMIT_OPTION_WITH_TIES) << 19)
            | (u64::from(gd != 0) << 20)
            | (u64::from(cst != 0) << 21)
            | (u64::from(pm != 0) << 22)
            | (u64::from(hgr != 0) << 23);
        return [f, rt, jt, tl];
    }
    if b == 1 {
        let [sq, cn, al, vl] = fd_batch(
            p,
            [
                FD_RANGETBLENTRY_SUBQUERY,
                FD_RANGETBLENTRY_CTENAME,
                FD_RANGETBLENTRY_ALIAS,
                FD_RANGETBLENTRY_VALUES_LISTS,
            ],
        );
        let an = if al != 0 {
            fd_get(u2p(al), FD_ALIAS_ALIASNAME)
        } else {
            0
        };
        return [sq, cn, an, vl];
    }
    if b == 2 {
        let [jav, fns, ge, jt] = fd_batch(
            p,
            [
                FD_RANGETBLENTRY_JOINALIASVARS,
                FD_RANGETBLENTRY_FUNCTIONS,
                FD_RANGETBLENTRY_GROUPEXPRS,
                FD_RANGETBLENTRY_JOINTYPE,
            ],
        );
        return [jav, fns, ge, pl_jc(jt)];
    }
    if b == 3 {
        return fd_batch(
            p,
            [
                FD_RANGETBLENTRY_COLTYPES,
                FD_RANGETBLENTRY_COLTYPMODS,
                FD_RANGETBLENTRY_COLCOLLATIONS,
                FD_RANGETBLENTRY_EREF,
            ],
        );
    }
    if b > 3 {
        let [jmc, al, jlc, er] = fd_batch(
            p,
            [
                FD_RANGETBLENTRY_JOINMERGEDCOLS,
                FD_RANGETBLENTRY_ALIAS,
                FD_RANGETBLENTRY_JOINLEFTCOLS,
                FD_RANGETBLENTRY_EREF,
            ],
        );
        let ecn = if er != 0 {
            fd_get(u2p(er), FD_ALIAS_COLNAMES)
        } else {
            0
        };
        let o3 = if b == 5 {
            fd_addr(p.cast_mut(), FD_RANGETBLENTRY_GROUPEXPRS) as usize as u64
        } else if er != 0 {
            fd_get(u2p(er), FD_ALIAS_ALIASNAME)
        } else {
            0
        };
        return [
            (jmc & 0xFFFF_FFFF) | (u64::from(al != 0) << 32),
            jlc,
            ecn,
            o3,
        ];
    }
    let [rk_raw, rkd, inh, lat, sb, sr, ts, sq] = fd_batch(
        p,
        [
            FD_RANGETBLENTRY_RTEKIND,
            FD_RANGETBLENTRY_RELKIND,
            FD_RANGETBLENTRY_INH,
            FD_RANGETBLENTRY_LATERAL,
            FD_RANGETBLENTRY_SECURITY_BARRIER,
            FD_RANGETBLENTRY_SELF_REFERENCE,
            FD_RANGETBLENTRY_TABLESAMPLE,
            FD_RANGETBLENTRY_SECURITYQUALS,
        ],
    );
    let [ifc, fo, rid, clvl, pi] = fd_batch(
        p,
        [
            FD_RANGETBLENTRY_INFROMCL,
            FD_RANGETBLENTRY_FUNCORDINALITY,
            FD_RANGETBLENTRY_RELID,
            FD_RANGETBLENTRY_CTELEVELSUP,
            FD_RANGETBLENTRY_PERMINFOINDEX,
        ],
    );
    let mut ga = SiftApArgs::default();
    ga.p[0] = p.cast_mut();
    ga.u[0] = 14;
    let is_grp = ap_q(11, &mut ga) != 0;
    let rk: u64 = if is_grp {
        7
    } else {
        match rk_raw {
            0 => 1, // RTE_RELATION
            1 => 2, // RTE_SUBQUERY
            2 => 3, // RTE_JOIN
            3 => 4, // RTE_FUNCTION
            5 => 5, // RTE_VALUES
            6 => 6, // RTE_CTE
            _ => 0,
        }
    };
    let flags = rk
        | ((rkd & 0xFF) << 8)
        | (u64::from(inh != 0) << 16)
        | (u64::from(lat != 0) << 17)
        | (u64::from(sb != 0) << 18)
        | (u64::from(sr != 0) << 19)
        | (u64::from(ts != 0) << 20)
        | (u64::from(sq != 0) << 21)
        | (u64::from(ifc != 0) << 22)
        | (u64::from(fo != 0) << 23);
    [flags, rid, clvl, pi]
}

pub(crate) fn get_planner_path(op: u32, p: *const c_void, b: u64) -> [u64; 4] {
    if op == 47 {
        match b {
            0 => fd_batch(
                p,
                [
                    FD_PLANNERINFO_PARSE,
                    FD_PLANNERINFO_PARENT_ROOT,
                    FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
                    FD_PLANNERINFO_PROCESSED_TLIST,
                ],
            ),
            1 => fd_batch(
                p,
                [
                    FD_PLANNERINFO_EQ_CLASSES,
                    FD_PLANNERINFO_ALL_BASERELS,
                    FD_PLANNERINFO_ALL_QUERY_RELS,
                    FD_PLANNERINFO_JOIN_INFO_LIST,
                ],
            ),
            2 => fd_batch(
                p,
                [
                    FD_PLANNERINFO_GROUP_PATHKEYS,
                    FD_PLANNERINFO_SORT_PATHKEYS,
                    FD_PLANNERINFO_DISTINCT_PATHKEYS,
                    FD_PLANNERINFO_WINDOW_PATHKEYS,
                ],
            ),
            3 => fd_batch(
                p,
                [
                    FD_PLANNERINFO_QUERY_PATHKEYS,
                    FD_PLANNERINFO_PLACEHOLDER_LIST,
                    FD_PLANNERINFO_INIT_PLANS,
                    FD_PLANNERINFO_PLAN_PARAMS,
                ],
            ),
            4 => {
                let [sz, noa, hpc, ql, glob] = fd_batch(
                    p,
                    [
                        FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                        FD_PLANNERINFO_NUMORDEREDAGGS,
                        FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS,
                        FD_PLANNERINFO_QUERY_LEVEL,
                        FD_PLANNERINFO_GLOB,
                    ],
                );
                let [sp, ro] = if glob != 0 {
                    fd_batch(
                        u2p(glob),
                        [FD_PLANNERGLOBAL_SUBPLANS, FD_PLANNERGLOBAL_RELATIONOIDS],
                    )
                } else {
                    [0, 0]
                };
                [
                    (sz & 0xFFFF_FFFF) | ((noa & 0xFFFF_FFFF) << 32),
                    (hpc & 1) | (ql << 8),
                    sp,
                    ro,
                ]
            }
            5 => {
                let [lt, tf, arl] = fd_batch(
                    p,
                    [
                        FD_PLANNERINFO_LIMIT_TUPLES,
                        FD_PLANNERINFO_TUPLE_FRACTION,
                        FD_PLANNERINFO_APPEND_REL_LIST,
                    ],
                );
                [lt, tf, arl, 0]
            }
            _ => {
                let mut a = SiftApArgs::default();
                a.p[0] = p.cast_mut();
                a.u[0] = 8;
                if b < 200 {
                    a.u[1] = 0;
                    a.i[0] = (b - 100) as i64;
                } else if b < 100_000 {
                    a.u[1] = 1;
                    a.i[0] = (b - 1000) as i64;
                } else {
                    a.u[1] = 2;
                    a.i[0] = (b - 100_000) as i64;
                }
                [ap_q(11, &mut a), 0, 0, 0]
            }
        }
    } else if op == 48 {
        match b {
            0 => {
                let [rid, rok, rk, ma, rids, nn, bri] = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_RELID,
                        FD_RELOPTINFO_RELOPTKIND,
                        FD_RELOPTINFO_RTEKIND,
                        FD_RELOPTINFO_MAX_ATTR,
                        FD_RELOPTINFO_RELIDS,
                        FD_RELOPTINFO_NOTNULLATTNUMS,
                        FD_RELOPTINFO_BASERESTRICTINFO,
                    ],
                );
                let mut a = SiftApArgs::default();
                a.p[0] = p.cast_mut();
                a.u[0] = 0;
                let ds = ap_q(11, &mut a);
                [
                    rid | (rok << 16)
                        | (rk << 24)
                        | ((ma & 0xFFFF) << 32)
                        | ((ds & 1) << 48)
                        | (((ds >> 1) & 1) << 49),
                    rids,
                    nn,
                    bri,
                ]
            }
            1 => fd_batch(
                p,
                [
                    FD_RELOPTINFO_INDEXLIST,
                    FD_RELOPTINFO_JOININFO,
                    FD_RELOPTINFO_PATHLIST,
                    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
                ],
            ),
            2 => {
                let [rt, ts, pg] = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_RELTARGET,
                        FD_RELOPTINFO_RELTABLESPACE,
                        FD_RELOPTINFO_PAGES,
                    ],
                );
                let [ex, w] = if rt != 0 {
                    fd_batch(u2p(rt), [FD_PATHTARGET_EXPRS, FD_PATHTARGET_WIDTH])
                } else {
                    [0, 0]
                };
                [rt, ex, (w & 0xFFFF_FFFF) | (ts << 32), pg]
            }
            3 => {
                let [rw, tp, rt] = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_ROWS,
                        FD_RELOPTINFO_TUPLES,
                        FD_RELOPTINFO_RELTARGET,
                    ],
                );
                let [cs, cp] = if rt != 0 {
                    fd_batch(
                        u2p(rt),
                        [FD_PATHTARGET_COST_STARTUP, FD_PATHTARGET_COST_PER_TUPLE],
                    )
                } else {
                    [0, 0]
                };
                [rw, tp, cs, cp]
            }
            4 => fd_batch(
                p,
                [
                    FD_RELOPTINFO_PART_RELS,
                    FD_RELOPTINFO_LIVE_PARTS,
                    FD_RELOPTINFO_PART_SCHEME,
                    FD_RELOPTINFO_SUBROOT,
                ],
            ),
            5 => {
                let [lr, tpr] = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_LATERAL_RELIDS,
                        FD_RELOPTINFO_TOP_PARENT_RELIDS,
                    ],
                );
                let mut a = SiftApArgs::default();
                a.p[0] = p.cast_mut();
                a.u[0] = 9;
                a.u[1] = 1;
                [lr, tpr, ap_q(11, &mut a), 0]
            }
            _ => {
                let mut a = SiftApArgs::default();
                a.p[0] = p.cast_mut();
                a.u[0] = 9;
                if b < 10_000 {
                    a.u[1] = 0;
                    a.i[0] = (b - 100) as i64;
                    [ap_q(11, &mut a), 0, 0, 0]
                } else {
                    a.u[1] = 2;
                    a.i[0] = (b - 10_000) as i64;
                    ap_q(11, &mut a);
                    [a.u[0], a.u[1], a.u[2], 0]
                }
            }
        }
    } else if b == 0 {
        let [pt, pa, ps, pi, par, ptg, pk] = fd_batch(
            p,
            [
                FD_PATH_PATHTYPE,
                FD_PATH_PARALLEL_AWARE,
                FD_PATH_PARALLEL_SAFE,
                FD_PATH_PARAM_INFO,
                FD_PATH_PARENT,
                FD_PATH_PATHTARGET,
                FD_PATH_PATHKEYS,
            ],
        );
        [
            pt | (u64::from(pa != 0) << 16)
                | (u64::from(ps != 0) << 17)
                | (u64::from(pi == 0) << 18),
            par,
            ptg,
            pk,
        ]
    } else if b == 1 {
        let [rw, sc, tc] = fd_batch(p, [FD_PATH_ROWS, FD_PATH_STARTUP_COST, FD_PATH_TOTAL_COST]);
        let mut a = SiftApArgs::default();
        a.p[0] = p.cast_mut();
        a.u[0] = 1;
        [rw, sc, tc, ap_q(11, &mut a)]
    } else if b != 2 {
        let [ex, w] = fd_batch(p, [FD_PATHTARGET_EXPRS, FD_PATHTARGET_WIDTH]);
        [ex, w & 0xFFFF_FFFF, 0, 0]
    } else {
        let (_, _, _, path_tag, _) = node_tags(p, false);
        match path_tag {
            10 => fd_batch(
                p,
                [
                    FD_CUSTOMPATH_CUSTOM_PATHS,
                    FD_CUSTOMPATH_METHODS,
                    FD_CUSTOMPATH_CUSTOM_PRIVATE,
                    FD_CUSTOMPATH_FLAGS,
                ],
            ),
            11..=13 => {
                let [o, i] = fd_batch(p, [FD_JOINPATH_OUTERJOINPATH, FD_JOINPATH_INNERJOINPATH]);
                [o, i, 0, 0]
            }
            14 => [fd_get(p, FD_APPENDPATH_SUBPATHS), 0, 0, 0],
            15 => [fd_get(p, FD_MERGEAPPENDPATH_SUBPATHS), 0, 0, 0],
            24 | 25 => [fd_get(p, FD_SORTPATH_SUBPATH), 0, 0, 0],
            22 => [fd_get(p, FD_PROJECTIONPATH_SUBPATH), 0, 0, 0],
            17 => [fd_get(p, FD_MATERIALPATH_SUBPATH), 0, 0, 0],
            18 => [fd_get(p, FD_MEMOIZEPATH_SUBPATH), 0, 0, 0],
            19 => [fd_get(p, FD_UNIQUEPATH_SUBPATH), 0, 0, 0],
            8 => [fd_get(p, FD_SUBQUERYSCANPATH_SUBPATH), 0, 0, 0],
            36 => [fd_get(p, FD_LIMITPATH_SUBPATH), 0, 0, 0],
            34 => [fd_get(p, FD_LOCKROWSPATH_SUBPATH), 0, 0, 0],
            28 => {
                let [sp, ng] = fd_batch(p, [FD_AGGPATH_SUBPATH, FD_AGGPATH_NUMGROUPS]);
                [sp, ng, 0, 0]
            }
            26 => [fd_get(p, FD_GROUPPATH_SUBPATH), 0, 0, 0],
            29 => {
                let [sp, st, rl] = fd_batch(
                    p,
                    [
                        FD_GROUPINGSETSPATH_SUBPATH,
                        FD_GROUPINGSETSPATH_AGGSTRATEGY,
                        FD_GROUPINGSETSPATH_ROLLUPS,
                    ],
                );
                [sp, st, rl, 0]
            }
            31 => {
                let [sp, wc] = fd_batch(p, [FD_WINDOWAGGPATH_SUBPATH, FD_WINDOWAGGPATH_WINCLAUSE]);
                [sp, wc, 0, 0]
            }
            21 => [fd_get(p, FD_GATHERMERGEPATH_SUBPATH), 0, 0, 0],
            _ => [0; 4],
        }
    }
}
