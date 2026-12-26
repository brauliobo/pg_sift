//! Unified `agg_plan_pg_{a,b,c}.c` backend for `agg::plan::bridge::rewrite_host`.
//! Replaces `sift_pl_node_get`, `sift_pl_node_set`, and `sift_pl_pg_try` from
//! the retired `src/host_pg/agg_plan_pg_pl_rest.c`.

pub(crate) use crate::agg::plan::host::join::u2p;
#[cfg(feature = "host-pg")]
pub(crate) mod catalog;
#[cfg(feature = "host-pg")]
pub(crate) mod node_set;
#[cfg(feature = "host-pg")]
pub(crate) mod nodes;
#[cfg(feature = "host-pg")]
pub(crate) mod throwing;

use core::ffi::c_void;
use core::ptr;

use crate::agg::plan::host::client::{
    SiftApArgs, ap_q, bms_q, fd_addr, fd_batch, fd_get, node_tags,
};
use crate::agg::plan::host::fields::*;

use crate::agg::plan::host::rewrite::nodes::{get_planner_path, get_query_rte};

#[inline]
pub(crate) fn pl_jc(jt: u64) -> u64 {
    match jt {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        _ => 9,
    }
}

#[inline]
pub(crate) fn pl_sc(st: u64) -> u64 {
    match st {
        0 => 0,
        1 => 1,
        2 => 2,
        4 => 3, // EXPR_SUBLINK
        5 => 4, // ARRAY_SUBLINK
        7 => 5, // CTE_SUBLINK
        _ => 9,
    }
}

pub(crate) fn pl_tag_code(n: *const c_void) -> u64 {
    if n.is_null() {
        return 0;
    }
    let (_, ast, plan, path, _) = node_tags(n, false);
    match ast {
        1 => 1,   // Query
        23 => 2,  // RangeTblEntry
        2 => 3,   // RangeTblRef
        3 => 4,   // FromExpr
        4 => 5,   // JoinExpr
        5 => 6,   // SetOperationStmt
        25 => 7,  // CommonTableExpr
        19 => 8,  // TargetEntry
        62 => 9,  // SortGroupClause
        6 => 10,  // Var
        7 => 11,  // Const
        8 => 12,  // Param
        16 => 13, // RelabelType
        9 => 14,  // OpExpr
        10 => 15, // FuncExpr
        12 => 16, // BoolExpr
        13 => 17, // BooleanTest
        11 => 18, // NullTest
        30 => 19, // CaseExpr
        31 => 20, // CaseWhen
        18 => 21, // CoalesceExpr
        39 => 22, // NullIfExpr
        38 => 23, // DistinctExpr
        40 => 24, // RowCompareExpr
        14 => 25, // ScalarArrayOpExpr
        15 => 26, // SubLink
        27 => 27, // SubPlan
        17 => 28, // Aggref
        29 => 29, // WindowFunc
        63 => 30, // WindowClause
        21 => 31, // PlaceHolderVar
        20 => 32, // List
        46 => 33, // ArrayExpr
        50 => 34, // CollateExpr
        22 => 35, // GroupingFunc
        45 => 36, // JsonExpr
        51 => 72, // RowExpr
        44 => 73, // MinMaxExpr
        33 => 74, // CoerceViaIO
        28 => 75, // AlternativeSubPlan
        _ => match plan {
            20 => 37, // CustomScan
            21 => 38, // Append
            22 => 39, // MergeAppend
            7 => 40,  // SubqueryScan
            3 => 41,  // NestLoop
            12 => 42, // Material
            41 => 43, // Memoize
            8 => 44,  // Result
            5 => 45,  // Sort
            42 => 46, // Unique
            10 => 47, // Agg
            4 => 48,  // Hash
            30 => 49, // Limit
            9 => 50,  // CteScan
            17 => 81, // SeqScan
            31 => 82, // SampleScan
            18 => 83, // IndexScan
            19 => 84, // IndexOnlyScan
            25 => 85, // BitmapHeapScan
            26 => 86, // TidScan
            27 => 87, // TidRangeScan
            16 => 88, // ForeignScan
            _ => match path {
                10 => 51, // CustomPath
                22 => 52, // ProjectionPath
                31 => 53, // WindowAggPath
                8 => 54,  // SubqueryScanPath
                24 => 55, // SortPath
                25 => 56, // IncrementalSortPath
                20 => 57, // GatherPath
                21 => 58, // GatherMergePath
                28 => 59, // AggPath
                26 => 60, // GroupPath
                29 => 61, // GroupingSetsPath
                11 => 62, // NestPath
                12 => 63, // MergePath
                13 => 64, // HashPath
                14 => 65, // AppendPath
                15 => 66, // MergeAppendPath
                17 => 67, // MaterialPath
                18 => 68, // MemoizePath
                19 => 69, // UniquePath
                36 => 70, // LimitPath
                34 => 71, // LockRowsPath
                _ => 99,
            },
        },
    }
}

