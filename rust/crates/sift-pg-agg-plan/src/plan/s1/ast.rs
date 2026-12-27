//! Core `s1_ast` leaf ops (`1..=26`, `100..=106`) over `ap_host`.

use crate::plan::host::inlines::{copy_string, new_node, pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_d, p2u, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr, node_tags, read,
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
    fn record_plan_function_dependency(root: *mut sift_abi::HostPlannerInfo, funcid: u32);
    fn psprintf(fmt: *const core::ffi::c_char, ...) -> *mut c_void;
}

fn make_node_s1(io: &S1Io) -> Result<u64, SiftError> {
    let k = io.i[0];
    let [a0, a1, a2, a3, a4, _] = io.a;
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
        6 => Ok(p2u(pg_leaf::target_entry(
            u2p(a0),
            io.i[1],
            core::ptr::null_mut(),
            0,
            0,
        )?)),
        8 => {
            let cp = pg_leaf::ast_copy(u2p(a0))?;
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
                let ta = pg_leaf::expression_info(u2p(a3))?;
                let atypes = pg_leaf::oid_list(ta.ty)?;
                fd_set_batch(
                    cp,
                    [
                        (FD_AGGREF_ARGS, args),
                        (FD_AGGREF_AGGARGTYPES, p2u(atypes)),
                        (FD_AGGREF_INPUTCOLLID, ta.collation),
                    ],
                );
            } else if (fl & 16) != 0 {
                let args = u2p(read::agg_args(cp as u64));
                let tle = u2p(list_ptr(args.cast(), 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, a3);
                let ta = pg_leaf::expression_info(u2p(a3))?;
                let atypes = pg_leaf::oid_list(ta.ty)?;
                fd_set(cp, FD_AGGREF_AGGARGTYPES, p2u(atypes));
            } else if (fl & 32) != 0 {
                let tle = pg_leaf::target_entry(u2p(a3), 1, core::ptr::null_mut(), 0, 0)?;
                let args = pg_leaf::list1(tle)?;
                let atypes = pg_leaf::oid_list(23)?;
                fd_set_batch(
                    cp,
                    [
                        (FD_AGGREF_ARGS, p2u(args)),
                        (FD_AGGREF_AGGARGTYPES, p2u(atypes)),
                    ],
                );
            } else if (fl & 128) != 0 {
                let args = u2p(read::agg_args(cp as u64));
                let tle = u2p(list_ptr(args.cast(), 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, a3);
            }
            if (fl & 64) != 0 {
                fd_set_batch(cp, [(FD_AGGREF_AGGTYPE, 20), (FD_AGGREF_AGGTRANSTYPE, 20)]);
            }
            let neg1 = (-1i64) as u64;
            fd_set_batch(cp, [(FD_AGGREF_AGGNO, neg1), (FD_AGGREF_AGGTRANSNO, neg1)]);
            Ok(p2u(cp))
        }
        _ => Ok(p2u(pg_leaf::make_func(a0, a1, u2p(a2), a3, a4, io.i[1])?)),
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
        2 => Ok(crate::plan::host::client::list_int(u2p(a0).cast(), i0)),
        3 => {
            let ap = crate::plan::host::inlines::sift_op_strategies(a0)?;
            Ok(p2u(ap))
        }
        4 => {
            let ap = pg_leaf::packed_bytes(a0)?;
            let len = ap.len as u32;
            let dst = pg_leaf::context_alloc(u2p(a1), u64::from(len.max(1)))?;
            if len > 0 {
                // SAFETY: `ap.data` holds `len` bytes of detoasted varlena data; `dst` is freshly allocated.
                unsafe {
                    ptr::copy_nonoverlapping(ap.data.cast::<u8>(), dst.cast::<u8>(), len as usize)
                };
            }
            io.out[1] = u64::from(len);
            Ok(p2u(dst))
        }
        5 => {
            if a1 == 0 {
                Ok(read::const_value(a0))
            } else {
                let ap = pg_leaf::widen(a0)?;
                Ok(ap.to_bits())
            }
        }
        6 => {
            let ap = pg_leaf::numeric_key(a0, 0, i0)?;
            io.out[1] = ap.lo as u64;
            Ok(ap.key)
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
                let ap = pg_leaf::array_info(a0)?;
                let (arr, et) = (ap.array, ap.element);
                let da = crate::plan::host::inlines::array_elements(arr, et)?;
                io.out[1..4].copy_from_slice(&[
                    p2u(da.nulls),
                    (da.count as u32 as u64) | (et << 32),
                    p2u(arr),
                ]);
                Ok(p2u(da.values))
            } else {
                let _ = pg_leaf::free(u2p(a0))?;
                let _ = pg_leaf::free(u2p(a1))?;
                if a2 != a3 {
                    let _ = pg_leaf::free(u2p(a2))?;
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
            let g3 = crate::plan::host::snapshot::planner_constants();
            let utf8 = ((g3.encoding >> 16) & 1) != 0;
            let maxl = (g3.encoding >> 24) & 0xFF;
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
                let interval = inspect::interval(u2p(a0));
                Ok(u64::from(
                    interval.month == 0 && interval.day == 0 && interval.time == 0,
                ))
            }
            3 => {
                let v = pg_leaf::ast_volatile(u2p(a0))?;
                if v != 0 {
                    return Ok(1);
                }
                Ok(pg_leaf::ast_returns_set(u2p(a0))?)
            }
            4 => invoke::bool_ptr_ptr(
                if i1 == 0 {
                    initplan_ok as *mut c_void
                } else {
                    lut_subplan_ok as *mut c_void
                },
                a0,
                a1,
            ),
            5 => {
                let pids = u2p(fd_get(u2p(a0), FD_SUBPLAN_PARAMIDS));
                Ok(if i1 < 0 {
                    list_length(pids.cast())
                } else {
                    crate::plan::host::client::list_int(pids.cast(), i1)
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
                    || pid_i > list_length(sps.cast()) as i64
                {
                    return Ok(0);
                }
                let pl = u2p(list_ptr(sps.cast(), pid_i - 1));
                Ok(u64::from(u2p(fd_get(pl, FD_PLAN_EXTPARAM)).is_null()))
            }
            7 => {
                let cv = read::const_value(a0);
                if a1 == 0 {
                    Ok(cv)
                } else {
                    let ap = pg_leaf::packed_bytes(cv)?;
                    Ok(p2u(ap.packed))
                }
            }
            _ => {
                let ap = pg_leaf::parallel_safe(u2p(a0), u2p(a1))?;
                Ok(ap)
            }
        },
        19 => {
            let v = pg_leaf::ast_copy(u2p(a0))?;
            let ap = pg_leaf::type_base(read::var_type(v as u64) as u32)?;
            fd_set_batch(
                v,
                [
                    (FD_VAR_VARNO, a1),
                    (FD_VAR_VARNOSYN, a1),
                    (FD_VAR_VARATTNO, i0 as u64),
                    (FD_VAR_VARATTNOSYN, i0 as u64),
                ],
            );
            fd_set(v, FD_VAR_VARTYPE, ap);
            Ok(p2u(v))
        }
        20 => {
            if i0 == 0 {
                Ok(fd_get(u2p(a0), FD_SIFTAGGRESOLVER_ELEM_RELID))
            } else {
                let [cfn, ctx] =
                    fd_batch(u2p(a0), [FD_SIFTAGGRESOLVER_COLUMN, FD_SIFTAGGRESOLVER_CTX]);
                let ok = invoke::bool_ptr_ptr_bool_ptr(u2p(cfn), ctx, a1, 1, a2)?;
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
                    invoke::call!(sift_agg_result_vec_type, u32_u32, a0)?
                } else {
                    0
                };
                Ok(nat)
            }
            1 => {
                let ap = pg_leaf::type_layout(a0 as u32)?;
                Ok(((ap.len as u16) as u64) | ((ap.byval & 1) << 16))
            }
            2 => invoke::call!(sift_agg_key_generic, bool_ptr_ptr, a0, a1),
            3 => Ok(u64::from(
                crate::plan::host::inlines::sift_agg_kind_distinct(a0),
            )),
            4 => invoke::call!(sift_agg_collapse_offset_sums, ptr_ptr, a0),
            5 => {
                let cp = pg_leaf::copy_entry(u2p(a0))?;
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
                let settings = crate::plan::host::snapshot::store_settings();
                Ok((settings.block_limits >> 16) & 0xFFFF)
            }
            8 => {
                let ap = pg_leaf::numeric_out(read::const_value(a0))?;
                Ok(p2u(ap))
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
                let dep = invoke::call!(sift_agg_deparse_planning, ptr_ptr_ptr_bool, a0, a1, 1)?;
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
                io.out[1..3].copy_from_slice(&[da, list_length(u2p(dd).cast())]);
                let ffs = invoke::call!(sift_agg_float_factor_sum, bool_ptr, a1)? != 0;
                let osa = invoke::call!(sift_agg_osa_eligible, bool_ptr, a1)?;
                Ok(u64::from(lvl != 0 || spl != 0 || ffs) | (osa << 1))
            }
            5 => {
                let g0 = crate::plan::host::snapshot::planner_settings();
                let g7 = crate::plan::host::snapshot::store_settings();
                let hm = pg_leaf::hash_limit()?;
                io.out[1..4].copy_from_slice(&[
                    g7.slot_sizes & 0xFFFF,
                    (g7.slot_sizes >> 16) & 0xFFFF,
                    g0.work_mem as u64,
                ]);
                Ok(hm)
            }
            1 => {
                let jv =
                    crate::plan::cte::cols_api::plan_json_vars_or_test_rs(a0, a2, true, false)?;
                let st = invoke::call!(sift_agg_placeholder_strip_strict, ptr_ptr, jv)?;
                fd_set(u2p(a1), FD_TARGETENTRY_EXPR, st);
                Ok(st)
            }
            3 => invoke::call!(
                sift_agg_plan_read_column,
                bool_ptr_ptr_bool_ptr,
                a0,
                a1,
                1,
                a2
            ),
            4 => {
                let root = fd_get(u2p(a0), FD_AGGPLAN_ROOT);
                invoke::call!(record_plan_function_dependency, void_ptr_u32, root, a1)?;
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
                Ok(p2u(pg_leaf::null_const(a0, i0, a4)?))
            } else {
                let val = if a5 != 0 {
                    let ca = pg_leaf::numeric(a1 as i64)?;
                    ca
                } else {
                    a1
                };
                Ok(p2u(pg_leaf::make_const(
                    a0,
                    i0,
                    a4,
                    i1,
                    val,
                    0,
                    u64::from(a3 != 0),
                )?))
            }
        }
        101 => Ok(p2u(pg_leaf::make_var(a0, i0, a1, i1, a2, 0)?)),
        102 => {
            let opno = if a0 != 0 {
                a0
            } else {
                let oa = pg_leaf::lookup_operator(i0 as u64, i1 as u64, 0, u2p(a5))?;
                oa
            };
            Ok(p2u(pg_leaf::make_op(
                opno,
                a1,
                0,
                u2p(a2),
                u2p(a3),
                0,
                a4,
                1,
            )?))
        }
        103 => make_node_s1(io),
        104 => match i0 {
            0 => Ok(p2u(pg_leaf::int_list(a0 as i32 as i64)?)),
            1 => {
                let mut l = u2p(a0);
                for x in [a1, a2, a3, a4, a5] {
                    l = pg_leaf::append_int(l, x as i32 as i64)?;
                }
                Ok(p2u(l))
            }
            2 => Ok(p2u(pg_leaf::list2(u2p(a0), u2p(a1))?)),
            3 => Ok(p2u(pg_leaf::append(u2p(a0), u2p(a1))?)),
            5 => Ok(p2u(pg_leaf::list1(u2p(a0))?)),
            6 => Ok(p2u(pg_leaf::concat(u2p(a0), u2p(a1))?)),
            7 => Ok(p2u(pg_leaf::copy_list(u2p(a0))?)),
            8 => Ok(p2u(pg_leaf::append_int(u2p(a0), a1 as i32 as i64)?)),
            9 => {
                let _ = pg_leaf::free_list(u2p(a0))?;
                Ok(0)
            }
            _ => Ok(p2u(match a1 {
                0 => pg_leaf::ast_make_or(u2p(a0))?,
                1 => pg_leaf::ast_make_not(u2p(a0))?,
                _ => pg_leaf::ast_negate(u2p(a0))?,
            })),
        },
        105 => {
            pack!(ap, p = [u2p(a0)], u[1] = [a1, a2], i = [i0]);
            Ok(p2u(op_d(0, ap)?.p[0]))
        }
        106 => match i0 {
            0 => Ok(u64::from(
                crate::plan::host::client::bitmap(u2p(a0).cast()).member((i1) as i32),
            )),
            1 => Ok(p2u(pg_leaf::bms_add_member(u2p(a0), i1)?)),
            2 => {
                let _ = pg_leaf::bms_free(u2p(a0))?;
                Ok(0)
            }
            3 => Ok(crate::plan::host::client::bitmap(u2p(a0).cast()).next((i1) as i32) as u64),
            4 => Ok(p2u(pg_leaf::bms_intersect(u2p(a0), u2p(a1))?)),
            5 => Ok(p2u(pg_leaf::bms_add_members(u2p(a0), u2p(a1))?)),
            6 => Ok(u64::from(
                crate::plan::host::client::bitmap(u2p(a0).cast())
                    .overlaps(crate::plan::host::client::bitmap(u2p(a1).cast())),
            )),
            7 => Ok(crate::plan::host::client::bitmap(u2p(a0).cast()).membership()),
            8 => Ok(crate::plan::host::client::bitmap(u2p(a0).cast()).count()),
            9 => Ok(crate::plan::host::client::bitmap(u2p(a0).cast()).next(-1) as u64),
            10 => Ok(p2u(pg_leaf::truncate(u2p(a0), i1)?)),
            11 => Ok(crate::plan::host::client::contains_int(u2p(a0).cast(), i1)),
            12 => Ok(p2u(pg_leaf::ast_var_clause(u2p(a0), i1)?)),
            13 => Ok(pg_leaf::ast_has_vars(u2p(a0))?),
            14 => Ok(p2u(pg_leaf::ast_varnos(u2p(a1), u2p(a0))?)),
            15 => Ok(crate::plan::bridge::ast_helpers::plain_var_impl(a0)),
            _ => Ok(u64::from(u2p(a0).is_null())),
        },
        _ => Ok(0),
    }
}
