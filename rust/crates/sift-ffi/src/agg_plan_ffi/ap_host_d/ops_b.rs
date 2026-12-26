//! Rust handlers for slimmed `agg_plan_pg_d.c` ops `304..=306`
//! (`ap_d_scope_cat`, `ap_d_s1_plan`, `ap_d_pb_plan_refuse`).
#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_op_raw, ap_q, arr_rw, ast_op, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, tfn,
};

use crate::agg_core::plan::col_scope_keys::sift_keymap_type;
use crate::agg_core::plan::pb::exports::sift_agg_arm_priced;
use crate::agg_core::plan::pb::exports::sift_agg_card_group_estimate;
use crate::agg_core::plan::pb::exports::sift_agg_const_array_len;
use crate::agg_core::plan::pb::exports::sift_agg_dim_cost;
use crate::agg_core::plan::pb::exports::sift_agg_group_exprs_of;
use crate::agg_core::plan::pb::exports::sift_agg_normal_cost;
use crate::agg_core::plan::pb::exports::sift_agg_quals_sel;
use crate::agg_core::plan::pb::exports::sift_agg_scope_candidate;
use crate::agg_core::plan::pb::exports::sift_agg_scope_close;
use crate::agg_core::plan::pb::exports::sift_agg_scope_compile_member_rollup;
use crate::agg_core::plan::pb::exports::sift_agg_scope_count;
use crate::agg_core::plan::pb::exports::sift_agg_scope_index_advice;
use crate::agg_core::plan::pb::exports::sift_agg_scope_index_usable;
use crate::agg_core::plan::pb::exports::sift_agg_scope_join_cost;
use crate::agg_core::plan::pb::exports::sift_agg_scope_open;
use crate::agg_core::plan::pb::exports::sift_agg_scope_out_float_sum_has_nan;
use crate::agg_core::plan::pb::exports::sift_agg_scope_spec_pack;
use crate::agg_core::plan::pb::exports::sift_agg_scope_spec_unpack;
use crate::agg_core::plan::pb::exports::sift_agg_scope_union_key_col;
use crate::agg_core::plan::pb::exports::sift_scope_legs;
use crate::agg_core::plan::pb::exports::sift_scope_read_indexes;
use crate::agg_core::plan::pb::exports::sift_scope_specs;
use crate::agg_core::plan::plan_fuse_show::sift_agg_scope_const_keys;
use crate::agg_core::plan::qual_exports::sift_agg_rel_leaves;
use crate::agg_plan_ffi::scope_dim_rt::sift_agg_scope_expr_hashable_det;
use crate::agg_plan_pl_rest_ffi::part::sift_agg_leaf_attno_of;
use crate::agg_plan_pl_rest_ffi::part::sift_agg_top_attno_of;
use crate::agg_plan_pl_rest_ffi::rewrite::sift_agg_distinct_key_of_row;
use crate::ile::host_spec::sift_agg_spec_pack;
use crate::ile::host_spec::sift_agg_spec_unpack;
use crate::ile::safety::agg_rel_security_ok;
use crate::ile::safety::agg_rinfos_may_raise;
use crate::ile::safety_pred::agg_planned_dim_may_raise;
use crate::ile::safety_pred::agg_planned_query_may_raise;
use crate::ile::safety_pred::lut_subplan_ok;
use crate::ile::util::sift_agg_force_price;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_read_of;
use crate::r3_ajsp_ffi::scope_route::sift_agg_scope_route_free;
use crate::r3_apv_ffi::core_a::explain::sift_agg_deparse_planning;
use crate::r3_apv_ffi::s1_exports::sift_agg_strip_zero_interval;
use crate::r3_apv_ffi::s1_exports::sift_vn_rewrite_aggs_opts;
use crate::r3_apv_ffi::s1_exports::sift_vn_rewrite_tlist_opts;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_vexpr_quals;
use crate::sys::crt::host::sql_host::sift_api_check_desc;
use crate::sys::crt::host::store_host::sift_store_ops_require;
use crate::sys::shm::agg_join::exports::sift_agg_join_has_custom_path;

use crate::agg_plan_ffi::ap_pg_externs::InitMaterializedSRF;
use crate::agg_pwt_ffi::pg_sys::{FunctionCall1Coll, FunctionCall2Coll};
use crate::r3_f1_ct_ffi::f1_host::hash_destroy;

