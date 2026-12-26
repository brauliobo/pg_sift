//! Unified `agg_plan_pg_{a,b,c,d,e}.c` backend for `agg::plan::scope::pg_leaf`.
//! Replaces `sift_scope_pg_cb`, `sift_pg_scope_cat`, and `sift_pg_scope_exec`
//! from the retired `src/host_pg/agg_plan_pg_scope.c`.

#[cfg(feature = "host-pg")]
pub(crate) mod cat;
#[cfg(feature = "host-pg")]
pub(crate) mod cat_ops;
#[cfg(feature = "host-pg")]
pub(crate) mod cat_walk;
#[cfg(feature = "host-pg")]
pub(crate) mod exec;
#[cfg(feature = "host-pg")]
pub(crate) mod nodes;

use crate::agg::plan::consts::LIMIT_OPTION_COUNT;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, bms_op, bms_q, fd_batch, fd_get, fd_set, list_q, node_tags,
};
use crate::agg::plan::host::fields::*;
use crate::ffi_guard;

use crate::agg::plan::scope::pg::nodes::{scope_expr, scope_node, scope_struct};

#[inline]
pub(crate) fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub(crate) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

pub(crate) fn scope_tag_code(n: *const c_void) -> u64 {
    if n.is_null() {
        return 0;
    }
    let (_, ast, plan, path, _) = node_tags(n, false);
    match ast {
        6 => 1,        // Var
        7 => 2,        // Const
        9 => 3,        // OpExpr
        10 => 4,       // FuncExpr
        14 => 5,       // ScalarArrayOpExpr
        11 => 6,       // NullTest
        12 => 7,       // BoolExpr
        15 => 8,       // SubLink
        8 => 9,        // Param
        30 => 10,      // CaseExpr
        31 => 11,      // CaseWhen
        33 => 12,      // CoerceViaIO
        18 => 13,      // CoalesceExpr
        16 => 14,      // RelabelType
        13 => 15,      // BooleanTest
        32 => 16,      // CaseTestExpr
        38 => 17,      // DistinctExpr
        39 => 18,      // NullIfExpr
        27 => 19,      // SubPlan
        28 => 20,      // AlternativeSubPlan
        17 => 21,      // Aggref
        29 => 22,      // WindowFunc
        22 => 23,      // GroupingFunc
        21 => 24,      // PlaceHolderVar
        60 => 25,      // CurrentOfExpr
        61 => 26,      // NextValueExpr
        1 => 27,       // Query
        20 => 28,      // List
        52..=54 => 29, // IntList / OidList / XidList
        46 => 30,      // ArrayExpr
        37 => 31,      // SubscriptingRef
        4 => 32,       // JoinExpr
        3 => 33,       // FromExpr
        2 => 34,       // RangeTblRef
        44 => 39,      // MinMaxExpr
        40 => 40,      // RowCompareExpr
        34 => 41,      // CoerceToDomain
        50 => 42,      // CollateExpr
        36 => 43,      // FieldSelect
        35 => 44,      // ArrayCoerceExpr
        51 => 45,      // RowExpr
        58 => 46,      // ConvertRowtypeExpr
        59 => 47,      // NamedArgExpr
        5 => 48,       // SetOperationStmt
        19 => 49,      // TargetEntry
        _ => match plan {
            7 => 50,  // SubqueryScan
            21 => 51, // Append
            22 => 52, // MergeAppend
            23 => 53, // BitmapAnd
            24 => 54, // BitmapOr
            3 => 55,  // NestLoop
            1 => 56,  // HashJoin
            2 => 57,  // MergeJoin
            17 => 58, // SeqScan
            31 => 59, // SampleScan
            18 => 60, // IndexScan
            19 => 61, // IndexOnlyScan
            25 => 62, // BitmapHeapScan
            26 => 63, // TidScan
            27 => 64, // TidRangeScan
            20 => 65, // CustomScan
            _ => match path {
                10 => 35, // CustomPath
                20 => 36, // GatherPath
                11 => 37, // NestPath
                _ => 38,
            },
        },
    }
}

