//! `node_set` backend for `agg::plan::host::rewrite`.
#![cfg(feature = "host-pg")]
use super::u2p;
use crate::agg::plan::host::client::{SiftApArgs, ap_q, fd_get, fd_set, fd_set_batch};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::host::rewrite::throwing as ops;
use core::ptr;

pub(crate) fn node_set(op: u32, a: u64, b: u64, c: u64, d: u64) {
    let p = u2p(a);
    match op {
        1 => match b {
            0 => {
                let jt = u2p(fd_get(p, FD_QUERY_JOINTREE));
                fd_set(jt, FD_FROMEXPR_QUALS, c);
            }
            1 => fd_set(p, FD_QUERY_HAVINGQUAL, c),
            2 => fd_set(p, FD_QUERY_TARGETLIST, c),
            3 => fd_set(p, FD_QUERY_SETOPERATIONS, c),
            4 => fd_set(p, FD_QUERY_RTABLE, c),
            5 => match c {
                1 => fd_set(p, FD_QUERY_HASAGGS, u64::from(d != 0)),
                2 => fd_set(p, FD_QUERY_HASSUBLINKS, u64::from(d != 0)),
                3 => fd_set(p, FD_QUERY_HASGROUPRTE, u64::from(d != 0)),
                4 => fd_set(p, FD_QUERY_CANSETTAG, u64::from(d != 0)),
                5 => fd_set(p, FD_QUERY_COMMANDTYPE, d),
                _ => {}
            },
            6 => {
                let jt = u2p(fd_get(p, FD_QUERY_JOINTREE));
                fd_set(jt, FD_FROMEXPR_FROMLIST, c);
            }
            7 => fd_set(p, FD_QUERY_GROUPCLAUSE, c),
            8 => fd_set(p, FD_QUERY_DISTINCTCLAUSE, c),
            9 => fd_set(p, FD_QUERY_CTELIST, c),
            10 => fd_set(p, FD_QUERY_JOINTREE, c),
            11 => fd_set(p, FD_QUERY_RTEPERMINFOS, c),
            12 => fd_set_batch(
                p,
                [
                    (FD_QUERY_QUERYID, c),
                    (FD_QUERY_STMT_LOCATION, d & 0xFFFF_FFFF),
                    (FD_QUERY_STMT_LEN, d >> 32),
                ],
            ),
            13 => fd_set(p, FD_QUERY_QUERYSOURCE, c),
            _ => {
                let mut ga = SiftApArgs::default();
                ga.u[0] = 3;
                ap_q(10, &mut ga);
                let qsz = ((ga.u[5] >> 32) & 0xFFFF) as usize;
                // SAFETY: caller passes two valid `Query *` pointers.
                unsafe { ptr::copy_nonoverlapping(u2p(c).cast::<u8>(), p.cast::<u8>(), qsz) };
            }
        },
        15 => match b {
            0 => {
                let rk = match c {
                    1 => 0,
                    2 => 1,
                    3 => 2,
                    4 => 3,
                    5 => 5,
                    6 => 6,
                    _ => 8,
                };
                fd_set(p, FD_RANGETBLENTRY_RTEKIND, rk);
            }
            1 => fd_set(p, FD_RANGETBLENTRY_SUBQUERY, c),
            2 => fd_set(p, FD_RANGETBLENTRY_GROUPEXPRS, c),
            3 => fd_set(p, FD_RANGETBLENTRY_CTENAME, c),
            4 => fd_set_batch(
                p,
                [
                    (FD_RANGETBLENTRY_CTELEVELSUP, c),
                    (FD_RANGETBLENTRY_SELF_REFERENCE, u64::from(d != 0)),
                ],
            ),
            5 => fd_set_batch(
                p,
                [
                    (FD_RANGETBLENTRY_LATERAL, u64::from(c != 0)),
                    (FD_RANGETBLENTRY_INFROMCL, u64::from(d != 0)),
                ],
            ),
            6 => fd_set(
                p,
                FD_RANGETBLENTRY_JOINTYPE,
                match c {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    _ => 3,
                },
            ),
            7 => fd_set(p, FD_RANGETBLENTRY_ALIAS, c),
            8 => fd_set(p, FD_RANGETBLENTRY_EREF, c),
            9 => {
                let al = u2p(fd_get(
                    p,
                    if d == 0 {
                        FD_RANGETBLENTRY_EREF
                    } else {
                        FD_RANGETBLENTRY_ALIAS
                    },
                ));
                if !al.is_null() {
                    fd_set(al, FD_ALIAS_COLNAMES, c);
                }
            }
            10 => fd_set_batch(
                p,
                [
                    (FD_RANGETBLENTRY_COLTYPES, c),
                    (FD_RANGETBLENTRY_COLTYPMODS, d),
                ],
            ),
            11 => fd_set_batch(
                p,
                [
                    (FD_RANGETBLENTRY_COLCOLLATIONS, c),
                    (FD_RANGETBLENTRY_VALUES_LISTS, d),
                ],
            ),
            12 => {
                fd_set(p, FD_RANGETBLENTRY_JOINALIASVARS, c);
                if d != u64::MAX {
                    fd_set(p, FD_RANGETBLENTRY_JOINRIGHTCOLS, d);
                }
            }
            13 => fd_set_batch(
                p,
                [
                    (FD_RANGETBLENTRY_JOINLEFTCOLS, c),
                    (FD_RANGETBLENTRY_JOIN_USING_ALIAS, d),
                ],
            ),
            _ => fd_set_batch(
                p,
                [
                    (FD_RANGETBLENTRY_FUNCTIONS, c),
                    (FD_RANGETBLENTRY_PERMINFOINDEX, d),
                ],
            ),
        },
        16 => match b {
            0 => fd_set(
                p,
                FD_SUBLINK_SUBLINKTYPE,
                match c {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 4,
                    _ => 5,
                },
            ),
            1 => fd_set_batch(p, [(FD_SUBLINK_SUBSELECT, c), (FD_SUBLINK_TESTEXPR, d)]),
            2 => fd_set(p, FD_SUBLINK_LOCATION, c),
            _ => fd_set(p, FD_SUBLINK_OPERNAME, c),
        },
        17 => match b {
            0 => fd_set(p, FD_COMMONTABLEEXPR_CTEQUERY, c),
            1 => fd_set(p, FD_COMMONTABLEEXPR_CTEREFCOUNT, c),
            2 => fd_set_batch(
                p,
                [
                    (FD_COMMONTABLEEXPR_CTENAME, c),
                    (FD_COMMONTABLEEXPR_LOCATION, d),
                ],
            ),
            _ => fd_set(
                p,
                FD_COMMONTABLEEXPR_CTEMATERIALIZED,
                if c == 1 {
                    1
                } else if c == 2 {
                    2
                } else {
                    0
                },
            ),
        },
        18 => match b {
            0 => fd_set(p, FD_AGGREF_AGGFILTER, c),
            1 => fd_set(p, FD_AGGREF_ARGS, c),
            2 => fd_set_batch(p, [(FD_AGGREF_AGGNO, c), (FD_AGGREF_AGGTRANSNO, d)]),
            3 => fd_set_batch(p, [(FD_AGGREF_AGGFNOID, c), (FD_AGGREF_AGGTYPE, d)]),
            4 => fd_set_batch(p, [(FD_AGGREF_AGGARGTYPES, c), (FD_AGGREF_AGGDISTINCT, d)]),
            5 => fd_set_batch(p, [(FD_AGGREF_AGGCOLLID, c), (FD_AGGREF_INPUTCOLLID, d)]),
            6 => {
                if c != u64::MAX {
                    fd_set(p, FD_AGGREF_AGGTRANSTYPE, c);
                }
                fd_set(p, FD_AGGREF_AGGSTAR, u64::from(d != 0));
            }
            7 => fd_set_batch(
                p,
                [
                    (FD_AGGREF_AGGKIND, u64::from(b'n')),
                    (FD_AGGREF_AGGSPLIT, 0),
                    (FD_AGGREF_AGGLEVELSUP, c),
                    (FD_AGGREF_LOCATION, d),
                ],
            ),
            _ => fd_set(p, FD_AGGREF_AGGDIRECTARGS, c),
        },
        19 => match b {
            0 => fd_set(p, FD_VAR_VARNULLINGRELS, c),
            1 => fd_set_batch(p, [(FD_VAR_VARNO, c), (FD_VAR_VARATTNO, d)]),
            2 => fd_set_batch(p, [(FD_VAR_VARNOSYN, c), (FD_VAR_VARATTNOSYN, d)]),
            3 => fd_set_batch(p, [(FD_VAR_VARLEVELSUP, c), (FD_VAR_LOCATION, d)]),
            _ => fd_set_batch(
                p,
                [
                    (FD_VAR_VARTYPE, c),
                    (FD_VAR_VARTYPMOD, d & 0xFFFF_FFFF),
                    (FD_VAR_VARCOLLID, d >> 32),
                ],
            ),
        },
        20 => {
            fd_set(p, FD_PLACEHOLDERVAR_PHNULLINGRELS, b);
            if c != 0 {
                fd_set(p, FD_PLACEHOLDERVAR_PHEXPR, c);
            }
        }
        21 => match b {
            0 => fd_set(p, FD_FROMEXPR_QUALS, c),
            1 => fd_set(p, FD_FROMEXPR_FROMLIST, c),
            2 => fd_set(p, FD_JOINEXPR_QUALS, c),
            3 => fd_set_batch(p, [(FD_JOINEXPR_LARG, c), (FD_JOINEXPR_RARG, d)]),
            4 => fd_set_batch(
                p,
                [
                    (
                        FD_JOINEXPR_JOINTYPE,
                        match c {
                            0 => 0,
                            1 => 1,
                            2 => 2,
                            _ => 3,
                        },
                    ),
                    (FD_JOINEXPR_RTINDEX, d),
                ],
            ),
            _ => fd_set(p, FD_RANGETBLREF_RTINDEX, c),
        },
        22 => match b {
            0 => fd_set(p, FD_TARGETENTRY_EXPR, c),
            1 => fd_set_batch(
                p,
                [
                    (FD_TARGETENTRY_RESNO, c),
                    (FD_TARGETENTRY_RESSORTGROUPREF, d),
                ],
            ),
            2 => fd_set(p, FD_BOOLEANTEST_ARG, c),
            3 => fd_set_batch(p, [(FD_CASEEXPR_ARG, c), (FD_CASEEXPR_DEFRESULT, d)]),
            4 => fd_set_batch(p, [(FD_CASEWHEN_EXPR, c), (FD_CASEWHEN_RESULT, d)]),
            5 => {
                fd_set(p, FD_OPEXPR_ARGS, c);
                if d != 0 {
                    fd_set(p, FD_OPEXPR_OPNO, d);
                }
            }
            6 => fd_set(p, FD_OPEXPR_OPFUNCID, c),
            7 => {
                // NodeSetTag(p, T_DistinctExpr): create dummy DistinctExpr or copy tag via node_tags?
                // Wait: set tag via ap_op(6, make_or_copy)? Better: read T_DistinctExpr once!
                let mut ma = SiftApArgs::default();
                ma.u[0] = 0;
                ma.u[1] = 0;
                // DistinctExpr is NodeTag written at offset 0 of OpExpr (u32): handled in ops::set_distinct_tag
                ops::set_distinct_tag(p);
            }
            8 => fd_set(p, FD_NULLTEST_ARG, c),
            9 => fd_set(p, FD_SCALARARRAYOPEXPR_ARGS, c),
            10 => fd_set_batch(
                p,
                [
                    (FD_SETOPERATIONSTMT_COLTYPES, c),
                    (FD_SETOPERATIONSTMT_COLTYPMODS, d),
                ],
            ),
            11 => fd_set(p, FD_SETOPERATIONSTMT_COLCOLLATIONS, c),
            12 => fd_set(p, FD_RANGETBLFUNCTION_FUNCEXPR, c),
            13 => fd_set_batch(
                p,
                [
                    (FD_SORTGROUPCLAUSE_TLESORTGROUPREF, c),
                    (FD_SORTGROUPCLAUSE_EQOP, d & 0xFFFF_FFFF),
                    (FD_SORTGROUPCLAUSE_SORTOP, d >> 32),
                ],
            ),
            14 => fd_set(p, FD_SORTGROUPCLAUSE_HASHABLE, u64::from(c != 0)),
            15 => fd_set(p, FD_COALESCEEXPR_ARGS, c),
            16 => fd_set(p, FD_BOOLEXPR_ARGS, c),
            17 => fd_set_batch(
                p,
                [(FD_ROWCOMPAREEXPR_LARGS, c), (FD_ROWCOMPAREEXPR_RARGS, d)],
            ),
            18 => fd_set_batch(
                p,
                [(FD_JSONEXPR_FORMATTED_EXPR, c), (FD_JSONEXPR_PATH_SPEC, d)],
            ),
            19 => {
                fd_set(p, FD_JSONEXPR_PASSING_VALUES, c);
                if d != 0 {
                    fd_set(p, FD_JSONEXPR_ON_EMPTY, d);
                }
            }
            20 => fd_set(p, FD_JSONEXPR_ON_ERROR, c),
            21 => fd_set(p, FD_JSONBEHAVIOR_EXPR, c),
            22 => fd_set_batch(
                p,
                [
                    (FD_CASEEXPR_CASETYPE, c),
                    (FD_CASEEXPR_CASECOLLID, d & 0xFFFF_FFFF),
                    (FD_CASEEXPR_LOCATION, d >> 32),
                ],
            ),
            23 => fd_set(p, FD_CASEEXPR_ARGS, c),
            24 => fd_set(p, FD_CASEWHEN_LOCATION, c),
            25 => fd_set_batch(
                p,
                [
                    (FD_NULLTEST_NULLTESTTYPE, u64::from(c != 0)),
                    (FD_NULLTEST_LOCATION, d),
                ],
            ),
            26 => fd_set_batch(
                p,
                [
                    (FD_BOOLEANTEST_BOOLTESTTYPE, c),
                    (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
                ],
            ),
            27 => fd_set_batch(
                p,
                [
                    (FD_COALESCEEXPR_COALESCETYPE, c),
                    (FD_COALESCEEXPR_COALESCECOLLID, d),
                    (FD_COALESCEEXPR_LOCATION, (-1i64) as u64),
                ],
            ),
            28 => fd_set_batch(
                p,
                [
                    (FD_PARAM_PARAMKIND, 2),
                    (FD_PARAM_PARAMID, c),
                    (FD_PARAM_PARAMTYPE, d & 0xFFFF_FFFF),
                    (FD_PARAM_PARAMTYPMOD, d >> 32),
                ],
            ),
            29 => fd_set(p, FD_PARAM_PARAMCOLLID, c),
            _ => {
                fd_set_batch(
                    p,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, c),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, d & 0xFFFF_FFFF),
                        (FD_SCALARARRAYOPEXPR_INPUTCOLLID, d >> 32),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    ],
                );
                fd_set(p, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
            }
        },
        23 => match b {
            0 => fd_set(p, FD_RELOPTINFO_RELTARGET, c),
            1 => {
                fd_set(p, FD_RELOPTINFO_PATHLIST, c);
                if d != 0 {
                    fd_set_batch(
                        p,
                        [
                            (FD_RELOPTINFO_CHEAPEST_STARTUP_PATH, 0),
                            (FD_RELOPTINFO_CHEAPEST_TOTAL_PATH, 0),
                        ],
                    );
                }
            }
            2 => fd_set_batch(
                p,
                [(FD_INDEXOPTINFO_INDPRED, c), (FD_INDEXOPTINFO_INDEXPRS, d)],
            ),
            3 => fd_set(p, FD_INDEXOPTINFO_INDEXKEYS, c),
            4 => {
                fd_set(p, FD_PATH_PARENT, c);
                if d != 0 {
                    fd_set(p, FD_PATH_PATHTARGET, d);
                }
            }
            5 => {
                fd_set(p, FD_PATH_PATHKEYS, c);
                if d != 0 {
                    fd_set(p, FD_PATH_ROWS, d);
                }
            }
            6 => fd_set_batch(p, [(FD_PATH_STARTUP_COST, c), (FD_PATH_TOTAL_COST, d)]),
            7 => fd_set_batch(
                p,
                [
                    (FD_PATH_PARALLEL_AWARE, u64::from((c & 1) != 0)),
                    (FD_PATH_PARALLEL_SAFE, u64::from((c & 2) != 0)),
                    (FD_PATH_PARALLEL_WORKERS, d),
                ],
            ),
            8 => fd_set(p, FD_CUSTOMPATH_CUSTOM_PRIVATE, c),
            9 => fd_set(p, FD_WINDOWAGGPATH_SUBPATH, c),
            10 => {
                let glob = u2p(fd_get(p, FD_PLANNERINFO_GLOB));
                fd_set(glob, FD_PLANNERGLOBAL_RELATIONOIDS, c);
            }
            11 => fd_set(p, FD_PATHTARGET_EXPRS, c),
            12 => fd_set_batch(p, [(FD_PLAN_TARGETLIST, c), (FD_PLAN_QUAL, d)]),
            13 => fd_set_batch(
                p,
                [
                    (FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, c),
                    (FD_CUSTOMSCAN_CUSTOM_PRIVATE, d),
                ],
            ),
            14 => fd_set_batch(
                p,
                [(FD_CUSTOMSCAN_CUSTOM_PLANS, c), (FD_CUSTOMSCAN_METHODS, d)],
            ),
            15 => fd_set_batch(
                p,
                [
                    (FD_SCAN_SCANRELID, 0),
                    (FD_CUSTOMSCAN_FLAGS, c),
                    (FD_PLAN_PARALLEL_SAFE, u64::from(d != 0)),
                ],
            ),
            16 => fd_set(p, FD_CUSTOMSCAN_CUSTOM_EXPRS, c),
            _ => {
                ops::set_custom_path_init(p, c, d);
            }
        },
        24 => {
            if b == 0 {
                fd_set(p, FD_SIFTAGGRELSOURCE_PART_ATT, c);
            } else {
                fd_set(p, FD_SIFTAGGRELSOURCE_IX, c);
            }
        }
        _ => {}
    }
    if op == 22 && b == 28 {
        fd_set(p, FD_PARAM_LOCATION, (-1i64) as u64);
    }
}