use crate::f2::scope::common::sift_scope_pairs_multiset;

unsafe extern "C" {
    static sift_agg_scope_why_subselect: *const core::ffi::c_char;
    fn sift_scope_fact_oid(a: *mut c_void) -> u32;
    fn hash_seq_init(st: *mut c_void, ht: *mut c_void);
    fn hash_seq_search(st: *mut c_void) -> *mut c_void;
}

fn op_304(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let v0 = a.u[1];
    let v1 = a.u[2];
    let [p0, p1] = [p2u(a.p[0]), p2u(a.p[1])];
    let in_u = |i: usize| -> u64 {
        if a.p[2].is_null() {
            0
        } else {
            unsafe { *a.p[2].cast::<u64>().add(i) }
        }
    };
    if sub == 3 && (a.i[0] == 7 || a.i[0] == 8) {
        a.u[0] = if a.i[0] == 7 {
            tfn(
                266,
                FunctionCall1Coll as *mut c_void,
                &[in_u(0), in_u(1), in_u(2)],
            )?
        } else {
            tfn(
                267,
                FunctionCall2Coll as *mut c_void,
                &[in_u(0), in_u(1), in_u(2), in_u(3)],
            )?
        };
        return Ok(true);
    }
    if sub == 4 {
        let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
        let ops = fd_get(a.p[0], FD_SCOPEPLAN_OPS);
        let jb = if ops != 0 {
            fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB)
        } else {
            0
        };
        if jb == 0 || fd_get(u2p(jb), FD_SIFTJSONBOPS_EXACT_VALUES) == 0 {
            a.u[0] = 0;
            return Ok(true);
        }
        let mut ex = a.p[1];
        if in_u(0) == 2 {
            ex = ast_op(20, ex, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            fd_set(ex, FD_COERCEVIAIO_RESULTTYPE, in_u(1));
        } else if in_u(0) == 3 {
            ex = ast_op(20, ex, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            fd_set_batch(
                ex,
                [
                    (FD_FUNCEXPR_FUNCRESULTTYPE, in_u(1)),
                    (FD_FUNCEXPR_FUNCID, in_u(2)),
                    (FD_FUNCEXPR_FUNCID, in_u(2)),
                    (FD_FUNCEXPR_FUNCID, in_u(2)),
                ],
            );
        }
        let mut ra = *a;
        ra.p[1] = ex;
        ap_op_raw(304, &mut ra)?;
        *a = ra;
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 4 {
        a.u[0] = match v1 {
            0 => tfn(
                3,
                sift_agg_scope_candidate as *mut c_void,
                &[p0, in_u(0), in_u(1)],
            )?,
            1 => tfn(
                1,
                sift_agg_scope_index_usable as *mut c_void,
                &[p0, in_u(0)],
            )?,
            2 => tfn(0, sift_agg_scope_count as *mut c_void, &[p0])?,
            3 => tfn(
                1,
                sift_agg_scope_compile_member_rollup as *mut c_void,
                &[p0, in_u(0)],
            )?,
            4 => tfn(
                1,
                sift_agg_scope_out_float_sum_has_nan as *mut c_void,
                &[p0, in_u(0)],
            )?,
            5 => tfn(0, sift_agg_scope_const_keys as *mut c_void, &[p0])?,
            6 => tfn(56, sift_agg_const_array_len as *mut c_void, &[p0])?,
            7 => tfn(21, sift_agg_scope_spec_pack as *mut c_void, &[p0])?,
            8 => tfn(21, sift_agg_scope_spec_unpack as *mut c_void, &[p0])?,
            9 => unsafe { sift_agg_scope_why_subselect as usize as u64 },
            10 => tfn(
                58,
                sift_agg_scope_union_key_col as *mut c_void,
                &[p0, in_u(0)],
            )?,
            11 => tfn(0, sift_agg_join_has_custom_path as *mut c_void, &[p0])?,
            12 => tfn(
                43,
                sift_agg_normal_cost as *mut c_void,
                &[p0, (-1.0f64).to_bits()],
            )?,
            13 => tfn(273, sift_agg_scope_join_cost as *mut c_void, &[p0, in_u(0)])?,
            14 => tfn(
                141,
                sift_agg_dim_cost as *mut c_void,
                &[p0, in_u(0), in_u(1)],
            )?,
            16 => tfn(
                270,
                sift_agg_card_group_estimate as *mut c_void,
                &[p0, in_u(0), in_u(1), in_u(2), in_u(3)],
            )?,
            _ => tfn(45, sift_agg_quals_sel as *mut c_void, &[p0, in_u(0), 0])?,
        };
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 5 && !matches!(v1, 2 | 24 | 25 | 26 | 27) {
        a.u[0] = match v1 {
            0 => {
                tfn(31, sift_agg_scope_open as *mut c_void, &[p0])?;
                0
            }
            1 => {
                tfn(31, sift_agg_scope_close as *mut c_void, &[p0])?;
                0
            }
            3 => {
                tfn(31, sift_agg_force_price as *mut c_void, &[p0])?;
                0
            }
            4 => {
                tfn(
                    82,
                    sift_agg_arm_priced as *mut c_void,
                    &[p0, in_u(0), in_u(1)],
                )?;
                0
            }
            6 => {
                tfn(
                    269,
                    sift_agg_scope_index_advice as *mut c_void,
                    &[p0, in_u(0), in_u(1), in_u(2)],
                )?;
                0
            }
            7 => {
                if p0 != 0 {
                    let [ext, rt] = fd_batch(u2p(p0), [FD_SIFTAGGSPEC_EXT, FD_SIFTAGGSPEC_ROUTE]);
                    if ext != 0 {
                        let _ = crate::agg_plan_ffi::ap_host::mem_op(
                            3,
                            u2p(ext),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                        )?;
                    }
                    if rt != 0 {
                        tfn(31, sift_agg_scope_route_free as *mut c_void, &[rt])?;
                    }
                    let _ = crate::agg_plan_ffi::ap_host::mem_op(
                        3,
                        u2p(p0),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                    )?;
                }
                0
            }
            8 => tfn(
                268,
                sift_agg_leaf_attno_of as *mut c_void,
                &[p0, in_u(0), in_u(1), in_u(2)],
            )?,
            9 => tfn(
                268,
                sift_agg_top_attno_of as *mut c_void,
                &[p0, in_u(0), in_u(1), in_u(2)],
            )?,
            10 => tfn(21, sift_agg_group_exprs_of as *mut c_void, &[p0])?,
            11 => tfn(23, sift_vn_rewrite_tlist_opts as *mut c_void, &[p0, 1])?,
            12 => tfn(23, sift_vn_rewrite_aggs_opts as *mut c_void, &[p0, 1])?,
            13 => tfn(21, sift_agg_spec_pack as *mut c_void, &[p0])?,
            14 => tfn(22, sift_agg_spec_unpack as *mut c_void, &[p0, in_u(0)])?,
            15 => tfn(
                27,
                sift_store_ops_require as *mut c_void,
                &[v0, u64::from(in_u(0) != 0)],
            )?,
            16 => tfn(21, sift_scope_read_indexes as *mut c_void, &[p0])?,
            17 => tfn(271, sift_scope_legs as *mut c_void, &[p0, in_u(0), in_u(1)])?,
            18 => {
                let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p0])?);
                let sp = arr_rw(fd_addr_p(ss, FD_SIFTSCOPESPECS_S), 8, in_u(0), false, 0);
                tfn(1, sift_scope_pairs_multiset as *mut c_void, &[p0, sp])?
            }
            19 => {
                let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p0])?);
                if ss.is_null() {
                    0
                } else {
                    fd_get(ss, FD_SIFTSCOPESPECS_N)
                }
            }
            20 => {
                let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p0])?);
                let sp = u2p(arr_rw(
                    fd_addr_p(ss, FD_SIFTSCOPESPECS_S),
                    8,
                    in_u(0),
                    false,
                    0,
                ));
                fd_get(sp, FD_SIFTSCOPESPEC_KEY_NAME)
            }
            21 => tfn(199, sift_scope_fact_oid as *mut c_void, &[p0])?,
            22 => tfn(
                1,
                sift_agg_distinct_key_of_row as *mut c_void,
                &[p0, in_u(0)],
            )?,
            _ => tfn(
                24,
                sift_agg_deparse_planning as *mut c_void,
                &[p0, p1, u64::from(in_u(0) != 0)],
            )?,
        };
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 6 && matches!(v1, 32 | 33 | 37 | 40 | 41 | 45 | 46 | 50) {
        a.u[0] = match v1 {
            32 => tfn(5, sift_keymap_type as *mut c_void, &[v0])?,
            33 => tfn(0, sift_agg_scope_expr_hashable_det as *mut c_void, &[p0])?,
            37 => tfn(1, agg_rel_security_ok as *mut c_void, &[p0, p1])?,
            40 => tfn(1, agg_planned_dim_may_raise as *mut c_void, &[p0, p1])?,
            41 => tfn(0, agg_planned_query_may_raise as *mut c_void, &[p0])?,
            45 => tfn(0, agg_rinfos_may_raise as *mut c_void, &[p0])?,
            46 => tfn(1, lut_subplan_ok as *mut c_void, &[p0, p1])?,
            _ => tfn(21, sift_agg_strip_zero_interval as *mut c_void, &[p0])?,
        };
        return Ok(true);
    }
    Ok(false)
}

