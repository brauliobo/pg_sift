#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;

pub(super) fn scope_expr(a: u64, b: u64, c: i32, out: &mut [u64; 4]) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    let pa = u2p(a);
    let pb = u2p(b);
    match c {
        0 => {
            ap.p[0] = pa;
            ap_op(100, &mut ap)?;
            out[1] = ap.i[0] as u64;
            out[2] = ap.u[1];
            Ok(ap.u[0])
        }
        1 => Ok(ap_host::ast_op(0, pa, pb, ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        2 => Ok(
            ap_host::ast_op(20, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                as u64,
        ),
        3 => {
            if a == 0 {
                Ok(0)
            } else if node_tags(pa, false).1 == 20 {
                Ok(a)
            } else {
                Ok(
                    ap_host::ast_op(23, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                        as usize as u64,
                )
            }
        }
        4 => Ok(
            ap_host::ast_op(24, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                as u64,
        ),
        5 => Ok(ap_host::ast_op(43, pb, pa, ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize as u64),
        6 => Ok(ap_host::ast_op(4, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        7 => Ok(ap_host::ast_op(6, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        8 => Ok(ap_host::ast_op(8, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        9 => Ok(ap_host::ast_op(5, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 1, 0)?.u[0]),
        10 => Ok(ap_host::ast_op(13, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        11 => Ok(ap_host::ast_op(1, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        12 => Ok(ap_host::ast_op(2, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        15 => {
            if a != 0 {
                ap.u[0] = 28;
                ap.p[0] = pa;
                ap.p[1] = pb;
                ap_op(301, &mut ap)?;
                Ok(ap.u[0])
            } else {
                ap.u[0] = 10;
                ap.i[0] = 0;
                ap.p[0] = pb;
                ap_op(300, &mut ap)?;
                Ok(ap.u[0])
            }
        }
        16 | 44 => {
            ap.u[0] = 10;
            ap.i[0] = if c == 16 { 1 } else { 2 };
            ap.p[0] = pa;
            ap_op(300, &mut ap)?;
            Ok(ap.u[0])
        }
        17 | 18 => {
            ap.u[0] = if c == 17 { 23 } else { 24 };
            ap.p[0] = pa;
            ap_op(301, &mut ap)?;
            Ok(ap.u[0])
        }
        19 | 20 | 36 => {
            ap.u[0] = 4;
            ap.u[1] = a;
            ap_op(102, &mut ap)?;
            Ok(if c == 19 {
                ap.u[0]
            } else if c == 20 {
                ap.u[2]
            } else {
                ap.u[1]
            })
        }
        21 | 22 => {
            ap.u[0] = 1;
            ap.u[1] = a;
            ap_op(101, &mut ap)?;
            if c == 21 {
                Ok(if b == 0 {
                    ap.u[1]
                } else if b == 1 {
                    ap.u[5]
                } else {
                    ap.u[2]
                })
            } else {
                Ok(u64::from(ap.u[6] != 0) | (u64::from(ap.u[7] != 0) << 1))
            }
        }
        23 => {
            ap.u[0] = 8;
            ap.u[1] = a;
            ap.u[2] = b;
            ap_op(102, &mut ap)?;
            Ok(ap.u[0])
        }
        24 => {
            ap.u[0] = 7;
            ap.u[1] = a;
            ap_op(101, &mut ap)?;
            Ok(ap.u[0])
        }
        25 => {
            ap.u[0] = 11;
            ap.u[1] = a;
            ap.u[2] = b;
            ap.u[3] = b;
            ap.i[0] = 1; // BTORDER_PROC
            ap_op(102, &mut ap)?;
            Ok(ap.u[0])
        }
        26 => {
            ap.u[0] = 30;
            ap.p[0] = pa;
            ap_op(301, &mut ap)?;
            Ok(ap.u[0])
        }
        27 => {
            ap.u[0] = 10;
            ap.i[0] = 5;
            ap.u[1] = a;
            ap.u[2] = b;
            ap_op(300, &mut ap)?;
            Ok(ap.u[0])
        }
        28 => {
            ap.u[0] = 5;
            ap.u[1] = a;
            ap_op(102, &mut ap)?;
            Ok(ap.u[3] & 0xFF)
        }
        29 => {
            ap.u[0] = 5;
            ap.u[1] = a;
            ap_op(101, &mut ap)?;
            Ok(ap.u[0])
        }
        30 => {
            let ca = ap_host::ast_op(9, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0];
            if ca != 0 {
                Ok(1)
            } else {
                Ok(ap_host::ast_op(11, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0])
            }
        }
        34 => {
            ap_host::ast_op(
                33,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
                0,
            )?;
            Ok(0)
        }
        35 => Ok(ap_host::ast_op(7, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        38 => {
            ap.u[0] = 10;
            ap.i[0] = 12;
            ap.p[0] = pa;
            ap_op(300, &mut ap)?;
            Ok(ap.u[0])
        }
        39 => {
            ap.u[0] = 166;
            ap.u[1] = a;
            ap_op(301, &mut ap)?;
            Ok((ap.u[0] >> 1) & 1)
        }
        42 => {
            ap.u[0] = 10;
            ap.i[0] = 7;
            ap.p[0] = pa;
            ap.p[1] = pb;
            ap_op(300, &mut ap)?;
            Ok(ap.u[0])
        }
        43 => {
            ap.u[0] = 15;
            ap.p[0] = pa;
            ap_op(301, &mut ap)?;
            Ok(ap.u[0])
        }
        47 => {
            ap.u[0] = 10;
            ap.p[0] = pa;
            ap.p[1] = pb;
            ap_op(201, &mut ap)?;
            Ok(ap.u[0])
        }
        48 => {
            ap.u[0] = 5;
            ap.p[0] = pa;
            ap.p[1] = pb;
            ap_op(201, &mut ap)?;
            Ok(ap.u[0])
        }
        49 => {
            ap.u[0] = 6;
            ap.p[0] = pa;
            Ok(ap_q(11, &mut ap))
        }
        51 => Ok(
            ap_host::ast_op(40, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                as u64,
        ),
        52 => Ok(
            ap_host::ast_op(45, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 16, 0)?.p[0] as usize
                as u64,
        ),
        53 => Ok(
            ap_host::ast_op(48, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                as u64,
        ),
        56 => Ok(ap_host::ast_op(16, pa, pb, ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        57 => Ok(ap_host::ast_op(17, pa, pb, ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        58 => Ok(
            ap_host::ast_op(22, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                as u64,
        ),
        59 => {
            ap_host::ast_op(31, pa, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
            Ok(0)
        }
        60 => {
            ap.u[0] = 50;
            ap.u[1] = a;
            ap_op(301, &mut ap)?;
            Ok(ap.u[0])
        }
        61 => {
            ap.u[0] = 12;
            ap.u[1] = 59;
            ap.u[2] = a;
            ap_op(300, &mut ap)?;
            Ok(ap.u[0])
        }
        62 => {
            ap.u[0] = 1;
            ap.u[1] = a;
            ap_op(101, &mut ap)?;
            Ok(ap.i[0] as u64)
        }
        _ => {
            ap.u[0] = 6;
            ap.i[0] = 6;
            ap.p[0] = pa;
            ap.p[1] = pb;
            ap.u[1] = if c == 54 { b } else { a };
            ap.u[2] = c as u64;
            ap_op(304, &mut ap)?;
            Ok(ap.u[0])
        }
    }
}

pub(super) fn scope_node(a: u64, b: u64, c: i32, out: &mut [u64; 4]) {
    let n = u2p(a) as *const c_void;
    match c {
        1 => {
            let [args, on, fnid, oc, ic] = fd_batch(
                n,
                [
                    FD_OPEXPR_ARGS,
                    FD_OPEXPR_OPNO,
                    FD_OPEXPR_OPFUNCID,
                    FD_OPEXPR_OPCOLLID,
                    FD_OPEXPR_INPUTCOLLID,
                ],
            );
            *out = [args, on, fnid, oc | (ic << 32)];
        }
        2 => {
            let [args, fid, rt, fc, ic] = fd_batch(
                n,
                [
                    FD_FUNCEXPR_ARGS,
                    FD_FUNCEXPR_FUNCID,
                    FD_FUNCEXPR_FUNCRESULTTYPE,
                    FD_FUNCEXPR_FUNCCOLLID,
                    FD_FUNCEXPR_INPUTCOLLID,
                ],
            );
            *out = [args, fid, rt, fc | (ic << 32)];
        }
        3 => {
            let [arg, rt, cf, rc] = fd_batch(
                n,
                [
                    FD_COERCEVIAIO_ARG,
                    FD_COERCEVIAIO_RESULTTYPE,
                    FD_COERCEVIAIO_COERCEFORMAT,
                    FD_COERCEVIAIO_RESULTCOLLID,
                ],
            );
            let fmt = match cf {
                0 => 1,
                2 => 2,
                1 => 3,
                _ => 0,
            };
            *out = [arg, rt, fmt, rc];
        }
        4 => {
            let [arg, args, def, ct, cc] = fd_batch(
                n,
                [
                    FD_CASEEXPR_ARG,
                    FD_CASEEXPR_ARGS,
                    FD_CASEEXPR_DEFRESULT,
                    FD_CASEEXPR_CASETYPE,
                    FD_CASEEXPR_CASECOLLID,
                ],
            );
            *out = [arg, args, def, ct | (cc << 32)];
        }
        5 => {
            let [e, res] = fd_batch(n, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]);
            *out = [e, res, 0, 0];
        }
        6 => {
            let [args, bop] = fd_batch(n, [FD_BOOLEXPR_ARGS, FD_BOOLEXPR_BOOLOP]);
            *out = [
                args,
                if bop == 0 {
                    0
                } else if bop == 1 {
                    1
                } else {
                    2
                },
                0,
                0,
            ];
        }
        7 => {
            let [arg, nt, ir] = fd_batch(
                n,
                [
                    FD_NULLTEST_ARG,
                    FD_NULLTEST_NULLTESTTYPE,
                    FD_NULLTEST_ARGISROW,
                ],
            );
            *out = [arg, u64::from(nt != 0), u64::from(ir != 0), 0];
        }
        8 => out[0] = fd_get(n, FD_BOOLEANTEST_ARG),
        9 => out[0] = fd_get(n, FD_COALESCEEXPR_ARGS),
        10 => out[0] = fd_get(n, FD_RELABELTYPE_ARG),
        11 => {
            let [ex, rn, rj, sgr] = fd_batch(
                n,
                [
                    FD_TARGETENTRY_EXPR,
                    FD_TARGETENTRY_RESNO,
                    FD_TARGETENTRY_RESJUNK,
                    FD_TARGETENTRY_RESSORTGROUPREF,
                ],
            );
            *out = [ex, rn, u64::from(rj != 0), sgr];
        }
        12 => {
            let [cl, pc, rr, sl] = fd_batch(
                n,
                [
                    FD_RESTRICTINFO_CLAUSE,
                    FD_RESTRICTINFO_PSEUDOCONSTANT,
                    FD_RESTRICTINFO_REQUIRED_RELIDS,
                    FD_RESTRICTINFO_SECURITY_LEVEL,
                ],
            );
            *out = [cl, u64::from(pc != 0), rr, sl];
        }
        13 => {
            let [fl, ql] = fd_batch(n, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]);
            *out = [fl, ql, 0, 0];
        }
        14 => out[0] = fd_get(n, FD_RANGETBLREF_RTINDEX),
        15 => {
            let [args, on, uo, ic] = fd_batch(
                n,
                [
                    FD_SCALARARRAYOPEXPR_ARGS,
                    FD_SCALARARRAYOPEXPR_OPNO,
                    FD_SCALARARRAYOPEXPR_USEOR,
                    FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                ],
            );
            *out = [args, on, u64::from(uo != 0), ic];
        }
        16 => {
            let [st, ss, te] = fd_batch(
                n,
                [
                    FD_SUBLINK_SUBLINKTYPE,
                    FD_SUBLINK_SUBSELECT,
                    FD_SUBLINK_TESTEXPR,
                ],
            );
            let is_q = u64::from(ss != 0 && node_tags(u2p(ss), false).1 == 1);
            *out = [
                match st {
                    0 => 0,
                    2 => 2,
                    5 => 5,
                    _ => 99,
                },
                ss,
                te,
                is_q,
            ];
        }
        17 => {
            let [args, flt, ty, ic, ds, ord, st] = fd_batch(
                n,
                [
                    FD_AGGREF_ARGS,
                    FD_AGGREF_AGGFILTER,
                    FD_AGGREF_AGGTYPE,
                    FD_AGGREF_INPUTCOLLID,
                    FD_AGGREF_AGGDISTINCT,
                    FD_AGGREF_AGGORDER,
                    FD_AGGREF_AGGSTAR,
                ],
            );
            *out = [
                args,
                flt,
                ty | (ic << 32),
                u64::from(ds != 0) | (u64::from(ord != 0) << 1) | (u64::from(st != 0) << 2),
            ];
        }
        19 => {
            let [jt, al, rti, l, r, q] = fd_batch(
                n,
                [
                    FD_JOINEXPR_JOINTYPE,
                    FD_JOINEXPR_ALIAS,
                    FD_JOINEXPR_RTINDEX,
                    FD_JOINEXPR_LARG,
                    FD_JOINEXPR_RARG,
                    FD_JOINEXPR_QUALS,
                ],
            );
            let jc = match jt {
                0 => 0,
                1 => 1,
                4 => 4,
                5 => 5,
                _ => 99,
            };
            *out = [
                jc | (u64::from(al != 0) << 8) | ((rti & 0xFFFF_FFFF) << 16),
                l,
                r,
                q,
            ];
        }
        20 => {
            let [pk, pid, pty] = fd_batch(
                n,
                [FD_PARAM_PARAMKIND, FD_PARAM_PARAMID, FD_PARAM_PARAMTYPE],
            );
            *out = [if pk <= 2 { pk } else { 99 }, pid, pty, 0];
        }
        21 => {
            let [jt, mr, sr, oj] = fd_batch(
                n,
                [
                    FD_SPECIALJOININFO_JOINTYPE,
                    FD_SPECIALJOININFO_MIN_RIGHTHAND,
                    FD_SPECIALJOININFO_SYN_RIGHTHAND,
                    FD_SPECIALJOININFO_OJRELID,
                ],
            );
            *out = [
                match jt {
                    0 => 0,
                    4 => 4,
                    1 => 1,
                    _ => 99,
                },
                mr,
                sr,
                oj,
            ];
        }
        22 => {
            let [so, nf, rf] = fd_batch(
                n,
                [
                    FD_SORTGROUPCLAUSE_SORTOP,
                    FD_SORTGROUPCLAUSE_NULLS_FIRST,
                    FD_SORTGROUPCLAUSE_TLESORTGROUPREF,
                ],
            );
            *out = [so, u64::from(nf != 0), rf, 0];
        }
        23 => {
            let [sop, all, l, r] = fd_batch(
                n,
                [
                    FD_SETOPERATIONSTMT_OP,
                    FD_SETOPERATIONSTMT_ALL,
                    FD_SETOPERATIONSTMT_LARG,
                    FD_SETOPERATIONSTMT_RARG,
                ],
            );
            *out = [u64::from(sop == 1) | (u64::from(all != 0) << 1), l, r, 0];
        }
        24 => {
            let [fe, cn, ct] = fd_batch(
                n,
                [
                    FD_RANGETBLFUNCTION_FUNCEXPR,
                    FD_RANGETBLFUNCTION_FUNCCOLNAMES,
                    FD_RANGETBLFUNCTION_FUNCCOLTYPES,
                ],
            );
            *out = [fe, cn, ct, 0];
        }
        25 => {
            let [nm, rc, q] = fd_batch(
                n,
                [
                    FD_COMMONTABLEEXPR_CTENAME,
                    FD_COMMONTABLEEXPR_CTERECURSIVE,
                    FD_COMMONTABLEEXPR_CTEQUERY,
                ],
            );
            *out = [nm, u64::from(rc != 0), q, 0];
        }
        26 => {
            let [pr, cr] = fd_batch(
                n,
                [FD_APPENDRELINFO_PARENT_RELID, FD_APPENDRELINFO_CHILD_RELID],
            );
            *out = [pr, cr, 0, 0];
        }
        27 => {
            let [ec, opf, nf] = fd_batch(
                n,
                [
                    FD_PATHKEY_PK_ECLASS,
                    FD_PATHKEY_PK_OPFAMILY,
                    FD_PATHKEY_PK_NULLS_FIRST,
                ],
            );
            let mut da = SiftApArgs::default();
            da.u[0] = 6;
            da.p[0] = n.cast_mut();
            let desc = ap_q(11, &mut da);
            *out = [ec, opf, u64::from(nf != 0) | (u64::from(desc != 0) << 1), 0];
        }
        28 => {
            let [lr, rr] = fd_batch(
                n,
                [FD_RESTRICTINFO_LEFT_RELIDS, FD_RESTRICTINFO_RIGHT_RELIDS],
            );
            *out = [lr, rr, 0, 0];
        }
        29 => fd_set(u2p(a), FD_TARGETENTRY_RESNO, b),
        30 => {
            let mut va = SiftApArgs::default();
            va.u[0] = 3;
            va.p[0] = n.cast_mut();
            va.i[0] = b as i64;
            out[0] = ap_q(11, &mut va);
        }
        31 => {
            out[0] = match b {
                0 => fd_get(n, FD_SUBPLAN_PARAMIDS),
                1 => fd_get(n, FD_ALTERNATIVESUBPLAN_SUBPLANS),
                2 => fd_get(n, FD_PLACEHOLDERVAR_PHRELS),
                3 => fd_get(n, FD_CASETESTEXPR_COLLATION),
                4 => {
                    let [mc, ic] =
                        fd_batch(n, [FD_MINMAXEXPR_MINMAXCOLLID, FD_MINMAXEXPR_INPUTCOLLID]);
                    mc | (ic << 32)
                }
                _ => fd_get(n, FD_ROWCOMPAREEXPR_INPUTCOLLIDS),
            };
        }
        _ => out[0] = fd_get(n, FD_ARRAYEXPR_ELEMENTS),
    }
}

pub(super) fn scope_struct(a: u64, b: u64, c: i32, out: &mut [u64; 4]) -> Result<(), SiftError> {
    let n = u2p(a) as *const c_void;
    match c {
        0 => {
            let [oid, am, uq, im, hy, nkc, nc, pg] = fd_batch(
                n,
                [
                    FD_INDEXOPTINFO_INDEXOID,
                    FD_INDEXOPTINFO_RELAM,
                    FD_INDEXOPTINFO_UNIQUE,
                    FD_INDEXOPTINFO_IMMEDIATE,
                    FD_INDEXOPTINFO_HYPOTHETICAL,
                    FD_INDEXOPTINFO_NKEYCOLUMNS,
                    FD_INDEXOPTINFO_NCOLUMNS,
                    FD_INDEXOPTINFO_PAGES,
                ],
            );
            let pd = fd_get(n, FD_INDEXOPTINFO_INDPRED);
            *out = [
                oid,
                am,
                u64::from(uq != 0)
                    | (u64::from(im != 0) << 1)
                    | (u64::from(hy != 0) << 2)
                    | ((nkc & 0xFFFF) << 8)
                    | ((nc & 0xFFFF) << 24)
                    | (pg << 40),
                pd,
            ];
        }
        1 => {
            let [ik, opf, col] = fd_batch(
                n,
                [
                    FD_INDEXOPTINFO_INDEXKEYS,
                    FD_INDEXOPTINFO_OPFAMILY,
                    FD_INDEXOPTINFO_INDEXCOLLATIONS,
                ],
            );
            out[0] = ap_host::arr_rw(u2p(ik), 4, b, false, 1);
            out[1] = ap_host::arr_rw(u2p(opf), 4, b, false, 0);
            out[2] = ap_host::arr_rw(u2p(col), 4, b, false, 0);
        }
        2 => {
            let [sc, tc, rw, ps, pi] = fd_batch(
                n,
                [
                    FD_PATH_STARTUP_COST,
                    FD_PATH_TOTAL_COST,
                    FD_PATH_ROWS,
                    FD_PATH_PARALLEL_SAFE,
                    FD_PATH_PARAM_INFO,
                ],
            );
            let (_, _, _, pt, _) = node_tags(n, false);
            let is_scope = pt == 10
                && fd_get(n, FD_CUSTOMPATH_METHODS)
                    == (&raw const crate::agg_plan_ffi::scope_pg_leaf::sift_agg_scope_path_methods
                        as usize as u64);
            *out = [
                sc,
                tc,
                rw,
                u64::from(ps != 0)
                    | (u64::from(pi == 0) << 1)
                    | (u64::from(is_scope) << 2)
                    | (u64::from(pt == 11) << 3),
            ];
        }
        3 => {
            let [ptg, pk, par] =
                fd_batch(n, [FD_PATH_PATHTARGET, FD_PATH_PATHKEYS, FD_PATH_PARENT]);
            let cp = if node_tags(n, false).3 == 10 {
                fd_get(n, FD_CUSTOMPATH_CUSTOM_PRIVATE)
            } else {
                0
            };
            *out = [ptg, pk, par, cp];
        }
        4 => {
            *out = fd_batch(
                n,
                [
                    FD_CUSTOMPATH_CUSTOM_PATHS,
                    FD_CUSTOMPATH_CUSTOM_PRIVATE,
                    FD_CUSTOMPATH_FLAGS,
                    FD_CUSTOMPATH_METHODS,
                ],
            )
        }
        5 => {
            let [lt, rt, tl] =
                fd_batch(n, [FD_PLAN_LEFTTREE, FD_PLAN_RIGHTTREE, FD_PLAN_TARGETLIST]);
            let (_, _, pt, _, _) = node_tags(n, false);
            let o2 = match pt {
                20 => fd_get(n, FD_CUSTOMSCAN_CUSTOM_PLANS),
                21 => fd_get(n, FD_APPEND_APPENDPLANS),
                22 => fd_get(n, FD_MERGEAPPEND_MERGEPLANS),
                23 => fd_get(n, FD_BITMAPAND_BITMAPPLANS),
                24 => fd_get(n, FD_BITMAPOR_BITMAPPLANS),
                _ => 0,
            };
            let o3 = if pt == 7 {
                fd_get(n, FD_SUBQUERYSCAN_SUBPLAN)
            } else {
                tl
            };
            *out = [lt, rt, o2, o3];
        }
        6 => {
            let [ip, ql] = fd_batch(n, [FD_PLAN_INITPLAN, FD_PLAN_QUAL]);
            let (_, _, pt, _, _) = node_tags(n, false);
            let o2 = if matches!(pt, 1..=3) {
                fd_get(n, FD_JOIN_JOINQUAL)
            } else {
                0
            };
            let o3 = if pt == 20 {
                fd_get(n, FD_CUSTOMSCAN_CUSTOM_PRIVATE)
            } else {
                0
            };
            *out = [ip, ql, o2, o3];
        }
        7 => {
            let [cp, ce, cr, m] = fd_batch(
                n,
                [
                    FD_CUSTOMSCAN_CUSTOM_PLANS,
                    FD_CUSTOMSCAN_CUSTOM_EXPRS,
                    FD_CUSTOMSCAN_CUSTOM_RELIDS,
                    FD_CUSTOMSCAN_METHODS,
                ],
            );
            let mut ga = SiftApArgs::default();
            ga.u[0] = 5;
            ap_q(10, &mut ga);
            let mut ha = SiftApArgs::default();
            ha.u[0] = 7;
            ha.p[0] = n.cast_mut();
            let fl = ap_q(11, &mut ha);
            let is_push = m == (ga.p[3] as usize as u64);
            *out = [
                cp,
                ce,
                cr,
                u64::from(is_push)
                    | (((fl >> 2) & 1) << 1)
                    | (((fl >> 3) & 1) << 2)
                    | (((fl >> 1) & 1) << 3),
            ];
        }
        8 => {
            let [pt, sp, rt] = fd_batch(
                n,
                [
                    FD_PLANNEDSTMT_PLANTREE,
                    FD_PLANNEDSTMT_SUBPLANS,
                    FD_PLANNEDSTMT_RTABLE,
                ],
            );
            *out = [pt, sp, rt, 0];
        }
        9 => {
            out[0] = match b {
                0 => {
                    let pt = node_tags(n, false).2;
                    if matches!(pt, 7 | 17..=20 | 25..=27 | 31) {
                        fd_get(n, FD_SCAN_SCANRELID)
                    } else {
                        0
                    }
                }
                1 => fd_get(n, FD_PATHTARGET_EXPRS),
                2 => fd_get(n, FD_GROUPPATHEXTRADATA_HAVINGQUAL),
                3 => fd_get(n, FD_JOINPATHEXTRADATA_SJINFO),
                _ => fd_get(n, FD_JOINPATHEXTRADATA_RESTRICTLIST),
            };
        }
        10 => {
            let [rt, ops, rid, tbl, np, root] = fd_batch(
                n,
                [
                    FD_AGGPLAN_SPEC_ROUTE,
                    FD_AGGPLAN_OPS,
                    FD_AGGPLAN_RELID,
                    FD_AGGPLAN_IS_TABLE,
                    FD_AGGPLAN_SPEC_NPARTS,
                    FD_AGGPLAN_ROOT,
                ],
            );
            *out = [
                rt,
                ops,
                rid | (u64::from(tbl != 0) << 32) | ((np & 0xFFFF_FFFF) << 33),
                root,
            ];
        }
        11 => {
            *out = fd_batch(
                n,
                [
                    FD_AGGPLAN_REL,
                    FD_AGGPLAN_INDEX,
                    FD_AGGPLAN_OUT,
                    FD_AGGPLAN_ELEM_REL,
                ],
            )
        }
        12 => {
            *out = fd_batch(
                n,
                [
                    FD_AGGPLAN_SPEC_EXT,
                    FD_AGGPLAN_DIM_RELS,
                    FD_AGGPLAN_SPEC_KEY_SHARE,
                    FD_AGGPLAN_SPEC_KEY_RUNS,
                ],
            )
        }
        _ => {
            let mut ap = SiftApArgs::default();
            let args = [u64::from(c != 13), b, 0, 0, 0, 0, 0, 0, 0];
            *out = cat_ops::xdim_op(p2u(n), 7, &args)?;
        }
    }
    Ok(())
}
