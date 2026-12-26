//! Core `s1_ast` leaf ops (`1..=26`, `100..=106`) over `ap_host`.

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_d, p2u, tfn, u2p};
use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, ast_op, bms_op, bms_q, fd_batch, fd_get, fd_set, fd_set_batch,
    list_op, list_q, make_node_op, mem_op, node_tags,
};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::s1::host::S1Io;

use crate::agg::plan::bridge::ast_helpers::sift_agg_plain_var;
use crate::agg::plan::cte::exports::sift_agg_plan_json_vars;
use crate::agg::plan::cte::exports::sift_agg_plan_read_column;
use crate::agg::plan::node::datum::sift_agg_key_generic;
use crate::agg::plan::node::datum::sift_agg_result_vec_type;
use crate::agg::plan::node::datum::sift_agg_type_native;
use crate::agg::plan::node::explain::sift_agg_deparse_planning;
use crate::agg::plan::pb::exports::sift_agg_float_factor_sum;
use crate::agg::plan::rewrites::offset_sums::sift_agg_collapse_offset_sums;
use crate::agg::plan::tail::rows_out::sift_agg_placeholder_strip_strict;
use crate::agg_core_b_ffi::shells_ext::sift_agg_osa_eligible;
use crate::ile::safety_pred::initplan_ok;
use crate::ile::safety_pred::lut_subplan_ok;

unsafe extern "C" {
    fn record_plan_function_dependency(root: *mut c_void, funcid: u32);
    fn psprintf(fmt: *const core::ffi::c_char, ...) -> *mut c_void;
}