pub(crate) fn pg_raw_ap(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => {
            let (_, _, _, _, stripped) = node_tags(u2p(a), b == 1);
            out[1] = p2u(stripped);
            out[0] = scope_tag_code(stripped);
        }
        2 => {
            let l = u2p(a);
            out[0] = if c >= 0 {
                list_q(
                    if b == 1 {
                        2
                    } else if b == 2 {
                        3
                    } else {
                        1
                    },
                    l,
                    i64::from(c),
                    ptr::null_mut(),
                    0,
                )
            } else {
                match c {
                    -1 => list_q(0, l, 0, ptr::null_mut(), 0),
                    -2 => ap_host::list_op(0, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                    -3 => {
                        ap_host::list_op(28, l, ptr::null_mut(), 0, 0)?;
                        0
                    }
                    -4 => ap_host::list_op(15, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                    -5 => ap_host::list_op(16, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                    -6 => ap_host::list_op(5, l, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
                    -7 => ap_host::list_op(30, l, u2p(b), 0, 0)?.u[0],
                    -8 => list_q(7, l, b as i64, ptr::null_mut(), 0),
                    -9 => ap_host::list_op(12, l, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
                    -10 => ap_host::list_op(22, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                    -12 => ap_host::list_op(3, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                    -13 => {
                        ap_host::list_op(1, l, ptr::null_mut(), b as i64, 0)?.p[0] as usize as u64
                    }
                    -14 => ap_host::list_op(2, l, ptr::null_mut(), 0, b)?.p[0] as usize as u64,
                    -15 => list_q(8, l, 0, ptr::null_mut(), b),
                    -16 => ap_host::list_op(19, l, ptr::null_mut(), 0, b)?.p[0] as usize as u64,
                    -17 => {
                        ap_host::list_op(14, l, ptr::null_mut(), b as i64, 0)?.p[0] as usize as u64
                    }
                    -18 => list_q(6, l, 0, u2p(b), 0),
                    -19 => {
                        list_q(4, l, 0, u2p(b), 0);
                        0
                    }
                    _ => {
                        ap_host::list_op(10, ptr::null_mut(), ptr::null_mut(), a as i64, 0)?.p[0]
                            as usize as u64
                    }
                }
            };
        }
        3 => {
            let bs = u2p(a);
            out[0] = match c {
                0 => bms_q(3, bs, ptr::null(), b as i64),
                1 => bms_q(2, bs, ptr::null(), b as i64),
                2 => bms_op(1, bs, ptr::null_mut(), b as i64, 0)? as usize as u64,
                3 => bms_q(8, bs, u2p(b), 0),
                4 => bms_q(7, bs, u2p(b), 0),
                5 => {
                    bms_op(11, bs, ptr::null_mut(), 0, 0)?;
                    0
                }
                6 => bms_q(1, bs, ptr::null(), 0),
                7 => bms_op(2, bs, ptr::null_mut(), b as i64, 0)? as usize as u64,
                8 => bms_op(10, bs, ptr::null_mut(), 0, 0)? as usize as u64,
                9 => bms_op(4, bs, u2p(b), 0, 0)? as usize as u64,
                10 => bms_op(6, bs, u2p(b), 0, 0)? as usize as u64,
                11 => bms_op(0, ptr::null_mut(), ptr::null_mut(), a as i64, 0)? as usize as u64,
                12 => bms_q(0, bs, ptr::null(), 0),
                13 => bms_q(9, bs, ptr::null(), 0),
                14 => bms_q(4, bs, ptr::null(), 0),
                15 => {
                    bms_op(3, ptr::null_mut(), ptr::null_mut(), a as i64, b as i64)? as usize as u64
                }
                _ => bms_q(6, bs, u2p(b), 0),
            };
        }
        4 => {
            if c == 0 {
                out = fd_batch(
                    u2p(a),
                    [
                        FD_VAR_VARNO,
                        FD_VAR_VARATTNO,
                        FD_VAR_VARLEVELSUP,
                        FD_VAR_VARNULLINGRELS,
                    ],
                );
            } else {
                let [ty, tm, co] =
                    fd_batch(u2p(a), [FD_VAR_VARTYPE, FD_VAR_VARTYPMOD, FD_VAR_VARCOLLID]);
                out = [ty, tm, co, 0];
            }
        }
        5 => {
            let [nl, ty, val, bv, len, co] = fd_batch(
                u2p(a),
                [
                    FD_CONST_CONSTISNULL,
                    FD_CONST_CONSTTYPE,
                    FD_CONST_CONSTVALUE,
                    FD_CONST_CONSTBYVAL,
                    FD_CONST_CONSTLEN,
                    FD_CONST_CONSTCOLLID,
                ],
            );
            out = [
                if c == 1 { co } else { u64::from(nl != 0) },
                ty,
                val,
                u64::from(bv != 0) | ((len & 0xFFFF) << 16),
            ];
        }
        6 => out[0] = scope_expr(a, b, c, &mut out)?,
        7 => scope_node(a, b, c, &mut out),
        8 => {
            let q = u2p(a);
            match c {
                0 => {
                    let [cmd, ha, hw, hs, hm, gc, gs, hv] = fd_batch(
                        q,
                        [
                            FD_QUERY_COMMANDTYPE,
                            FD_QUERY_HASAGGS,
                            FD_QUERY_HASWINDOWFUNCS,
                            FD_QUERY_HASTARGETSRFS,
                            FD_QUERY_HASMODIFYINGCTE,
                            FD_QUERY_GROUPCLAUSE,
                            FD_QUERY_GROUPINGSETS,
                            FD_QUERY_HAVINGQUAL,
                        ],
                    );
                    let [dc, sc, lc, lo, rm, hdo, hsl, hrs] = fd_batch(
                        q,
                        [
                            FD_QUERY_DISTINCTCLAUSE,
                            FD_QUERY_SORTCLAUSE,
                            FD_QUERY_LIMITCOUNT,
                            FD_QUERY_LIMITOFFSET,
                            FD_QUERY_ROWMARKS,
                            FD_QUERY_HASDISTINCTON,
                            FD_QUERY_HASSUBLINKS,
                            FD_QUERY_HASROWSECURITY,
                        ],
                    );
                    let [so, ct, jt, rt, tl] = fd_batch(
                        q,
                        [
                            FD_QUERY_SETOPERATIONS,
                            FD_QUERY_CTELIST,
                            FD_QUERY_JOINTREE,
                            FD_QUERY_RTABLE,
                            FD_QUERY_TARGETLIST,
                        ],
                    );
                    let base = cmd == 1
                        && ha == 0
                        && hw == 0
                        && hs == 0
                        && hm == 0
                        && gc == 0
                        && gs == 0
                        && hv == 0
                        && dc == 0
                        && sc == 0
                        && lc == 0
                        && lo == 0
                        && rm == 0;
                    let jt_q = if jt != 0 {
                        fd_get(u2p(jt), FD_FROMEXPR_QUALS)
                    } else {
                        1
                    };
                    let vshape = base
                        && hdo == 0
                        && hsl == 0
                        && hrs == 0
                        && so == 0
                        && ct == 0
                        && jt != 0
                        && jt_q == 0;
                    out = [
                        u64::from(cmd == 1) | (u64::from(vshape) << 1) | (u64::from(base) << 2),
                        rt,
                        jt,
                        tl,
                    ];
                }
                1 => {
                    out = fd_batch(
                        q,
                        [
                            FD_QUERY_SETOPERATIONS,
                            FD_QUERY_CTELIST,
                            FD_QUERY_HAVINGQUAL,
                            FD_QUERY_SORTCLAUSE,
                        ],
                    )
                }
                2 => {
                    let [ha, hw, hs, hrs, hdo, hsl, hm] = fd_batch(
                        q,
                        [
                            FD_QUERY_HASAGGS,
                            FD_QUERY_HASWINDOWFUNCS,
                            FD_QUERY_HASTARGETSRFS,
                            FD_QUERY_HASROWSECURITY,
                            FD_QUERY_HASDISTINCTON,
                            FD_QUERY_HASSUBLINKS,
                            FD_QUERY_HASMODIFYINGCTE,
                        ],
                    );
                    let [gc, gs, dc] = fd_batch(
                        q,
                        [
                            FD_QUERY_GROUPCLAUSE,
                            FD_QUERY_GROUPINGSETS,
                            FD_QUERY_DISTINCTCLAUSE,
                        ],
                    );
                    out = [
                        u64::from(ha != 0)
                            | (u64::from(hw != 0) << 1)
                            | (u64::from(hs != 0) << 2)
                            | (u64::from(hrs != 0) << 3)
                            | (u64::from(hdo != 0) << 4)
                            | (u64::from(hsl != 0) << 5)
                            | (u64::from(hm != 0) << 6),
                        gc,
                        gs,
                        dc,
                    ];
                }
                _ => {
                    let [lc, lo, lopt, rm] = fd_batch(
                        q,
                        [
                            FD_QUERY_LIMITCOUNT,
                            FD_QUERY_LIMITOFFSET,
                            FD_QUERY_LIMITOPTION,
                            FD_QUERY_ROWMARKS,
                        ],
                    );
                    out = [lc, lo, u64::from(lopt == LIMIT_OPTION_COUNT), rm];
                }
            }
        }
        9 => {
            let r = u2p(a);
            let [rk_raw, lat, sqs, sr, sb, vl, subq, clvl] = fd_batch(
                r,
                [
                    FD_RANGETBLENTRY_RTEKIND,
                    FD_RANGETBLENTRY_LATERAL,
                    FD_RANGETBLENTRY_SECURITYQUALS,
                    FD_RANGETBLENTRY_SELF_REFERENCE,
                    FD_RANGETBLENTRY_SECURITY_BARRIER,
                    FD_RANGETBLENTRY_VALUES_LISTS,
                    FD_RANGETBLENTRY_SUBQUERY,
                    FD_RANGETBLENTRY_CTELEVELSUP,
                ],
            );
            let k = match rk_raw {
                5 => 1,
                1 => 2,
                6 => 3,
                3 => 4,
                0 => 5,
                2 => 6,
                _ => 0,
            };
            if c == 0 {
                out = [
                    k | (u64::from(lat != 0) << 4)
                        | (u64::from(sqs != 0) << 5)
                        | (u64::from(sr != 0) << 6)
                        | (u64::from(sb != 0) << 8),
                    if k == 1 {
                        vl
                    } else if k == 2 {
                        subq
                    } else {
                        0
                    },
                    clvl,
                    0,
                ];
            } else if c == 1 {
                let [rid, rkd] = fd_batch(r, [FD_RANGETBLENTRY_RELID, FD_RANGETBLENTRY_RELKIND]);
                out = [rid, rkd & 0xFF, 0, 0];
            } else {
                let [inh, ts, fo, jt, fns, cn, jav] = fd_batch(
                    r,
                    [
                        FD_RANGETBLENTRY_INH,
                        FD_RANGETBLENTRY_TABLESAMPLE,
                        FD_RANGETBLENTRY_FUNCORDINALITY,
                        FD_RANGETBLENTRY_JOINTYPE,
                        FD_RANGETBLENTRY_FUNCTIONS,
                        FD_RANGETBLENTRY_CTENAME,
                        FD_RANGETBLENTRY_JOINALIASVARS,
                    ],
                );
                out = [
                    u64::from(inh != 0)
                        | (u64::from(ts != 0) << 1)
                        | (u64::from(fo != 0) << 2)
                        | ((jt & 0xFFFF_FFFF) << 8),
                    fns,
                    cn,
                    jav,
                ];
            }
        }
        10 => {
            let p = u2p(a);
            if c >= 100 {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 8;
                ra.u[1] = 1;
                ra.p[0] = p;
                ra.i[0] = i64::from(c - 100);
                out[0] = ap_q(11, &mut ra);
            } else if c == 0 {
                let [rid, bri, lrel, hej] = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_RELID,
                        FD_RELOPTINFO_BASERESTRICTINFO,
                        FD_RELOPTINFO_LATERAL_RELIDS,
                        FD_RELOPTINFO_HAS_ECLASS_JOINS,
                    ],
                );
                out = [rid, bri, lrel, u64::from(hej != 0)];
            } else if c == 3 {
                let [rok, rk, cp, ma, rids, ji, ctp] = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_RELOPTKIND,
                        FD_RELOPTINFO_RTEKIND,
                        FD_RELOPTINFO_CONSIDER_PARALLEL,
                        FD_RELOPTINFO_MAX_ATTR,
                        FD_RELOPTINFO_RELIDS,
                        FD_RELOPTINFO_JOININFO,
                        FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
                    ],
                );
                out = [
                    u64::from(rok == 0)
                        | (if rk == 1 {
                            2
                        } else if rk == 0 {
                            4
                        } else {
                            0
                        })
                        | (u64::from(cp != 0) << 3)
                        | ((ma & 0xFFFF) << 16),
                    rids,
                    ji,
                    ctp,
                ];
            } else if c == 4 {
                out = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_ROWS,
                        FD_RELOPTINFO_PAGES,
                        FD_RELOPTINFO_INDEXLIST,
                        FD_RELOPTINFO_SUBROOT,
                    ],
                );
            } else if c == 5 {
                out = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_RELTARGET,
                        FD_RELOPTINFO_PATHLIST,
                        FD_RELOPTINFO_NOTNULLATTNUMS,
                        FD_RELOPTINFO_TUPLES,
                    ],
                );
            } else if c == 9 {
                let mut ap = SiftApArgs::default();
                if b == 0 {
                    ap.u[0] = 12;
                    ap.u[1] = 32;
                    ap.p[0] = p;
                    ap.p[1] = ctx;
                    ap_op(300, &mut ap)?;
                } else {
                    ap.u[0] = 3;
                    ap.p[0] = p;
                    ap.u[1] = b;
                    ap_op(201, &mut ap)?;
                }
                out[0] = ap.p[0] as usize as u64;
            } else if c == 1 {
                let [ec, ji] = fd_batch(
                    p,
                    [FD_PLANNERINFO_EQ_CLASSES, FD_PLANNERINFO_JOIN_INFO_LIST],
                );
                out = [ec, ji, 0, 0];
            } else if c == 2 {
                let ji = u2p(fd_get(p, FD_PLANNERINFO_JOIN_INFO_LIST));
                let n = list_q(0, ji, 0, ptr::null_mut(), 0);
                let mut non_is = 0u64;
                for idx in 0..n as i64 {
                    let sj = u2p(list_q(1, ji, idx, ptr::null_mut(), 0));
                    let jt = fd_get(sj, FD_SPECIALJOININFO_JOINTYPE);
                    if jt != 0 && jt != 4 {
                        non_is = 1;
                    }
                }
                out = [n, non_is, 0, 0];
            } else if c == 6 {
                out = fd_batch(
                    p,
                    [
                        FD_PLANNERINFO_PARSE,
                        FD_PLANNERINFO_ALL_BASERELS,
                        FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
                        FD_PLANNERINFO_PARENT_ROOT,
                    ],
                );
            } else if c == 7 {
                let mut g1 = SiftApArgs::default();
                g1.u[0] = 8;
                g1.p[0] = p;
                g1.i[0] = 2; // UPPERREL_GROUP_AGG
                let u_ga = ap_q(11, &mut g1);
                g1.i[0] = 6; // UPPERREL_ORDERED
                let u_ord = ap_q(11, &mut g1);
                let [gpk, spk] = fd_batch(
                    p,
                    [FD_PLANNERINFO_GROUP_PATHKEYS, FD_PLANNERINFO_SORT_PATHKEYS],
                );
                out = [u_ga, u_ord, gpk, spk];
            } else {
                let [qsl, glob, sz, lt, rm, arl] = fd_batch(
                    p,
                    [
                        FD_PLANNERINFO_QUAL_SECURITY_LEVEL,
                        FD_PLANNERINFO_GLOB,
                        FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                        FD_PLANNERINFO_LIMIT_TUPLES,
                        FD_PLANNERINFO_ROWMARKS,
                        FD_PLANNERINFO_APPEND_REL_LIST,
                    ],
                );
                let pmok = if glob != 0 {
                    fd_get(u2p(glob), FD_PLANNERGLOBAL_PARALLELMODEOK)
                } else {
                    0
                };
                out = [
                    (qsl & 0xFFFF_FFFF) | (u64::from(pmok != 0) << 32) | ((sz & 0xFFFF_FFFF) << 33),
                    lt,
                    rm,
                    arl,
                ];
            }
        }
        11 => {
            let p = u2p(a);
            if c == 0 {
                let [bk, hc, hv, rids, co] = fd_batch(
                    p,
                    [
                        FD_EQUIVALENCECLASS_EC_BROKEN,
                        FD_EQUIVALENCECLASS_EC_HAS_CONST,
                        FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                        FD_EQUIVALENCECLASS_EC_RELIDS,
                        FD_EQUIVALENCECLASS_EC_COLLATION,
                    ],
                );
                let mut pa = SiftApArgs::default();
                pa.u[0] = 4;
                pa.p[0] = p;
                out = [
                    u64::from(bk != 0) | (u64::from(hc != 0) << 1) | (u64::from(hv != 0) << 2),
                    ap_q(11, &mut pa),
                    rids,
                    co,
                ];
            } else if c == 1 {
                let [opf, ms] = fd_batch(
                    p,
                    [
                        FD_EQUIVALENCECLASS_EC_OPFAMILIES,
                        FD_EQUIVALENCECLASS_EC_MEMBERS,
                    ],
                );
                out = [opf, ms, 0, 0];
            } else {
                let [ex, ic, ich, rids] = fd_batch(
                    p,
                    [
                        FD_EQUIVALENCEMEMBER_EM_EXPR,
                        FD_EQUIVALENCEMEMBER_EM_IS_CONST,
                        FD_EQUIVALENCEMEMBER_EM_IS_CHILD,
                        FD_EQUIVALENCEMEMBER_EM_RELIDS,
                    ],
                );
                out = [ex, u64::from(ic != 0) | (u64::from(ich != 0) << 1), rids, 0];
            }
        }
        12 => scope_struct(a, b, c, &mut out)?,
        _ => {}
    }
    Ok(out)
}

/// Direct C-ABI export `sift_scope_pg_cb` invoked by `sift_scope_run` -> `sift_rs_scope_ops_run`.
///
/// # Safety
/// `out` must point to 4 writable `u64`s; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_pg_cb(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let res = pg_raw_ap(ctx, op, a, b, c)?;
        if !out.is_null() {
            // SAFETY: caller passes a 4-element writable output array.
            unsafe { ptr::copy_nonoverlapping(res.as_ptr(), out, 4) };
        }
        Ok(())
    })
}
