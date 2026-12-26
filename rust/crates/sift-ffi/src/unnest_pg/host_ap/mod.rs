//! Unified `agg_plan_pg_{a,b,c,d,e}.c` backend for `unnest_pg::host`.
//! Replaces the retired `src/host_pg/agg_plan_pg_unnest.c` dispatcher with
//! shared `ap_host` (`sift_ap_query` / `sift_ap_op`) calls.

mod ops;
mod plan_exec;
pub(crate) use ops::{ast_op, cat_op, list_op};
pub(crate) use plan_exec::{exec_op, plan_op};

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    self, SiftApArgs, ap_op, ap_q, bms_op, bms_q, fd_batch, fd_get, fd_set, fd_set_batch, list_q,
    make_node_op, mem_op, node_tags,
};
use crate::unnest_pg::host::{SiftUnPgNode, SiftUnPgReq};

#[inline]
pub(super) fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub(super) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

fn inspect_plan_or_state(n: *const c_void, hint: u32, plan_tag: u8, out: &mut SiftUnPgNode) {
    let plan_sk = match plan_tag {
        17 => 1,
        18 => 2,
        19 => 3,
        25 => 4,
        3 => 5,
        30 => 6,
        8 => 7,
        7 => 8,
        5 => 9,
        20 => 10,
        _ => 0,
    };
    let state_sk = match plan_tag {
        34 => 1,
        35 => 2,
        36 => 3,
        37 => 4,
        38 => 5,
        39 | 40 => 6,
        _ => 0,
    };
    if hint == 1 || plan_sk != 0 {
        let [cost, tl, ql] = fd_batch(n, [FD_PLAN_TOTAL_COST, FD_PLAN_TARGETLIST, FD_PLAN_QUAL]);
        let a1 = match plan_sk {
            1..=4 | 8 => fd_get(n, FD_SCAN_SCANRELID) as i32,
            5 => fd_get(n, FD_JOIN_JOINTYPE) as i32,
            6 => fd_get(n, FD_LIMIT_LIMITOPTION) as i32,
            _ => 0,
        };
        let p2 = match plan_sk {
            2 => u2p(fd_get(n, FD_INDEXSCAN_INDEXQUALORIG)),
            3 => {
                let [rc, iq] = fd_batch(
                    n,
                    [FD_INDEXONLYSCAN_RECHECKQUAL, FD_INDEXONLYSCAN_INDEXQUAL],
                );
                u2p(if rc != 0 { rc } else { iq })
            }
            4 => u2p(fd_get(n, FD_BITMAPHEAPSCAN_BITMAPQUALORIG)),
            5 => u2p(fd_get(n, FD_NESTLOOP_NESTPARAMS)),
            6 => u2p(fd_get(n, FD_LIMIT_LIMITCOUNT)),
            7 => u2p(fd_get(n, FD_RESULT_RESCONSTANTQUAL)),
            _ => ptr::null_mut(),
        };
        let p3 = match plan_sk {
            3 => u2p(fd_get(n, FD_INDEXONLYSCAN_INDEXTLIST)),
            5 => u2p(fd_get(n, FD_JOIN_JOINQUAL)),
            6 => u2p(fd_get(n, FD_LIMIT_LIMITOFFSET)),
            _ => ptr::null_mut(),
        };
        out.tag = 42;
        out.f64 = f64::from_bits(cost);
        out.i32s[0] = plan_sk;
        out.i32s[1] = a1;
        out.ptrs[0] = u2p(tl);
        out.ptrs[1] = u2p(ql);
        out.ptrs[2] = p2;
        out.ptrs[3] = p3;
    } else if hint == 2 || state_sk != 0 {
        let [pl, lt, rt] = fd_batch(
            n,
            [
                FD_PLANSTATE_PLAN,
                FD_PLANSTATE_LEFTTREE,
                FD_PLANSTATE_RIGHTTREE,
            ],
        );
        let p3 = match state_sk {
            1 => u2p(fd_get(n, FD_SUBQUERYSCANSTATE_SUBPLAN)),
            2 => {
                let cps = u2p(fd_get(n, FD_CUSTOMSCANSTATE_CUSTOM_PS));
                if !cps.is_null() {
                    u2p(list_q(1, cps, 0, ptr::null_mut(), 0))
                } else {
                    ptr::null_mut()
                }
            }
            _ => ptr::null_mut(),
        };
        let p4 = match state_sk {
            3 | 4 | 6 => u2p(fd_get(n, FD_SCANSTATE_SS_CURRENTRELATION)),
            _ => ptr::null_mut(),
        };
        let p5 = match state_sk {
            3 => u2p(fd_get(n, FD_INDEXSCANSTATE_ISS_RELATIONDESC)),
            4 => u2p(fd_get(n, FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC)),
            5 => u2p(fd_get(n, FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC)),
            _ => ptr::null_mut(),
        };
        out.tag = 43;
        out.i32s[0] = state_sk;
        out.ptrs[0] = u2p(pl);
        out.ptrs[1] = u2p(lt);
        out.ptrs[2] = u2p(rt);
        out.ptrs[3] = p3;
        out.ptrs[4] = p4;
        out.ptrs[5] = p5;
    } else {
        out.tag = 44;
    }
}