fn make_node_s1(io: &S1Io) -> Result<u64, SiftError> {
    let k = io.i[0];
    let [a0, a1, a2, a3, a4, _] = io.a;
    let mut ap = SiftApArgs::default();
    match k {
        1 => {
            ap.u[1] = 12; // CaseWhen
            let n = make_node_op(&mut ap)?;
            fd_set_batch(
                n,
                [
                    (FD_CASEWHEN_EXPR, a0),
                    (FD_CASEWHEN_RESULT, a1),
                    (FD_CASEWHEN_LOCATION, io.i[1] as u64),
                ],
            );
            Ok(p2u(n))
        }
        2 => {
            ap.u[1] = 11; // CaseExpr
            let n = make_node_op(&mut ap)?;
            fd_set_batch(
                n,
                [
                    (FD_CASEEXPR_CASETYPE, a0),
                    (FD_CASEEXPR_CASECOLLID, a1),
                    (FD_CASEEXPR_ARGS, a2),
                    (FD_CASEEXPR_DEFRESULT, a3),
                ],
            );
            fd_set_batch(
                n,
                [
                    (FD_CASEEXPR_ARG, a4),
                    (FD_CASEEXPR_LOCATION, io.i[1] as u64),
                ],
            );
            Ok(p2u(n))
        }
        3 => {
            ap.u[1] = 13; // CoalesceExpr
            let n = make_node_op(&mut ap)?;
            fd_set_batch(
                n,
                [
                    (FD_COALESCEEXPR_COALESCETYPE, a0),
                    (FD_COALESCEEXPR_COALESCECOLLID, a2),
                    (FD_COALESCEEXPR_ARGS, a1),
                    (FD_COALESCEEXPR_LOCATION, io.i[1] as u64),
                ],
            );
            Ok(p2u(n))
        }
        4 => {
            ap.u[1] = 10; // BooleanTest
            let n = make_node_op(&mut ap)?;
            fd_set_batch(
                n,
                [
                    (FD_BOOLEANTEST_ARG, a0),
                    (FD_BOOLEANTEST_BOOLTESTTYPE, a1),
                    (FD_BOOLEANTEST_LOCATION, io.i[1] as u64),
                ],
            );
            Ok(p2u(n))
        }
        5 => {
            ap.u[1] = 9; // NullTest
            let n = make_node_op(&mut ap)?;
            fd_set_batch(
                n,
                [
                    (FD_NULLTEST_ARG, a0),
                    (FD_NULLTEST_NULLTESTTYPE, a1),
                    (FD_NULLTEST_LOCATION, (-1i64) as u64),
                ],
            );
            Ok(p2u(n))
        }
        6 => {
            ap.u[0] = 8; // makeTargetEntry
            ap.p[0] = u2p(a0);
            ap.i[0] = io.i[1];
            Ok(p2u(make_node_op(&mut ap)?))
        }
        8 => {
            let cp = ast_op(20, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            let fl = io.i[1];
            if a1 != 0 {
                fd_set(cp, FD_AGGREF_AGGFNOID, a1);
            }
            fd_set(cp, FD_AGGREF_AGGSTAR, u64::from((fl & 1) != 0));
            if (fl & 2) != 0 {
                fd_set(cp, FD_AGGREF_AGGFILTER, a2);
            }
            if (fl & 4) != 0 {
                fd_set_batch(cp, [(FD_AGGREF_ARGS, 0), (FD_AGGREF_AGGARGTYPES, 0)]);
            } else if (fl & 8) != 0 {
                let args = p2u(crate::agg::plan::host::inlines::sift_agg_arg_list(u2p(a3))?);
                let mut ta = SiftApArgs::default();
                ta.p[0] = u2p(a3);
                ap_op(100, &mut ta)?;
                let atypes = list_op(11, ptr::null_mut(), ptr::null_mut(), 0, ta.u[0])?.p[0];
                fd_set_batch(
                    cp,
                    [
                        (FD_AGGREF_ARGS, args),
                        (FD_AGGREF_AGGARGTYPES, p2u(atypes)),
                        (FD_AGGREF_INPUTCOLLID, ta.u[1]),
                    ],
                );
            } else if (fl & 16) != 0 {
                let args = u2p(fd_get(cp, FD_AGGREF_ARGS));
                let tle = u2p(list_q(1, args, 0, ptr::null_mut(), 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, a3);
                let mut ta = SiftApArgs::default();
                ta.p[0] = u2p(a3);
                ap_op(100, &mut ta)?;
                let atypes = list_op(11, ptr::null_mut(), ptr::null_mut(), 0, ta.u[0])?.p[0];
                fd_set(cp, FD_AGGREF_AGGARGTYPES, p2u(atypes));
            } else if (fl & 32) != 0 {
                let mut te = SiftApArgs::default();
                te.u[0] = 8;
                te.p[0] = u2p(a3);
                te.i[0] = 1;
                let tle = make_node_op(&mut te)?;
                let args = list_op(5, tle, ptr::null_mut(), 0, 0)?.p[0];
                let atypes = list_op(11, ptr::null_mut(), ptr::null_mut(), 0, 23)?.p[0];
                fd_set_batch(
                    cp,
                    [
                        (FD_AGGREF_ARGS, p2u(args)),
                        (FD_AGGREF_AGGARGTYPES, p2u(atypes)),
                    ],
                );
            } else if (fl & 128) != 0 {
                let args = u2p(fd_get(cp, FD_AGGREF_ARGS));
                let tle = u2p(list_q(1, args, 0, ptr::null_mut(), 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, a3);
            }
            if (fl & 64) != 0 {
                fd_set_batch(cp, [(FD_AGGREF_AGGTYPE, 20), (FD_AGGREF_AGGTRANSTYPE, 20)]);
            }
            let neg1 = (-1i64) as u64;
            fd_set_batch(cp, [(FD_AGGREF_AGGNO, neg1), (FD_AGGREF_AGGTRANSNO, neg1)]);
            Ok(p2u(cp))
        }
        _ => {
            ap.u[0] = 4; // makeFuncExpr
            ap.u[1] = a0;
            ap.u[2] = a1;
            ap.p[0] = u2p(a2);
            ap.u[3] = a3;
            ap.u[4] = a4;
            ap.i[0] = io.i[1];
            Ok(p2u(make_node_op(&mut ap)?))
        }
    }
}

pub(crate) fn ast_leaf(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [i0, i1, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match op {
        1 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a3);
            ap.u[1] = a1;
            ap.u[2] = a2;
            ap.i[0] = 14;
            ap.i[1] = i0;
            let _ = op_d(10, ap)?;
            Ok(0)
        }
        2 => Ok(list_q(2, u2p(a0), i0, ptr::null_mut(), 0)),
        3 => {
            ap.u[0] = 3;
            ap.u[1] = a0;
            ap_op(101, &mut ap)?;
            Ok(p2u(ap.p[0]))
        }
        4 => {
            ap.u[0] = 6;
            ap.u[1] = a0;
            ap_op(106, &mut ap)?;
            let len = ap.u[0] as u32;
            let dst = mem_op(
                7,
                u2p(a1),
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(len.max(1)),
                0,
                0,
            )?;
            if len > 0 {
                // SAFETY: `ap.p[0]` holds `len` bytes of detoasted varlena data; `dst` is freshly allocated.
                unsafe {
                    ptr::copy_nonoverlapping(ap.p[0].cast::<u8>(), dst.cast::<u8>(), len as usize)
                };
            }
            io.out[1] = u64::from(len);
            Ok(p2u(dst))
        }
        5 => {
            if a1 == 0 {
                Ok(fd_get(u2p(a0), FD_CONST_CONSTVALUE))
            } else {
                ap.u[0] = 9;
                ap.u[1] = a0;
                ap_op(106, &mut ap)?;
                Ok(ap.d[0].to_bits())
            }
        }
        6 => {
            ap.u[0] = 12;
            ap.u[1] = a0;
            ap.i[0] = i0;
            ap_op(107, &mut ap)?;
            io.out[1] = ap.i[0] as u64;
            Ok(ap.u[0])
        }
        7 => {
            let [arg, bt] = fd_batch(u2p(a0), [FD_BOOLEANTEST_ARG, FD_BOOLEANTEST_BOOLTESTTYPE]);
            io.out[1] = arg;
            Ok(bt)
        }
        8 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.i[0] = i0;
            let r = op_d(1, ap)?;
            io.out[1] = r.u[1];
            io.out[2] = r.u[2];
            Ok(r.u[0])
        }
        9 => {
            if i0 == 0 {
                ap.u[0] = 0;
                ap.u[1] = a0;
                ap_op(107, &mut ap)?;
                let (arr, et) = (ap.p[0], ap.u[0]);
                let mut ti = SiftApArgs::default();
                ti.u[0] = 0;
                ti.u[1] = et;
                ap_op(101, &mut ti)?;
                let mut da = SiftApArgs::default();
                da.u[0] = 1;
                da.p[0] = arr;
                da.u[1] = et;
                da.i[0] = ti.i[0];
                da.i[1] = ti.u[0] as i64;
                da.i[2] = ti.u[1] as i64;
                ap_op(107, &mut da)?;
                io.out[1] = p2u(da.p[1]);
                io.out[2] = (da.i[0] as u32 as u64) | (et << 32);
                io.out[3] = p2u(arr);
                Ok(p2u(da.p[0]))
            } else {
                let _ = mem_op(3, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let _ = mem_op(3, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                if a2 != a3 {
                    let _ = mem_op(3, u2p(a2), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                }
                Ok(0)
            }
        }
        10 => {
            crate::agg::plan::host::inlines::sift_bytes_put(u2p(a0), u2p(a1), a2 as u32)?;
            Ok(0)
        }
        11 => {
            ap.u[0] = 2;
            ap_q(10, &mut ap);
            let (iv_ov, idxv) = (ap.u[6], ap.u[7] & 0xFFFF_FFFF);
            let mut g3 = SiftApArgs::default();
            g3.u[0] = 3;
            ap_q(10, &mut g3);
            let utf8 = ((g3.u[4] >> 16) & 1) != 0;
            let maxl = (g3.u[4] >> 24) & 0xFF;
            io.out[1] = iv_ov;
            io.out[2] = idxv;
            Ok(u64::from(utf8 || maxl == 1))
        }
        16 => match i0 {
            1 => Ok(fd_get(
                u2p(a0),
                if i1 == 0 {
                    FD_RELABELTYPE_ARG
                } else {
                    FD_RELABELTYPE_RESULTTYPE
                },
            )),
            2 => {
                if a0 == 0 || node_tags(u2p(a0), false).1 != 7 {
                    return Ok(0);
                }
                let [nl, ty] = fd_batch(u2p(a0), [FD_CONST_CONSTISNULL, FD_CONST_CONSTTYPE]);
                if nl != 0 || ty != 1186 {
                    return Ok(0);
                }
                ap.u[0] = 12;
                ap.p[0] = u2p(a0);
                ap_q(11, &mut ap);
                Ok(u64::from(ap.u[1] == 0 && ap.u[2] == 0 && ap.u[3] == 0))
            }
            3 => {
                let v = ast_op(6, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0];
                if v != 0 {
                    return Ok(1);
                }
                Ok(ast_op(13, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0])
            }
            4 => tfn(
                1,
                if i1 == 0 {
                    initplan_ok as *mut c_void
                } else {
                    lut_subplan_ok as *mut c_void
                },
                &[a0, a1],
            ),
            5 => {
                let pids = u2p(fd_get(u2p(a0), FD_SUBPLAN_PARAMIDS));
                Ok(if i1 < 0 {
                    list_q(0, pids, 0, ptr::null_mut(), 0)
                } else {
                    list_q(2, pids, i1, ptr::null_mut(), 0)
                })
            }
            6 => {
                if a0 == 0 {
                    return Ok(0);
                }
                let es = u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE));
                let ps = if es.is_null() {
                    ptr::null_mut()
                } else {
                    u2p(fd_get(es, FD_ESTATE_ES_PLANNEDSTMT))
                };
                if ps.is_null() {
                    return Ok(0);
                }
                let [slt, uht, te, pp, args, sp, pid] = fd_batch(
                    u2p(a1),
                    [
                        FD_SUBPLAN_SUBLINKTYPE,
                        FD_SUBPLAN_USEHASHTABLE,
                        FD_SUBPLAN_TESTEXPR,
                        FD_SUBPLAN_PARPARAM,
                        FD_SUBPLAN_ARGS,
                        FD_SUBPLAN_SETPARAM,
                        FD_SUBPLAN_PLAN_ID,
                    ],
                );
                let sps = u2p(fd_get(ps, FD_PLANNEDSTMT_SUBPLANS));
                let pid_i = pid as i64;
                if slt != 2
                    || uht == 0
                    || te == 0
                    || pp != 0
                    || args != 0
                    || sp != 0
                    || pid_i < 1
                    || pid_i > list_q(0, sps, 0, ptr::null_mut(), 0) as i64
                {
                    return Ok(0);
                }
                let pl = u2p(list_q(1, sps, pid_i - 1, ptr::null_mut(), 0));
                Ok(bms_q(0, u2p(fd_get(pl, FD_PLAN_EXTPARAM)), ptr::null(), 0))
            }
            7 => {
                let cv = fd_get(u2p(a0), FD_CONST_CONSTVALUE);
                if a1 == 0 {
                    Ok(cv)
                } else {
                    ap.u[0] = 6;
                    ap.u[1] = cv;
                    ap_op(106, &mut ap)?;
                    Ok(p2u(ap.p[1]))
                }
            }
            _ => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap_op(201, &mut ap)?;
                Ok(ap.u[0])
            }
        },
        19 => {
            let v = ast_op(20, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            ap.u[0] = 1;
            ap.u[1] = fd_get(v, FD_VAR_VARTYPE);
            ap_op(101, &mut ap)?;
            fd_set_batch(
                v,
                [
                    (FD_VAR_VARNO, a1),
                    (FD_VAR_VARNOSYN, a1),
                    (FD_VAR_VARATTNO, i0 as u64),
                    (FD_VAR_VARATTNOSYN, i0 as u64),
                ],
            );
            fd_set(v, FD_VAR_VARTYPE, ap.u[0]);
            Ok(p2u(v))
        }
        20 => {
            if i0 == 0 {
                Ok(fd_get(u2p(a0), FD_SIFTAGGRESOLVER_ELEM_RELID))
            } else {
                let [cfn, ctx] =
                    fd_batch(u2p(a0), [FD_SIFTAGGRESOLVER_COLUMN, FD_SIFTAGGRESOLVER_CTX]);
                let ok = tfn(4, u2p(cfn), &[ctx, a1, 1, a2])?;
                if ok != 0 {
                    io.out[1] =
                        crate::agg::plan::host::inlines::sift_agg_col_input_attno(u2p(a2)) as u64;
                }
                Ok(ok)
            }
        }
        21 => match i0 {
            0 => {
                let nat = tfn(5, sift_agg_type_native as *mut c_void, &[a0])?;
                io.out[1] = if nat != 0 {
                    tfn(60, sift_agg_result_vec_type as *mut c_void, &[a0])?
                } else {
                    0
                };
                Ok(nat)
            }
            1 => {
                ap.u[0] = 0;
                ap.u[1] = a0;
                ap_op(101, &mut ap)?;
                Ok(((ap.i[0] as u16) as u64) | ((ap.u[0] & 1) << 16))
            }
            2 => tfn(1, sift_agg_key_generic as *mut c_void, &[a0, a1]),
            3 => Ok(u64::from(
                crate::agg::plan::host::inlines::sift_agg_kind_distinct(a0),
            )),
            4 => tfn(21, sift_agg_collapse_offset_sums as *mut c_void, &[a0]),
            5 => {
                ap.u[0] = 16;
                ap.p[0] = u2p(a0);
                let cp = make_node_op(&mut ap)?;
                fd_set(cp, FD_TARGETENTRY_EXPR, a1);
                Ok(p2u(cp))
            }
            6 => {
                if i1 < 0 {
                    Ok(fd_get(u2p(a0), FD_PATHTARGET_EXPRS))
                } else {
                    let sgr = fd_get(u2p(a0), FD_PATHTARGET_SORTGROUPREFS);
                    Ok(if sgr != 0 {
                        ap_host::arr_rw(u2p(sgr), 4, i1 as u64, false, 0)
                    } else {
                        0
                    })
                }
            }
            7 => {
                ap.u[0] = 7;
                ap_q(10, &mut ap);
                Ok((ap.u[0] >> 16) & 0xFFFF)
            }
            8 => {
                ap.u[0] = 6;
                ap.u[1] = fd_get(u2p(a0), FD_CONST_CONSTVALUE);
                ap_op(107, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            9 => {
                let [nxt, ks] = fd_batch(
                    u2p(a0),
                    [FD_SIFTAGGSCOPEROUTE_NEXT, FD_SIFTAGGSCOPEROUTE_KEYS],
                );
                io.out[1] = ks;
                Ok(nxt)
            }
            _ => Ok(u64::from(
                crate::agg::plan::host::inlines::sift_agg_col_same(u2p(a0), u2p(a1)),
            )),
        },
        25 => {
            if i0 == 1 {
                let dep = tfn(24, sift_agg_deparse_planning as *mut c_void, &[a0, a1, 1])?;
                let mut sa = SiftApArgs::default();
                sa.u[0] = 5;
                // Format "%s: %s" in Rust and pstrdup via mem_op(4)
                let s1 = if dep == 0 {
                    ""
                } else {
                    unsafe { core::ffi::CStr::from_ptr(u2p(dep).cast()) }
                        .to_str()
                        .unwrap_or("")
                };
                let s2 = if a2 == 0 {
                    ""
                } else {
                    unsafe { core::ffi::CStr::from_ptr(u2p(a2).cast()) }
                        .to_str()
                        .unwrap_or("")
                };
                let mut msg = format!("{s1}: {s2}");
                msg.push('\0');
                let p = mem_op(
                    4,
                    msg.as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?;
                Ok(p2u(p))
            } else {
                ap.u[1] = a0;
                ap.p[0] = u2p(a2);
                let r = op_d(2, ap)?;
                io.out[1] = p2u(r.p[0]);
                Ok(r.u[0])
            }
        }
        26 => match i0 {
            0 => {
                let [da, dd, lvl, spl] = fd_batch(
                    u2p(a1),
                    [
                        FD_AGGREF_AGGDIRECTARGS,
                        FD_AGGREF_AGGDISTINCT,
                        FD_AGGREF_AGGLEVELSUP,
                        FD_AGGREF_AGGSPLIT,
                    ],
                );
                io.out[1] = da;
                io.out[2] = list_q(0, u2p(dd), 0, ptr::null_mut(), 0);
                let ffs = tfn(0, sift_agg_float_factor_sum as *mut c_void, &[a1])? != 0;
                let osa = tfn(0, sift_agg_osa_eligible as *mut c_void, &[a1])?;
                Ok(u64::from(lvl != 0 || spl != 0 || ffs) | (osa << 1))
            }
            5 => {
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let mut g7 = SiftApArgs::default();
                g7.u[0] = 7;
                ap_q(10, &mut g7);
                let mut hm = SiftApArgs::default();
                hm.u[0] = 9;
                ap_op(201, &mut hm)?;
                io.out[1] = g7.u[1] & 0xFFFF;
                io.out[2] = (g7.u[1] >> 16) & 0xFFFF;
                io.out[3] = g0.i[0] as u64;
                Ok(hm.u[0])
            }
            1 => {
                let jv = tfn(24, sift_agg_plan_json_vars as *mut c_void, &[a0, a2, 1])?;
                let st = tfn(21, sift_agg_placeholder_strip_strict as *mut c_void, &[jv])?;
                fd_set(u2p(a1), FD_TARGETENTRY_EXPR, st);
                Ok(st)
            }
            3 => tfn(
                4,
                sift_agg_plan_read_column as *mut c_void,
                &[a0, a1, 1, a2],
            ),
            4 => {
                let root = fd_get(u2p(a0), FD_AGGPLAN_ROOT);
                tfn(
                    40,
                    record_plan_function_dependency as *mut c_void,
                    &[root, a1],
                )?;
                Ok(0)
            }
            7 => Ok(fd_get(u2p(a0), FD_AGGPLAN_GEN_VARS)),
            8 => {
                fd_set(u2p(a0), FD_AGGPLAN_GEN_VARS, a1);
                Ok(0)
            }
            _ => {
                fd_set(u2p(a0), FD_TARGETENTRY_EXPR, a1);
                Ok(0)
            }
        },
        100 => {
            if a2 != 0 {
                ap.u[0] = 6;
                ap.u[1] = a0;
                ap.u[2] = a4;
                ap.i[0] = i0;
                Ok(p2u(make_node_op(&mut ap)?))
            } else {
                let val = if a5 != 0 {
                    let mut ca = SiftApArgs::default();
                    ca.u[0] = 16;
                    ca.i[0] = 5;
                    ca.i[1] = a1 as i64;
                    ap_op(106, &mut ca)?;
                    ca.u[0]
                } else {
                    a1
                };
                ap.u[0] = 2;
                ap.u[1] = a0;
                ap.u[2] = a4;
                ap.u[3] = val;
                ap.u[4] = 0;
                ap.u[5] = u64::from(a3 != 0);
                ap.i[0] = i0;
                ap.i[1] = i1;
                Ok(p2u(make_node_op(&mut ap)?))
            }
        }
        101 => {
            ap.u[0] = 1;
            ap.u[1] = a0;
            ap.u[2] = a1;
            ap.u[3] = a2;
            ap.i[0] = i0;
            ap.i[1] = i1;
            Ok(p2u(make_node_op(&mut ap)?))
        }
        102 => {
            let opno = if a0 != 0 {
                a0
            } else {
                let mut oa = SiftApArgs::default();
                oa.u[0] = 7;
                oa.p[0] = u2p(a5);
                oa.u[1] = i0 as u64;
                oa.u[2] = i1 as u64;
                ap_op(102, &mut oa)?;
                oa.u[0]
            };
            ap.u[0] = 3;
            ap.u[1] = opno;
            ap.u[2] = a1;
            ap.u[3] = 0;
            ap.u[4] = a4;
            ap.p[0] = u2p(a2);
            ap.p[1] = u2p(a3);
            ap.i[0] = 1;
            Ok(p2u(make_node_op(&mut ap)?))
        }
        103 => make_node_s1(io),
        104 => match i0 {
            0 => Ok(p2u(list_op(
                10,
                ptr::null_mut(),
                ptr::null_mut(),
                a0 as i32 as i64,
                0,
            )?
            .p[0])),
            1 => {
                let mut l = u2p(a0);
                for x in [a1, a2, a3, a4, a5] {
                    l = list_op(1, l, ptr::null_mut(), x as i32 as i64, 0)?.p[0];
                }
                Ok(p2u(l))
            }
            2 => Ok(p2u(list_op(6, u2p(a0), u2p(a1), 0, 0)?.p[0])),
            3 => Ok(p2u(list_op(0, u2p(a0), u2p(a1), 0, 0)?.p[0])),
            5 => Ok(p2u(list_op(5, u2p(a0), ptr::null_mut(), 0, 0)?.p[0])),
            6 => Ok(p2u(list_op(15, u2p(a0), u2p(a1), 0, 0)?.p[0])),
            7 => Ok(p2u(list_op(12, u2p(a0), ptr::null_mut(), 0, 0)?.p[0])),
            8 => Ok(p2u(list_op(
                1,
                u2p(a0),
                ptr::null_mut(),
                a1 as i32 as i64,
                0,
            )?
            .p[0])),
            9 => {
                let _ = list_op(28, u2p(a0), ptr::null_mut(), 0, 0)?;
                Ok(0)
            }
            _ => Ok(p2u(ast_op(
                if a1 == 0 {
                    26
                } else if a1 == 1 {
                    27
                } else {
                    21
                },
                u2p(a0),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
                0,
            )?
            .p[0])),
        },
        105 => {
            ap.p[0] = u2p(a0);
            ap.u[1] = a1;
            ap.u[2] = a2;
            ap.i[0] = i0;
            Ok(p2u(op_d(0, ap)?.p[0]))
        }
        106 => match i0 {
            0 => Ok(bms_q(2, u2p(a0), ptr::null(), i1)),
            1 => Ok(p2u(bms_op(1, u2p(a0), ptr::null_mut(), i1, 0)?)),
            2 => {
                let _ = bms_op(11, u2p(a0), ptr::null_mut(), 0, 0)?;
                Ok(0)
            }
            3 => Ok(bms_q(3, u2p(a0), ptr::null(), i1)),
            4 => Ok(p2u(bms_op(6, u2p(a0), u2p(a1), 0, 0)?)),
            5 => Ok(p2u(bms_op(5, u2p(a0), u2p(a1), 0, 0)?)),
            6 => Ok(bms_q(8, u2p(a0), u2p(a1), 0)),
            7 => Ok(bms_q(9, u2p(a0), ptr::null(), 0)),
            8 => Ok(bms_q(1, u2p(a0), ptr::null(), 0)),
            9 => Ok(bms_q(4, u2p(a0), ptr::null(), 0)),
            10 => Ok(p2u(list_op(27, u2p(a0), ptr::null_mut(), i1, 0)?.p[0])),
            11 => Ok(list_q(7, u2p(a0), i1, ptr::null_mut(), 0)),
            12 => Ok(p2u(ast_op(
                45,
                u2p(a0),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                i1,
                0,
            )?
            .p[0])),
            13 => Ok(ast_op(4, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
            14 => Ok(p2u(ast_op(
                43,
                u2p(a1),
                u2p(a0),
                ptr::null_mut(),
                0,
                0,
                0,
                0,
            )?
            .p[0])),
            15 => tfn(21, sift_agg_plain_var as *mut c_void, &[a0]),
            _ => Ok(bms_q(0, u2p(a0), ptr::null(), 0)),
        },
        _ => Ok(0),
    }
}
