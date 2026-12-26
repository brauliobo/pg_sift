#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::abi::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::plan::host::inlines::{guc_args, host_op, read_fields, unary_ast};

pub fn scope_expr(a: u64, b: u64, c: i32, out: &mut [u64; 4]) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    let pa = u2p(a);
    let pb = u2p(b);
    match c {
        0 => {
            host_op!(ap, 100, p = [pa])?;
            out[1] = ap.i[0] as u64;
            out[2] = ap.u[1];
            Ok(ap.u[0])
        }
        1 => Ok(ap_host::ast_op(0, pa, pb, ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        2 => Ok(unary_ast(20, pa, 0)?.p[0] as usize as u64),
        3 => {
            if a == 0 {
                Ok(0)
            } else if node_tags(pa, false).1 == 20 {
                Ok(a)
            } else {
                Ok(unary_ast(23, pa, 0)?.p[0] as usize as u64)
            }
        }
        4 => Ok(unary_ast(24, pa, 0)?.p[0] as usize as u64),
        5 => Ok(ap_host::ast_op(43, pb, pa, ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize as u64),
        6 => Ok(unary_ast(4, pa, 0)?.u[0]),
        7 => Ok(unary_ast(6, pa, 0)?.u[0]),
        8 => Ok(unary_ast(8, pa, 0)?.u[0]),
        9 => Ok(unary_ast(5, pa, 1)?.u[0]),
        10 => Ok(unary_ast(13, pa, 0)?.u[0]),
        11 => Ok(unary_ast(1, pa, 0)?.u[0]),
        12 => Ok(unary_ast(2, pa, 0)?.u[0]),
        15 => {
            if a != 0 {
                host_op!(ap, 301, u = [28], p = [pa, pb])?;
                Ok(ap.u[0])
            } else {
                host_op!(ap, 300, u = [10], i = [0], p = [pb])?;
                Ok(ap.u[0])
            }
        }
        16 | 44 => {
            host_op!(
                ap,
                300,
                u = [10],
                i = [if c == 16 { 1 } else { 2 }],
                p = [pa]
            )?;
            Ok(ap.u[0])
        }
        17 | 18 => {
            host_op!(ap, 301, u = [if c == 17 { 23 } else { 24 }], p = [pa])?;
            Ok(ap.u[0])
        }
        19 | 20 | 36 => {
            host_op!(ap, 102, u = [4, a])?;
            Ok(if c == 19 {
                ap.u[0]
            } else if c == 20 {
                ap.u[2]
            } else {
                ap.u[1]
            })
        }
        21 | 22 => {
            host_op!(ap, 101, u = [1, a])?;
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
            host_op!(ap, 102, u = [8, a, b])?;
            Ok(ap.u[0])
        }
        24 => {
            host_op!(ap, 101, u = [7, a])?;
            Ok(ap.u[0])
        }
        25 => {
            host_op!(ap, 102, u = [11, a, b, b], i = [1])?;
            Ok(ap.u[0])
        }
        26 => {
            host_op!(ap, 301, u = [30], p = [pa])?;
            Ok(ap.u[0])
        }
        27 => {
            host_op!(ap, 300, u = [10, a, b], i = [5])?;
            Ok(ap.u[0])
        }
        28 => {
            host_op!(ap, 102, u = [5, a])?;
            Ok(ap.u[3] & 0xFF)
        }
        29 => {
            host_op!(ap, 101, u = [5, a])?;
            Ok(ap.u[0])
        }
        30 => {
            let ca = unary_ast(9, pa, 0)?.u[0];
            if ca != 0 {
                Ok(1)
            } else {
                Ok(unary_ast(11, pa, 0)?.u[0])
            }
        }
        34 => {
            unary_ast(33, ptr::null_mut(), 0)?;
            Ok(0)
        }
        35 => Ok(unary_ast(7, pa, 0)?.u[0]),
        38 => {
            host_op!(ap, 300, u = [10], i = [12], p = [pa])?;
            Ok(ap.u[0])
        }
        39 => {
            host_op!(ap, 301, u = [166, a])?;
            Ok((ap.u[0] >> 1) & 1)
        }
        42 => {
            host_op!(ap, 300, u = [10], i = [7], p = [pa, pb])?;
            Ok(ap.u[0])
        }
        43 => {
            host_op!(ap, 301, u = [15], p = [pa])?;
            Ok(ap.u[0])
        }
        47 => {
            host_op!(ap, 201, u = [10], p = [pa, pb])?;
            Ok(ap.u[0])
        }
        48 => {
            host_op!(ap, 201, u = [5], p = [pa, pb])?;
            Ok(ap.u[0])
        }
        49 => {
            ap.u[0] = 6;
            ap.p[0] = pa;
            Ok(ap_q(11, &mut ap))
        }
        51 => Ok(unary_ast(40, pa, 0)?.p[0] as usize as u64),
        52 => Ok(ap_host::pull_vars(pa, PVC_RECURSE_PLACEHOLDERS)? as usize as u64),
        53 => Ok(unary_ast(48, pa, 0)?.p[0] as usize as u64),
        56 => Ok(ap_host::ast_op(16, pa, pb, ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        57 => Ok(ap_host::ast_op(17, pa, pb, ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        58 => Ok(unary_ast(22, pa, 0)?.p[0] as usize as u64),
        59 => {
            unary_ast(31, pa, 0)?;
            Ok(0)
        }
        60 => {
            host_op!(ap, 301, u = [50, a])?;
            Ok(ap.u[0])
        }
        61 => {
            host_op!(ap, 300, u = [12, 59, a])?;
            Ok(ap.u[0])
        }
        62 => {
            host_op!(ap, 101, u = [1, a])?;
            Ok(ap.i[0] as u64)
        }
        _ => {
            host_op!(
                ap,
                304,
                u = [6, if c == 54 { b } else { a }, c as u64],
                i = [6],
                p = [pa, pb]
            )?;
            Ok(ap.u[0])
        }
    }
}

pub fn scope_node(a: u64, b: u64, c: i32, out: &mut [u64; 4]) {
    let n = u2p(a) as *const c_void;
    match c {
        1 | 2 => {
            let fields = if c == 1 {
                OP_EXPR_FIELDS
            } else {
                FUNC_EXPR_FIELDS
            };
            let [args, id, detail, coll, input] = fd_batch(n, fields);
            *out = [args, id, detail, coll | (input << 32)];
        }
        3 => {
            let [arg, rt, cf, rc] = fd_batch(n, IO_COERCION_FIELDS);
            let fmt = match cf {
                0 => 1,
                2 => 2,
                1 => 3,
                _ => 0,
            };
            *out = [arg, rt, fmt, rc];
        }
        4 => {
            read_fields!(
                n,
                arg = FD_CASEEXPR_ARG,
                args = FD_CASEEXPR_ARGS,
                def = FD_CASEEXPR_DEFRESULT,
                ct = FD_CASEEXPR_CASETYPE,
                cc = FD_CASEEXPR_CASECOLLID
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
            read_fields!(
                n,
                arg = FD_NULLTEST_ARG,
                nt = FD_NULLTEST_NULLTESTTYPE,
                ir = FD_NULLTEST_ARGISROW
            );
            *out = [arg, u64::from(nt != 0), u64::from(ir != 0), 0];
        }
        8 => out[0] = fd_get(n, FD_BOOLEANTEST_ARG),
        9 => out[0] = fd_get(n, FD_COALESCEEXPR_ARGS),
        10 => out[0] = fd_get(n, FD_RELABELTYPE_ARG),
        11 => {
            let [ex, rn, rj, sgr] = fd_batch(n, TARGET_ENTRY_FIELDS);
            *out = [ex, rn, u64::from(rj != 0), sgr];
        }
        12 => {
            let [cl, pc, rr, sl] = fd_batch(n, SCOPE_RESTRICTION_FIELDS);
            *out = [cl, u64::from(pc != 0), rr, sl];
        }
        13 => {
            let [fl, ql] = fd_batch(n, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]);
            *out = [fl, ql, 0, 0];
        }
        14 => out[0] = fd_get(n, FD_RANGETBLREF_RTINDEX),
        15 => {
            let [args, on, uo, ic] = fd_batch(n, SCALAR_ARRAY_FIELDS);
            *out = [args, on, u64::from(uo != 0), ic];
        }
        16 => {
            let [st, ss, te] = fd_batch(n, SUBLINK_FIELDS);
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
            read_fields!(
                n,
                args = FD_AGGREF_ARGS,
                flt = FD_AGGREF_AGGFILTER,
                ty = FD_AGGREF_AGGTYPE,
                ic = FD_AGGREF_INPUTCOLLID,
                ds = FD_AGGREF_AGGDISTINCT,
                ord = FD_AGGREF_AGGORDER,
                st = FD_AGGREF_AGGSTAR
            );
            *out = [
                args,
                flt,
                ty | (ic << 32),
                u64::from(ds != 0) | (u64::from(ord != 0) << 1) | (u64::from(st != 0) << 2),
            ];
        }
        19 => {
            read_fields!(
                n,
                jt = FD_JOINEXPR_JOINTYPE,
                al = FD_JOINEXPR_ALIAS,
                rti = FD_JOINEXPR_RTINDEX,
                l = FD_JOINEXPR_LARG,
                r = FD_JOINEXPR_RARG,
                q = FD_JOINEXPR_QUALS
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
            read_fields!(
                n,
                pk = FD_PARAM_PARAMKIND,
                pid = FD_PARAM_PARAMID,
                pty = FD_PARAM_PARAMTYPE
            );
            *out = [if pk <= 2 { pk } else { 99 }, pid, pty, 0];
        }
        21 => {
            read_fields!(
                n,
                jt = FD_SPECIALJOININFO_JOINTYPE,
                mr = FD_SPECIALJOININFO_MIN_RIGHTHAND,
                sr = FD_SPECIALJOININFO_SYN_RIGHTHAND,
                oj = FD_SPECIALJOININFO_OJRELID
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
            read_fields!(
                n,
                so = FD_SORTGROUPCLAUSE_SORTOP,
                nf = FD_SORTGROUPCLAUSE_NULLS_FIRST,
                rf = FD_SORTGROUPCLAUSE_TLESORTGROUPREF
            );
            *out = [so, u64::from(nf != 0), rf, 0];
        }
        23 => {
            read_fields!(
                n,
                sop = FD_SETOPERATIONSTMT_OP,
                all = FD_SETOPERATIONSTMT_ALL,
                l = FD_SETOPERATIONSTMT_LARG,
                r = FD_SETOPERATIONSTMT_RARG
            );
            *out = [u64::from(sop == 1) | (u64::from(all != 0) << 1), l, r, 0];
        }
        24 => {
            read_fields!(
                n,
                fe = FD_RANGETBLFUNCTION_FUNCEXPR,
                cn = FD_RANGETBLFUNCTION_FUNCCOLNAMES,
                ct = FD_RANGETBLFUNCTION_FUNCCOLTYPES
            );
            *out = [fe, cn, ct, 0];
        }
        25 => {
            read_fields!(
                n,
                nm = FD_COMMONTABLEEXPR_CTENAME,
                rc = FD_COMMONTABLEEXPR_CTERECURSIVE,
                q = FD_COMMONTABLEEXPR_CTEQUERY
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
            read_fields!(
                n,
                ec = FD_PATHKEY_PK_ECLASS,
                opf = FD_PATHKEY_PK_OPFAMILY,
                nf = FD_PATHKEY_PK_NULLS_FIRST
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

pub fn scope_struct(a: u64, b: u64, c: i32, out: &mut [u64; 4]) -> Result<(), SiftError> {
    let n = u2p(a) as *const c_void;
    match c {
        0 => {
            read_fields!(
                n,
                oid = FD_INDEXOPTINFO_INDEXOID,
                am = FD_INDEXOPTINFO_RELAM,
                uq = FD_INDEXOPTINFO_UNIQUE,
                im = FD_INDEXOPTINFO_IMMEDIATE,
                hy = FD_INDEXOPTINFO_HYPOTHETICAL,
                nkc = FD_INDEXOPTINFO_NKEYCOLUMNS,
                nc = FD_INDEXOPTINFO_NCOLUMNS,
                pg = FD_INDEXOPTINFO_PAGES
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
            read_fields!(
                n,
                ik = FD_INDEXOPTINFO_INDEXKEYS,
                opf = FD_INDEXOPTINFO_OPFAMILY,
                col = FD_INDEXOPTINFO_INDEXCOLLATIONS
            );
            out[0] = ap_host::arr_rw(u2p(ik), 4, b, false, 1);
            out[1] = ap_host::arr_rw(u2p(opf), 4, b, false, 0);
            out[2] = ap_host::arr_rw(u2p(col), 4, b, false, 0);
        }
        2 => {
            read_fields!(
                n,
                sc = FD_PATH_STARTUP_COST,
                tc = FD_PATH_TOTAL_COST,
                rw = FD_PATH_ROWS,
                ps = FD_PATH_PARALLEL_SAFE,
                pi = FD_PATH_PARAM_INFO
            );
            let (_, _, _, pt, _) = node_tags(n, false);
            let is_scope = pt == 10
                && fd_get(n, FD_CUSTOMPATH_METHODS)
                    == (&raw const crate::plan::scope::pg_leaf::sift_agg_scope_path_methods as usize
                        as u64);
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
            read_fields!(
                n,
                ptg = FD_PATH_PATHTARGET,
                pk = FD_PATH_PATHKEYS,
                par = FD_PATH_PARENT
            );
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
            read_fields!(
                n,
                lt = FD_PLAN_LEFTTREE,
                rt = FD_PLAN_RIGHTTREE,
                tl = FD_PLAN_TARGETLIST
            );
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
            read_fields!(
                n,
                cp = FD_CUSTOMSCAN_CUSTOM_PLANS,
                ce = FD_CUSTOMSCAN_CUSTOM_EXPRS,
                cr = FD_CUSTOMSCAN_CUSTOM_RELIDS,
                m = FD_CUSTOMSCAN_METHODS
            );
            let ga = guc_args(5);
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
            read_fields!(
                n,
                pt = FD_PLANNEDSTMT_PLANTREE,
                sp = FD_PLANNEDSTMT_SUBPLANS,
                rt = FD_PLANNEDSTMT_RTABLE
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
            read_fields!(
                n,
                rt = FD_AGGPLAN_SPEC_ROUTE,
                ops = FD_AGGPLAN_OPS,
                rid = FD_AGGPLAN_RELID,
                tbl = FD_AGGPLAN_IS_TABLE,
                np = FD_AGGPLAN_SPEC_NPARTS,
                root = FD_AGGPLAN_ROOT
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
            let args = [u64::from(c != 13), b, 0, 0, 0, 0, 0, 0, 0];
            *out = cat_ops::xdim_op(p2u(n), 7, &args)?;
        }
    }
    Ok(())
}

const OP_EXPR_FIELDS: [u16; 5] = [
    FD_OPEXPR_ARGS,
    FD_OPEXPR_OPNO,
    FD_OPEXPR_OPFUNCID,
    FD_OPEXPR_OPCOLLID,
    FD_OPEXPR_INPUTCOLLID,
];
const FUNC_EXPR_FIELDS: [u16; 5] = [
    FD_FUNCEXPR_ARGS,
    FD_FUNCEXPR_FUNCID,
    FD_FUNCEXPR_FUNCRESULTTYPE,
    FD_FUNCEXPR_FUNCCOLLID,
    FD_FUNCEXPR_INPUTCOLLID,
];
const IO_COERCION_FIELDS: [u16; 4] = [
    FD_COERCEVIAIO_ARG,
    FD_COERCEVIAIO_RESULTTYPE,
    FD_COERCEVIAIO_COERCEFORMAT,
    FD_COERCEVIAIO_RESULTCOLLID,
];
const TARGET_ENTRY_FIELDS: [u16; 4] = [
    FD_TARGETENTRY_EXPR,
    FD_TARGETENTRY_RESNO,
    FD_TARGETENTRY_RESJUNK,
    FD_TARGETENTRY_RESSORTGROUPREF,
];
const SCOPE_RESTRICTION_FIELDS: [u16; 4] = [
    FD_RESTRICTINFO_CLAUSE,
    FD_RESTRICTINFO_PSEUDOCONSTANT,
    FD_RESTRICTINFO_REQUIRED_RELIDS,
    FD_RESTRICTINFO_SECURITY_LEVEL,
];
const SCALAR_ARRAY_FIELDS: [u16; 4] = [
    FD_SCALARARRAYOPEXPR_ARGS,
    FD_SCALARARRAYOPEXPR_OPNO,
    FD_SCALARARRAYOPEXPR_USEOR,
    FD_SCALARARRAYOPEXPR_INPUTCOLLID,
];
const SUBLINK_FIELDS: [u16; 3] = [
    FD_SUBLINK_SUBLINKTYPE,
    FD_SUBLINK_SUBSELECT,
    FD_SUBLINK_TESTEXPR,
];
