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
use crate::plan::host::unnest::ops::cat_op;
use crate::plan::host::unnest::plan_exec::plan_op;
use crate::plan::unnest::exists::plan::unnest_tests_beside_inner;
use crate::plan::unnest::host::{
    SiftUnPgReq, UNNEST_TAG_SAOP as TAG_SAOP, bms_next_member, bms_num_members,
    bms_singleton_member, lappend, list_len, list_member_ptr, list_nth, node_inspect, pg_globals,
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
        let mut er = SiftUnPgReq::default();
        er.p[0] = *pv.elem_rel;
        let etuples = plan_op(5, er)?.f64s[1];
        if etuples <= 0.0 {
            return Ok(input_rows);
        }
        let semi = !(*pv.xseed).is_null() && (*(*pv.xseed)).elem.semi;
        let raw = (if semi {
            input_rows
        } else {
            input_rows / etuples
        }) * per_row;
        let mut cr = SiftUnPgReq::default();
        cr.f64s[0] = raw;
        Ok(cat_op(30, cr)?.f64s[0])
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
            let mut rr = SiftUnPgReq::default();
            rr.p[0] = *pv.rel;
            let rel_rows = plan_op(5, rr)?.f64s[0];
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
                let mut ir = SiftUnPgReq::default();
                ir.p[0] = *pv.index;
                plan_op(8, ir)?.u32s[0]
            } else {
                0
            };
            let mut nd = 1.0f64;
            for j in 0..(*pv.spec).nkeys as usize {
                let k = &*(*pv.spec).key.add(j);
                let idx_leaf = if k.src == SAGG_SRC_ATTR && ix_oid != 0 {
                    let mut lr = SiftUnPgReq::default();
                    lr.i32s[0] = 10;
                    lr.u32s[0] = ix_oid;
                    lr.i32s[1] = k.attno - 1;
                    plan_op(57, lr)?.u64s[0] as i32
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
        let mut rr = SiftUnPgReq::default();
        rr.p[0] = *pv.rel;
        Ok(rows.min(plan_op(5, rr)?.f64s[0]))
    }
}

