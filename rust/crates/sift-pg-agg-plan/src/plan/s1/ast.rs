//! Core `s1_ast` leaf ops (`1..=26`, `100..=106`) over `ap_host`.

use crate::plan::host::inlines::{
    copy_string, guc_args, host_op, new_node, pack, read_fields, scalar_op, unary_ast,
};
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_d, p2u, tfn, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, ap_q, ast_op, bms_op, bms_q, fd_batch, fd_get, fd_set, fd_set_batch, list_length,
    list_op, list_ptr, list_q, make_node_op, mem_op, node_tags, read,
};
use crate::plan::host::fields::*;
use crate::plan::s1::host::S1Io;

use crate::hooks::sift_agg_osa_eligible;
use crate::ile::safety_pred::initplan_ok;
use crate::ile::safety_pred::lut_subplan_ok;
use crate::plan::cte::exports::sift_agg_plan_read_column;
use crate::plan::node::datum::sift_agg_key_generic;
use crate::plan::node::datum::sift_agg_result_vec_type;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::sift_agg_float_factor_sum;
use crate::plan::rewrites::offset_sums::sift_agg_collapse_offset_sums;
use crate::plan::tail::rows_out::sift_agg_placeholder_strip_strict;

unsafe extern "C" {
    fn record_plan_function_dependency(root: *mut c_void, funcid: u32);
    fn psprintf(fmt: *const core::ffi::c_char, ...) -> *mut c_void;
}

