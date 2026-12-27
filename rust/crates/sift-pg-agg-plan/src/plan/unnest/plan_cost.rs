//! Submodule split from `plan.rs`.

use crate::hooks::agg_col_same;
use crate::hooks::sift_agg_unnest_group_of;
use crate::hooks::{
    sift_rs_un_key_leaf, sift_rs_un_native_map_cost, sift_rs_un_pairs_cost, sift_rs_un_reread_cost,
};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::unnest::{
    AGG_REFUSE_COST, JOIN_INNER, RELOPT_BASEREL, RTE_FUNCTION, SAGG_SRC_ATTR, SIFT_CSTAT_HAS_NDV,
    SIFT_FUSED_MAX_ARMS, distinct_fusable, kind_distinct,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::{SAGG_E_EACH, SAGG_E_EACH_TEXT, SIFT_OPEN_OPS};
use crate::plan::cost::model::sift_card_mean;
use crate::plan::unnest::exists::plan::unnest_tests_beside_inner;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    UNNEST_TAG_SAOP as TAG_SAOP, bms_next_member, bms_num_members, bms_singleton_member, lappend,
    list_len, list_member_ptr, list_nth, node_inspect, pg_globals,
};
use crate::plan::unnest::host_plan::{
    agg_plan_view, extra_having, fact_ok, for_each_source_plan, plan_add_path, rel_card_view,
    rel_info, safety_flag, simple_rel,
};
use crate::plan::unnest::jsonb::{unnest_rte_inner, unnest_rte_joined_inner};
use crate::plan::unnest::jsonb_seed::unnest_seed_inner;
use crate::plan::unnest::plan::unnest_ready_inner;
use crate::plan::unnest::plan::{SIFT_COL_ARRLEN_LANES, UNNEST_FLOOR_ROWS, join_kind};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_OSA;
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLT_VARLENA};
use sift_host::SiftError;

fn quals_of(quals: *const c_void, params: bool) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    for i in 0..list_len(quals)? {
        let ri_ptr = list_nth(quals, i)?;
        let ri = node_inspect(ri_ptr)?;
        if safety_flag(3, ri.ptrs[0], ptr::null(), 0)? == params {
            out = lappend(out, ri_ptr)?;
        }
    }
    Ok(out)
}

unsafe fn lengths_leaf(p: *mut c_void) -> Result<c_int, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let e = &(*(*pv.xseed)).elem;
        if e.image != 0 {
            let d = &*(*(*pv.leaves).schema).cols.add(e.group_leaf as usize);
            let is_head = d.col_type == SIFT_COLT_VARLENA
                && d.lanes == SIFT_COL_ARRLEN_LANES
                && (d.flags & SIFT_COLD_SHAPE) == 0;
            return Ok(if is_head { e.group_leaf + 1 } else { -1 });
        }
        if e.group_leaf >= 0 || (*pv.leaves).schema.is_null() {
            Ok(e.group_leaf)
        } else {
            Ok(sift_agg_unnest_group_of(pv.leaves, e.attno, ptr::null()))
        }
    }
}

unsafe fn elems_per_row(p: *mut c_void) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let v = rel_card_view(*pv.relid, *pv.is_table)?;
        let gl = lengths_leaf(p)?;
        if v.is_null() || gl < 0 || (gl as u32) >= (*v).ncols {
            return Ok(-1.0);
        }
        if let Some(ensure) = (*v).ensure_col {
            ensure(v, gl as u32);
        }
        let cs = &*(*v).cols.add(gl as usize);
        if cs.total_rows > 0 {
            Ok(sift_card_mean(cs) * (1.0 - (cs.null_rows as f64) / (cs.total_rows as f64)))
        } else {
            Ok(-1.0)
        }
    }
}