pub unsafe fn unnest_read_share_inner(p: *mut c_void, join_rows: f64) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.rel` is valid.
    unsafe {
        let mut rr = SiftUnPgReq::default();
        rr.p[0] = *pv.rel;
        let tuples = plan_op(5, rr)?.f64s[1];
        let mut gr = SiftUnPgReq::default();
        gr.i32s[0] = 8;
        gr.p[0] = p;
        gr.f64s[2] = join_rows;
        let go = plan_op(57, gr)?;
        Ok((go.f64s[0] / tuples.max(1.0)).min(1.0).min(go.f64s[1]))
    }
}

pub unsafe fn unnest_pairs_cost_inner(
    p: *mut c_void,
    input_rel: *const c_void,
) -> Result<f64, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut rr = SiftUnPgReq::default();
        rr.p[0] = *pv.rel;
        let rel_i = plan_op(5, rr)?;
        let mut ir = SiftUnPgReq::default();
        ir.p[0] = input_rel.cast_mut();
        let in_rows = plan_op(5, ir)?.f64s[0];
        let mut selr = SiftUnPgReq::default();
        selr.p[0] = *pv.root;
        selr.p[1] = quals_of(rel_i.p[3], true)?;
        selr.i32s[0] = 0;
        selr.i32s[1] = JOIN_INNER;
        let guess = cat_op(32, selr)?.f64s[0];
        let unnest_rows = unnest_rows_inner(p, in_rows)?;
        let read = unnest_read_share_inner(p, in_rows)?;
        let mut res_qual = 0.0f64;
        for i in 0..list_len(rel_i.p[3])? {
            let ri_ptr = list_nth(rel_i.p[3], i)?;
            if !list_member_ptr(*pv.key_quals, ri_ptr)? {
                let cl = node_inspect(ri_ptr)?.ptrs[0];
                let cn = node_inspect(cl)?;
                if cn.tag == TAG_SAOP && cn.i32s[0] == 0 {
                    let mut cr = SiftUnPgReq::default();
                    cr.p[0] = cl;
                    cr.p[1] = *pv.root;
                    res_qual += cat_op(31, cr)?.f64s[1];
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
            let mut er = SiftUnPgReq::default();
            er.p[0] = *pv.elem_rel;
            let ei = plan_op(5, er)?;
            let mut pr = SiftUnPgReq::default();
            pr.p[0] = ei.p[6];
            let fc = plan_op(7, pr)?.f64s[0];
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
        let mut fcr = SiftUnPgReq::default();
        fcr.i32s[0] = 6;
        fcr.i32s[1] = i32::from(*pv.is_table);
        let fetch_c = plan_op(57, fcr)?.f64s[0];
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
    input_rel: *const c_void,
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
            let mut pr = SiftUnPgReq::default();
            pr.p[0] = *pv.root;
            let all_base = plan_op(3, pr)?.p[3];
            if bms_num_members(all_base)? != 2 {
                return Ok(false);
            }
            let mut rr = SiftUnPgReq::default();
            rr.p[0] = *pv.rel;
            let rel_i = plan_op(5, rr)?;
            if rel_i.p[6].is_null() {
                return Ok(false);
            }
            let mut cpr = SiftUnPgReq::default();
            cpr.p[0] = rel_i.p[6];
            if plan_op(7, cpr)?.u64s[0] != 0 {
                return Ok(false);
            }
            let v = rel_card_view(*pv.relid, *pv.is_table)?;
            let open_pages = 1.0
                + if !v.is_null() {
                    ((*v).nfiles as f64).max(1.0)
                } else {
                    1.0
                };
            let mut tr = SiftUnPgReq::default();
            tr.u32s[0] = rel_i.u32s[0];
            let spc_random = cat_op(23, tr)?.f64s[0];
            let mut nrr = SiftUnPgReq::default();
            nrr.i32s[0] = 7;
            nrr.p[0] = *pv.root;
            nrr.p[1] = *pv.rel;
            let native_read = plan_op(57, nrr)?.f64s[0];
            let mut er = SiftUnPgReq::default();
            er.p[0] = *pv.elem_rel;
            let ecp = plan_op(5, er)?.p[6];
            let mut epr = SiftUnPgReq::default();
            epr.p[0] = ecp;
            let elem_total = plan_op(7, epr)?.f64s[0];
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
                let mut ref_r = SiftUnPgReq::default();
                ref_r.i32s[0] = 3;
                ref_r.u32s[0] = AGG_REFUSE_COST;
                ref_r.p[0] = c"single".as_ptr().cast_mut().cast();
                ref_r.p[1] = c"a btree read of the few cached fact rows and the pairs of their maps costs less than opening the scan".as_ptr().cast_mut().cast();
                ref_r.f64s[0] = 0.0;
                ref_r.f64s[1] = -1.0;
                plan_op(55, ref_r)?;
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
                let mut cr = SiftUnPgReq::default();
                cr.p[0] = p;
                cr.p[1] = extra;
                cr.p[2] = group_exprs;
                if plan_op(18, cr)?.u64s[0] != 0
                    // SAFETY: `p` is valid.
                    && unsafe { unnest_ready_inner(p)? }
                {
                    // SAFETY: `p` is valid.
                    let pc = unsafe { unnest_pairs_cost_inner(p, input_rel.cast())? };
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
        let mut rr = SiftUnPgReq::default();
        rr.p[0] = rel.cast();
        let ri = plan_op(5, rr)?;
        let mut pr = SiftUnPgReq::default();
        pr.p[0] = root.cast();
        let pi = plan_op(3, pr)?;
        if rte.i32s[0] != RTE_FUNCTION
            || rte.i32s[5] == 0
            || ri.i32s[1] != RELOPT_BASEREL
            || !ri.p[3].is_null()
            || bms_num_members(ri.p[1])? != 1
            || bms_num_members(pi.p[3])? != 2
        {
            return Ok(());
        }
        let fact_rti = bms_singleton_member(ri.p[1])?;
        if fact_rti <= 0 || fact_rti >= pi.i32s[0] {
            return Ok(());
        }
        let mut srr = SiftUnPgReq::default();
        srr.p[0] = root.cast();
        srr.i32s[0] = 0;
        srr.i32s[1] = fact_rti;
        let fact = plan_op(4, srr)?.p[0];
        if fact.is_null() {
            return Ok(());
        }
        let mut fr = SiftUnPgReq::default();
        fr.p[0] = fact;
        let fi = plan_op(5, fr)?;
        if fi.i32s[1] != RELOPT_BASEREL || fi.p[3].is_null() || fi.p[6].is_null() {
            return Ok(());
        }
        let mut cpr = SiftUnPgReq::default();
        cpr.p[0] = fi.p[6];
        if plan_op(7, cpr)?.u64s[0] != 0 {
            return Ok(());
        }
        let (cpu_op, _, _, _, _) = pg_globals()?;
        let mut nrr = SiftUnPgReq::default();
        nrr.i32s[0] = 7;
        nrr.p[0] = root.cast();
        nrr.p[1] = fact;
        if plan_op(57, nrr)?.f64s[0] >= SIFT_OPEN_OPS * cpu_op {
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
                    let mut cl = SiftUnPgReq::default();
                    cl.f64s[0] = per_row;
                    let clamped = cat_op(30, cl)?.f64s[0];
                    let mut wr = SiftUnPgReq::default();
                    wr.p[0] = rel.cast();
                    wr.f64s[0] = clamped;
                    plan_op(6, wr)?;
                    for pi_idx in 0..list_len(ri.p[7])? {
                        let mut pwr = SiftUnPgReq::default();
                        pwr.p[0] = list_nth(ri.p[7], pi_idx)?;
                        pwr.i32s[0] = 1;
                        pwr.f64s[0] = clamped;
                        plan_op(7, pwr)?;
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
        let mut qr = SiftUnPgReq::default();
        qr.p[0] = root.cast();
        qr.p[1] = output_rel.cast();
        if plan_op(21, qr)?.u64s[0] == 0 {
            return Ok(());
        }
        let mut br = SiftUnPgReq::default();
        br.p[0] = root.cast();
        br.p[1] = input_rel.cast();
        let base = plan_op(22, br)?.p[0];
        if bms_num_members(base)? != 2 {
            return Ok(());
        }
        let a = bms_next_member(base, -1)?;
        let b = bms_next_member(base, a)?;
        let mut gr = SiftUnPgReq::default();
        gr.p[0] = root.cast();
        let group_exprs = plan_op(23, gr)?.p[0];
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
