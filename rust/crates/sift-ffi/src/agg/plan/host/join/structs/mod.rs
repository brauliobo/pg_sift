//! Struct-read / path-subpath ops (`30..=98`) for `agg::plan::host::join`.

#[cfg(feature = "host-pg")]
pub(crate) mod tail;

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_q, node_tags,
};
use crate::agg::plan::host::fields::*;

pub(crate) fn datum_i64_leaf(ty: u32, v: u64) -> i64 {
    match ty {
        1082 | 3912 | 23 | 3904 => i64::from(v as u32 as i32),
        16 => i64::from((v & 0xFF) != 0),
        _ => v as i64,
    }
}

pub(crate) fn path_whole_sub(p: *const c_void, mode: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[0] = 3;
    ap.i[0] = 7;
    ap.p[0] = p.cast_mut();
    ap_op(202, &mut ap)?;
    if !ap.p[0].is_null() {
        return Ok(p2u(ap.p[0]));
    }
    let pt = node_tags(p, false).3;
    Ok(match pt {
        28 => fd_get(p, FD_AGGPATH_SUBPATH),
        26 => fd_get(p, FD_GROUPPATH_SUBPATH),
        29 => fd_get(p, FD_GROUPINGSETSPATH_SUBPATH),
        31 => fd_get(p, FD_WINDOWAGGPATH_SUBPATH),
        24 => fd_get(p, FD_SORTPATH_SUBPATH),
        25 => fd_get(p, FD_INCREMENTALSORTPATH_SPATH_SUBPATH),
        22 => fd_get(p, FD_PROJECTIONPATH_SUBPATH),
        23 => fd_get(p, FD_PROJECTSETPATH_SUBPATH),
        17 => fd_get(p, FD_MATERIALPATH_SUBPATH),
        19 => fd_get(p, FD_UNIQUEPATH_SUBPATH),
        20 => fd_get(p, FD_GATHERPATH_SUBPATH),
        21 => fd_get(p, FD_GATHERMERGEPATH_SUBPATH),
        18 if mode == 1 => fd_get(p, FD_MEMOIZEPATH_SUBPATH),
        36 if mode == 2 => fd_get(p, FD_LIMITPATH_SUBPATH),
        _ => 0,
    })
}

pub(crate) fn jpg_plan_tag_code(plan_tag: u8) -> u64 {
    match plan_tag {
        17 => 1,  // SeqScan
        18 => 2,  // IndexScan
        19 => 3,  // IndexOnlyScan
        25 => 4,  // BitmapHeapScan
        33 => 5,  // BitmapIndexScan
        20 => 6,  // CustomScan
        3 => 7,   // NestLoop
        1 => 8,   // HashJoin
        4 => 9,   // Hash
        7 => 10,  // SubqueryScan
        9 => 11,  // CteScan
        32 => 12, // ValuesScan
        21 => 13, // Append
        22 => 14, // MergeAppend
        30 => 15, // Limit
        _ => 0,
    }
}