pub unsafe fn unnest_rows_inner(p: *mut c_void, input_rows: f64) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let per_row = if !(*pv.elem_rel).is_null() && (*pv.series_rel).is_null() {
            elems_per_row(p)?
        } else {
            -1.0
        };
        if per_row < 0.0 {
            return Ok(input_rows);
        }
        let mut er = requests::RelationPaths::default();
        er.arg0 = *pv.elem_rel;
        let etuples = er.execute()?.f64s[1];
        if etuples <= 0.0 {
            return Ok(input_rows);
        }
        let semi = !(*pv.xseed).is_null() && (*(*pv.xseed)).elem.semi;
        let raw = (if semi {
            input_rows
        } else {
            input_rows / etuples
        }) * per_row;
        let mut cr = requests::ClampRows::default();
        cr.f64s[0] = raw;
        Ok(cr.execute()?.f64s[0])
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_rows`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_rows(p: *const c_void, input_rows: f64) -> f64 {
    pg_call_ret(input_rows, || {
        // SAFETY: `p` is valid.
        unsafe { unnest_rows_inner(p.cast_mut(), input_rows) }
    })
}

/// Exported C-ABI replacement for `sift_agg_unnest_floor_groups`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_floor_groups(p: *const c_void, input_rows: f64) -> f64 {
    pg_call_ret(-1.0, || {
        let mp = p.cast_mut();
        let pv = agg_plan_view(mp)?;
        // SAFETY: `pv` points to valid `AggPlan` fields.
        unsafe {
            let v = rel_card_view(*pv.relid, *pv.is_table)?;
            let per_row = if !(*pv.xseed).is_null() && !(*pv.elem_rel).is_null() {
                elems_per_row(mp)?
            } else {
                -1.0
            };
            let mut rr = requests::RelationPaths::default();
            rr.arg0 = *pv.rel;
            let rel_rows = rr.execute()?.f64s[0];
            let scan = rel_rows * per_row;
            if v.is_null()
                || per_row < 0.0
                || (*pv.spec).nsets > 0
                || input_rows > UNNEST_FLOOR_ROWS
                || scan <= input_rows
            {
                return Ok(-1.0);
            }
            let ix_oid = if !(*pv.index).is_null() {
                let mut ir = requests::PathInfo::default();
                ir.arg0 = *pv.index;
                ir.execute()?.u32s[0]
            } else {
                0
            };
            let mut nd = 1.0f64;
            for j in 0..(*pv.spec).nkeys as usize {
                let k = &*(*pv.spec).key.add(j);
                let idx_leaf = if k.src == SAGG_SRC_ATTR && ix_oid != 0 {
                    let mut lr = requests::PlanOutput::default();
                    lr.i32s[0] = 10;
                    lr.u32s[0] = ix_oid;
                    lr.i32s[1] = k.attno - 1;
                    lr.execute()?.u64s[0] as i32
                } else {
                    -1
                };
                let leaf = sift_rs_un_key_leaf(k, &(*(*pv.xseed)).elem, idx_leaf);
                if leaf < 0 || (leaf as u32) >= (*v).ncols {
                    return Ok(-1.0);
                }
                let cs = &*(*v).cols.add(leaf as usize);
                if (cs.flags & SIFT_CSTAT_HAS_NDV) == 0 {
                    return Ok(-1.0);
                }
                nd *= cs.ndv_est.max(1.0);
            }
            Ok((input_rows * scan).sqrt().min(nd).max(1.0))
        }
    })
}

unsafe fn unheld_rows(p: *mut c_void) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let v = rel_card_view(*pv.relid, *pv.is_table)?;
        let e = &(*(*pv.xseed)).elem;
        let mut rows = 0.0f64;
        if !v.is_null() {
            for c in -1..e.ncols {
                let leaf = if c < 0 {
                    e.group_leaf
                } else {
                    e.col_leaf[c as usize]
                };
                if leaf >= 0 && (leaf as u32) < (*v).ncols {
                    rows = rows.max((*(*v).cols.add(leaf as usize)).unheld_rows as f64);
                }
            }
        }
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.rel;
        Ok(rows.min(rr.execute()?.f64s[0]))
    }
}

pub unsafe fn unnest_read_share_inner(p: *mut c_void, join_rows: f64) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.rel` is valid.
    unsafe {
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.rel;
        let tuples = rr.execute()?.f64s[1];
        let mut gr = requests::PlanOutput::default();
        gr.i32s[0] = 8;
        gr.arg0 = p;
        gr.f64s[2] = join_rows;
        let go = gr.execute()?;
        Ok((go.f64s[0] / tuples.max(1.0)).min(1.0).min(go.f64s[1]))
    }
}