fn make_node_s1(io: &S1Io) -> Result<u64, SiftError> {
    let k = io.i[0];
    let [a0, a1, a2, a3, a4, _] = io.a;
    let mut ap = SiftApArgs::default();
    match k {
        1 => new_node(
            12,
            [
                (FD_CASEWHEN_EXPR, a0),
                (FD_CASEWHEN_RESULT, a1),
                (FD_CASEWHEN_LOCATION, io.i[1] as u64),
            ],
        )
        .map(|node| p2u(node)),
        2 => {
            let n = new_node(
                11,
                [
                    (FD_CASEEXPR_CASETYPE, a0),
                    (FD_CASEEXPR_CASECOLLID, a1),
                    (FD_CASEEXPR_ARGS, a2),
                    (FD_CASEEXPR_DEFRESULT, a3),
                ],
            )?;
            fd_set_batch(
                n,
                [
                    (FD_CASEEXPR_ARG, a4),
                    (FD_CASEEXPR_LOCATION, io.i[1] as u64),
                ],
            );
            Ok(p2u(n))
        }
        3 => new_node(
            13,
            [
                (FD_COALESCEEXPR_COALESCETYPE, a0),
                (FD_COALESCEEXPR_COALESCECOLLID, a2),
                (FD_COALESCEEXPR_ARGS, a1),
                (FD_COALESCEEXPR_LOCATION, io.i[1] as u64),
            ],
        )
        .map(|node| p2u(node)),
        4 | 5 => {
            let (tag, arg, kind, location, offset) = if k == 4 {
                (
                    10,
                    FD_BOOLEANTEST_ARG,
                    FD_BOOLEANTEST_BOOLTESTTYPE,
                    FD_BOOLEANTEST_LOCATION,
                    io.i[1],
                )
            } else {
                (
                    9,
                    FD_NULLTEST_ARG,
                    FD_NULLTEST_NULLTESTTYPE,
                    FD_NULLTEST_LOCATION,
                    -1,
                )
            };
            new_node(tag, [(arg, a0), (kind, a1), (location, offset as u64)]).map(|node| p2u(node))
        }
        6 => {
            ap.u[0] = 8; // makeTargetEntry
            ap.p[0] = u2p(a0);
            ap.i[0] = io.i[1];
            Ok(p2u(make_node_op(&mut ap)?))
        }
        8 => {
            let cp = unary_ast(20, u2p(a0), 0)?.p[0];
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
                let args = p2u(crate::plan::host::inlines::sift_agg_arg_list(u2p(a3))?);
                let mut ta = SiftApArgs::default();
                host_op!(ta, 100, p = [u2p(a3)])?;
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
                let args = u2p(read::agg_args(cp as u64));
                let tle = u2p(list_ptr(args, 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, a3);
                let mut ta = SiftApArgs::default();
                host_op!(ta, 100, p = [u2p(a3)])?;
                let atypes = list_op(11, ptr::null_mut(), ptr::null_mut(), 0, ta.u[0])?.p[0];
                fd_set(cp, FD_AGGREF_AGGARGTYPES, p2u(atypes));
            } else if (fl & 32) != 0 {
                let mut te = SiftApArgs::default();
                pack!(te, u = [8], p = [u2p(a3)], i = [1]);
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
                let args = u2p(read::agg_args(cp as u64));
                let tle = u2p(list_ptr(args, 0));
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

pub fn ast_leaf(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [i0, i1, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match op {
        1 => {
            pack!(ap, p = [u2p(a0), u2p(a3)], u[1] = [a1, a2], i = [14, i0]);
            let _ = op_d(10, ap)?;
            Ok(0)
        }
        2 => Ok(list_q(2, u2p(a0), i0, ptr::null_mut(), 0)),
        3 => {
            host_op!(ap, 101, u = [3, a0])?;
            Ok(p2u(ap.p[0]))
        }
        4 => {
            host_op!(ap, 106, u = [6, a0])?;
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
                Ok(read::const_value(a0))
            } else {
                host_op!(ap, 106, u = [9, a0])?;
                Ok(ap.d[0].to_bits())
            }
        }
        6 => {
            host_op!(ap, 107, u = [12, a0], i = [i0])?;
            io.out[1] = ap.i[0] as u64;
            Ok(ap.u[0])
        }
        7 => {
            let [arg, bt] = fd_batch(u2p(a0), [FD_BOOLEANTEST_ARG, FD_BOOLEANTEST_BOOLTESTTYPE]);
            io.out[1] = arg;
            Ok(bt)
        }
        8 => {
            pack!(ap, p = [a0, a1, a2].map(u2p), i = [i0]);
            let r = op_d(1, ap)?;
            io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
            Ok(r.u[0])
        }
        9 => {
            if i0 == 0 {
                host_op!(ap, 107, u = [0, a0])?;
                let (arr, et) = (ap.p[0], ap.u[0]);
                let da = crate::plan::host::inlines::array_elements(arr, et)?;
                io.out[1..4].copy_from_slice(&[
                    p2u(da.p[1]),
                    (da.i[0] as u32 as u64) | (et << 32),
                    p2u(arr),
                ]);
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
            crate::plan::host::inlines::sift_bytes_put(u2p(a0), u2p(a1), a2 as u32)?;
            Ok(0)
        }
        11 => {
            let layout = sift_pg_sys::pg_layout();
            let iv_ov =
                u64::from(layout.inner_var as u32) | (u64::from(layout.outer_var as u32) << 32);
            let idxv = u64::from(layout.index_var as u32);
            let g3 = guc_args(3);
            let utf8 = ((g3.u[4] >> 16) & 1) != 0;
            let maxl = (g3.u[4] >> 24) & 0xFF;
            io.out[1..3].copy_from_slice(&[iv_ov, idxv]);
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
                let v = unary_ast(6, u2p(a0), 0)?.u[0];
                if v != 0 {
                    return Ok(1);
                }
                Ok(unary_ast(13, u2p(a0), 0)?.u[0])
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
                    list_length(pids)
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
                read_fields!(
                    u2p(a1),
                    slt = FD_SUBPLAN_SUBLINKTYPE,
                    uht = FD_SUBPLAN_USEHASHTABLE,
                    te = FD_SUBPLAN_TESTEXPR,
                    pp = FD_SUBPLAN_PARPARAM,
                    args = FD_SUBPLAN_ARGS,
                    sp = FD_SUBPLAN_SETPARAM,
                    pid = FD_SUBPLAN_PLAN_ID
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
                    || pid_i > list_length(sps) as i64
                {
                    return Ok(0);
                }
                let pl = u2p(list_ptr(sps, pid_i - 1));
                Ok(bms_q(0, u2p(fd_get(pl, FD_PLAN_EXTPARAM)), ptr::null(), 0))
            }
            7 => {
                let cv = read::const_value(a0);
                if a1 == 0 {
                    Ok(cv)
                } else {
                    host_op!(ap, 106, u = [6, cv])?;
                    Ok(p2u(ap.p[1]))
                }
            }
            _ => {
                host_op!(ap, 201, u = [10], p = [u2p(a0), u2p(a1)])?;
                Ok(ap.u[0])
            }
        },
        19 => {
            let v = unary_ast(20, u2p(a0), 0)?.p[0];
            host_op!(ap, 101, u = [1, read::var_type(v as u64)])?;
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
                        crate::plan::host::inlines::sift_agg_col_input_attno(u2p(a2)) as u64;
                }
                Ok(ok)
            }
        }
        21 => match i0 {
            0 => {
                let nat = u64::from(crate::plan::node::datum::type_native(a0 as u32)?);
                io.out[1] = if nat != 0 {
                    tfn(60, sift_agg_result_vec_type as *mut c_void, &[a0])?
                } else {
                    0
                };
                Ok(nat)
            }
            1 => {
                host_op!(ap, 101, u = [0, a0])?;
                Ok(((ap.i[0] as u16) as u64) | ((ap.u[0] & 1) << 16))
            }
            2 => tfn(1, sift_agg_key_generic as *mut c_void, &[a0, a1]),
            3 => Ok(u64::from(
                crate::plan::host::inlines::sift_agg_kind_distinct(a0),
            )),
            4 => tfn(21, sift_agg_collapse_offset_sums as *mut c_void, &[a0]),
            5 => {
                pack!(ap, u = [16], p = [u2p(a0)]);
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
                host_op!(ap, 107, u = [6, read::const_value(a0)])?;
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
            _ => Ok(u64::from(crate::plan::host::inlines::sift_agg_col_same(
                u2p(a0),
                u2p(a1),
            ))),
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
                let p = copy_string(msg.as_ptr().cast_mut().cast())?;
                Ok(p2u(p))
            } else {
                pack!(ap, u[1] = [a0], p = [u2p(a2)]);
                let r = op_d(2, ap)?;
                io.out[1] = p2u(r.p[0]);
                Ok(r.u[0])
            }
        }
        26 => match i0 {
            0 => {
                read_fields!(
                    u2p(a1),
                    da = FD_AGGREF_AGGDIRECTARGS,
                    dd = FD_AGGREF_AGGDISTINCT,
                    lvl = FD_AGGREF_AGGLEVELSUP,
                    spl = FD_AGGREF_AGGSPLIT
                );
                io.out[1..3].copy_from_slice(&[da, list_length(u2p(dd))]);
                let ffs = tfn(0, sift_agg_float_factor_sum as *mut c_void, &[a1])? != 0;
                let osa = tfn(0, sift_agg_osa_eligible as *mut c_void, &[a1])?;
                Ok(u64::from(lvl != 0 || spl != 0 || ffs) | (osa << 1))
            }
            5 => {
                let g0 = guc_args(0);
                let g7 = guc_args(7);
                let hm = scalar_op(201, &[9])?;
                io.out[1..4].copy_from_slice(&[
                    g7.u[1] & 0xFFFF,
                    (g7.u[1] >> 16) & 0xFFFF,
                    g0.i[0] as u64,
                ]);
                Ok(hm.u[0])
            }
            1 => {
                let jv =
                    crate::plan::cte::cols_api::plan_json_vars_or_test_rs(a0, a2, true, false)?;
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
                    host_op!(ca, 106, u = [16], i = [5, a1 as i64])?;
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
                host_op!(oa, 102, u = [7, i0 as u64, i1 as u64], p = [u2p(a5)])?;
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
            pack!(ap, p = [u2p(a0)], u[1] = [a1, a2], i = [i0]);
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
            12 => Ok(p2u(unary_ast(45, u2p(a0), i1)?.p[0])),
            13 => Ok(unary_ast(4, u2p(a0), 0)?.u[0]),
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
            15 => Ok(crate::plan::bridge::ast_helpers::plain_var_impl(a0)),
            _ => Ok(bms_q(0, u2p(a0), ptr::null(), 0)),
        },
        _ => Ok(0),
    }
}