pub(crate) fn jpg_structs(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    inp: &[u64],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut ap = SiftApArgs::default();
    let p = u2p(a);
    let mut out = [0u64; 4];
    match op {
        30 => {
            ap.p[0] = p;
            ap_op(100, &mut ap)?;
            out = [ap.u[0], ap.i[0] as u64, ap.u[1], 0];
        }
        31 => {
            let [vno, att, ty, lvl, tm, co, nr] = fd_batch(
                p,
                [
                    FD_VAR_VARNO,
                    FD_VAR_VARATTNO,
                    FD_VAR_VARTYPE,
                    FD_VAR_VARLEVELSUP,
                    FD_VAR_VARTYPMOD,
                    FD_VAR_VARCOLLID,
                    FD_VAR_VARNULLINGRELS,
                ],
            );
            out = [
                (vno & 0xFFFF_FFFF) | ((att & 0xFFFF_FFFF) << 32),
                ty | (lvl << 32),
                (tm & 0xFFFF_FFFF) | (co << 32),
                u64::from(nr != 0),
            ];
        }
        32 => {
            let [ty, nl, val] = fd_batch(
                p,
                [
                    FD_CONST_CONSTTYPE,
                    FD_CONST_CONSTISNULL,
                    FD_CONST_CONSTVALUE,
                ],
            );
            out = [
                ty | (u64::from(nl != 0) << 32),
                val,
                if nl != 0 {
                    0
                } else {
                    datum_i64_leaf(ty as u32, val) as u64
                },
                0,
            ];
        }
        33 => {
            let [on, ic, args] =
                fd_batch(p, [FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID, FD_OPEXPR_ARGS]);
            let len = list_q(0, u2p(args), 0, ptr::null_mut(), 0);
            let a0 = if len >= 1 {
                list_q(1, u2p(args), 0, ptr::null_mut(), 0)
            } else {
                0
            };
            let a1 = if len >= 2 {
                list_q(1, u2p(args), 1, ptr::null_mut(), 0)
            } else {
                0
            };
            out = [on, (len & 0xFFFF_FFFF) | (ic << 32), a0, a1];
        }
        34 => {
            let [fid, va, args] = fd_batch(
                p,
                [
                    FD_FUNCEXPR_FUNCID,
                    FD_FUNCEXPR_FUNCVARIADIC,
                    FD_FUNCEXPR_ARGS,
                ],
            );
            let len = list_q(0, u2p(args), 0, ptr::null_mut(), 0);
            let a0 = if args != 0 {
                list_q(1, u2p(args), 0, ptr::null_mut(), 0)
            } else {
                0
            };
            out = [fid | (u64::from(va != 0) << 32), len, args, a0];
        }
        35 => {
            let [pk, pid, pty, pco] = if a != 0 {
                fd_batch(
                    p,
                    [
                        FD_PARAM_PARAMKIND,
                        FD_PARAM_PARAMID,
                        FD_PARAM_PARAMTYPE,
                        FD_PARAM_PARAMCOLLID,
                    ],
                )
            } else {
                [0; 4]
            };
            let [narg, nir] = if b != 0 {
                fd_batch(u2p(b), [FD_NULLTEST_ARG, FD_NULLTEST_ARGISROW])
            } else {
                [0; 2]
            };
            out = [
                if a != 0 {
                    pk | ((pid & 0xFFFF_FFFF) << 32)
                } else {
                    0
                },
                if a != 0 { pty | (pco << 32) } else { 0 },
                narg,
                nir,
            ];
        }
        36 => {
            let [args, arg, def, ct, cc] = fd_batch(
                p,
                [
                    FD_CASEEXPR_ARGS,
                    FD_CASEEXPR_ARG,
                    FD_CASEEXPR_DEFRESULT,
                    FD_CASEEXPR_CASETYPE,
                    FD_CASEEXPR_CASECOLLID,
                ],
            );
            out = [args, arg, def, ct | (cc << 32)];
        }
        37 => {
            let [ce, cr] = if a != 0 {
                fd_batch(p, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT])
            } else {
                [0; 2]
            };
            let [rl, rr] = if b != 0 {
                fd_batch(u2p(b), [FD_ROWCOMPAREEXPR_LARGS, FD_ROWCOMPAREEXPR_RARGS])
            } else {
                [0; 2]
            };
            out = [ce, cr, rl, rr];
        }
        38 => {
            let [ex, lvl] = fd_batch(p, [FD_PLACEHOLDERVAR_PHEXPR, FD_PLACEHOLDERVAR_PHLEVELSUP]);
            let ev = if b != 0 {
                ap.u[0] = 4;
                ap.p[0] = u2p(b);
                ap.p[1] = p;
                ap_op(201, &mut ap)?;
                p2u(ap.p[0])
            } else {
                0
            };
            out = [ex, lvl, ev, 0];
        }
        39 => {
            ap.u[0] = 4;
            ap.u[1] = a;
            ap_op(102, &mut ap)?;
            let (oc, cm, st) = (ap.u[0], ap.u[2], ap.u[1]);
            let in_opf = if b != 0 {
                ap = SiftApArgs::default();
                ap.u[0] = 9;
                ap.u[1] = a;
                ap.u[2] = b;
                ap_op(102, &mut ap)?;
                ap.u[0]
            } else {
                0
            };
            out = [oc, cm, st, in_opf];
        }
        40 => {
            out = fd_batch(
                p,
                [
                    FD_TARGETENTRY_EXPR,
                    FD_TARGETENTRY_RESNO,
                    FD_TARGETENTRY_RESJUNK,
                    FD_TARGETENTRY_RESSORTGROUPREF,
                ],
            )
        }
        41 => {
            ap.u[0] = 12;
            ap.p[0] = p;
            ap.p[1] = u2p(b);
            ap_op(201, &mut ap)?;
            let ex = p2u(ap.p[0]);
            ap = SiftApArgs::default();
            ap.u[0] = 29;
            ap.p[0] = p;
            ap.p[1] = u2p(b);
            ap_op(200, &mut ap)?;
            let tle = p2u(ap.p[0]);
            let [so, rf] = fd_batch(
                p,
                [
                    FD_SORTGROUPCLAUSE_SORTOP,
                    FD_SORTGROUPCLAUSE_TLESORTGROUPREF,
                ],
            );
            out = [ex, tle, so, rf];
        }
        42 => {
            let [cmd, ha, hw, hs, hsl, hm, hdo, rm] = fd_batch(
                p,
                [
                    FD_QUERY_COMMANDTYPE,
                    FD_QUERY_HASAGGS,
                    FD_QUERY_HASWINDOWFUNCS,
                    FD_QUERY_HASTARGETSRFS,
                    FD_QUERY_HASSUBLINKS,
                    FD_QUERY_HASMODIFYINGCTE,
                    FD_QUERY_HASDISTINCTON,
                    FD_QUERY_ROWMARKS,
                ],
            );
            let [lopt, rt, tl, jt] = fd_batch(
                p,
                [
                    FD_QUERY_LIMITOPTION,
                    FD_QUERY_RTABLE,
                    FD_QUERY_TARGETLIST,
                    FD_QUERY_JOINTREE,
                ],
            );
            out = [
                cmd | (u64::from(ha != 0) << 8)
                    | (u64::from(hw != 0) << 9)
                    | (u64::from(hs != 0) << 10)
                    | (u64::from(hsl != 0) << 11)
                    | (u64::from(hm != 0) << 12)
                    | (u64::from(hdo != 0) << 13)
                    | (u64::from(rm != 0) << 14)
                    | (lopt << 16),
                rt,
                tl,
                jt,
            ];
        }
        43 => {
            out = fd_batch(
                p,
                [
                    FD_QUERY_SORTCLAUSE,
                    FD_QUERY_GROUPCLAUSE,
                    FD_QUERY_DISTINCTCLAUSE,
                    FD_QUERY_GROUPINGSETS,
                ],
            )
        }
        44 => {
            out = fd_batch(
                p,
                [
                    FD_QUERY_HAVINGQUAL,
                    FD_QUERY_LIMITCOUNT,
                    FD_QUERY_LIMITOFFSET,
                    FD_QUERY_SETOPERATIONS,
                ],
            )
        }
        45 => {
            let [ct, jt] = fd_batch(p, [FD_QUERY_CTELIST, FD_QUERY_JOINTREE]);
            let [fl, ql] = if jt != 0 {
                fd_batch(u2p(jt), [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS])
            } else {
                [0; 2]
            };
            out = [ct, fl, ql, 0];
        }
        46 => {
            let [sop, all, l, r] = fd_batch(
                p,
                [
                    FD_SETOPERATIONSTMT_OP,
                    FD_SETOPERATIONSTMT_ALL,
                    FD_SETOPERATIONSTMT_LARG,
                    FD_SETOPERATIONSTMT_RARG,
                ],
            );
            out = [u64::from(sop == 1 && all != 0), l, r, 0];
        }
        47 => {
            let [cq, cn] = fd_batch(p, [FD_COMMONTABLEEXPR_CTEQUERY, FD_COMMONTABLEEXPR_CTENAME]);
            let eq = if b != 0 && cn != 0 {
                // SAFETY: both `cn` and `b` are valid NUL-terminated C strings.
                unsafe {
                    CStr::from_ptr(u2p(cn).cast::<c_char>())
                        == CStr::from_ptr(u2p(b).cast::<c_char>())
                }
            } else {
                false
            };
            out = [cq, u64::from(eq), 0, 0];
        }
        48 => {
            let [cl, cj, hj, mop, ipd, pc, icl, cr] = fd_batch(
                p,
                [
                    FD_RESTRICTINFO_CLAUSE,
                    FD_RESTRICTINFO_CAN_JOIN,
                    FD_RESTRICTINFO_HASHJOINOPERATOR,
                    FD_RESTRICTINFO_MERGEOPFAMILIES,
                    FD_RESTRICTINFO_IS_PUSHED_DOWN,
                    FD_RESTRICTINFO_PSEUDOCONSTANT,
                    FD_RESTRICTINFO_IS_CLONE,
                    FD_RESTRICTINFO_CLAUSE_RELIDS,
                ],
            );
            let rr = fd_get(p, FD_RESTRICTINFO_REQUIRED_RELIDS);
            let rpd = if b != 0 {
                ap.u[0] = 3;
                ap.i[0] = 11;
                ap.p[0] = p;
                ap.p[1] = u2p(b);
                ap_op(202, &mut ap)?;
                ap.u[0]
            } else {
                0
            };
            out = [
                cl,
                u64::from(cj != 0)
                    | (u64::from(hj != 0 || mop != 0) << 1)
                    | (u64::from(ipd != 0) << 2)
                    | (u64::from(pc != 0) << 3)
                    | (u64::from(icl != 0) << 4)
                    | (u64::from(rpd != 0) << 5),
                cr,
                rr,
            ];
        }
        49 => {
            let [or, lr, rr] = fd_batch(
                p,
                [
                    FD_RESTRICTINFO_OUTER_RELIDS,
                    FD_RESTRICTINFO_LEFT_RELIDS,
                    FD_RESTRICTINFO_RIGHT_RELIDS,
                ],
            );
            let o3 = fd_get(
                p,
                if b == 1 {
                    FD_RESTRICTINFO_HASHJOINOPERATOR
                } else if b == 2 {
                    FD_RESTRICTINFO_MERGEOPFAMILIES
                } else {
                    FD_RESTRICTINFO_PARENT_EC
                },
            );
            out = [or, lr, rr, o3];
        }
        50 => {
            let [hc, hv, bk, co, ms, opf, src] = fd_batch(
                p,
                [
                    FD_EQUIVALENCECLASS_EC_HAS_CONST,
                    FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                    FD_EQUIVALENCECLASS_EC_BROKEN,
                    FD_EQUIVALENCECLASS_EC_COLLATION,
                    FD_EQUIVALENCECLASS_EC_MEMBERS,
                    FD_EQUIVALENCECLASS_EC_OPFAMILIES,
                    FD_EQUIVALENCECLASS_EC_SOURCES,
                ],
            );
            out = [
                u64::from(hc != 0)
                    | (u64::from(hv != 0) << 1)
                    | (u64::from(bk != 0) << 2)
                    | (co << 32),
                ms,
                opf,
                src,
            ];
        }
        51 => {
            let [ex, ic] = fd_batch(
                p,
                [
                    FD_EQUIVALENCEMEMBER_EM_EXPR,
                    FD_EQUIVALENCEMEMBER_EM_IS_CHILD,
                ],
            );
            out = [ex, ic, 0, 0];
        }
        52 => {
            let [pr, par, sz, hl, hpc, qsl] = fd_batch(
                p,
                [
                    FD_PLANNERINFO_PARSE,
                    FD_PLANNERINFO_PARENT_ROOT,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                    FD_PLANNERINFO_HASLATERALRTES,
                    FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS,
                    FD_PLANNERINFO_QUAL_SECURITY_LEVEL,
                ],
            );
            out = [
                pr,
                par,
                sz,
                u64::from(hl != 0) | (u64::from(hpc != 0) << 1) | (u64::from(qsl > 0) << 2),
            ];
        }
        53 => {
            out = fd_batch(
                p,
                [
                    FD_PLANNERINFO_ALL_BASERELS,
                    FD_PLANNERINFO_OUTER_JOIN_RELS,
                    FD_PLANNERINFO_JOIN_INFO_LIST,
                    FD_PLANNERINFO_EQ_CLASSES,
                ],
            )
        }
        54 => {
            out = fd_batch(
                p,
                [
                    FD_PLANNERINFO_TUPLE_FRACTION,
                    FD_PLANNERINFO_PLACEHOLDER_LIST,
                    FD_PLANNERINFO_PLANNER_CXT,
                    FD_PLANNERINFO_GLOB,
                ],
            )
        }
        55 => {
            out = fd_batch(
                p,
                [
                    FD_PLANNERINFO_WINDOW_PATHKEYS,
                    FD_PLANNERINFO_DISTINCT_PATHKEYS,
                    FD_PLANNERINFO_SORT_PATHKEYS,
                    FD_PLANNERINFO_GROUP_PATHKEYS,
                ],
            )
        }
        56 => {
            out = fd_batch(
                p,
                [
                    FD_PLANNERINFO_QUERY_PATHKEYS,
                    FD_PLANNERINFO_PLAN_PARAMS,
                    FD_PLANNERINFO_INIT_PLANS,
                    FD_PLANNERINFO_CTE_PLAN_IDS,
                ],
            )
        }
        57 => {
            let [sra, srte, sz] = fd_batch(
                p,
                [
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY,
                    FD_PLANNERINFO_SIMPLE_RTE_ARRAY,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                ],
            );
            let bi = b as i32;
            if bi >= 0 && bi < sz as i32 {
                out[0] = ap_host::arr_rw(u2p(sra), 8, b, false, 0);
                out[1] = if srte != 0 {
                    ap_host::arr_rw(u2p(srte), 8, b, false, 0)
                } else {
                    0
                };
            }
        }
        58 => {
            let [rok, rk, lr, ctp, cp, rid, rids, bri] = fd_batch(
                p,
                [
                    FD_RELOPTINFO_RELOPTKIND,
                    FD_RELOPTINFO_RTEKIND,
                    FD_RELOPTINFO_LATERAL_RELIDS,
                    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
                    FD_RELOPTINFO_CONSIDER_PARALLEL,
                    FD_RELOPTINFO_RELID,
                    FD_RELOPTINFO_RELIDS,
                    FD_RELOPTINFO_BASERESTRICTINFO,
                ],
            );
            let rt = fd_get(p, FD_RELOPTINFO_RELTARGET);
            let rtex = if rt != 0 {
                fd_get(u2p(rt), FD_PATHTARGET_EXPRS)
            } else {
                0
            };
            let ctp_pi = if ctp != 0 {
                fd_get(u2p(ctp), FD_PATH_PARAM_INFO)
            } else {
                0
            };
            let is_other = rok == 2 || rok == 3; // RELOPT_OTHER_MEMBER_REL / OTHER_JOINREL
            out = [
                rok | (rk << 8)
                    | (u64::from(lr != 0) << 16)
                    | (u64::from(ctp != 0) << 17)
                    | (u64::from(ctp_pi != 0) << 18)
                    | (u64::from(cp != 0) << 19)
                    | (u64::from(is_other) << 20)
                    | (rid << 32),
                rids,
                bri,
                rtex,
            ];
        }
        59 => {
            let [rw, tp, rt, rok, tpr, rids] = fd_batch(
                p,
                [
                    FD_RELOPTINFO_ROWS,
                    FD_RELOPTINFO_TUPLES,
                    FD_RELOPTINFO_RELTARGET,
                    FD_RELOPTINFO_RELOPTKIND,
                    FD_RELOPTINFO_TOP_PARENT_RELIDS,
                    FD_RELOPTINFO_RELIDS,
                ],
            );
            let w = if rt != 0 {
                fd_get(u2p(rt), FD_PATHTARGET_WIDTH)
            } else {
                0
            };
            let is_other = rok == 2 || rok == 3;
            out = [rw, tp, w, if is_other { tpr } else { rids }];
        }
        60 => {
            out = fd_batch(
                p,
                [
                    FD_RELOPTINFO_PATHLIST,
                    FD_RELOPTINFO_PARTIAL_PATHLIST,
                    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
                    FD_RELOPTINFO_JOININFO,
                ],
            )
        }
        61 => {
            out = fd_batch(
                p,
                [
                    FD_RELOPTINFO_SUBROOT,
                    FD_RELOPTINFO_LATERAL_RELIDS,
                    FD_RELOPTINFO_INDEXLIST,
                    FD_RELOPTINFO_LIVE_PARTS,
                ],
            )
        }
        62 => {
            let [pr, tp, av, rt] = fd_batch(
                p,
                [
                    FD_RELOPTINFO_PART_RELS,
                    FD_RELOPTINFO_TOP_PARENT,
                    FD_RELOPTINFO_ALLVISFRAC,
                    FD_RELOPTINFO_RELTARGET,
                ],
            );
            out = [
                if b > 0 && pr != 0 {
                    ap_host::arr_rw(u2p(pr), 8, b - 1, false, 0)
                } else {
                    0
                },
                tp,
                av,
                rt,
            ];
        }
        _ => return tail::jpg_structs_part(op, a, b, c, inp),
    }
    Ok(out)
}