pub unsafe fn unnest_pairs_cost_inner(
    p: *mut c_void,
    input_rel: *const sift_abi::HostRelOptInfo,
) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.rel;
        let rel_i = rr.execute()?;
        let mut ir = requests::RelationPaths::default();
        ir.arg0 = input_rel.cast_mut().cast();
        let in_rows = ir.execute()?.f64s[0];
        let mut selr = requests::Selectivity::default();
        selr.arg0 = *pv.root;
        selr.arg1 = quals_of(rel_i.arg3, true)?;
        selr.i32s[0] = 0;
        selr.i32s[1] = JOIN_INNER;
        let guess = selr.execute()?.f64s[0];
        let unnest_rows = unnest_rows_inner(p, in_rows)?;
        let read = unnest_read_share_inner(p, in_rows)?;
        let mut res_qual = 0.0f64;
        for i in 0..list_len(rel_i.arg3)? {
            let ri_ptr = list_nth(rel_i.arg3, i)?;
            if !list_member_ptr(*pv.key_quals, ri_ptr)? {
                let cl = node_inspect(ri_ptr)?.ptrs[0];
                let cn = node_inspect(cl)?;
                if cn.tag == TAG_SAOP && cn.i32s[0] == 0 {
                    let mut cr = requests::QualCost::default();
                    cr.arg0 = cl;
                    cr.arg1 = *pv.root;
                    res_qual += cr.execute()?.f64s[1];
                }
            }
        }
        let spec = &*pv.spec;
        let mut heavy = 0i32;
        let mut fused_cols = 0i32;
        if spec.nkeys > 0 {
            for j in 0..spec.naggs as usize {
                let a = &*spec.agg.add(j);
                if distinct_fusable(a) {
                    let mut same = 0i32;
                    for pa in sift_pg_base::guard::opt_slice(spec.agg, j) {
                        if distinct_fusable(pa) && agg_col_same(&pa.arg, &a.arg) {
                            same += 1;
                        }
                    }
                    if same % SIFT_FUSED_MAX_ARMS == 0 {
                        fused_cols += 1;
                    }
                } else if kind_distinct(a.kind) || a.kind == SAGG_OSA {
                    heavy += 1;
                }
            }
        }
        let (cpu_op, cpu_tup, _, _, _) = pg_globals()?;
        let has_elem = !(*pv.elem_rel).is_null();
        let (elem_tuples, elem_rows, fn_total) = if has_elem {
            let mut er = requests::RelationPaths::default();
            er.arg0 = *pv.elem_rel;
            let ei = er.execute()?;
            let mut pr = requests::PathRows::default();
            pr.arg0 = ei.arg6;
            let fc = pr.execute()?.f64s[0];
            (ei.f64s[1], ei.f64s[0], fc)
        } else {
            (0.0, 0.0, 0.0)
        };
        let gl = if has_elem {
            (*(*pv.xseed)).elem.group_leaf
        } else {
            -1
        };
        let uh = if gl >= 0 { unheld_rows(p)? } else { 0.0 };
        let mut fcr = requests::PlanOutput::default();
        fcr.i32s[0] = 6;
        fcr.i32s[1] = i32::from(*pv.is_table);
        let fetch_c = fcr.execute()?.f64s[0];
        let reread = if has_elem {
            sift_rs_un_reread_cost(
                gl,
                uh,
                *pv.heap_rows,
                rel_i.f64s[1],
                rel_i.f64s[0],
                fetch_c,
                fn_total,
                elem_rows,
                cpu_tup,
            )
        } else {
            0.0
        };
        Ok(sift_rs_un_pairs_cost(
            has_elem,
            elem_tuples,
            in_rows,
            !(*pv.xseed).is_null() && (*(*pv.xseed)).ndims > 0,
            rel_i.f64s[0],
            rel_i.f64s[1],
            guess,
            unnest_rows,
            read,
            res_qual,
            heavy + fused_cols,
            cpu_op,
            reread,
        ))
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_pairs_cost`.
///
/// # Safety
/// `p` and `input_rel` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_pairs_cost(
    p: *mut c_void,
    input_rel: *const sift_abi::HostRelOptInfo,
) -> f64 {
    pg_call_ret(0.0, || {
        // SAFETY: valid pointers.
        unsafe { unnest_pairs_cost_inner(p, input_rel) }
    })
}

/// Exported C-ABI replacement for `sift_agg_unnest_native_wins`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_native_wins(p: *const c_void, startup_cost: f64) -> bool {
    pg_call_ret(false, || {
        let mp = p.cast_mut();
        let pv = agg_plan_view(mp)?;
        // SAFETY: `pv` points to valid `AggPlan` fields.
        unsafe {
            let map = !(*pv.xseed).is_null()
                && ((*(*pv.xseed)).elem.r#fn == SAGG_E_EACH
                    || (*(*pv.xseed)).elem.r#fn == SAGG_E_EACH_TEXT);
            let per_row = if map { elems_per_row(mp)? } else { -1.0 };
            if per_row < 0.0 {
                return Ok(false);
            }
            let mut pr = requests::PlannerInfo::default();
            pr.arg0 = (*pv.root).cast();
            let all_base = pr.execute()?.arg3;
            if bms_num_members(all_base)? != 2 {
                return Ok(false);
            }
            let mut rr = requests::RelationPaths::default();
            rr.arg0 = *pv.rel;
            let rel_i = rr.execute()?;
            if rel_i.arg6.is_null() {
                return Ok(false);
            }
            let mut cpr = requests::PathRows::default();
            cpr.arg0 = rel_i.arg6;
            if cpr.execute()?.u64s[0] != 0 {
                return Ok(false);
            }
            let v = rel_card_view(*pv.relid, *pv.is_table)?;
            let open_pages = 1.0
                + if !v.is_null() {
                    ((*v).nfiles as f64).max(1.0)
                } else {
                    1.0
                };
            let mut tr = requests::PageCost::default();
            tr.u32s[0] = rel_i.u32s[0];
            let spc_random = tr.execute()?.f64s[0];
            let mut nrr = requests::PlanOutput::default();
            nrr.i32s[0] = 7;
            nrr.arg0 = (*pv.root).cast();
            nrr.arg1 = *pv.rel;
            let native_read = nrr.execute()?.f64s[0];
            let mut er = requests::RelationPaths::default();
            er.arg0 = *pv.elem_rel;
            let ecp = er.execute()?.arg6;
            let mut epr = requests::PathRows::default();
            epr.arg0 = ecp;
            let elem_total = epr.execute()?.f64s[0];
            let (cpu_op, cpu_tup, _, _, _) = pg_globals()?;
            let cost = sift_rs_un_native_map_cost(
                native_read,
                rel_i.f64s[0],
                elem_total,
                per_row,
                cpu_tup,
                cpu_op,
            );
            if cost < startup_cost + open_pages * spc_random {
                let mut ref_r = requests::PricePlan::default();
                ref_r.i32s[0] = 3;
                ref_r.u32s[0] = AGG_REFUSE_COST;
                ref_r.arg0 = c"single".as_ptr().cast_mut().cast();
                ref_r.arg1 = c"a btree read of the few cached fact rows and the pairs of their maps costs less than opening the scan".as_ptr().cast_mut().cast();
                ref_r.f64s[0] = 0.0;
                ref_r.f64s[1] = -1.0;
                ref_r.execute()?;
                return Ok(true);
            }
            Ok(false)
        }
    })
}

unsafe fn try_fact(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    fact: *mut c_void,
    elem_rel: *mut c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
) -> Result<(), SiftError> {
    if !fact_ok(root, fact)? {
        return Ok(());
    }
    let mut rte = CSiftAggElemRte::zeroed();
    if !unnest_rte_inner(root, fact, elem_rel, &mut rte)? {
        return Ok(());
    }
    let elem_id = rel_info(elem_rel)?.i32s[0];
    let (jok, left) = join_kind(root, elem_id)?;
    if !jok {
        return Ok(());
    }
    let having = extra_having(extra)?;
    let in_rows = rel_info(input_rel.cast())?.f64s[0];
    for_each_source_plan(
        root,
        fact,
        input_rel,
        output_rel.cast(),
        |_| Ok(true),
        |p, _s_i, _rel| {
            // SAFETY: `p` is valid `AggPlan`.
            if unsafe { unnest_seed_inner(p, elem_rel, &rte, left)? } {
                let pv = agg_plan_view(p)?;
                // SAFETY: `pv` is valid.
                unsafe {
                    *pv.check_path_avg = pv.has_float8_paths_bounded();
                    unnest_tests_beside_inner(p, &rte, output_rel.cast(), extra, ptr::null())?;
                }
                let mut cr = requests::PlanAction::default();
                cr.arg0 = p;
                cr.arg1 = extra;
                cr.arg2 = group_exprs;
                if cr.execute(18)?.u64s[0] != 0
                    // SAFETY: `p` is valid.
                    && unsafe { unnest_ready_inner(p)? }
                {
                    // SAFETY: `p` is valid.
                    let pc = unsafe { unnest_pairs_cost_inner(p, input_rel)? };
                    plan_add_path(p, group_exprs, having, 0.0, pc, in_rows)?;
                }
            }
            Ok(true)
        },
    )
}

/// Exported C-ABI replacement for `sift_agg_unnest_apply_rel`.
///
/// # Safety
/// Pointers must be valid per `agg/plan/ffi.h`.
pub unsafe extern "C" fn sift_agg_unnest_apply_rel(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rte_ptr: *mut c_void,
) {
    pg_call(|| {
        let rte = node_inspect(rte_ptr)?;
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = rel.cast();
        let ri = rr.execute()?;
        let mut pr = requests::PlannerInfo::default();
        pr.arg0 = root.cast();
        let pi = pr.execute()?;
        if rte.i32s[0] != RTE_FUNCTION
            || rte.i32s[5] == 0
            || ri.i32s[1] != RELOPT_BASEREL
            || !ri.arg3.is_null()
            || bms_num_members(ri.arg1)? != 1
            || bms_num_members(pi.arg3)? != 2
        {
            return Ok(());
        }
        let fact_rti = bms_singleton_member(ri.arg1)?;
        if fact_rti <= 0 || fact_rti >= pi.i32s[0] {
            return Ok(());
        }
        let mut srr = requests::PlannerRelation::default();
        srr.arg0 = root.cast();
        srr.i32s[0] = 0;
        srr.i32s[1] = fact_rti;
        let fact = srr.execute()?.arg0;
        if fact.is_null() {
            return Ok(());
        }
        let mut fr = requests::RelationPaths::default();
        fr.arg0 = fact;
        let fi = fr.execute()?;
        if fi.i32s[1] != RELOPT_BASEREL || fi.arg3.is_null() || fi.arg6.is_null() {
            return Ok(());
        }
        let mut cpr = requests::PathRows::default();
        cpr.arg0 = fi.arg6;
        if cpr.execute()?.u64s[0] != 0 {
            return Ok(());
        }
        let (cpu_op, _, _, _, _) = pg_globals()?;
        let mut nrr = requests::PlanOutput::default();
        nrr.i32s[0] = 7;
        nrr.arg0 = root.cast();
        nrr.arg1 = fact;
        if nrr.execute()?.f64s[0] >= SIFT_OPEN_OPS * cpu_op {
            return Ok(());
        }
        if !fact_ok(root, fact)? {
            return Ok(());
        }
        let mut erte = CSiftAggElemRte::zeroed();
        if !unnest_rte_joined_inner(root, fact, rel.cast(), &mut erte)?
            || (erte.r#fn != SAGG_E_EACH && erte.r#fn != SAGG_E_EACH_TEXT)
        {
            return Ok(());
        }
        for_each_source_plan(
            root,
            fact,
            ptr::null_mut(),
            ptr::null_mut(),
            |_| Ok(true),
            |p, _s_i, _srel| {
                // SAFETY: `p` is valid.
                let per_row = if unsafe { unnest_seed_inner(p, rel.cast(), &erte, false)? } {
                    // SAFETY: `p` is valid.
                    unsafe { elems_per_row(p)? }
                } else {
                    -1.0
                };
                if per_row > 0.0 && per_row < ri.f64s[0] {
                    let mut cl = requests::ClampRows::default();
                    cl.f64s[0] = per_row;
                    let clamped = cl.execute()?.f64s[0];
                    let mut wr = requests::SetRows::default();
                    wr.arg0 = rel.cast();
                    wr.f64s[0] = clamped;
                    wr.execute()?;
                    for pi_idx in 0..list_len(ri.arg7)? {
                        let mut pwr = requests::PathRows::default();
                        pwr.arg0 = list_nth(ri.arg7, pi_idx)?;
                        pwr.i32s[0] = 1;
                        pwr.f64s[0] = clamped;
                        pwr.execute()?;
                    }
                    return Ok(false);
                }
                Ok(true)
            },
        )
    });
}

/// Exported C-ABI replacement for `sift_agg_unnest_upper_paths`.
///
/// # Safety
/// Pointers must be valid per `agg/plan/ffi.h`.
pub unsafe extern "C" fn sift_agg_unnest_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    pg_call(|| {
        let mut qr = requests::PlanAction::default();
        qr.arg0 = root.cast();
        qr.arg1 = output_rel.cast();
        if qr.execute(21)?.u64s[0] == 0 {
            return Ok(());
        }
        let mut br = requests::PlanAction::default();
        br.arg0 = root.cast();
        br.arg1 = input_rel.cast();
        let base = br.execute(22)?.arg0;
        if bms_num_members(base)? != 2 {
            return Ok(());
        }
        let a = bms_next_member(base, -1)?;
        let b = bms_next_member(base, a)?;
        let mut gr = requests::PlanAction::default();
        gr.arg0 = root.cast();
        let group_exprs = gr.execute(23)?.arg0;
        let rel_a = simple_rel(root, a)?;
        let rel_b = simple_rel(root, b)?;
        // SAFETY: valid planner pointers.
        unsafe {
            try_fact(
                root,
                input_rel,
                output_rel,
                rel_a,
                rel_b,
                extra,
                group_exprs,
            )?;
            try_fact(
                root,
                input_rel,
                output_rel,
                rel_b,
                rel_a,
                extra,
                group_exprs,
            )?;
        }
        Ok(())
    });
}
