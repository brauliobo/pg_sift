//! Rust handlers for slimmed `agg_plan_pg_bridge.c` ops `304..=306`
//! (`ap_d_scope_cat`, `ap_d_s1_plan`, `ap_d_pb_plan_refuse`).
#![cfg(feature = "host-pg")]

use crate::hooks::sift_scope_fact_oid;
use crate::plan::host::invoke;

use crate::plan::host::inspect;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch,
};
use crate::plan::host::fields::*;

use crate::hooks::sift_agg_join_has_custom_path;
use crate::hooks::sift_api_check_desc;
use crate::hooks::sift_store_ops_require;
use crate::ile::safety::agg_rinfos_may_raise;
use crate::ile::safety_pred::lut_subplan_ok;
use crate::ile::util::sift_agg_force_price;
use crate::plan::expr::lower::sift_agg_vexpr_quals;
use crate::plan::fuse::show::sift_agg_scope_const_keys;
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::part2::sift_agg_card_group_estimate;
use crate::plan::pb::exports::part2::sift_agg_dim_cost;
use crate::plan::pb::exports::part2::sift_agg_quals_sel;
use crate::plan::pb::exports::part2::sift_agg_scope_index_advice;
use crate::plan::pb::exports::part2::sift_agg_scope_join_cost;
use crate::plan::pb::exports::part3::sift_agg_scope_candidate;
use crate::plan::pb::exports::part3::sift_agg_scope_close;
use crate::plan::pb::exports::part3::sift_agg_scope_compile_member_rollup;
use crate::plan::pb::exports::part3::sift_agg_scope_count;
use crate::plan::pb::exports::part3::sift_agg_scope_index_usable;
use crate::plan::pb::exports::part3::sift_agg_scope_open;
use crate::plan::pb::exports::part3::sift_agg_scope_out_float_sum_has_nan;
use crate::plan::pb::exports::part3::sift_agg_scope_spec_pack;
use crate::plan::pb::exports::part3::sift_agg_scope_spec_unpack;
use crate::plan::pb::exports::part3::sift_agg_scope_union_key_col;
use crate::plan::pb::exports::part3::sift_scope_read_indexes;
use crate::plan::pb::exports::sift_agg_arm_priced;
use crate::plan::pb::exports::sift_agg_const_array_len;
use crate::plan::pb::exports::sift_agg_group_exprs_of;
use crate::plan::pb::exports::sift_agg_normal_cost;
use crate::plan::pb::exports::sift_scope_legs;
use crate::plan::pb::exports::sift_scope_specs;
use crate::plan::qual::exports::sift_agg_rel_leaves;
use crate::plan::rewrites::offset_sums::sift_agg_distinct_key_of_row;
use crate::plan::rewrites::partition::sift_agg_leaf_attno_of;
use crate::plan::rewrites::partition::sift_agg_top_attno_of;
use crate::plan::s1::exports::sift_agg_strip_zero_interval;
use crate::plan::s1::exports::sift_vn_rewrite_aggs_opts;
use crate::plan::s1::exports::sift_vn_rewrite_tlist_opts;
use crate::plan::scope::col_keys::sift_keymap_type;
use crate::plan::scope::dim_compose::dimension_groups::sift_agg_scope_expr_hashable_det;
use crate::plan::scope::route_cache::sift_agg_scope_route_free;

use crate::pg::externs::hash_destroy;
use sift_pg_agg_abi::externs::InitMaterializedSRF;
use sift_pg_agg_abi::externs::{FunctionCall1Coll, FunctionCall2Coll};

use crate::hooks::sift_scope_pairs_multiset;

unsafe extern "C" {
    static sift_agg_scope_why_subselect: *const core::ffi::c_char;
    fn hash_seq_init(st: *mut c_void, ht: *mut c_void);
    fn hash_seq_search(st: *mut c_void) -> *mut c_void;
}