#[inline]
fn fd_addr_p(p: *mut c_void, id: u16) -> *mut c_void {
    crate::agg_plan_ffi::ap_host::fd_addr(p, id)
}

fn op_305(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if a.u[0] == 3 && a.i[0] == 3 {
        let cx = if a.p[0].is_null() {
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            g0.p[0]
        } else {
            a.p[0]
        };
        let ok = a.p[1].is_null()
            || tfn(
                282,
                sift_agg_vexpr_quals as *mut c_void,
                &[
                    p2u(cx),
                    p2u(a.p[1]),
                    a.u[1],
                    p2u(a.p[3]),
                    p2u(a.p[2]),
                    p2u(fd_addr(a.p[4], FD_SIFTAGGSPLITQUALS_MACHINE)),
                ],
            )? != 0;
        fd_set(
            a.p[4],
            FD_SIFTAGGSPLITQUALS_HAS_MACHINE,
            u64::from(!a.p[1].is_null()),
        );
        a.u[0] = u64::from(ok);
        return Ok(true);
    }
    if a.u[0] == 4 && a.i[0] >= 0 && !a.p[0].is_null() {
        let opf = arr_rw(
            u2p(fd_get(a.p[0], FD_RELATIONDATA_RD_OPFAMILY)),
            4,
            a.i[0] as u64,
            false,
            0,
        );
        let mut s = SiftApArgs::default();
        s.u[0] = 8;
        s.u[1] = a.u[1];
        s.u[2] = opf;
        ap_op(102, &mut s)?;
        let mut td = SiftApArgs::default();
        td.u[0] = 10;
        td.p[0] = a.p[0];
        td.i[0] = a.i[0] + 1;
        ap_q(11, &mut td);
        let mut bt = SiftApArgs::default();
        bt.u[0] = 1;
        bt.u[1] = td.u[0];
        ap_op(101, &mut bt)?;
        a.u[0] = (s.u[0] & 0xFFFF) | ((bt.u[0] & 0xFFFF_FFFF) << 32);
        return Ok(true);
    }
    Ok(false)
}

