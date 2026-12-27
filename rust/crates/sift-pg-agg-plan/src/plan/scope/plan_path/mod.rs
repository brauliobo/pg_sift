#[cfg(feature = "host-pg")]
pub mod emit;
#[cfg(feature = "host-pg")]
pub mod path;
use crate::plan::abi::scope::{CScopePlan, CScopeSpec, plain_agg_col};
use crate::plan::scope::compile::{compile_fact_quals_rs, sift_rs_scope_plan_compile_agg};
use crate::plan::scope::dim_compose::dimension_groups::{CScopeTopkDim, topk_dim_expr};
use crate::plan::scope::dim_map::sift_agg_scope_dim_join_paths;
use crate::plan::scope::dimension_filters::{
    sift_agg_scope_measure_json, sift_agg_scope_topk_collect_quals, sift_agg_scope_topk_find_dims,
};
use crate::plan::scope::keys_cube::keys::key_var;
use crate::plan::scope::keys_cube::list_cube_out_col;
use crate::plan::scope::lookup_graph::{
    sift_agg_scope_lookup_cost, sift_agg_scope_lookup_group_rows, sift_agg_scope_lookup_out_col,
    sift_agg_scope_lookup_paths,
};
use crate::plan::scope::map_summary::sift_agg_scope_map_each_out_col;
use crate::plan::scope::match_driver::{sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok};
use crate::plan::scope::matching::pairs::plain_table;
use crate::plan::scope::periods::cover::{key_state, topk_in_reach};
use crate::plan::scope::periods::{is_int_type, period_col};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    PgScopeHost, bms_add_range, bms_count, bms_equal, bms_intersect, bms_is_member, cat,
    collect_rtis, copy_obj, cost_snapshot, cstr_to_pg, exec, expr_eq, expr_type_mod_coll,
    guc_snapshot, lappend, lappend_oid, linitial_set, list_concat, list_copy_tail, list_delete_ptr,
    list_len, list_make1, list_member, list_member_ptr, list_nth, list_nth_int, p2u,
    pg_alloc_typed, pg_free, pg_only_host, rte_fetch, scope_pg_call, sift_agg_scope_path_methods,
    sift_agg_scope_scan_methods, strip_relabel, tag, u2p,
};
use crate::plan::scope::plan_driver::sift_rs_scope_plan_add_col;
use crate::plan::scope::route_plan::plan::route_share_summary;
use crate::plan::scope::route_plan::route_keys_eval;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostPlannerInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggCol, CSiftAggSpec};
use sift_scope_plan::plan_core::{
    rows_counted_ok, summary_shape_ok, topk_shape_ok, validate_topk_tie,
};
use sift_vec::scope_plan::path_engine::{
    ReadPriceIn, ScanPriceIn, candidate_cost_total, out_price_delta, read_price_compute,
    run_detach_summary_paths, run_out_has_summary_path, run_pathkey_is_month_asc,
    run_reattach_summary_paths, run_take_child, scan_price_compute,
};
use sift_vec::scope_plan::spec_codec::{InputLayoutError, InputLayoutParams, compute_input_layout};
const TOPK_LIMIT: f64 = sift_scope_plan::spec::SCOPE_TOPK_MAX as f64;
use crate::abi::consts::BTREE_AM_OID;
use crate::plan::consts::{SCOPE_TOPK_MAX_KEYS, SIFT_AGG_MAX_KEYS_INT as SIFT_AGG_MAX_KEYS};
thread_local! {
    static DETACHED_SKIP_PREAGG_OUT: Cell<u64> = const { Cell::new(0) };
}
/// C-ABI mirror of `SiftScopeInputLayout` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeInputLayout {
    pub ps_dim_joins: [c_int; 2],
    pub ps_key_rel: c_int,
    pub ps_member_rel: c_int,
    pub ps_lookups: [c_int; 2],
    pub expr_key: c_int,
    pub expr_lo: [c_int; 2],
    pub expr_hi: [c_int; 2],
    pub expr_dim_sets: [c_int; 2],
    pub expr_dim_nulls: [c_int; 2],
    pub expr_dim_flt_nulls: [c_int; 2],
    pub expr_lookup_nulls: [c_int; 2],
    pub expr_limit: c_int,
    pub expr_offset: c_int,
    pub expr_member_cover: c_int,
    pub expr_scan_params: [c_int; 2],
    pub n_exprs: c_int,
}
/* ---- Column / measure / fact helpers (`agg_plan_scope_path.c`) ---- */
pub fn index_col(p: *const CScopePlan, v: *const c_void) -> Result<i32, SiftError> {
    let pl = unsafe { &*p };
    let v0 = scope_pg::variable(p2u(v), 0)?;
    let fid = scope_pg::relation(p2u(pl.fact), 0)?[0];
    if v0[0] != fid || v0[2] != 0 {
        return Ok(-1);
    }
    let att = v0[1] as i16;
    if pl.index.is_null() {
        if att <= 0 {
            return Ok(-1);
        }
        return Ok(if pl.leaf.is_null() {
            i32::from(att)
        } else {
            cat(5, p2u(pl.root), 8, 4, &[p2u(pl.leaf), fid, att as u64])?[0] as i64 as i32
        });
    }
    let ncols = ((scope_pg::plan_fields(p2u(pl.index), 0, 0)?[2] >> 24) & 0xFFFF) as i32;
    for i in 0..ncols {
        if scope_pg::plan_fields(p2u(pl.index), i as u64, 1)?[0] as i16 == att {
            return Ok(i + 1);
        }
    }
    Ok(-1)
}
pub unsafe extern "C" fn sift_agg_scope_index_col(p: *const CScopePlan, v: *const c_void) -> c_int {
    unsafe { scope_pg_call(-1, || index_col(p, v)) }
}
pub fn fact_attno(p: *const CScopePlan, col: i32) -> Result<i16, SiftError> {
    let pl = unsafe { &*p };
    if !pl.index.is_null() {
        return Ok(scope_pg::plan_fields(p2u(pl.index), (col - 1) as u64, 1)?[0] as i16);
    }
    if pl.leaf.is_null() {
        return Ok(col as i16);
    }
    let fid = scope_pg::relation(p2u(pl.fact), 0)?[0];
    Ok(cat(5, p2u(pl.root), 9, 4, &[p2u(pl.leaf), fid, col as u64])?[0] as i64 as i16)
}
pub fn opfamily(p: *const CScopePlan, col: i32) -> Result<u32, SiftError> {
    unsafe {
        let pl = &*p;
        if pl.index.is_null() {
            Ok(*pl.table_opfamily.add(col as usize))
        } else {
            Ok(scope_pg::plan_fields(p2u(pl.index), (col - 1) as u64, 1)?[1] as u32)
        }
    }
}
pub fn measure_col(
    p: *mut CScopePlan,
    arg: *const c_void,
    is_f8_leaf: *mut bool,
) -> Result<i32, SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(is_f8_leaf, false);
        if tag(p2u(arg))? == 1 {
            let col = index_col(p, arg)?;
            let pl = &*p;
            if col > 0 {
                for m in 0..pl.layout.nmeas.max(0) as usize {
                    if pl.layout.meas_col[m] == col
                        && pl.layout.meas_path[m] == 0
                        && pl.layout.meas_key[m][0] == 0
                    {
                        return Ok(m as i32);
                    }
                }
            }
            return Ok(-1);
        }
        Ok(sift_agg_scope_measure_json(p, arg, is_f8_leaf))
    }
}
pub fn measure_of(p: *mut CScopePlan, arg: *const c_void) -> Result<i32, SiftError> {
    measure_col(p, arg, ptr::null_mut())
}
pub fn fact_ok(root: *mut HostPlannerInfo, rel: *mut c_void) -> Result<bool, SiftError> {
    if rel.is_null() {
        return Ok(false);
    }
    let r0 = scope_pg::relation(p2u(rel), 0)?;
    let r3 = scope_pg::relation(p2u(rel), 3)?;
    Ok((r3[0] & 1) != 0 && plain_table(rte_fetch(p2u(root), r0[0] as u32)?)? && r0[2] == 0)
}
/* ---- Plan compile helpers (`agg_plan_scope_plan.c`) ---- */
pub fn member_var(p: *const CScopePlan, n: u64) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel(n)?;
    Ok(t == 1 && index_col(p, u2p(bare))? == unsafe { (*p).layout.member_col })
}
fn compile_walk(n: u64, p: *mut CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        if n == 0 {
            return Ok(false);
        }
        let t = tag(n)?;
        if t == 23 || t == 22 {
            return Ok(true);
        }
        if t == 21 {
            return Ok(!sift_rs_scope_plan_compile_agg(p, u2p(n)));
        }
        let pl = &*p;
        if key_var(p, u2p(n))? && (pl.spec.by_key || pl.spec.key_given) {
            sift_rs_scope_plan_add_col(p, u2p(n), -1);
            return Ok(false);
        }
        if pl.spec.by_member && member_var(p, n)? {
            sift_rs_scope_plan_add_col(p, u2p(n), -5);
            return Ok(false);
        }
        if !pl.month_expr.is_null() && expr_eq(n, p2u(pl.month_expr))? {
            sift_rs_scope_plan_add_col(p, u2p(n), -2);
            return Ok(false);
        }
        for i in 0..pl.spec.ngroup_dims {
            let de = (*pl.spec.dim_groups.add(i as usize)).expr;
            if expr_eq(n, p2u(de))? {
                sift_rs_scope_plan_add_col(p, u2p(n), -6 - i * 8);
                return Ok(false);
            }
        }
        for i in 0..list_len(p2u(pl.key_rel_group_exprs))? {
            if expr_eq(n, list_nth(p2u(pl.key_rel_group_exprs), i)?)? {
                sift_rs_scope_plan_add_col(p, u2p(n), -6 - 1 - i * 8);
                return Ok(false);
            }
        }
        let pc = period_col(p, u2p(n))?;
        if pc != 0 {
            sift_rs_scope_plan_add_col(p, u2p(n), pc);
            return Ok(false);
        }
        let (mut slot, mut kind) = (-1i32, 3i32);
        if pl.spec.map_each {
            let s = sift_agg_scope_map_each_out_col(p, u2p(n));
            if s >= 0 {
                slot = s;
                kind = 3;
            }
        }
        if slot < 0 && pl.spec.list_cube {
            let s = list_cube_out_col(p, u2p(n))?;
            if s >= 0 {
                slot = s;
                kind = 7;
            }
        }
        if slot < 0 && pl.spec.nlookup_groups > 0 {
            let s = sift_agg_scope_lookup_out_col(p, u2p(n));
            if s >= 0 {
                slot = s;
                kind = 5;
            }
        }
        if slot >= 0 {
            sift_rs_scope_plan_add_col(p, u2p(n), -6 - kind - slot * 8);
            return Ok(false);
        }
        if !pl.bin_band_expr.is_null() && expr_eq(n, p2u(pl.bin_band_expr))? {
            sift_rs_scope_plan_add_col(p, u2p(n), -6 - 6);
            return Ok(false);
        }
        if t == 1 {
            return Ok(true);
        }
        let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
        for i in 0..list_len(kids)? {
            if compile_walk(list_nth(kids, i)?, p)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn plan_fact_rinfo_clause(p: *const CScopePlan, idx: i32) -> Result<(u64, bool), SiftError> {
    let pl = unsafe { &*p };
    let br = scope_pg::relation(p2u(pl.fact), 0)?[1];
    let ri = scope_pg::node_fields(list_nth(br, idx)?, 0, 12)?;
    if ri[1] != 0 {
        return Ok((0, false));
    }
    let cl = ri[0];
    let in_ix =
        !pl.index.is_null() && list_member(scope_pg::plan_fields(p2u(pl.index), 0, 0)?[3], cl)?;
    let in_sum = !pl.summary_index.is_null()
        && scope_pg::expression(
            list_make1(cl)?,
            scope_pg::plan_fields(p2u(pl.summary_index), 0, 0)?[3],
            56,
        )?[0]
            != 0;
    if in_ix || in_sum {
        return Ok((0, true));
    }
    Ok((cl, false))
}
pub fn plan_inspect_qual(
    p: *const CScopePlan,
    clause: u64,
) -> Result<(bool, bool, i32, bool), SiftError> {
    let t = tag(clause)?;
    let is_nt = t == 6;
    let is_op = t == 3;
    let (mut is_null_op, mut null_col) = (false, -1i32);
    if is_nt {
        let nt = scope_pg::node_fields(clause, 0, 7)?;
        is_null_op = nt[1] == 0;
        if tag(nt[0])? == 1 && nt[2] == 0 {
            null_col = index_col(p, u2p(nt[0]))?;
        }
    }
    Ok((is_nt, is_null_op, null_col, is_op))
}
pub fn plan_out_walk_and_exprs(
    p: *mut CScopePlan,
    out: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<(bool, *const c_void), SiftError> {
    let exprs = scope_pg::plan_fields(scope_pg::relation(p2u(out), 5)?[0], 1, 9)?[0];
    let hv = scope_pg::plan_fields(p2u(extra), 2, 9)?[0];
    let ok = !compile_walk(exprs, p)? && (hv == 0 || !compile_walk(hv, p)?);
    Ok((ok, u2p(exprs)))
}
#[allow(clippy::too_many_arguments)]
pub fn plan_agg_prep(
    p: *const CScopePlan,
    written: *mut c_void,
    star_buf: *mut u64,
) -> Result<(*mut c_void, u32, bool, *const c_void, *const c_void), SiftError> {
    let pl = unsafe { &*p };
    let wr = scope_pg::node_fields(p2u(written), 0, 17)?;
    let restype = wr[2] as u32;
    let has_distinct = (wr[3] & 1) != 0;
    let single_arg = if list_len(wr[0])? == 1 {
        scope_pg::node_fields(list_nth(wr[0], 0)?, 0, 11)?[0]
    } else {
        0
    };
    let mut is_rows_counted = false;
    if single_arg != 0 && tag(single_arg)? == 1 {
        let v0 = scope_pg::variable(single_arg, 0)?;
        let fid = scope_pg::relation(p2u(pl.fact), 0)?[0];
        let fnn = scope_pg::relation(p2u(pl.fact), 5)?[2];
        let att = v0[1] as i16;
        if v0[0] == fid
            && v0[2] == 0
            && att > 0
            && (bms_is_member(i32::from(att), fnn)?
                || index_col(p, u2p(single_arg))? == pl.layout.member_col)
        {
            let kr = cat(5, p2u(written), 1, 0, &[])?;
            if kr[0] != 0 {
                let kind = kr[1] as u32;
                let dist_row = kind == 6 && cat(5, p2u(written), 3, 0, &[p2u(pl.fact)])?[0] != 0;
                if rows_counted_ok(
                    kind,
                    pl.spec.by_key,
                    pl.spec.key_given,
                    pl.spec.key_array,
                    pl.once,
                    dist_row,
                ) {
                    is_rows_counted = true;
                }
            }
        }
    }
    let _ = star_buf;
    if is_rows_counted {
        return Ok((
            ptr::null_mut(),
            restype,
            has_distinct,
            u2p(wr[1]),
            ptr::null(),
        ));
    }
    Ok((written, restype, has_distinct, u2p(wr[1]), u2p(single_arg)))
}
pub fn plan_pairs_groups_ok(p: *mut CScopePlan) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        let r6 = scope_pg::relation(p2u(pl.root), 6)?;
        let tlist = scope_pg::query_fields(r6[0], 0)?[3];
        let pid = scope_pg::relation(p2u(pl.pairs), 0)?[0] as i32;
        for i in 0..list_len(r6[2])? {
            let g = cat(2, list_nth(r6[2], i)?, tlist, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
            if !key_var(p, u2p(g))?
                && bms_is_member(pid, scope_pg::expression(p2u(pl.root), g, 5)?[0])?
            {
                if pl.why.is_null() {
                    let dp = cat(2, p2u(pl.root), g, 0, &[1, 0, 0, 0, 0, 0, 0, 8])?[0];
                    let txt = crate::guard::cstr_or_empty(u2p::<c_char>(dp));
                    pl.why = cstr_to_pg(&format!(
                        "the statement reads a column of the scope relation other than its key as a group key: {txt}"
                    ))?;
                }
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn plan_upper_precheck(
    root: *mut HostPlannerInfo,
    in_rel: *mut c_void,
    out_rel: *mut c_void,
) -> Result<bool, SiftError> {
    let guc = guc_snapshot()?.0;
    let q = scope_pg::relation(p2u(root), 6)?[0];
    let q2 = scope_pg::query_fields(q, 2)?;
    let qsec = scope_pg::relation(p2u(root), 8)?[0] as u32 as i32;
    Ok((guc & 1) != 0
        && summary_shape_ok(
            (guc & 2) != 0,
            (guc & 4) != 0,
            (q2[0] & 1) != 0,
            (q2[0] & 8) != 0,
            qsec,
            (q2[0] & 16) != 0,
            (q2[0] & 4) != 0,
            list_len(q2[2])?,
        )
        && scope_pg::relation(p2u(out_rel), 5)?[0] != 0
        && scope_pg::relation(p2u(in_rel), 3)?[3] != 0)
}
pub fn plan_refuse_derived(p: *const CScopePlan) -> Result<(), SiftError> {
    let sum = p2u(unsafe { (*p).summary });
    let oid = cat(3, sum, 12, 1, &[])?[0];
    let am = cat(3, sum, 4, 2, &[])?[0];
    let name = cat(3, sum, 6, 1, &[])?[0];
    let _ = cat(5, oid, 5, 4, &[am, 1, name, 0])?;
    Ok(())
}
pub fn plan_route_fact_ok(
    root: *mut HostPlannerInfo,
    fact: *mut c_void,
) -> Result<bool, SiftError> {
    let guc = guc_snapshot()?.0;
    let fid = scope_pg::relation(p2u(fact), 0)?[0] as u32;
    Ok((guc & 1) != 0
        && (scope_pg::relation(p2u(fact), 3)?[0] & 1) != 0
        && plain_table(rte_fetch(p2u(root), fid)?)?)
}
pub fn plan_int_keys_expr(keys: *const c_void) -> Result<bool, SiftError> {
    let t = expr_type_mod_coll(p2u(keys))?.0;
    let base = if scope_pg::expression(u64::from(t), 1, 21)?[0] != 0 {
        scope_pg::expression(u64::from(t), 0, 21)?[0] as u32
    } else {
        t
    };
    Ok(is_int_type(base))
}
fn topk_limit_param(limit: u64) -> Result<bool, SiftError> {
    if limit == 0 {
        return Ok(false);
    }
    let b = scope_pg::expression(limit, 0, 51)?[0];
    Ok(b != 0 && tag(b)? == 9 && scope_pg::node_fields(b, 0, 20)?[0] == 0)
}
#[allow(clippy::too_many_arguments)]
pub fn plan_topk_precheck(
    root: *mut HostPlannerInfo,
    in_rel: *mut c_void,
) -> Result<Option<(Vec<i32>, u64, u64, i32, i32)>, SiftError> {
    let guc = guc_snapshot()?.0;
    let r6 = scope_pg::relation(p2u(root), 6)?;
    let r7 = scope_pg::relation(p2u(root), 7)?;
    let r8 = scope_pg::relation(p2u(root), 8)?;
    let target = r7[1];
    let brels = bms_intersect(scope_pg::relation(p2u(in_rel), 3)?[1], r6[1])?;
    let q = r6[0];
    let q0 = scope_pg::query_fields(q, 0)?;
    let q1 = scope_pg::query_fields(q, 1)?;
    let q2 = scope_pg::query_fields(q, 2)?;
    let q3 = scope_pg::query_fields(q, 3)?;
    let plain = (q2[0] & (1 | 2 | 16 | 4)) == 0 && q2[1] == 0 && q2[2] == 0 && q2[3] == 0;
    let lc = q3[0] != 0 && tag(q3[0])? == 2 && scope_pg::constant(q3[0], 0)?[0] == 0;
    let oc = q3[1] != 0 && tag(q3[1])? == 2;
    let onull = oc && scope_pg::constant(q3[1], 0)?[0] != 0;
    let lv = if lc {
        scope_pg::constant(q3[0], 0)?[2] as i64
    } else {
        0
    };
    let ov = if oc && !onull {
        scope_pg::constant(q3[1], 0)?[2] as i64
    } else {
        0
    };
    if (guc & 1) == 0 || target == 0 {
        return Ok(None);
    }
    let Some((limit, offset)) = topk_shape_ok(
        (guc & 2) != 0,
        (guc & 4) != 0,
        (q0[0] & 1) != 0,
        plain,
        (q2[0] & 8) != 0,
        r8[0] as u32 as i32,
        r8[2] == 0,
        bms_count(brels)?,
        scope_pg::relation(p2u(root), 2)?[0] as i32,
        q3[2] != 0,
        list_len(q1[3])?,
        f64::from_bits(r8[1]),
        topk_limit_param(q3[0])?,
        lc,
        lv,
        q3[1] == 0,
        topk_limit_param(q3[1])?,
        oc,
        onull,
        ov,
    ) else {
        return Ok(None);
    };
    Ok(Some((collect_rtis(brels)?, brels, target, limit, offset)))
}
pub fn plan_topk_pair_ok(
    p: *mut CScopePlan,
    brels: u64,
    target: u64,
    nr: i32,
) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        Ok(!pl.fact.is_null()
            && !pl.pairs.is_null()
            && fact_ok(pl.root, pl.fact)?
            && sift_agg_scope_pairs_ok(p)
            && sift_agg_scope_pairs_joined(p)
            && !pl.outer
            && scope_pg::relation(p2u(pl.pairs), 3)?[2] == 0
            && (nr <= 2 || { sift_agg_scope_topk_find_dims(p, u2p(brels), u2p(target)) }))
    }
}
fn topk_order(p: *mut CScopePlan, sgc: u64) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let tl = scope_pg::query_fields(scope_pg::relation(p2u(pl.root), 6)?[0], 0)?[3];
    let v = cat(2, sgc, tl, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
    let col = if tag(v)? == 1 {
        index_col(p, u2p(v))?
    } else {
        -1
    };
    let has_ring = if !pl.summary.is_null() {
        bms_is_member(col, p2u(pl.layout.ring_cols))?
    } else {
        exec(5, p2u(pl.scope), 3, 1, &[p2u(pl.irel), col as u64])?[0] != 0
    };
    let sgi = scope_pg::node_fields(sgc, 0, 22)?;
    if col < 1
        || !has_ring
        || scope_pg::expression(sgi[0], u64::from(opfamily(p, col)?), 23)?[0] != 5
    {
        return Ok(false);
    }
    pl.spec.ring_col = col;
    pl.spec.nulls_first = sgi[1] != 0;
    let fnn = scope_pg::relation(p2u(pl.fact), 5)?[2];
    pl.spec.leaf_not_null = bms_is_member(scope_pg::variable(v, 0)?[1] as i16 as i32, fnn)?;
    Ok(true)
}
fn topk_tie(p: *mut CScopePlan, sgc: u64) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let tl = scope_pg::query_fields(scope_pg::relation(p2u(pl.root), 6)?[0], 0)?[3];
    let v = cat(2, sgc, tl, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
    if tag(v)? != 1 {
        return Ok(false);
    }
    let col = index_col(p, u2p(v))?;
    let sgi = scope_pg::node_fields(sgc, 0, 22)?;
    let strat = if col > 0 {
        scope_pg::expression(sgi[0], u64::from(opfamily(p, col)?), 23)?[0] as i32
    } else {
        0
    };
    let fnn = scope_pg::relation(p2u(pl.fact), 5)?[2];
    let nn = bms_is_member(scope_pg::variable(v, 0)?[1] as i16 as i32, fnn)?;
    let vty = scope_pg::variable(v, 1)?[0] as u32;
    let Some(tie_desc) = validate_topk_tie(col, nn, strat, vty) else {
        return Ok(false);
    };
    pl.spec.tie_desc = tie_desc;
    pl.spec.tie_col = col;
    Ok(true)
}
fn topk_fetch_key(p: *mut CScopePlan) -> Result<bool, SiftError> {
    let pl = unsafe { &mut *p };
    let fid = scope_pg::relation(p2u(pl.fact), 0)?[0] as u32;
    let relid = scope_pg::range_table(rte_fetch(p2u(pl.root), fid)?, 1)?[0];
    let fnn = scope_pg::relation(p2u(pl.fact), 5)?[2];
    let ixs = scope_pg::relation(p2u(pl.fact), 4)?[2];
    let irel_oid = cat(3, p2u(pl.irel), 12, 1, &[])?[0];
    for i in 0..list_len(ixs)? {
        let ix = list_nth(ixs, i)?;
        let info = scope_pg::plan_fields(ix, 0, 0)?;
        let fl = info[2];
        let nkey = ((fl >> 8) & 0xFFFF) as u16;
        if info[1] as u32 != BTREE_AM_OID
            || (fl & 1) == 0
            || (fl & 2) == 0
            || (fl & 4) != 0
            || info[3] != 0
            || nkey != 1
        {
            continue;
        }
        let att = scope_pg::plan_fields(ix, 0, 1)?[0] as i16;
        if att <= 0 || !bms_is_member(i32::from(att), fnn)? {
            continue;
        }
        let ty = cat(3, relid, 2, 1, &[att as u64])?[0] as u32;
        if !is_int_type(ty) {
            continue;
        }
        let v = cat(1, u64::from(fid), 0, 0, &[0, 0, 0, 0, att as u64])?[0];
        let col = index_col(p, u2p(v))?;
        let cls = scope_pg::expression(u64::from(ty), 0, 60)?[0];
        if col > 0
            && exec(
                5,
                p2u(pl.ops),
                10,
                1,
                &[irel_oid, u64::from(pl.index.is_null()), col as u64, cls],
            )?[0]
                != 0
        {
            pl.spec.fetch_index = info[0] as u32;
            pl.spec.fetch_col = col;
            return Ok(true);
        }
    }
    Ok(false)
}
fn topk_output(p: *mut CScopePlan, target: u64) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        let relid = cat(3, p2u(pl.irel), 12, 1, &[])?[0];
        let fid = scope_pg::relation(p2u(pl.fact), 0)?[0] as u32;
        let fact_oid = scope_pg::range_table(rte_fetch(p2u(pl.root), fid)?, 1)?[0];
        let exprs = scope_pg::plan_fields(target, 1, 9)?[0];
        let nexprs = list_len(exprs)?;
        let mut fetch = false;
        let mut dim_needed = vec![false; pl.ndim_rels.max(0) as usize];
        pl.scan_spec = MaybeUninit::zeroed().assume_init();
        let _ = exec(2, p2u(&mut pl.scan_spec), 9, 1, &[0, relid])?;
        pl.scan_spec.is_table = pl.index.is_null();
        pl.scan_spec.key = pg_alloc_typed::<CSiftAggCol>(nexprs.max(1) as usize, false)?;
        for i in 0..nexprs {
            let e = list_nth(exprs, i)?;
            let is_key = key_var(p, u2p(e))?;
            let is_var = tag(e)? == 1;
            let col = if is_key || !is_var {
                -1
            } else {
                index_col(p, u2p(e))?
            };
            let mut what = if is_key { -1 } else { col };
            let vty = if is_var {
                scope_pg::variable(e, 1)?[0] as u32
            } else {
                0
            };
            let holds = !is_key
                && col >= 1
                && exec(
                    5,
                    p2u(pl.ops),
                    10,
                    1,
                    &[
                        relid,
                        u64::from(pl.index.is_null()),
                        col as u64,
                        scope_pg::expression(u64::from(vty), 0, 60)?[0],
                    ],
                )?[0]
                    != 0;
            if !is_key && !holds {
                let dwhat = topk_dim_expr(p, e, &mut dim_needed)?;
                if dwhat == -1 {
                    if !is_var {
                        return Ok(false);
                    }
                    let v0 = scope_pg::variable(e, 0)?;
                    if v0[0] as u32 != fid || v0[2] != 0 || (v0[1] as i16) <= 0 {
                        return Ok(false);
                    }
                    what = -4;
                    fetch = true;
                } else {
                    what = dwhat;
                }
            }
            if pl.scan_spec.nkeys == SIFT_AGG_MAX_KEYS {
                return Ok(false);
            }
            let ety = expr_type_mod_coll(e)?.0;
            *(pl.scan_spec.key.cast_mut()).add(pl.scan_spec.nkeys as usize) =
                plain_agg_col(what, ety, 0);
            pl.scan_spec.nkeys += 1;
            let _ = cat(5, p2u(&mut pl.fact_tlist), 2, 4, &[copy_obj(e)?])?;
        }
        pl.spec.ntopk_dims = pl.ndim_rels;
        let tds = pg_alloc_typed::<CScopeTopkDim>(pl.ndim_rels.max(0) as usize, true)?;
        pl.spec.topk_dims = tds.cast();
        for (k, dr) in (sift_pg_base::guard::opt_slice(pl.dim_rels, pl.ndim_rels as usize))
            .iter()
            .enumerate()
        {
            let td = &mut *tds.add(k);
            td.left = dr.left;
            td.pk_index = if dim_needed[k] { dr.pk_index } else { 0 };
            if dim_needed[k] {
                let ftype = cat(3, fact_oid, 2, 1, &[dr.fk_att as u64])?[0] as u32;
                let fv = cat(1, u64::from(fid), 0, 0, &[0, 0, 0, 0, dr.fk_att as u64])?[0];
                let fcol = index_col(p, u2p(fv))?;
                td.fk_att = dr.fk_att;
                td.fk_type = ftype;
                if fcol > 0
                    && exec(
                        5,
                        p2u(pl.ops),
                        10,
                        1,
                        &[
                            relid,
                            0,
                            fcol as u64,
                            scope_pg::expression(u64::from(ftype), 0, 60)?[0],
                        ],
                    )?[0]
                        != 0
                {
                    td.fk_col = fcol;
                } else {
                    td.fk_col = 0;
                    fetch = true;
                }
            }
        }
        sift_agg_scope_topk_collect_quals(p, dim_needed.as_ptr());
        Ok(!fetch || topk_fetch_key(p)?)
    }
}
pub fn plan_topk_step(p: *mut CScopePlan, target: u64, step: u8) -> Result<bool, SiftError> {
    unsafe {
        let pl = &*p;
        let sort_cl = scope_pg::query_fields(scope_pg::relation(p2u(pl.root), 6)?[0], 1)?[3];
        Ok(match step {
            0 => {
                (!pl.spec.key_array
                    || tag(p2u(pl.key_expr))? != 2
                    || cat(5, p2u(pl.key_expr), 5, 3, &[])?[0] as i32 <= SCOPE_TOPK_MAX_KEYS)
                    && (pl.summary.is_null() || pl.layout.topk > 0)
            }
            1 => (compile_fact_quals_rs(p)) && pl.spec.ndim_filters == 0,
            2 => topk_order(p, list_nth(sort_cl, 0)?)?,
            3 => !pl.spec.ranged || pl.spec.ring_col == pl.layout.time_col,
            4 => list_len(sort_cl)? == 1 || topk_tie(p, list_nth(sort_cl, 1)?)?,
            _ => topk_output(p, target)?,
        })
    }
}
pub fn plan_topk_emit(
    p: *mut CScopePlan,
    root: *mut HostPlannerInfo,
    out_rel: *mut c_void,
    target: *mut c_void,
) -> Result<bool, SiftError> {
    if !topk_in_reach(p)? {
        return Ok(false);
    }
    let lim_tup = f64::from_bits(scope_pg::relation(p2u(root), 8)?[1]);
    let join = take_child(out_rel, lim_tup)?;
    if join.is_null() {
        return Ok(false);
    }
    let pl = unsafe { &mut *p };
    let join_p2 = scope_pg::plan_fields(p2u(join), 0, 2)?;
    let join_rows = f64::from_bits(join_p2[2]);
    let join_cost = f64::from_bits(join_p2[1]);
    let est_rows = if pl.spec.limit > 0 && pl.spec.offset >= 0 {
        f64::from(pl.spec.limit + pl.spec.offset)
    } else {
        join_rows
    };
    let sort_pks = scope_pg::relation(p2u(root), 7)?[3];
    let cp = cat(
        1,
        p2u(out_rel),
        6,
        1,
        &[
            0.0f64.to_bits(),
            0.0f64.to_bits(),
            est_rows.to_bits(),
            sort_pks,
            0,
            list_make1(p2u(join))?,
            0,
        ],
    )?[0];
    let (mut st, mut tot) = read_price(pl)?;
    let (ost, otot) = out_price_delta_for(pl, est_rows.min(TOPK_LIMIT))?;
    st += ost;
    tot += otot;
    pl.spec.once = pl.once;
    let priv_list = lappend(
        lappend(
            lappend(
                lappend(
                    list_make1(list_make1(cat(5, p2u(&pl.spec), 7, 3, &[])?[0])?)?,
                    p2u(pl.fact_tlist),
                )?,
                0,
            )?,
            scope_exprs(pl)?,
        )?,
        cat(5, p2u(&pl.scan_spec), 13, 4, &[])?[0],
    )?;
    let _ = cat(1, cp, 24, 1, &[st.to_bits(), tot.to_bits(), 0])?;
    let _ = cat(
        1,
        cp,
        25,
        1,
        &[sort_pks, list_make1(p2u(join))?, priv_list, p2u(target)],
    )?;
    let _ = cat(5, cp, 3, 4, &[])?;
    let cp_tot = f64::from_bits(scope_pg::plan_fields(cp, 0, 2)?[1]);
    if pl.spec.summary_oid != 0 {
        let scope_am = cat(3, 0, 100, 4, &[])?[0];
        let _ = cat(
            5,
            u64::from(pl.spec.summary_oid),
            5,
            4,
            &[scope_am, 0, cp_tot.to_bits(), join_cost.to_bits()],
        )?;
    }
    if cp_tot >= join_cost {
        let _ = cat(1, p2u(out_rel), 22, 1, &[p2u(join)])?;
        return Ok(false);
    }
    let _ = cat(1, p2u(out_rel), 22, 1, &[cp])?;
    if !list_member_ptr(scope_pg::relation(p2u(out_rel), 5)?[1], cp)? {
        let _ = cat(1, p2u(out_rel), 22, 1, &[p2u(join)])?;
    }
    Ok(true)
}
pub use crate::plan::scope::plan_path::emit::*;
pub use crate::plan::scope::plan_path::path::*;