pub(crate) fn node_inspect_hint(n: *const c_void, hint: u32) -> Result<SiftUnPgNode, SiftError> {
    let mut out = SiftUnPgNode::default();
    if n.is_null() {
        return Ok(out);
    }
    let (_, ast_tag, plan_tag, _, _) = node_tags(n, false);
    if hint != 0 {
        inspect_plan_or_state(n, hint, plan_tag, &mut out);
        return Ok(out);
    }
    match ast_tag {
        6 => {
            let [vno, att, lvl, tm, ty, co, nr] = fd_batch(
                n,
                [
                    FD_VAR_VARNO,
                    FD_VAR_VARATTNO,
                    FD_VAR_VARLEVELSUP,
                    FD_VAR_VARTYPMOD,
                    FD_VAR_VARTYPE,
                    FD_VAR_VARCOLLID,
                    FD_VAR_VARNULLINGRELS,
                ],
            );
            out.tag = 1;
            out.i32s[0..4].copy_from_slice(&[vno as i32, att as i32, lvl as i32, tm as i32]);
            out.u32s[0..2].copy_from_slice(&[ty as u32, co as u32]);
            out.ptrs[0] = u2p(nr);
        }
        7 => {
            let [tm, len, nul, bv, ty, co, val] = fd_batch(
                n,
                [
                    FD_CONST_CONSTTYPMOD,
                    FD_CONST_CONSTLEN,
                    FD_CONST_CONSTISNULL,
                    FD_CONST_CONSTBYVAL,
                    FD_CONST_CONSTTYPE,
                    FD_CONST_CONSTCOLLID,
                    FD_CONST_CONSTVALUE,
                ],
            );
            out.tag = 2;
            out.i32s[0..4].copy_from_slice(&[tm as i32, len as i32, nul as i32, bv as i32]);
            out.u32s[0..2].copy_from_slice(&[ty as u32, co as u32]);
            out.u64s[0] = val;
        }
        8 => {
            let [kd, id, tm, ty, co] = fd_batch(
                n,
                [
                    FD_PARAM_PARAMKIND,
                    FD_PARAM_PARAMID,
                    FD_PARAM_PARAMTYPMOD,
                    FD_PARAM_PARAMTYPE,
                    FD_PARAM_PARAMCOLLID,
                ],
            );
            out.tag = 3;
            out.i32s[0..3].copy_from_slice(&[kd as i32, id as i32, tm as i32]);
            out.u32s[0..2].copy_from_slice(&[ty as u32, co as u32]);
        }
        9 => {
            let [loc, op, fnid, rt, ic, args] = fd_batch(
                n,
                [
                    FD_OPEXPR_LOCATION,
                    FD_OPEXPR_OPNO,
                    FD_OPEXPR_OPFUNCID,
                    FD_OPEXPR_OPRESULTTYPE,
                    FD_OPEXPR_INPUTCOLLID,
                    FD_OPEXPR_ARGS,
                ],
            );
            out.tag = 4;
            out.i32s[0] = loc as i32;
            out.u32s[0..4].copy_from_slice(&[op as u32, fnid as u32, rt as u32, ic as u32]);
            out.ptrs[0] = u2p(args);
        }
        10 => {
            let [fmt, var, loc, fid, rt, ic, args] = fd_batch(
                n,
                [
                    FD_FUNCEXPR_FUNCFORMAT,
                    FD_FUNCEXPR_FUNCVARIADIC,
                    FD_FUNCEXPR_LOCATION,
                    FD_FUNCEXPR_FUNCID,
                    FD_FUNCEXPR_FUNCRESULTTYPE,
                    FD_FUNCEXPR_INPUTCOLLID,
                    FD_FUNCEXPR_ARGS,
                ],
            );
            out.tag = 5;
            out.i32s[0..3].copy_from_slice(&[fmt as i32, var as i32, loc as i32]);
            out.u32s[0..3].copy_from_slice(&[fid as u32, rt as u32, ic as u32]);
            out.ptrs[0] = u2p(args);
        }
        12 => {
            let [bop, loc, args] = fd_batch(
                n,
                [FD_BOOLEXPR_BOOLOP, FD_BOOLEXPR_LOCATION, FD_BOOLEXPR_ARGS],
            );
            out.tag = 6;
            out.i32s[0..2].copy_from_slice(&[bop as i32, loc as i32]);
            out.ptrs[0] = u2p(args);
        }
        11 => {
            let [nt, isr, loc, arg] = fd_batch(
                n,
                [
                    FD_NULLTEST_NULLTESTTYPE,
                    FD_NULLTEST_ARGISROW,
                    FD_NULLTEST_LOCATION,
                    FD_NULLTEST_ARG,
                ],
            );
            out.tag = 7;
            out.i32s[0..3].copy_from_slice(&[nt as i32, isr as i32, loc as i32]);
            out.ptrs[0] = u2p(arg);
        }
        13 => {
            let [bt, loc, arg] = fd_batch(
                n,
                [
                    FD_BOOLEANTEST_BOOLTESTTYPE,
                    FD_BOOLEANTEST_LOCATION,
                    FD_BOOLEANTEST_ARG,
                ],
            );
            out.tag = 8;
            out.i32s[0..2].copy_from_slice(&[bt as i32, loc as i32]);
            out.ptrs[0] = u2p(arg);
        }
        30 => {
            let [loc, ct, cc, arg, args, def] = fd_batch(
                n,
                [
                    FD_CASEEXPR_LOCATION,
                    FD_CASEEXPR_CASETYPE,
                    FD_CASEEXPR_CASECOLLID,
                    FD_CASEEXPR_ARG,
                    FD_CASEEXPR_ARGS,
                    FD_CASEEXPR_DEFRESULT,
                ],
            );
            out.tag = 9;
            out.i32s[0] = loc as i32;
            out.u32s[0..2].copy_from_slice(&[ct as u32, cc as u32]);
            out.ptrs[0..3].copy_from_slice(&[u2p(arg), u2p(args), u2p(def)]);
        }
        31 => {
            let [e, res] = fd_batch(n, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]);
            out.tag = 10;
            out.ptrs[0..2].copy_from_slice(&[u2p(e), u2p(res)]);
        }
        32 => out.tag = 11,
        14 => {
            let [uo, loc, op, fnid, ic, args] = fd_batch(
                n,
                [
                    FD_SCALARARRAYOPEXPR_USEOR,
                    FD_SCALARARRAYOPEXPR_LOCATION,
                    FD_SCALARARRAYOPEXPR_OPNO,
                    FD_SCALARARRAYOPEXPR_OPFUNCID,
                    FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                    FD_SCALARARRAYOPEXPR_ARGS,
                ],
            );
            out.tag = 12;
            out.i32s[0..2].copy_from_slice(&[uo as i32, loc as i32]);
            out.u32s[0..3].copy_from_slice(&[op as u32, fnid as u32, ic as u32]);
            out.ptrs[0] = u2p(args);
        }
        38 => {
            let [op, fnid, ic, args] = fd_batch(
                n,
                [
                    FD_DISTINCTEXPR_OPNO,
                    FD_DISTINCTEXPR_OPFUNCID,
                    FD_DISTINCTEXPR_INPUTCOLLID,
                    FD_DISTINCTEXPR_ARGS,
                ],
            );
            out.tag = 13;
            out.u32s[0..3].copy_from_slice(&[op as u32, fnid as u32, ic as u32]);
            out.ptrs[0] = u2p(args);
        }
        16 => {
            let [tm, rt, rc, arg] = fd_batch(
                n,
                [
                    FD_RELABELTYPE_RESULTTYPMOD,
                    FD_RELABELTYPE_RESULTTYPE,
                    FD_RELABELTYPE_RESULTCOLLID,
                    FD_RELABELTYPE_ARG,
                ],
            );
            out.tag = 14;
            out.i32s[0] = tm as i32;
            out.u32s[0..2].copy_from_slice(&[rt as u32, rc as u32]);
            out.ptrs[0] = u2p(arg);
        }
        33 => {
            let [rt, rc, arg] = fd_batch(
                n,
                [
                    FD_COERCEVIAIO_RESULTTYPE,
                    FD_COERCEVIAIO_RESULTCOLLID,
                    FD_COERCEVIAIO_ARG,
                ],
            );
            out.tag = 15;
            out.u32s[0..2].copy_from_slice(&[rt as u32, rc as u32]);
            out.ptrs[0] = u2p(arg);
        }
        21 => {
            let [lvl, id, ex, nr] = fd_batch(
                n,
                [
                    FD_PLACEHOLDERVAR_PHLEVELSUP,
                    FD_PLACEHOLDERVAR_PHID,
                    FD_PLACEHOLDERVAR_PHEXPR,
                    FD_PLACEHOLDERVAR_PHNULLINGRELS,
                ],
            );
            out.tag = 16;
            out.i32s[0..2].copy_from_slice(&[lvl as i32, id as i32]);
            out.ptrs[0..2].copy_from_slice(&[u2p(ex), u2p(nr)]);
        }
        15 => {
            let [st, loc, te, ss] = fd_batch(
                n,
                [
                    FD_SUBLINK_SUBLINKTYPE,
                    FD_SUBLINK_LOCATION,
                    FD_SUBLINK_TESTEXPR,
                    FD_SUBLINK_SUBSELECT,
                ],
            );
            out.tag = 17;
            out.i32s[0..2].copy_from_slice(&[st as i32, loc as i32]);
            out.ptrs[0..2].copy_from_slice(&[u2p(te), u2p(ss)]);
        }
        27 => {
            let [st, uh, pid, te, pp, args, sp, pids] = fd_batch(
                n,
                [
                    FD_SUBPLAN_SUBLINKTYPE,
                    FD_SUBPLAN_USEHASHTABLE,
                    FD_SUBPLAN_PLAN_ID,
                    FD_SUBPLAN_TESTEXPR,
                    FD_SUBPLAN_PARPARAM,
                    FD_SUBPLAN_ARGS,
                    FD_SUBPLAN_SETPARAM,
                    FD_SUBPLAN_PARAMIDS,
                ],
            );
            out.tag = 18;
            out.i32s[0..3].copy_from_slice(&[st as i32, uh as i32, pid as i32]);
            out.ptrs[0..5].copy_from_slice(&[u2p(te), u2p(pp), u2p(args), u2p(sp), u2p(pids)]);
        }
        28 => out.tag = 19,
        17 => {
            let [fnid, ty, args, flt, ord, dst] = fd_batch(
                n,
                [
                    FD_AGGREF_AGGFNOID,
                    FD_AGGREF_AGGTYPE,
                    FD_AGGREF_ARGS,
                    FD_AGGREF_AGGFILTER,
                    FD_AGGREF_AGGORDER,
                    FD_AGGREF_AGGDISTINCT,
                ],
            );
            out.tag = 20;
            out.u32s[0..2].copy_from_slice(&[fnid as u32, ty as u32]);
            out.ptrs[0..4].copy_from_slice(&[u2p(args), u2p(flt), u2p(ord), u2p(dst)]);
        }
        29 => out.tag = 21,
        19 => {
            let [rn, rj, ex] = fd_batch(
                n,
                [
                    FD_TARGETENTRY_RESNO,
                    FD_TARGETENTRY_RESJUNK,
                    FD_TARGETENTRY_EXPR,
                ],
            );
            out.tag = 22;
            out.i32s[0..2].copy_from_slice(&[rn as i32, rj as i32]);
            out.ptrs[0] = u2p(ex);
        }
        42 => {
            let [pc, pd, cl, clause, orel, rrel] = fd_batch(
                n,
                [
                    FD_RESTRICTINFO_PSEUDOCONSTANT,
                    FD_RESTRICTINFO_IS_PUSHED_DOWN,
                    FD_RESTRICTINFO_IS_CLONE,
                    FD_RESTRICTINFO_CLAUSE,
                    FD_RESTRICTINFO_OUTER_RELIDS,
                    FD_RESTRICTINFO_REQUIRED_RELIDS,
                ],
            );
            out.tag = 23;
            out.i32s[0..3].copy_from_slice(&[pc as i32, pd as i32, cl as i32]);
            out.ptrs[0..3].copy_from_slice(&[u2p(clause), u2p(orel), u2p(rrel)]);
        }
        1 => {
            let [cmd, jt, rt, tl, hv, cte, pm, gc] = fd_batch(
                n,
                [
                    FD_QUERY_COMMANDTYPE,
                    FD_QUERY_JOINTREE,
                    FD_QUERY_RTABLE,
                    FD_QUERY_TARGETLIST,
                    FD_QUERY_HAVINGQUAL,
                    FD_QUERY_CTELIST,
                    FD_QUERY_RTEPERMINFOS,
                    FD_QUERY_GROUPCLAUSE,
                ],
            );
            let [ha, hw, hs, hf, hm, hsl, gs, lc] = fd_batch(
                n,
                [
                    FD_QUERY_HASAGGS,
                    FD_QUERY_HASWINDOWFUNCS,
                    FD_QUERY_HASTARGETSRFS,
                    FD_QUERY_HASFORUPDATE,
                    FD_QUERY_HASMODIFYINGCTE,
                    FD_QUERY_HASSUBLINKS,
                    FD_QUERY_GROUPINGSETS,
                    FD_QUERY_LIMITCOUNT,
                ],
            );
            let [lo, dc, rm, so] = fd_batch(
                n,
                [
                    FD_QUERY_LIMITOFFSET,
                    FD_QUERY_DISTINCTCLAUSE,
                    FD_QUERY_ROWMARKS,
                    FD_QUERY_SETOPERATIONS,
                ],
            );
            let fl = (u32::from(ha != 0))
                | (u32::from(hw != 0) << 1)
                | (u32::from(hs != 0) << 2)
                | (u32::from(hf != 0) << 3)
                | (u32::from(hm != 0) << 4)
                | (u32::from(hsl != 0) << 5)
                | (u32::from(gc != 0) << 6)
                | (u32::from(gs != 0) << 7)
                | (u32::from(hv != 0) << 8)
                | (u32::from(lc != 0) << 9)
                | (u32::from(lo != 0) << 10)
                | (u32::from(dc != 0) << 11)
                | (u32::from(rm != 0) << 12)
                | (u32::from(so != 0) << 13)
                | (u32::from(cte != 0) << 14);
            out.tag = 24;
            out.i32s[0] = cmd as i32;
            out.u32s[0] = fl;
            out.ptrs[0..7].copy_from_slice(&[
                u2p(jt),
                u2p(rt),
                u2p(tl),
                u2p(hv),
                u2p(cte),
                u2p(pm),
                u2p(gc),
            ]);
        }
        3 => {
            let [fl, ql] = fd_batch(n, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]);
            out.tag = 25;
            out.ptrs[0..2].copy_from_slice(&[u2p(fl), u2p(ql)]);
        }
        4 => {
            let [jt, rti, l, r, q] = fd_batch(
                n,
                [
                    FD_JOINEXPR_JOINTYPE,
                    FD_JOINEXPR_RTINDEX,
                    FD_JOINEXPR_LARG,
                    FD_JOINEXPR_RARG,
                    FD_JOINEXPR_QUALS,
                ],
            );
            out.tag = 26;
            out.i32s[0..2].copy_from_slice(&[jt as i32, rti as i32]);
            out.ptrs[0..3].copy_from_slice(&[u2p(l), u2p(r), u2p(q)]);
        }
        23 => {
            let [rk, rkd, fo, sb, inh, lat, ifc, pi] = fd_batch(
                n,
                [
                    FD_RANGETBLENTRY_RTEKIND,
                    FD_RANGETBLENTRY_RELKIND,
                    FD_RANGETBLENTRY_FUNCORDINALITY,
                    FD_RANGETBLENTRY_SECURITY_BARRIER,
                    FD_RANGETBLENTRY_INH,
                    FD_RANGETBLENTRY_LATERAL,
                    FD_RANGETBLENTRY_INFROMCL,
                    FD_RANGETBLENTRY_PERMINFOINDEX,
                ],
            );
            let [rid, jt, fns, sq, ts, sqls, al, er] = fd_batch(
                n,
                [
                    FD_RANGETBLENTRY_RELID,
                    FD_RANGETBLENTRY_JOINTYPE,
                    FD_RANGETBLENTRY_FUNCTIONS,
                    FD_RANGETBLENTRY_SUBQUERY,
                    FD_RANGETBLENTRY_TABLESAMPLE,
                    FD_RANGETBLENTRY_SECURITYQUALS,
                    FD_RANGETBLENTRY_ALIAS,
                    FD_RANGETBLENTRY_EREF,
                ],
            );
            out.tag = 27;
            out.i32s = [
                rk as i32,
                rkd as u8 as i32,
                fo as i32,
                sb as i32,
                inh as i32,
                lat as i32,
                ifc as i32,
                pi as i32,
            ];
            out.u32s[0..2].copy_from_slice(&[rid as u32, jt as u32]);
            out.ptrs[0..6].copy_from_slice(&[
                u2p(fns),
                u2p(sq),
                u2p(ts),
                u2p(sqls),
                u2p(al),
                u2p(er),
            ]);
        }
        26 => {
            let [cc, fe, cn, ct, cm] = fd_batch(
                n,
                [
                    FD_RANGETBLFUNCTION_FUNCCOLCOUNT,
                    FD_RANGETBLFUNCTION_FUNCEXPR,
                    FD_RANGETBLFUNCTION_FUNCCOLNAMES,
                    FD_RANGETBLFUNCTION_FUNCCOLTYPES,
                    FD_RANGETBLFUNCTION_FUNCCOLTYPMODS,
                ],
            );
            out.tag = 28;
            out.i32s[0] = cc as i32;
            out.ptrs[0..4].copy_from_slice(&[u2p(fe), u2p(cn), u2p(ct), u2p(cm)]);
        }
        2 => {
            out.tag = 29;
            out.i32s[0] = fd_get(n, FD_RANGETBLREF_RTINDEX) as i32;
        }
        20 => {
            out.tag = 30;
            out.i32s[0] = list_q(0, n, 0, ptr::null_mut(), 0) as i32;
        }
        43 => {
            let mut a = SiftApArgs::default();
            a.p[0] = n.cast_mut();
            a.u[0] = 3;
            out.tag = 31;
            out.cstr = ap_q(11, &mut a) as usize as *const c_char;
        }
        18 => {
            out.tag = 32;
            out.ptrs[0] = u2p(fd_get(n, FD_COALESCEEXPR_ARGS));
        }
        44 => out.tag = 33,
        40 => {
            let [la, ra] = fd_batch(n, [FD_ROWCOMPAREEXPR_LARGS, FD_ROWCOMPAREEXPR_RARGS]);
            out.tag = 34;
            out.ptrs[0..2].copy_from_slice(&[u2p(la), u2p(ra)]);
        }
        45 => {
            let [fe, ps, pv, oe, oer] = fd_batch(
                n,
                [
                    FD_JSONEXPR_FORMATTED_EXPR,
                    FD_JSONEXPR_PATH_SPEC,
                    FD_JSONEXPR_PASSING_VALUES,
                    FD_JSONEXPR_ON_EMPTY,
                    FD_JSONEXPR_ON_ERROR,
                ],
            );
            out.tag = 35;
            out.ptrs[0] = u2p(fe);
            out.ptrs[1] = u2p(ps);
            out.ptrs[2] = u2p(pv);
            out.ptrs[3] = if oe != 0 {
                u2p(fd_get(u2p(oe), FD_JSONBEHAVIOR_EXPR))
            } else {
                ptr::null_mut()
            };
            out.ptrs[4] = if oer != 0 {
                u2p(fd_get(u2p(oer), FD_JSONBEHAVIOR_EXPR))
            } else {
                ptr::null_mut()
            };
        }
        46 => {
            out.tag = 36;
            out.ptrs[0] = u2p(fd_get(n, FD_ARRAYEXPR_ELEMENTS));
        }
        37 => out.tag = 37,
        47 => {
            let [jt, mr] = fd_batch(
                n,
                [
                    FD_SPECIALJOININFO_JOINTYPE,
                    FD_SPECIALJOININFO_MIN_RIGHTHAND,
                ],
            );
            out.tag = 38;
            out.i32s[0] = jt as i32;
            out.ptrs[0] = u2p(mr);
        }
        25 => {
            out.tag = 39;
            out.ptrs[0] = u2p(fd_get(n, FD_COMMONTABLEEXPR_CTEQUERY));
        }
        48 => {
            out.tag = 40;
            out.i32s[0] = fd_get(n, FD_PLANNERPARAMITEM_PARAMID) as i32;
        }
        49 => {
            let [no, val] = fd_batch(n, [FD_NESTLOOPPARAM_PARAMNO, FD_NESTLOOPPARAM_PARAMVAL]);
            out.tag = 41;
            out.i32s[0] = no as i32;
            out.ptrs[0] = u2p(val);
        }
        _ => inspect_plan_or_state(n, 0, plan_tag, &mut out),
    }
    Ok(out)
}