fn op_306(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let (sub, k) = (a.u[0], a.u[1]);
    if sub == 0 && k == 1 {
        let fc = a.p[0];
        let mut ra = SiftApArgs::default();
        ra.u[0] = 0;
        ra.u[1] = 1;
        ra.p[0] = fc;
        ap_op_raw(306, &mut ra)?;
        let (raw, sql) = (ra.p[0], ra.p[1]);
        let stmt = u2p(fd_get(raw, FD_RAWSTMT_STMT));
        let rsi = u2p(fd_get(fc, FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO));
        tfn(40, InitMaterializedSRF as *mut c_void, &[p2u(fc), 0])?;
        let [sr, sd] = fd_batch(rsi, [FD_RETURNSETINFO_SETRESULT, FD_RETURNSETINFO_SETDESC]);
        let na = fd_get(u2p(sd), FD_TUPLEDESCDATA_NATTS);
        let tys: &[u32] = match na {
            6 => &[25, 16, 25, 25, 701, 701],
            7 => &[25, 16, 25, 25, 25, 701, 701],
            _ => &[25, 16, 25, 25, 25, 701, 701, 25],
        };
        tfn(
            279,
            sift_api_check_desc as *mut c_void,
            &[
                sd,
                p2u(tys.as_ptr().cast()),
                tys.len() as u64,
                tys.len() as u64,
            ],
        )?;
        let mut g0 = SiftApArgs::default();
        ap_q(10, &mut g0);
        *a = SiftApArgs {
            p: [
                raw,
                sql,
                stmt,
                u2p(sr),
                u2p(sd),
                g0.p[0],
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            ..Default::default()
        };
        return Ok(true);
    }
    if sub == 3 && k == 5 {
        let m = u2p(fd_get(a.p[0], FD_CTEWALK_MEMO));
        let [ctes, names] = fd_batch(m, [FD_SCANMEMO_CTES, FD_SCANMEMO_NAMES]);
        if ctes != 0 {
            let mut sq = [0u64; 8];
            tfn(
                32,
                hash_seq_init as *mut c_void,
                &[p2u(sq.as_mut_ptr().cast()), ctes],
            )?;
            loop {
                let rd = u2p(tfn(
                    21,
                    hash_seq_search as *mut c_void,
                    &[p2u(sq.as_mut_ptr().cast())],
                )?);
                if rd.is_null() {
                    break;
                }
                let [bci, bc] = fd_batch(rd, [FD_CTEREAD_BODY_COPY_INDEX, FD_CTEREAD_BODY_COPIES]);
                if bci != 0 {
                    list_op(28, u2p(bc), ptr::null_mut(), 0, 0)?;
                    tfn(31, hash_destroy as *mut c_void, &[bci])?;
                }
            }
            tfn(31, hash_destroy as *mut c_void, &[ctes])?;
            tfn(31, hash_destroy as *mut c_void, &[names])?;
            fd_set(m, FD_SCANMEMO_CTES, 0);
            fd_set(m, FD_SCANMEMO_NAMES, 0);
        }
        return Ok(true);
    }
    if sub == 4 && k == 0 && a.u[2] != 2 {
        // SAFETY: `a.p[0]` is `*mut ApDateShiftCx` with layout `{ p, has_var, add_var }`.
        let [p, has_var, add_var] = unsafe {
            let q = a.p[0].cast::<*mut c_void>();
            [*q, *q.add(1), *q.add(2)]
        };
        if a.u[2] == 3 {
            a.p[0] = p;
        } else if a.u[2] == 1 {
            if (a.u[3] & 1) != 0 {
                tfn(32, add_var, &[p2u(p), p2u(a.p[1])])?;
            }
            if (a.u[3] & 2) != 0 {
                tfn(32, add_var, &[p2u(p), p2u(a.p[2])])?;
            }
        } else {
            let bc = crate::agg_plan_ffi::ap_host::mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                crate::agg_plan_ffi::ap_host::struct_size(SZ_SIFTAGGCOL),
                0,
                0,
            )?;
            let sc = if !a.p[2].is_null() {
                crate::agg_plan_ffi::ap_host::mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    crate::agg_plan_ffi::ap_host::struct_size(SZ_SIFTAGGCOL),
                    0,
                    0,
                )?
            } else {
                ptr::null_mut()
            };
            let ok = tfn(
                4,
                sift_agg_read_of as *mut c_void,
                &[p2u(p), p2u(a.p[1]), 0, p2u(bc)],
            )? != 0
                && fd_get(bc, FD_SIFTAGGCOL_DERIVE) == 0
                && fd_get(bc, FD_SIFTAGGCOL_TYPID) == 1082
                && (sc.is_null()
                    || tfn(
                        4,
                        sift_agg_read_of as *mut c_void,
                        &[p2u(p), p2u(a.p[2]), 0, p2u(sc)],
                    )? != 0);
            if ok {
                let h1 = tfn(1, has_var, &[p2u(p), p2u(a.p[1])])?;
                let h2 = if !a.p[2].is_null() {
                    tfn(1, has_var, &[p2u(p), p2u(a.p[2])])?
                } else {
                    0
                };
                *a = SiftApArgs {
                    p: [
                        fd_addr_p(p, FD_AGGPLAN_SPEC),
                        bc,
                        sc,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [1, h1 | (h2 << 1), 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                *a = SiftApArgs::default();
            }
        }
        return Ok(true);
    }
    let _ = sift_agg_rel_leaves as *const c_void;
    Ok(false)
}

pub(super) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        304 => op_304(a),
        305 => op_305(a),
        306 => op_306(a),
        _ => Ok(false),
    }
}
