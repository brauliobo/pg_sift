use super::{op_d, u2p};
use crate::hooks::sift_agg_osa_eligible;
use crate::ile::safety_pred::{initplan_ok, lut_subplan_ok};
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::cte::exports::sift_agg_plan_read_column;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{fd_get, fd_set, list_length, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{copy_string, new_node, pack};
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::node::datum::{sift_agg_key_generic, sift_agg_result_vec_type};
use crate::plan::node::explain::sift_agg_deparse_planning;
use crate::plan::pb::exports::sift_agg_float_factor_sum;
use crate::plan::rewrites::offset_sums::sift_agg_collapse_offset_sums;
use crate::plan::tail::rows_out::sift_agg_placeholder_strip_strict;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
unsafe extern "C" {
    fn record_plan_function_dependency(root: *mut sift_abi::HostPlannerInfo, funcid: u32);
}
pub fn make_boolean_test(a0: u64, a1: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let (tag, arg, kind, location, offset) = {
            (
                9,
                FD_NULLTEST_ARG,
                FD_NULLTEST_NULLTESTTYPE,
                FD_NULLTEST_LOCATION,
                -1,
            )
        };
        new_node(tag, [(arg, a0), (kind, a1), (location, offset as u64)]).map(|node| node)
    };
    out[0] = (value?) as usize as u64;
    Ok(out)
}
pub fn make_target(a0: *mut sift_abi::PgNode, fl: i64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::target_entry(a0, fl, ptr::null_mut(), 0, 0)?)
}
pub fn make_null_test(a0: u64, a1: u64, fl: i64) -> Result<u64, SiftError> {
    let (tag, arg, kind, location, offset) = {
        (
            10,
            FD_BOOLEANTEST_ARG,
            FD_BOOLEANTEST_BOOLTESTTYPE,
            FD_BOOLEANTEST_LOCATION,
            fl,
        )
    };
    new_node(tag, [(arg, a0), (kind, a1), (location, offset as u64)])
        .map(|node| (node) as usize as u64)
}
pub fn make_case_when(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok((new_node(
        12,
        [
            (FD_CASEWHEN_EXPR, a0),
            (FD_CASEWHEN_RESULT, a1),
            (FD_CASEWHEN_LOCATION, (-1i64) as u64),
        ],
    )
    .map(|node| node)?) as usize as u64)
}
pub fn make_case(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let n = new_node(
        11,
        [
            (FD_CASEEXPR_CASETYPE, a0),
            (FD_CASEEXPR_CASECOLLID, a1),
            (FD_CASEEXPR_ARGS, a2),
            (FD_CASEEXPR_DEFRESULT, a3),
        ],
    )?;
    fd_set(n, FD_CASEEXPR_ARG, a4);
    fd_set(n, FD_CASEEXPR_LOCATION, (-1i64) as u64);
    Ok(n)
}
pub fn copy_aggregate(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a3: *mut sift_abi::PgNode,
    fl: i64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = pg::ast_copy(a0)?;
    if a1 != 0 {
        fd_set(cp, FD_AGGREF_AGGFNOID, a1);
    }
    fd_set(cp, FD_AGGREF_AGGSTAR, u64::from((fl & 1) != 0));
    if (fl & 2) != 0 {
        fd_set(cp, FD_AGGREF_AGGFILTER, 0);
    }
    if (fl & 4) != 0 {
        fd_set_ptr(cp, FD_AGGREF_ARGS, ptr::null_mut::<sift_abi::PgNode>());
        fd_set_ptr(
            cp,
            FD_AGGREF_AGGARGTYPES,
            ptr::null_mut::<sift_abi::PgNode>(),
        );
    } else if (fl & 8) != 0 {
        let args = crate::plan::host::inlines::sift_agg_arg_list(a3)?;
        let ta = pg::expression_info(a3)?;
        let atypes = pg::oid_list(ta.ty)?;
        fd_set_ptr(cp, FD_AGGREF_ARGS, args);
        fd_set_ptr(cp, FD_AGGREF_AGGARGTYPES, atypes);
        fd_set(cp, FD_AGGREF_INPUTCOLLID, ta.collation);
    } else if (fl & 16) != 0 {
        let args = read::agg_args(cp).cast::<c_void>();
        let tle = list_node(args.cast(), 0).cast();
        fd_set_ptr(tle, FD_TARGETENTRY_EXPR, a3);
        let ta = pg::expression_info(a3)?;
        let atypes = pg::oid_list(ta.ty)?;
        fd_set_ptr(cp, FD_AGGREF_AGGARGTYPES, atypes);
    } else if (fl & 32) != 0 {
        let tle = pg::target_entry(a3, 1, ptr::null_mut(), 0, 0)?;
        let args = pg::list1(tle)?;
        let atypes = pg::oid_list(23)?;
        fd_set_ptr(cp, FD_AGGREF_ARGS, args);
        fd_set_ptr(cp, FD_AGGREF_AGGARGTYPES, atypes);
    } else if (fl & 128) != 0 {
        let args = read::agg_args(cp).cast::<c_void>();
        let tle = list_node(args.cast(), 0).cast();
        fd_set_ptr(tle, FD_TARGETENTRY_EXPR, a3);
    }
    if (fl & 64) != 0 {
        fd_set(cp, FD_AGGREF_AGGTYPE, 20);
        fd_set(cp, FD_AGGREF_AGGTRANSTYPE, 20);
    }
    let neg1 = (-1i64) as u64;
    fd_set(cp, FD_AGGREF_AGGNO, neg1);
    fd_set(cp, FD_AGGREF_AGGTRANSNO, neg1);
    Ok(cp)
}
pub fn make_function(a0: u64, a1: u64, a2: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = (pg::make_func(a0, a1, a2, 0, 0, 0)?) as usize as u64;
    Ok(out)
}
pub fn make_coalesce(a0: u64, a1: u64, a2: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(new_node(
        13,
        [
            (FD_COALESCEEXPR_COALESCETYPE, a0),
            (FD_COALESCEEXPR_COALESCECOLLID, a2),
            (FD_COALESCEEXPR_ARGS, a1),
            (FD_COALESCEEXPR_LOCATION, (-1i64) as u64),
        ],
    )
    .map(|node| node)?)
}
pub fn type_native(a0: u64) -> Result<(u64, u64), SiftError> {
    let nat = u64::from(crate::plan::node::datum::type_native(a0 as u32)?);
    Ok((
        nat,
        if nat != 0 {
            invoke::u32_u32(sift_agg_result_vec_type as *mut sift_abi::PgNode, a0)?
        } else {
            0
        },
    ))
}
pub fn type_layout(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_layout(a0 as u32)?;
    Ok(((ap.len as u16) as u64) | ((ap.byval & 1) << 16))
}
pub fn list_int(a0: *mut sift_abi::PgNode, i0: i64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::list_int(a0.cast(), i0))
}
pub fn aggscoperoute_next_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let nxt = fd_ptr(a0, FD_SIFTAGGSCOPEROUTE_NEXT);
    let ks = fd_ptr(a0, FD_SIFTAGGSCOPEROUTE_KEYS);
    Ok((nxt, ks))
}
pub fn parallel_safe(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let ap = pg::parallel_safe(a0, a1)?;
    Ok(ap)
}
pub fn copy(a0: *mut sift_abi::PgNode, i0: i64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let v = pg::ast_copy(a0)?;
    let ap = pg::type_base(read::var_type(v) as u32)?;
    fd_set(v, FD_VAR_VARNO, 1);
    fd_set(v, FD_VAR_VARNOSYN, 1);
    fd_set(v, FD_VAR_VARATTNO, i0 as u64);
    fd_set(v, FD_VAR_VARATTNOSYN, i0 as u64);
    fd_set(v, FD_VAR_VARTYPE, ap);
    Ok(v)
}
pub fn collapse_offset_sums(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_agg_collapse_offset_sums as *mut sift_abi::PgNode, a0)
}
pub fn aggresolver_elem_relid(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a0, FD_SIFTAGGRESOLVER_ELEM_RELID))
}
pub fn int_list(a0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::int_list(a0 as i32 as i64)?)
}
pub fn ast_u2p(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let cfn = fd_ptr(a0, FD_SIFTAGGRESOLVER_COLUMN);
    let ctx = fd_ptr(a0, FD_SIFTAGGRESOLVER_CTX);
    let ok = invoke::bool_ptr_ptr_bool_ptr(cfn, ctx, a1, 1, a2)?;
    if ok != 0 {
        out[1] = crate::plan::host::inlines::sift_agg_col_input_attno(a2) as u64;
    }
    out[0] = ok;
    Ok((out[0], out[1]))
}
pub fn append_int(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut l = a0;
    for x in [a1, a2, a3, a4, a5] {
        l = pg::append_int(l, x as i32 as i64)?;
    }
    Ok(l)
}
pub fn list2(a0: u64, a1: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::list2(u2p(a0), a1)?)
}
pub fn append(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::append(a0, a1)?)
}
pub fn kind_distinct(a0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::inlines::sift_agg_kind_distinct(a0),
    ))
}
pub fn key_generic(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(sift_agg_key_generic as *mut sift_abi::PgNode, a0, a1)
}
pub fn store_settings() -> Result<u64, SiftError> {
    let settings = snapshot::store_settings();
    Ok((settings.block_limits >> 16) & 0xFFFF)
}
pub fn copy_entry(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = pg::copy_entry(a0)?;
    fd_set_ptr(cp, FD_TARGETENTRY_EXPR, a1);
    Ok(cp)
}
pub fn pathtarget_exprs(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_PATHTARGET_EXPRS))
}
pub fn pathtarget_exprs_fields(a0: *mut sift_abi::PgNode, i1: i64) -> Result<u64, SiftError> {
    if i1 < 0 {
        Ok(fd_get(a0, FD_PATHTARGET_EXPRS))
    } else {
        let sgr = fd_ptr(a0, FD_PATHTARGET_SORTGROUPREFS);
        Ok(if !sgr.is_null() {
            ap_host::arr_rw(sgr, 4, i1 as u64, false, 0)
        } else {
            0
        })
    }
}
pub fn numeric_key(a0: u64, i0: i64) -> Result<(u64, u64), SiftError> {
    let ap = pg::numeric_key(a0, 0, i0)?;
    Ok((ap.key, ap.lo as u64))
}
pub fn single_item_list(a0: u64) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = Ok(pg::list1(u2p(a0))?);
    Ok((value?) as usize as u64)
}
pub fn copy_list(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::copy_list(a0)?)
}
pub fn concat(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::concat(a0, a1)?)
}
pub fn var_clause(a0: *mut sift_abi::PgNode, i1: i64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_var_clause(a0, i1)?)
}
pub fn booleantest_arg_fields(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let arg = fd_get(a0, FD_BOOLEANTEST_ARG);
    let bt = fd_get(a0, FD_BOOLEANTEST_BOOLTESTTYPE);
    Ok((bt, arg))
}
pub fn ast_append_int(a0: u64, a1: u64) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> =
        Ok(pg::append_int(u2p(a0), a1 as i32 as i64)?);
    Ok((value?) as usize as u64)
}
pub fn array_info(a0: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let ap = pg::array_info(a0)?;
        let (arr, et) = (ap.array, ap.element);
        let da = crate::plan::host::inlines::array_elements(arr, et)?;
        out[1..4].copy_from_slice(&[
            (da.nulls) as usize as u64,
            (da.count as u32 as u64) | (et << 32),
            (arr) as usize as u64,
        ]);
        Ok(da.values)
    };
    out[0] = (value?) as usize as u64;
    Ok(out)
}
pub fn make_var(a0: u64, a1: u64, a2: u64, i0: i64, i1: i64) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = Ok(pg::make_var(a0, i0, a1, i1, a2, 0)?);
    Ok((value?) as usize as u64)
}
pub fn const_value(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(read::const_value(a0))
}
pub fn param_or_const_value(
    a0: u64,
    a1: u64,
    a2: u64,
    i0: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, a1, a2].map(u2p), i = [i0]);
    let r = op_d(1, ap)?;
    out[1..3].copy_from_slice(&[r.value, r.flags]);
    out[0] = r.action;
    Ok((out[0], out[1], out[2]))
}
pub fn free_list(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let _ = pg::free_list(a0)?;
    Ok(0)
}
pub fn pg_layout() -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let layout = sift_pg_sys::pg_layout();
    let iv_ov = u64::from(layout.inner_var as u32) | (u64::from(layout.outer_var as u32) << 32);
    let idxv = u64::from(layout.index_var as u32);
    let g3 = snapshot::planner_constants();
    let utf8 = ((g3.encoding >> 16) & 1) != 0;
    let maxl = (g3.encoding >> 24) & 0xFF;
    out[1..3].copy_from_slice(&[iv_ov, idxv]);
    out[0] = u64::from(utf8 || maxl == 1);
    Ok(out[0])
}
pub fn bytes_put(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
) -> Result<(), SiftError> {
    crate::plan::host::inlines::sift_bytes_put(a0, a1, a2 as u32)?;
    Ok(())
}
pub fn spec_column(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    i0: i64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, a3], u[1] = [a1, a2], i = [14, i0]);
    let _ = op_d(10, ap)?;
    Ok(())
}
pub fn col_same(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_agg_col_same(
        a0, a1,
    )))
}
pub fn packed_bytes(a0: u64, a1: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let ap = pg::packed_bytes(a0)?;
        let len = ap.len as u32;
        let dst = pg::context_alloc(a1, u64::from(len.max(1)))?;
        if len > 0 {
            unsafe {
                ptr::copy_nonoverlapping(ap.data.cast::<u8>(), dst.cast::<u8>(), len as usize)
            };
        }
        out[1] = u64::from(len);
        Ok(dst)
    };
    out[0] = (value?) as usize as u64;
    Ok((out[0], out[1]))
}
pub fn op_strategies(a0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = crate::plan::host::inlines::sift_op_strategies(a0)?;
    Ok(ap)
}
pub fn widen(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::widen(a0)?;
    Ok(ap.to_bits())
}
pub fn free(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: u64,
) -> Result<(), SiftError> {
    let _ = pg::free(a0)?;
    let _ = pg::free(a1)?;
    if a2 != a3 {
        let _ = pg::free(u2p(a2))?;
    }
    Ok(())
}
pub fn member(a0: u64, i1: i64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::client::bitmap(u2p(a0).cast()).member((i1) as i32),
    ))
}
pub fn bms_add_member(
    a0: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_add_member(a0, i1)?)
}
pub fn negate(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_negate(a0)?)
}
pub fn make_or(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = Ok(pg::ast_make_or(a0)?);
    Ok((value?) as usize as u64)
}
pub fn make_not(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_make_not(a0)?)
}
pub fn mutate_vars_state(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0],
        u[1] = [139, (a2) as usize as u64],
        i = [(-1_i64)]
    );
    Ok(op_d(0, ap)?.plan.cast())
}
pub fn bms_free(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let _ = pg::bms_free(a0)?;
    Ok(0)
}
pub fn next(a0: *mut sift_abi::PgNode, i1: i64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(a0.cast()).next((i1) as i32) as u64)
}
pub fn ast_initplan_ok(a0: u64, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(
        lut_subplan_ok as *mut sift_abi::PgNode,
        a0 as usize as *mut sift_abi::PgNode,
        a1,
    )
}
pub fn subplan_paramids(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let pids = field_pointer(a0, FD_SUBPLAN_PARAMIDS);
    Ok({ list_length(pids.cast()) })
}
pub fn ast_list_int(a0: *mut sift_abi::PgNode, i1: i64) -> Result<u64, SiftError> {
    let pids = field_pointer(a0, FD_SUBPLAN_PARAMIDS);
    Ok(if i1 < 0 {
        list_length(pids.cast())
    } else {
        crate::plan::host::client::list_int(pids.cast(), i1)
    })
}
pub fn plan_init_is_simple(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(initplan_ok as *mut sift_abi::PgNode, a0, a1)
}
pub fn volatile(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    if pg::ast_volatile(node)? != 0 {
        return Ok(1);
    }
    pg::ast_returns_set(node)
}
pub fn truncate(a0: *mut sift_abi::PgNode, i1: i64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::truncate(a0, i1)?)
}
pub fn bms_intersect(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_intersect(a0, a1)?)
}
pub fn varnos(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_varnos(a1, a0)?)
}
pub fn bms_add_members(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::bms_add_members(a0, a1)?)
}
pub fn members_empty(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(a0.is_null()))
}
pub fn membership(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(a0.cast()).membership())
}
pub fn count(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(a0.cast()).count())
}
pub fn plain_var(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(ast_helpers::plain_var_impl(a0))
}
pub fn overlaps(a0: *mut sift_abi::PgNode, a1: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::client::bitmap(a0.cast())
            .overlaps(crate::plan::host::client::bitmap(u2p(a1).cast())),
    ))
}
pub fn planner_settings() -> Result<u64, SiftError> {
    Ok(snapshot::planner_settings().work_mem as u64)
}
pub fn memory_settings() -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let g0 = snapshot::planner_settings();
    let g7 = snapshot::store_settings();
    let hm = pg::hash_limit()?;
    out[1..4].copy_from_slice(&[
        g7.slot_sizes & 0xFFFF,
        (g7.slot_sizes >> 16) & 0xFFFF,
        g0.work_mem as u64,
    ]);
    out[0] = hm;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn serial_function_info(a0: u64, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, u[1] = [a0], p = [u2p(a2)]);
    let r = op_d(2, ap)?;
    Ok((r.action, (r.plan) as usize as u64))
}
pub fn aggregate_checks(a1: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let da = fd_get(u2p(a1), FD_AGGREF_AGGDIRECTARGS);
    let dd = fd_ptr(u2p(a1), FD_AGGREF_AGGDISTINCT);
    let lvl = fd_get(u2p(a1), FD_AGGREF_AGGLEVELSUP);
    let spl = fd_get(u2p(a1), FD_AGGREF_AGGSPLIT);
    out[1..3].copy_from_slice(&[da, list_length(dd.cast())]);
    let ffs = invoke::bool_ptr(
        sift_agg_float_factor_sum as *mut sift_abi::PgNode,
        a1 as usize as *mut sift_abi::PgNode,
    )? != 0;
    let osa = invoke::bool_ptr(
        sift_agg_osa_eligible as *mut sift_abi::PgNode,
        a1 as usize as *mut sift_abi::PgNode,
    )?;
    out[0] = u64::from(lvl != 0 || spl != 0 || ffs) | (osa << 1);
    Ok((out[0], out[1], out[2]))
}
pub fn strip_placeholders(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let jv = cols_api::plan_json_vars_or_test_rs(
            a0 as usize as *mut sift_abi::PgNode,
            a2,
            true,
            false,
        )? as usize as *mut sift_abi::PgNode;
        let st = invoke::ptr_ptr(
            sift_agg_placeholder_strip_strict as *mut sift_abi::PgNode,
            jv,
        )?;
        fd_set_ptr(u2p(a1), FD_TARGETENTRY_EXPR, st);
        Ok(st)
    };
    Ok(value? as usize as u64)
}
pub fn plan_read_column(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr_bool_ptr(
        sift_agg_plan_read_column as *mut sift_abi::PgNode,
        a0 as usize as *mut sift_abi::PgNode,
        a1 as usize as *mut sift_abi::PgNode,
        1,
        a2 as usize as *mut sift_abi::PgNode,
    )
}
pub fn generated_variables(a0: u64) -> Result<u64, SiftError> {
    Ok(fd_get(u2p(a0), FD_AGGPLAN_GEN_VARS))
}
pub fn set_target_expression(a0: u64, a1: u64) -> Result<(), SiftError> {
    fd_set_ptr(
        u2p(a0),
        FD_TARGETENTRY_EXPR,
        a1 as usize as *mut sift_abi::PgNode,
    );
    Ok(())
}
pub fn set_generated_variables(a0: u64, a1: u64) -> Result<(), SiftError> {
    fd_set(u2p(a0), FD_AGGPLAN_GEN_VARS, a1);
    Ok(())
}
pub fn record_function_dependency(a0: u64, a1: u64) -> Result<(), SiftError> {
    let root = fd_ptr(u2p(a0), FD_AGGPLAN_ROOT);
    invoke::void_ptr_u32(
        record_plan_function_dependency as *mut sift_abi::PgNode,
        root,
        a1,
    )?;
    Ok(())
}
pub fn deparse_planning(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let dep = invoke::ptr_ptr_ptr_bool(
            sift_agg_deparse_planning as *mut sift_abi::PgNode,
            a0 as usize as *mut sift_abi::PgNode,
            a1 as usize as *mut sift_abi::PgNode,
            1,
        )?;
        let s1 = if dep.is_null() {
            ""
        } else {
            unsafe { core::ffi::CStr::from_ptr(dep.cast()) }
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
        Ok(p)
    };
    Ok(value? as usize as u64)
}
pub fn ast_volatile(a0: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let v = pg::ast_volatile(u2p(a0))?;
    if v != 0 {
        return {
            out[0] = 1;
            Ok(out[0])
        };
    }
    out[0] = pg::ast_returns_set(u2p(a0))?;
    Ok(out[0])
}
pub fn make_variable(a1: u64, a2: u64, i0: i64, i1: i64) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = Ok(pg::make_var(1, i0, a1, i1, a2, 0)?);
    Ok(value? as usize as u64)
}
pub fn ast_type_layout(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_layout(a0 as u32)?;
    Ok(((ap.len as u16) as u64) | ((ap.byval & 1) << 16))
}
pub fn numeric_out(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::numeric_out(read::const_value(a0))?;
    Ok(ap)
}
pub fn aggregate_final_info(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let cfn = fd_ptr(a0, FD_SIFTAGGRESOLVER_COLUMN);
    let ctx = fd_ptr(a0, FD_SIFTAGGRESOLVER_CTX);
    let ok = invoke::bool_ptr_ptr_bool_ptr(cfn, ctx, a1, 1, a2)?;
    if ok != 0 {
        out[1] = crate::plan::host::inlines::sift_agg_col_input_attno(a2) as u64;
    }
    out[0] = ok;
    Ok(out[0])
}
pub fn mutate_tree(
    node: *mut sift_abi::PgNode,
    entry: u32,
    arg: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut args = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        args,
        p = [node],
        u[1] = [u64::from(entry), (arg) as usize as u64],
        i = [0]
    );
    Ok(op_d(0, args)?.plan.cast())
}
pub fn special_varnos() -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let layout = sift_pg_sys::pg_layout();
    let iv_ov = u64::from(layout.inner_var as u32) | (u64::from(layout.outer_var as u32) << 32);
    let idxv = u64::from(layout.index_var as u32);
    let g3 = snapshot::planner_constants();
    let utf8 = ((g3.encoding >> 16) & 1) != 0;
    let maxl = (g3.encoding >> 24) & 0xFF;
    out[1..3].copy_from_slice(&[iv_ov, idxv]);
    out[0] = u64::from(utf8 || maxl == 1);
    Ok((out[1], out[2]))
}
pub fn make_constant(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: u64,
    i0: i64,
    i1: i64,
) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        if a2 != 0 {
            Ok(pg::null_const(a0, i0, a4)?)
        } else {
            let val = if a5 != 0 {
                let ca = pg::numeric(a1 as i64)?;
                ca
            } else {
                a1
            };
            Ok(pg::make_const(
                a0,
                i0,
                a4,
                i1,
                val,
                0,
                u64::from(!a3.is_null()),
            )?)
        }
    };
    Ok(value? as usize as u64)
}
pub fn make_operator(
    a0: u64,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
    i0: i64,
    i1: i64,
) -> Result<u64, SiftError> {
    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let opno = if a0 != 0 {
            a0
        } else {
            let oa = pg::lookup_operator(i0 as u64, i1 as u64, 0, a5)?;
            oa
        };
        Ok(pg::make_op(opno, a1, 0, a2, a3, 0, a4, 1)?)
    };
    Ok(value? as usize as u64)
}
pub fn relabel_argument(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a0, FD_RELABELTYPE_ARG))
}
pub fn relabel_type(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a0, FD_RELABELTYPE_RESULTTYPE))
}
pub fn interval_constant(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    if a0.is_null() || node_tags(a0, false).1 != 7 {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let nl = fd_get(a0, FD_CONST_CONSTISNULL);
    let ty = fd_get(a0, FD_CONST_CONSTTYPE);
    if nl != 0 || ty != 1186 {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let interval = inspect::interval(a0);
    out[0] = u64::from(interval.month == 0 && interval.day == 0 && interval.time == 0);
    Ok(out[0])
}
pub fn subplan_init_is_simple(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(lut_subplan_ok as *mut sift_abi::PgNode, a0, a1)
}
pub fn subplan_param_count(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let pids = field_pointer(a0, FD_SUBPLAN_PARAMIDS);
    Ok({ list_length(pids.cast()) })
}
pub fn subplan_param(a0: *mut sift_abi::PgNode, i1: i64) -> Result<u64, SiftError> {
    let pids = field_pointer(a0, FD_SUBPLAN_PARAMIDS);
    Ok(if i1 < 0 {
        list_length(pids.cast())
    } else {
        crate::plan::host::client::list_int(pids.cast(), i1)
    })
}
pub fn init_expression_state(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    if a0.is_null() {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let es = field_pointer(a0, FD_PLANSTATE_STATE);
    let ps = if es.is_null() {
        ptr::null_mut()
    } else {
        field_pointer(es, FD_ESTATE_ES_PLANNEDSTMT)
    };
    if ps.is_null() {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let slt = fd_get(a1, FD_SUBPLAN_SUBLINKTYPE);
    let uht = fd_get(a1, FD_SUBPLAN_USEHASHTABLE);
    let te = fd_get(a1, FD_SUBPLAN_TESTEXPR);
    let pp = fd_get(a1, FD_SUBPLAN_PARPARAM);
    let args = fd_get(a1, FD_SUBPLAN_ARGS);
    let sp = fd_get(a1, FD_SUBPLAN_SETPARAM);
    let pid = fd_get(a1, FD_SUBPLAN_PLAN_ID);
    let sps = field_pointer(ps, FD_PLANNEDSTMT_SUBPLANS);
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
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let pl = list_node(sps.cast(), pid_i - 1);
    out[0] = u64::from(field_pointer(pl, FD_PLAN_EXTPARAM).is_null());
    Ok(out[0])
}
pub fn constant_text(a0: *mut sift_abi::PgNode, a1: u64) -> Result<u64, SiftError> {
    let cv = read::const_value(a0);
    if a1 == 0 {
        Ok(cv)
    } else {
        let ap = pg::packed_bytes(cv)?;
        Ok((ap.packed) as usize as u64)
    }
}
pub fn is_parallel_safe(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let ap = pg::parallel_safe(a0, a1)?;
    Ok(ap)
}