pub(crate) fn node_get(op: u32, a: u64, b: u64) -> [u64; 4] {
    let p = u2p(a) as *const c_void;
    match op {
        0 => [pl_tag_code(p), 0, 0, 0],
        1 | 2 => get_query_rte(op, p, b),
        11 => {
            if b == 1 {
                fd_batch(
                    p,
                    [
                        FD_VAR_VARTYPMOD,
                        FD_VAR_VARNULLINGRELS,
                        FD_VAR_VARNOSYN,
                        FD_VAR_LOCATION,
                    ],
                )
            } else {
                let [vno, att, lvl, ty, co, nr] = fd_batch(
                    p,
                    [
                        FD_VAR_VARNO,
                        FD_VAR_VARATTNO,
                        FD_VAR_VARLEVELSUP,
                        FD_VAR_VARTYPE,
                        FD_VAR_VARCOLLID,
                        FD_VAR_VARNULLINGRELS,
                    ],
                );
                let non_empty = u64::from(bms_q(0, u2p(nr), ptr::null(), 0) == 0);
                [vno, att, lvl | (ty << 32), co | (non_empty << 32)]
            }
        }
        13 => {
            let [ty, tm, co, nl, bv, len, val] = fd_batch(
                p,
                [
                    FD_CONST_CONSTTYPE,
                    FD_CONST_CONSTTYPMOD,
                    FD_CONST_CONSTCOLLID,
                    FD_CONST_CONSTISNULL,
                    FD_CONST_CONSTBYVAL,
                    FD_CONST_CONSTLEN,
                    FD_CONST_CONSTVALUE,
                ],
            );
            [
                ty,
                tm,
                co | (u64::from(nl != 0) << 32)
                    | (u64::from(bv != 0) << 33)
                    | ((len & 0xFFFF) << 40),
                val,
            ]
        }
        14 => {
            let [on, fnid, rt, ic, rs, args] = fd_batch(
                p,
                [
                    FD_OPEXPR_OPNO,
                    FD_OPEXPR_OPFUNCID,
                    FD_OPEXPR_OPRESULTTYPE,
                    FD_OPEXPR_INPUTCOLLID,
                    FD_OPEXPR_OPRETSET,
                    FD_OPEXPR_ARGS,
                ],
            );
            [on, fnid, rt | (ic << 32), if b == 1 { rs } else { args }]
        }
        15 => fd_batch(
            p,
            [
                FD_FUNCEXPR_FUNCID,
                FD_FUNCEXPR_FUNCRESULTTYPE,
                FD_FUNCEXPR_INPUTCOLLID,
                FD_FUNCEXPR_ARGS,
            ],
        ),
        16 => {
            let [bop, args] = fd_batch(p, [FD_BOOLEXPR_BOOLOP, FD_BOOLEXPR_ARGS]);
            [
                if bop == 0 {
                    0
                } else if bop == 1 {
                    1
                } else {
                    2
                },
                args,
                0,
                0,
            ]
        }
        17 => {
            let [bt, arg] = fd_batch(p, [FD_BOOLEANTEST_BOOLTESTTYPE, FD_BOOLEANTEST_ARG]);
            [bt, arg, 0, 0]
        }
        18 => {
            let [nt, arg, ir] = fd_batch(
                p,
                [
                    FD_NULLTEST_NULLTESTTYPE,
                    FD_NULLTEST_ARG,
                    FD_NULLTEST_ARGISROW,
                ],
            );
            [u64::from(nt != 0), arg, ir, 0]
        }
        19 => {
            let [st, te, ss, loc] = fd_batch(
                p,
                [
                    FD_SUBLINK_SUBLINKTYPE,
                    FD_SUBLINK_TESTEXPR,
                    FD_SUBLINK_SUBSELECT,
                    FD_SUBLINK_LOCATION,
                ],
            );
            [pl_sc(st), te, ss, loc]
        }
        20 => match b {
            1 => {
                let [at, ds, or, lvl, kd, st, va, da] = fd_batch(
                    p,
                    [
                        FD_AGGREF_AGGARGTYPES,
                        FD_AGGREF_AGGDISTINCT,
                        FD_AGGREF_AGGORDER,
                        FD_AGGREF_AGGLEVELSUP,
                        FD_AGGREF_AGGKIND,
                        FD_AGGREF_AGGSTAR,
                        FD_AGGREF_AGGVARIADIC,
                        FD_AGGREF_AGGDIRECTARGS,
                    ],
                );
                let fl = lvl
                    | (u64::from(kd != u64::from(b'n')) << 16)
                    | (u64::from(st != 0) << 24)
                    | (u64::from(va != 0) << 25)
                    | (u64::from(da != 0) << 26)
                    | ((kd & 0xFF) << 32);
                [at, ds, or, fl]
            }
            2 => {
                let [da, loc, ano] = fd_batch(
                    p,
                    [FD_AGGREF_AGGDIRECTARGS, FD_AGGREF_LOCATION, FD_AGGREF_AGGNO],
                );
                [da, loc, ano & 0xFFFF_FFFF, 0]
            }
            _ => {
                let [fnid, ty, co, ic, args, flt] = fd_batch(
                    p,
                    [
                        FD_AGGREF_AGGFNOID,
                        FD_AGGREF_AGGTYPE,
                        FD_AGGREF_AGGCOLLID,
                        FD_AGGREF_INPUTCOLLID,
                        FD_AGGREF_ARGS,
                        FD_AGGREF_AGGFILTER,
                    ],
                );
                [fnid | (ty << 32), co | (ic << 32), args, flt]
            }
        },
        23 => {
            let [jt, rti, l, r, q] = fd_batch(
                p,
                [
                    FD_JOINEXPR_JOINTYPE,
                    FD_JOINEXPR_RTINDEX,
                    FD_JOINEXPR_LARG,
                    FD_JOINEXPR_RARG,
                    FD_JOINEXPR_QUALS,
                ],
            );
            [pl_jc(jt) | (rti << 32), l, r, q]
        }
        24 => {
            let [fl, q] = fd_batch(p, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]);
            [fl, q, 0, 0]
        }
        25 => [fd_get(p, FD_RANGETBLREF_RTINDEX), 0, 0, 0],
        26 => {
            if b == 1 {
                let [tm, co, gc] = fd_batch(
                    p,
                    [
                        FD_SETOPERATIONSTMT_COLTYPMODS,
                        FD_SETOPERATIONSTMT_COLCOLLATIONS,
                        FD_SETOPERATIONSTMT_GROUPCLAUSES,
                    ],
                );
                [tm, co, gc, 0]
            } else {
                let [sop, all, l, r, ct] = fd_batch(
                    p,
                    [
                        FD_SETOPERATIONSTMT_OP,
                        FD_SETOPERATIONSTMT_ALL,
                        FD_SETOPERATIONSTMT_LARG,
                        FD_SETOPERATIONSTMT_RARG,
                        FD_SETOPERATIONSTMT_COLTYPES,
                    ],
                );
                [u64::from(sop == 1) | (u64::from(all != 0) << 8), l, r, ct]
            }
        }
        28 => {
            let [ex, rn, sgr, rj, nm] = fd_batch(
                p,
                [
                    FD_TARGETENTRY_EXPR,
                    FD_TARGETENTRY_RESNO,
                    FD_TARGETENTRY_RESSORTGROUPREF,
                    FD_TARGETENTRY_RESJUNK,
                    FD_TARGETENTRY_RESNAME,
                ],
            );
            [ex, rn, sgr | (u64::from(rj != 0) << 32), nm]
        }
        29 => {
            let [rf, eq, so, nf, hb] = fd_batch(
                p,
                [
                    FD_SORTGROUPCLAUSE_TLESORTGROUPREF,
                    FD_SORTGROUPCLAUSE_EQOP,
                    FD_SORTGROUPCLAUSE_SORTOP,
                    FD_SORTGROUPCLAUSE_NULLS_FIRST,
                    FD_SORTGROUPCLAUSE_HASHABLE,
                ],
            );
            [rf, eq, so, u64::from(nf != 0) | (u64::from(hb != 0) << 1)]
        }
        30 => {
            let [nm, q, mat, rec, rc] = fd_batch(
                p,
                [
                    FD_COMMONTABLEEXPR_CTENAME,
                    FD_COMMONTABLEEXPR_CTEQUERY,
                    FD_COMMONTABLEEXPR_CTEMATERIALIZED,
                    FD_COMMONTABLEEXPR_CTERECURSIVE,
                    FD_COMMONTABLEEXPR_CTEREFCOUNT,
                ],
            );
            [
                nm,
                q,
                (if mat == 1 {
                    1
                } else if mat == 2 {
                    2
                } else {
                    0
                }) | (u64::from(rec != 0) << 8),
                rc,
            ]
        }
        31 => {
            let [pk, pid, pty] = fd_batch(
                p,
                [FD_PARAM_PARAMKIND, FD_PARAM_PARAMID, FD_PARAM_PARAMTYPE],
            );
            [if pk <= 2 { pk } else { 9 }, pid, pty, 0]
        }
        32 => {
            if b == 1 {
                let [arg, rt, rc] = fd_batch(
                    p,
                    [
                        FD_COERCEVIAIO_ARG,
                        FD_COERCEVIAIO_RESULTTYPE,
                        FD_COERCEVIAIO_RESULTCOLLID,
                    ],
                );
                [arg, rt, 0, rc]
            } else {
                fd_batch(
                    p,
                    [
                        FD_RELABELTYPE_ARG,
                        FD_RELABELTYPE_RESULTTYPE,
                        FD_RELABELTYPE_RESULTTYPMOD,
                        FD_RELABELTYPE_RESULTCOLLID,
                    ],
                )
            }
        }
        33 => {
            let [arg, args, def, ct, cc] = fd_batch(
                p,
                [
                    FD_CASEEXPR_ARG,
                    FD_CASEEXPR_ARGS,
                    FD_CASEEXPR_DEFRESULT,
                    FD_CASEEXPR_CASETYPE,
                    FD_CASEEXPR_CASECOLLID,
                ],
            );
            [arg, args, def, ct | (cc << 32)]
        }
        34 => {
            let [e, res] = fd_batch(p, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]);
            [e, res, 0, 0]
        }
        35 => match node_tags(p, false).1 {
            46 => {
                let [el, et, md] = fd_batch(
                    p,
                    [
                        FD_ARRAYEXPR_ELEMENTS,
                        FD_ARRAYEXPR_ELEMENT_TYPEID,
                        FD_ARRAYEXPR_MULTIDIMS,
                    ],
                );
                [el, et, md, 0]
            }
            51 => [fd_get(p, FD_ROWEXPR_ARGS), 0, 0, 0],
            50 => [fd_get(p, FD_COLLATEEXPR_ARG), 0, 0, 0],
            18 => [fd_get(p, FD_COALESCEEXPR_ARGS), 0, 0, 0],
            39 => [fd_get(p, FD_NULLIFEXPR_ARGS), 0, 0, 0],
            _ => [0; 4],
        },
        36 => {
            if node_tags(p, false).1 == 14 {
                fd_batch(
                    p,
                    [
                        FD_SCALARARRAYOPEXPR_OPNO,
                        FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                        FD_SCALARARRAYOPEXPR_ARGS,
                        FD_SCALARARRAYOPEXPR_USEOR,
                    ],
                )
            } else {
                let [on, ic, args] = fd_batch(
                    p,
                    [
                        FD_DISTINCTEXPR_OPNO,
                        FD_DISTINCTEXPR_INPUTCOLLID,
                        FD_DISTINCTEXPR_ARGS,
                    ],
                );
                [on, ic, args, 0]
            }
        }
        37 => {
            if b == 1 {
                [fd_get(p, FD_ROWCOMPAREEXPR_INPUTCOLLIDS), 0, 0, 0]
            } else {
                let mut ra = SiftApArgs::default();
                ra.p[0] = p.cast_mut();
                ra.u[0] = 2;
                let rk = ap_q(11, &mut ra);
                let [opf, la, rarg] = fd_batch(
                    p,
                    [
                        FD_ROWCOMPAREEXPR_OPFAMILIES,
                        FD_ROWCOMPAREEXPR_LARGS,
                        FD_ROWCOMPAREEXPR_RARGS,
                    ],
                );
                [
                    match rk {
                        1 => 1,
                        2 => 2,
                        4 => 3,
                        5 => 4,
                        _ => 0,
                    },
                    opf,
                    la,
                    rarg,
                ]
            }
        }
        38 => fd_batch(
            p,
            [
                FD_PLACEHOLDERVAR_PHEXPR,
                FD_PLACEHOLDERVAR_PHRELS,
                FD_PLACEHOLDERVAR_PHNULLINGRELS,
                FD_PLACEHOLDERVAR_PHLEVELSUP,
            ],
        ),
        39 => {
            if b == 1 {
                let [wc, ic, loc] = fd_batch(
                    p,
                    [
                        FD_WINDOWFUNC_WINCOLLID,
                        FD_WINDOWFUNC_INPUTCOLLID,
                        FD_WINDOWFUNC_LOCATION,
                    ],
                );
                [wc, ic, loc, 0]
            } else {
                let [fnid, ty, wr, wa, ws, args, flt] = fd_batch(
                    p,
                    [
                        FD_WINDOWFUNC_WINFNOID,
                        FD_WINDOWFUNC_WINTYPE,
                        FD_WINDOWFUNC_WINREF,
                        FD_WINDOWFUNC_WINAGG,
                        FD_WINDOWFUNC_WINSTAR,
                        FD_WINDOWFUNC_ARGS,
                        FD_WINDOWFUNC_AGGFILTER,
                    ],
                );
                [
                    fnid | (ty << 32),
                    wr | (u64::from(wa != 0) << 32) | (u64::from(ws != 0) << 33),
                    args,
                    flt,
                ]
            }
        }
        40 => {
            if b == 1 {
                let [so, eo] =
                    fd_batch(p, [FD_WINDOWCLAUSE_STARTOFFSET, FD_WINDOWCLAUSE_ENDOFFSET]);
                [so, eo, 0, 0]
            } else {
                let [wr, fo, pc, oc, so, eo] = fd_batch(
                    p,
                    [
                        FD_WINDOWCLAUSE_WINREF,
                        FD_WINDOWCLAUSE_FRAMEOPTIONS,
                        FD_WINDOWCLAUSE_PARTITIONCLAUSE,
                        FD_WINDOWCLAUSE_ORDERCLAUSE,
                        FD_WINDOWCLAUSE_STARTOFFSET,
                        FD_WINDOWCLAUSE_ENDOFFSET,
                    ],
                );
                [
                    wr | ((fo & 0xFFFF_FFFF) << 32),
                    pc,
                    oc,
                    u64::from(so != 0) | (u64::from(eo != 0) << 1),
                ]
            }
        }
        41 => {
            let mut ia = SiftApArgs::default();
            ia.p[0] = p.cast_mut();
            ia.u[0] = 12;
            ap_q(11, &mut ia);
            [ia.u[0], ia.u[1], ia.u[2], ia.u[3]]
        }
        42 => match b {
            1 => fd_batch(
                p,
                [
                    FD_SUBPLAN_TESTEXPR,
                    FD_SUBPLAN_ARGS,
                    FD_SUBPLAN_SETPARAM,
                    FD_SUBPLAN_STARTUP_COST,
                ],
            ),
            2 => [fd_get(p, FD_SUBPLAN_PER_CALL_COST), 0, 0, 0],
            _ => {
                let [st, pid, nm, uh] = fd_batch(
                    p,
                    [
                        FD_SUBPLAN_SUBLINKTYPE,
                        FD_SUBPLAN_PLAN_ID,
                        FD_SUBPLAN_PLAN_NAME,
                        FD_SUBPLAN_USEHASHTABLE,
                    ],
                );
                [pl_sc(st), pid, nm, uh]
            }
        },
        43 => {
            let [oj, jt, ml, mr] = fd_batch(
                p,
                [
                    FD_SPECIALJOININFO_OJRELID,
                    FD_SPECIALJOININFO_JOINTYPE,
                    FD_SPECIALJOININFO_MIN_LEFTHAND,
                    FD_SPECIALJOININFO_MIN_RIGHTHAND,
                ],
            );
            [oj | (pl_jc(jt) << 32), ml, mr, 0]
        }
        44 => {
            let [cl, pc, pd, sl, orel, crel] = fd_batch(
                p,
                [
                    FD_RESTRICTINFO_CLAUSE,
                    FD_RESTRICTINFO_PSEUDOCONSTANT,
                    FD_RESTRICTINFO_IS_PUSHED_DOWN,
                    FD_RESTRICTINFO_SECURITY_LEVEL,
                    FD_RESTRICTINFO_OUTER_RELIDS,
                    FD_RESTRICTINFO_CLAUSE_RELIDS,
                ],
            );
            [
                cl,
                u64::from(pc != 0) | (u64::from(pd != 0) << 1) | (sl << 8),
                orel,
                crel,
            ]
        }
        45 => match b {
            0 => {
                let [rf, lv] = fd_batch(p, [FD_GROUPINGFUNC_REFS, FD_GROUPINGFUNC_AGGLEVELSUP]);
                [rf, lv, 0, 0]
            }
            1 => {
                let [fe, ps, pv] = fd_batch(
                    p,
                    [
                        FD_JSONEXPR_FORMATTED_EXPR,
                        FD_JSONEXPR_PATH_SPEC,
                        FD_JSONEXPR_PASSING_VALUES,
                    ],
                );
                [fe, ps, pv, 0]
            }
            2 => {
                let [oe, oer] = fd_batch(p, [FD_JSONEXPR_ON_EMPTY, FD_JSONEXPR_ON_ERROR]);
                [
                    u64::from(oe != 0),
                    if oe != 0 {
                        fd_get(u2p(oe), FD_JSONBEHAVIOR_EXPR)
                    } else {
                        0
                    },
                    u64::from(oer != 0),
                    if oer != 0 {
                        fd_get(u2p(oer), FD_JSONBEHAVIOR_EXPR)
                    } else {
                        0
                    },
                ]
            }
            3 => [fd_get(p, FD_RANGETBLFUNCTION_FUNCEXPR), 0, 0, 0],
            4 => [fd_get(p, FD_ALTERNATIVESUBPLAN_SUBPLANS), 0, 0, 0],
            5 => [fd_get(p, FD_PLANNERPARAMITEM_PARAMID), 0, 0, 0],
            6 => {
                let mut sa = SiftApArgs::default();
                sa.p[0] = p.cast_mut();
                sa.u[0] = 3;
                [ap_q(11, &mut sa), 0, 0, 0]
            }
            _ => [fd_get(p, FD_GROUPPATHEXTRADATA_HAVINGQUAL), 0, 0, 0],
        },
        46 => match b {
            0 => {
                let [hc, hv, opf, co, ms] = fd_batch(
                    p,
                    [
                        FD_EQUIVALENCECLASS_EC_HAS_CONST,
                        FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                        FD_EQUIVALENCECLASS_EC_OPFAMILIES,
                        FD_EQUIVALENCECLASS_EC_COLLATION,
                        FD_EQUIVALENCECLASS_EC_MEMBERS,
                    ],
                );
                [u64::from(hc != 0) | (u64::from(hv != 0) << 1), opf, co, ms]
            }
            1 => [fd_get(p, FD_EQUIVALENCECLASS_EC_RELIDS), 0, 0, 0],
            2 => fd_batch(
                p,
                [
                    FD_EQUIVALENCEMEMBER_EM_EXPR,
                    FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                    FD_EQUIVALENCEMEMBER_EM_IS_CHILD,
                    FD_EQUIVALENCEMEMBER_EM_RELIDS,
                ],
            ),
            _ => {
                let [opf, nf, ec] = fd_batch(
                    p,
                    [
                        FD_PATHKEY_PK_OPFAMILY,
                        FD_PATHKEY_PK_NULLS_FIRST,
                        FD_PATHKEY_PK_ECLASS,
                    ],
                );
                let [co, ms] = fd_batch(
                    u2p(ec),
                    [
                        FD_EQUIVALENCECLASS_EC_COLLATION,
                        FD_EQUIVALENCECLASS_EC_MEMBERS,
                    ],
                );
                [opf | (u64::from(nf != 0) << 32), co, ms, ec]
            }
        },
        47 | 48 | 51 => get_planner_path(op, p, b),
        49 => {
            let [pr, cr, tv] = fd_batch(
                p,
                [
                    FD_APPENDRELINFO_PARENT_RELID,
                    FD_APPENDRELINFO_CHILD_RELID,
                    FD_APPENDRELINFO_TRANSLATED_VARS,
                ],
            );
            [pr, cr, tv, 0]
        }
        50 => {
            if b == 0 {
                let [oid, am, nc, nkc, po, uq, im, hy] = fd_batch(
                    p,
                    [
                        FD_INDEXOPTINFO_INDEXOID,
                        FD_INDEXOPTINFO_RELAM,
                        FD_INDEXOPTINFO_NCOLUMNS,
                        FD_INDEXOPTINFO_NKEYCOLUMNS,
                        FD_INDEXOPTINFO_PREDOK,
                        FD_INDEXOPTINFO_UNIQUE,
                        FD_INDEXOPTINFO_IMMEDIATE,
                        FD_INDEXOPTINFO_HYPOTHETICAL,
                    ],
                );
                let [sa, ip, pd] = fd_batch(
                    p,
                    [
                        FD_INDEXOPTINFO_AMSEARCHARRAY,
                        FD_INDEXOPTINFO_INDEXPRS,
                        FD_INDEXOPTINFO_INDPRED,
                    ],
                );
                [
                    oid | (am << 32),
                    (nc & 0xFFFF)
                        | ((nkc & 0xFFFF) << 16)
                        | (u64::from(po != 0) << 32)
                        | (u64::from(uq != 0) << 33)
                        | (u64::from(im != 0) << 34)
                        | (u64::from(hy != 0) << 35)
                        | (u64::from(sa != 0) << 36),
                    ip,
                    pd,
                ]
            } else {
                fd_batch(
                    p,
                    [
                        FD_INDEXOPTINFO_INDEXKEYS,
                        FD_INDEXOPTINFO_OPFAMILY,
                        FD_INDEXOPTINFO_OPCINTYPE,
                        FD_INDEXOPTINFO_INDEXCOLLATIONS,
                    ],
                )
            }
        }
        52 => match b {
            0 => fd_batch(
                p,
                [
                    FD_PLAN_LEFTTREE,
                    FD_PLAN_RIGHTTREE,
                    FD_PLAN_QUAL,
                    FD_PLAN_EXTPARAM,
                ],
            ),
            1 => {
                let (_, _, pt, _, _) = node_tags(p, false);
                let rid = fd_get(p, FD_SCAN_SCANRELID);
                let ch = match pt {
                    20 => fd_get(p, FD_CUSTOMSCAN_CUSTOM_PLANS),
                    21 => fd_get(p, FD_APPEND_APPENDPLANS),
                    22 => fd_get(p, FD_MERGEAPPEND_MERGEPLANS),
                    _ => 0,
                };
                let sq = if pt == 7 {
                    fd_get(p, FD_SUBQUERYSCAN_SUBPLAN)
                } else {
                    0
                };
                [rid, ch, sq, 0]
            }
            _ => {
                let [pt, sp, rt] = fd_batch(
                    p,
                    [
                        FD_PLANNEDSTMT_PLANTREE,
                        FD_PLANNEDSTMT_SUBPLANS,
                        FD_PLANNEDSTMT_RTABLE,
                    ],
                );
                [pt, sp, rt, 0]
            }
        },
        53 => {
            let mut ra = SiftApArgs::default();
            ra.p[0] = p.cast_mut();
            ra.u[0] = 10;
            ra.i[0] = b as i64;
            ap_q(11, &mut ra);
            if b == 0 {
                [ra.u[0], ra.u[1], ra.u[2], ra.u[3]]
            } else {
                [ra.u[0] | ((ra.u[1] & 0xFFFF_FFFF) << 32), 0, 0, 0]
            }
        }
        54 => match b {
            0 => fd_batch(
                p,
                [
                    FD_SIFTSTOREOPS_ZONE,
                    FD_SIFTSTOREOPS_ORDER,
                    FD_SIFTSTOREOPS_JSONB,
                    FD_SIFTSTOREOPS_SCOPE,
                ],
            ),
            1 => {
                let mut sa = SiftApArgs::default();
                sa.p[0] = p.cast_mut();
                sa.u[0] = 11;
                ap_q(11, &mut sa);
                [sa.u[0], sa.u[1], sa.u[2] & 0x1F, sa.u[3] & 3]
            }
            2 => {
                let [nc, cn, cs] = fd_batch(
                    p,
                    [
                        FD_SIFTCOLSCHEMA_NCOLS,
                        FD_SIFTCOLSCHEMA_CONNECTED,
                        FD_SIFTCOLSCHEMA_COLS,
                    ],
                );
                [nc, cn, cs, 0]
            }
            3 => {
                let [sc, na] = fd_batch(p, [FD_SIFTCOLREL_SCHEMA, FD_SIFTCOLREL_NATTS]);
                [sc, na, 0, 0]
            }
            4 => [fd_get(p, FD_SIFTAGGAGGPRICE_RANGE_PRUNE), 0, 0, 0],
            5 => {
                let [nx, ky, sm] = fd_batch(
                    p,
                    [
                        FD_SIFTAGGSCOPEROUTE_NEXT,
                        FD_SIFTAGGSCOPEROUTE_KEYS,
                        FD_SIFTAGGSCOPEROUTE_SUMMARY_OID,
                    ],
                );
                [nx, ky, sm, 0]
            }
            _ => {
                let [co, cx, ao] = fd_batch(
                    p,
                    [
                        FD_SIFTAGGRESOLVER_COLUMN,
                        FD_SIFTAGGRESOLVER_CTX,
                        FD_SIFTAGGRESOLVER_ARITH_OK,
                    ],
                );
                [co, cx, ao, 0]
            }
        },
        55 => {
            let mut ga = SiftApArgs::default();
            match b {
                0 => {
                    ap_q(10, &mut ga);
                    [
                        ga.d[0].to_bits(),
                        ga.d[1].to_bits(),
                        ga.i[0] as u64,
                        ga.i[1] as u64,
                    ]
                }
                1 => {
                    ap_q(10, &mut ga);
                    [
                        u64::from((ga.u[0] & 1) != 0),
                        u64::from((ga.u[0] & 2) != 0),
                        ga.u[1],
                        ga.p[0] as usize as u64,
                    ]
                }
                2 => {
                    ga.u[0] = 1;
                    ap_q(10, &mut ga);
                    [ga.u[0], ga.u[1], ga.u[2], ga.u[3]]
                }
                3 => {
                    ga.u[0] = 1;
                    ap_q(10, &mut ga);
                    [ga.u[4], ga.u[5], ga.u[6], ga.u[7]]
                }
                4 => {
                    ga.u[0] = 5;
                    ap_q(10, &mut ga);
                    [
                        ga.p[0] as usize as u64,
                        ga.p[1] as usize as u64,
                        ga.p[2] as usize as u64,
                        ga.p[3] as usize as u64,
                    ]
                }
                5 => {
                    ga.u[0] = 3;
                    ap_q(10, &mut ga);
                    [(ga.u[4] >> 16) & 1, (ga.u[4] >> 24) & 0xFF, 0, 0]
                }
                _ => {
                    ga.u[0] = 3;
                    ap_q(10, &mut ga);
                    [ga.u[0], ga.u[1], ga.u[2], ga.u[3]]
                }
            }
        }
        56 => {
            if b == 0 {
                fd_batch(
                    p,
                    [
                        FD_SIFTAGGRELSOURCE_RELOID,
                        FD_SIFTAGGRELSOURCE_IS_TABLE,
                        FD_SIFTAGGRELSOURCE_IX,
                        FD_SIFTAGGRELSOURCE_PART_ATT,
                    ],
                )
            } else {
                let mut ra = SiftApArgs::default();
                ra.p[0] = p.cast_mut();
                ra.u[0] = 13;
                ra.i[0] = (b - 1) as i64;
                [ap_q(11, &mut ra), 0, 0, 0]
            }
        }
        _ => [0; 4],
    }
}