pub fn scope_catalog(a: &mut SiftApArgs) -> Result<bool, SiftError> {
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
            invoke::call!(
                FunctionCall1Coll,
                u64_ptr_u32_u64,
                in_u(0),
                in_u(1),
                in_u(2)
            )?
        } else {
            invoke::call!(
                FunctionCall2Coll,
                u64_ptr_u32_u64_u64,
                in_u(0),
                in_u(1),
                in_u(2),
                in_u(3)
            )?
        };
        return Ok(true);
    }
    if sub == 4 {
        let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
        let ops = fd_get(a.p[0], FD_SCOPEPLAN_OPS);
        let jb = fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB);
        if jb == 0 || fd_get(u2p(jb), FD_SIFTJSONBOPS_EXACT_VALUES) == 0 {
            a.u[0] = 0;
            return Ok(true);
        }
        let mut ex = a.p[1];
        if in_u(0) == 2 {
            ex = pg_leaf::ast_copy(ex)?;
            fd_set(ex, FD_COERCEVIAIO_RESULTTYPE, in_u(1));
        } else if in_u(0) == 3 {
            ex = pg_leaf::ast_copy(ex)?;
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
        operations::pg_scope_catalog(&mut ra)?;
        *a = ra;
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 4 {
        a.u[0] = match v1 {
            0 => invoke::call!(
                sift_agg_scope_candidate,
                bool_ptr_ptr_ptr,
                p0,
                in_u(0),
                in_u(1)
            )?,
            1 => invoke::call!(sift_agg_scope_index_usable, bool_ptr_ptr, p0, in_u(0))?,
            2 => invoke::call!(sift_agg_scope_count, int_ptr, p0)?,
            3 => invoke::call!(
                sift_agg_scope_compile_member_rollup,
                bool_ptr_ptr,
                p0,
                in_u(0)
            )?,
            4 => invoke::call!(
                sift_agg_scope_out_float_sum_has_nan,
                bool_ptr_ptr,
                p0,
                in_u(0)
            )?,
            5 => invoke::call!(sift_agg_scope_const_keys, int_ptr, p0)?,
            6 => invoke::call!(sift_agg_const_array_len, int_ptr, p0)?,
            7 => invoke::call!(sift_agg_scope_spec_pack, ptr_ptr, p0)?,
            8 => invoke::call!(sift_agg_scope_spec_unpack, ptr_ptr, p0)?,
            9 => unsafe { sift_agg_scope_why_subselect as usize as u64 },
            10 => invoke::call!(sift_agg_scope_union_key_col, i16_ptr_ptr, p0, in_u(0))?,
            11 => invoke::call!(sift_agg_join_has_custom_path, bool_ptr, p0)?,
            12 => invoke::call!(sift_agg_normal_cost, f64_ptr_f64, p0, (-1.0f64).to_bits())?,
            13 => invoke::call!(sift_agg_scope_join_cost, f64_ptr_u32, p0, in_u(0))?,
            14 => invoke::call!(sift_agg_dim_cost, f64_ptr_ptr_ptr, p0, in_u(0), in_u(1))?,
            16 => invoke::call!(
                sift_agg_card_group_estimate,
                f64_ptr_ptr_ptr_ptr_f64,
                p0,
                in_u(0),
                in_u(1),
                in_u(2),
                in_u(3)
            )?,
            _ => invoke::call!(sift_agg_quals_sel, f64_ptr_ptr_int, p0, in_u(0), 0)?,
        };
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 5 && !matches!(v1, 2 | 24 | 25 | 26 | 27) {
        a.u[0] = match v1 {
            0 => {
                invoke::call!(sift_agg_scope_open, void_ptr, p0)?;
                0
            }
            1 => {
                invoke::call!(sift_agg_scope_close, void_ptr, p0)?;
                0
            }
            3 => {
                invoke::call!(sift_agg_force_price, void_ptr, p0)?;
                0
            }
            4 => {
                invoke::call!(sift_agg_arm_priced, void_ptr_f64_f64, p0, in_u(0), in_u(1))?;
                0
            }
            6 => {
                invoke::call!(
                    sift_agg_scope_index_advice,
                    void_ptr_ptr_i16_i16,
                    p0,
                    in_u(0),
                    in_u(1),
                    in_u(2)
                )?;
                0
            }
            7 => {
                if p0 != 0 {
                    let [ext, rt] = fd_batch(u2p(p0), [FD_SIFTAGGSPEC_EXT, FD_SIFTAGGSPEC_ROUTE]);
                    if ext != 0 {
                        let _ = pg_leaf::free(u2p(ext))?;
                    }
                    if rt != 0 {
                        invoke::call!(sift_agg_scope_route_free, void_ptr, rt)?;
                    }
                    let _ = pg_leaf::free(u2p(p0))?;
                }
                0
            }
            8 => invoke::call!(
                sift_agg_leaf_attno_of,
                i16_ptr_ptr_u32_i16,
                p0,
                in_u(0),
                in_u(1),
                in_u(2)
            )?,
            9 => invoke::call!(
                sift_agg_top_attno_of,
                i16_ptr_ptr_u32_i16,
                p0,
                in_u(0),
                in_u(1),
                in_u(2)
            )?,
            10 => invoke::call!(sift_agg_group_exprs_of, ptr_ptr, p0)?,
            11 => invoke::call!(sift_vn_rewrite_tlist_opts, ptr_ptr_bool, p0, 1)?,
            12 => invoke::call!(sift_vn_rewrite_aggs_opts, ptr_ptr_bool, p0, 1)?,
            13 => crate::ile::host_spec::spec_pack_impl(p0 as *mut _)? as u64,
            14 => crate::ile::host_spec::spec_unpack_impl(p0 as *mut _, in_u(0) as *mut _)? as u64,
            15 => invoke::call!(
                sift_store_ops_require,
                ptr_u32_bool,
                v0,
                u64::from(in_u(0) != 0)
            )?,
            16 => invoke::call!(sift_scope_read_indexes, ptr_ptr, p0)?,
            17 => invoke::call!(sift_scope_legs, int_ptr_int_ptr, p0, in_u(0), in_u(1))?,
            18 => {
                let ss = u2p(invoke::call!(sift_scope_specs, ptr_ptr, p0)?);
                let sp = arr_rw(fd_addr_p(ss, FD_SIFTSCOPESPECS_S), 8, in_u(0), false, 0);
                invoke::call!(sift_scope_pairs_multiset, bool_ptr_ptr, p0, sp)?
            }
            19 => {
                let ss = u2p(invoke::call!(sift_scope_specs, ptr_ptr, p0)?);
                if ss.is_null() {
                    0
                } else {
                    fd_get(ss, FD_SIFTSCOPESPECS_N)
                }
            }
            20 => {
                let ss = u2p(invoke::call!(sift_scope_specs, ptr_ptr, p0)?);
                let sp = u2p(arr_rw(
                    fd_addr_p(ss, FD_SIFTSCOPESPECS_S),
                    8,
                    in_u(0),
                    false,
                    0,
                ));
                fd_get(sp, FD_SIFTSCOPESPEC_KEY_NAME)
            }
            21 => invoke::call!(sift_scope_fact_oid, u32_ptr, p0)?,
            22 => invoke::call!(sift_agg_distinct_key_of_row, bool_ptr_ptr, p0, in_u(0))?,
            _ => invoke::call!(
                sift_agg_deparse_planning,
                ptr_ptr_ptr_bool,
                p0,
                p1,
                u64::from(in_u(0) != 0)
            )?,
        };
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 6 && matches!(v1, 32 | 33 | 37 | 40 | 41 | 45 | 46 | 50) {
        a.u[0] = match v1 {
            32 => u64::from(sift_keymap_type(v0 as u32)),
            33 => invoke::call!(sift_agg_scope_expr_hashable_det, bool_ptr, p0)?,
            37 => u64::from(crate::ile::safety::rel_security_ok_impl(
                p0 as *mut _,
                p1 as *mut _,
            )?),
            40 => u64::from(crate::ile::safety_pred::planned_dim_may_raise_impl(
                p0 as *mut _,
                p1 as *mut _,
            )?),
            41 => u64::from(crate::ile::safety_pred::planned_query_may_raise_impl(
                p0 as *mut _,
            )?),
            45 => invoke::call!(agg_rinfos_may_raise, bool_ptr, p0)?,
            46 => invoke::call!(lut_subplan_ok, bool_ptr_ptr, p0, p1)?,
            _ => invoke::call!(sift_agg_strip_zero_interval, ptr_ptr, p0)?,
        };
        return Ok(true);
    }
    Ok(false)
}

#[inline]
fn fd_addr_p(p: *mut c_void, id: u16) -> *mut c_void {
    crate::plan::host::client::fd_addr(p, id)
}

pub fn star_plan(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if a.u[0] == 3 && a.i[0] == 3 {
        let cx = if a.p[0].is_null() {
            let g0 = crate::plan::host::snapshot::planner_settings();
            g0.current_context
        } else {
            a.p[0]
        };
        let ok = a.p[1].is_null()
            || invoke::call!(
                sift_agg_vexpr_quals,
                bool_ptr_ptr_u32_ptr_ptr_ptr,
                p2u(cx),
                p2u(a.p[1]),
                a.u[1],
                p2u(a.p[3]),
                p2u(a.p[2]),
                p2u(fd_addr(a.p[4], FD_SIFTAGGSPLITQUALS_MACHINE))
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
        let s = pg_leaf::operator_strategy(a.u[1], opf)?;
        let relation_attr = inspect::relation_attr(a.p[0], a.i[0] + 1);
        let bt = pg_leaf::type_base(relation_attr.ty as u32)?;
        a.u[0] = (s & 0xFFFF) | ((bt & 0xFFFF_FFFF) << 32);
        return Ok(true);
    }
    Ok(false)
}

pub fn plan_hooks(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let (sub, k) = (a.u[0], a.u[1]);
    if sub == 0 && k == 1 {
        let fc = a.p[0];
        let mut ra = SiftApArgs::default();
        ra.u[0] = 0;
        ra.u[1] = 1;
        ra.p[0] = fc;
        operations::pg_plan_hooks(&mut ra)?;
        let (raw, sql) = (ra.p[0], ra.p[1]);
        let stmt = u2p(fd_get(raw, FD_RAWSTMT_STMT));
        let rsi = u2p(fd_get(fc, FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO));
        invoke::call!(InitMaterializedSRF, void_ptr_u32, p2u(fc), 0)?;
        let [sr, sd] = fd_batch(rsi, [FD_RETURNSETINFO_SETRESULT, FD_RETURNSETINFO_SETDESC]);
        let na = fd_get(u2p(sd), FD_TUPLEDESCDATA_NATTS);
        let tys: &[u32] = match na {
            6 => &[25, 16, 25, 25, 701, 701],
            7 => &[25, 16, 25, 25, 25, 701, 701],
            _ => &[25, 16, 25, 25, 25, 701, 701, 25],
        };
        invoke::call!(
            sift_api_check_desc,
            void_ptr_ptr_int_int,
            sd,
            p2u(tys.as_ptr().cast()),
            tys.len() as u64,
            tys.len() as u64
        )?;
        let g0 = crate::plan::host::snapshot::planner_settings();
        *a = SiftApArgs::default().with_p(&[raw, sql, stmt, u2p(sr), u2p(sd), g0.current_context]);
        return Ok(true);
    }
    if sub == 3 && k == 5 {
        let m = u2p(fd_get(a.p[0], FD_CTEWALK_MEMO));
        let [ctes, names] = fd_batch(m, [FD_SCANMEMO_CTES, FD_SCANMEMO_NAMES]);
        if ctes != 0 {
            let mut sq = [0u64; 8];
            invoke::call!(
                hash_seq_init,
                void_ptr_ptr,
                p2u(sq.as_mut_ptr().cast()),
                ctes
            )?;
            loop {
                let rd = u2p(invoke::call!(
                    hash_seq_search,
                    ptr_ptr,
                    p2u(sq.as_mut_ptr().cast())
                )?);
                if rd.is_null() {
                    break;
                }
                let [bci, bc] = fd_batch(rd, [FD_CTEREAD_BODY_COPY_INDEX, FD_CTEREAD_BODY_COPIES]);
                if bci != 0 {
                    pg_leaf::free_list(u2p(bc))?;
                    invoke::call!(hash_destroy, void_ptr, bci)?;
                }
            }
            invoke::call!(hash_destroy, void_ptr, ctes)?;
            invoke::call!(hash_destroy, void_ptr, names)?;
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
                invoke::void_ptr_ptr(add_var, p2u(p), p2u(a.p[1]))?;
            }
            if (a.u[3] & 2) != 0 {
                invoke::void_ptr_ptr(add_var, p2u(p), p2u(a.p[2]))?;
            }
        } else {
            let bc = pg_leaf::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGCOL))?;
            let sc = if !a.p[2].is_null() {
                pg_leaf::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGCOL))?
            } else {
                ptr::null_mut()
            };
            let ok = crate::plan::cte::cols_api::read_of_rs(p2u(p), p2u(a.p[1]), false, p2u(bc))?
                && fd_get(bc, FD_SIFTAGGCOL_DERIVE) == 0
                && fd_get(bc, FD_SIFTAGGCOL_TYPID) == 1082
                && (sc.is_null()
                    || crate::plan::cte::cols_api::read_of_rs(
                        p2u(p),
                        p2u(a.p[2]),
                        false,
                        p2u(sc),
                    )?);
            if ok {
                let h1 = invoke::bool_ptr_ptr(has_var, p2u(p), p2u(a.p[1]))?;
                let h2 = if !a.p[2].is_null() {
                    invoke::bool_ptr_ptr(has_var, p2u(p), p2u(a.p[2]))?
                } else {
                    0
                };
                *a = SiftApArgs::default()
                    .with_p(&[fd_addr_p(p, FD_AGGPLAN_SPEC), bc, sc])
                    .with_u(&[1, h1 | (h2 << 1)]);
            } else {
                *a = SiftApArgs::default();
            }
        }
        return Ok(true);
    }
    let _ = sift_agg_rel_leaves as *const c_void;
    Ok(false)
}
