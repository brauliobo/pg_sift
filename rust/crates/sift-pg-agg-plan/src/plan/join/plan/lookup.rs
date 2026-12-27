//! Lookup and rows-paths planning for `agg_plan_join_plan.c`.

use crate::plan::host::join as join_host;
use core::ffi::{c_int, c_void};

use sift_cost::join_plan::{
    ROLE_FACT, ROLE_NONE, join_add_total_cost, join_int_key, join_key_prune_eligible,
    validate_join_shape,
};
use sift_cost::star::plan::star_allow_row_tests;
use sift_host::SiftError;

use crate::hooks::{
    date_ts_pair, join_add_result, join_charge_and_lift, join_collect_lateral, join_cut_rels,
    join_dim_rel_ok, join_dim_rel_passes, join_fact_needs_elem, join_key_prune_one,
    join_placeholder_in_quals, join_prep_test_dim, join_raise_order_ok, join_rows_quiet,
    join_seed_dims, join_seed_resid, note_try_fact,
};
use crate::plan::abi::join::{
    CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::plan::join::pg::bms_free;
use crate::plan::join::pg::bms_is_member;
use crate::plan::join::pg::bms_members;
use crate::plan::join::pg::bms_num_members;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_call;
use crate::plan::join::pg::pg_call_ret;
use crate::plan::join::pg::pg_expr_type;
use crate::plan::join::pg::pg_node_tag;
use crate::plan::join::pg::pg_plain_var;
use crate::plan::join::pg::pg_pull_varnos;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use crate::plan::join::push::push_small_side;
use crate::plan::join::shape::{
    join_chain_dims, join_demotes_lateral_fact, join_dim_lookup_cost, join_elem_keys_late,
    join_elem_nest_ok, join_guessed_keys, join_lookup_cost, join_make_dims, join_one_dim,
    join_outer_covered_ok, join_rows_shape_ok, join_skew_keys,
};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};

use super::*;

fn shape_ok(
    root: u64,
    base: u64,
    output_rel: u64,
    extra: u64,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<bool, SiftError> {
    if !dim_rels_ok(root, sh)?
        || !equivalence_keys(root, base, sh)?
        || (!sh.series.is_null() && join_host::ext::unnest(u64_pm(sh), 0, 2, &[])?[0] == 0)
    {
        return Ok(false);
    }
    join_chain_dims(root, sh, rows)?;
    if !join_clauses(root, base, sh)? {
        return Ok(false);
    }
    if !rows {
        join_host::ext::tail::pg_expression(root, output_rel, 6, &[extra, u64_pm(sh)])?[0];
    }
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        if !sh.dim[i].lateral
            && !join_dim_rel_passes(
                root,
                u64_pm(sh.dim[i].rel),
                sh.nd,
                sh.dim[i].mode,
                !sh.dim[i].on.is_null(),
            )?
        {
            return Ok(false);
        }
    }
    if join_host::ext::exists(root, u64_p(sh), 7, &[])?[0] == 0 || list_len(u64_pm(sh.resid))? > 64
    {
        return Ok(false);
    }
    join_elem_keys_late(root, sh)?;
    let preagg_am = join_host::ext::catalog()?[1] as u32;
    let mut has_preagg = false;
    if preagg_am != 0 {
        let ixs = join_host::structs::relation_subquery(u64_pm(sh.fact))?[2];
        let nix = list_len(ixs)?;
        for i in 0..nix {
            if (join_host::structs::tail::index(list_nth(ixs, i)?)?[1] as u32) == preagg_am {
                has_preagg = true;
            }
        }
    }
    let parse = join_host::structs::planner(root)?[0];
    let has_aggs = ((join_host::structs::query_flags(parse)?[0] >> 8) & 1) != 0;
    let mut ir = shape_ir_basic(sh)?;
    ir.flags = u32::from(sh.semi)
        | (u32::from(!sh.sub_qual.is_null()) << 1)
        | (u32::from(!sh.resid.is_null()) << 2)
        | (u32::from(!sh.splits.is_null()) << 3)
        | (u32::from(!sh.test_dims.is_null()) << 4)
        | (u32::from(has_preagg) << 5)
        | (u32::from(rows) << 6)
        | (u32::from(has_aggs) << 7)
        | (u32::from(join_elem_nest_ok(sh)?) << 8)
        | (u32::from(join_outer_covered_ok(sh)?) << 9);
    let nd_now = sh.nd.max(0) as usize;
    for i in 0..nd_now {
        let d = &sh.dim[i];
        let mut k_needs = false;
        for k in 0..d.nkeys.max(0) as usize {
            if k_needs {
                break;
            }
            let pr = u64_p(d.probe[k]);
            let pty = pg_expr_type(pr)?;
            let pcls = join_host::ext::aggregate_class(u64::from(pty), 0)?[0] as u32;
            if d.null_safe[k]
                || !d.kexpr[k].is_null()
                || pg_node_tag(pr)? != 1
                || join_role(u64_p(sh), pr)? != ROLE_FACT
                || !join_int_key(pcls, pty)
                || (d.mode == SAGG_J_SEMI_EQUI
                    && date_ts_pair(pty, pg_var_info(u64_p(d.key[k]))?.2))
            {
                k_needs = true;
            }
        }
        let is_base = (join_host::structs::relation(u64_pm(d.rel))?[0] & 0xff) == 0;
        ir.dims[i].flags = u32::from(!d.on.is_null())
            | (u32::from(d.lateral) << 1)
            | (u32::from(d.closing) << 2)
            | (u32::from(is_base) << 3)
            | (u32::from(join_dim_rel_ok(root, u64_pm(d.rel), sh.nd)?) << 4)
            | (u32::from(d.mode == SAGG_J_SEMI_EQUI && push_small_side(root, u64_pm(d.rel))?) << 5)
            | (u32::from(k_needs) << 6);
    }
    let nr = list_len(u64_pm(sh.resid))?;
    let mut rvars = Vec::with_capacity(nr);
    for i in 0..nr {
        let ri = list_nth(u64_pm(sh.resid), i)?;
        let cl = join_host::structs::restriction(ri, 0)?[0];
        rvars.push(bms_relmask(pg_pull_varnos(root, cl)?)?);
    }
    Ok(validate_join_shape(&ir, &rvars))
}

fn shape_of(
    root: u64,
    input_rel: u64,
    output_rel: u64,
    extra: u64,
    base: u64,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<bool, SiftError> {
    let nbase = bms_num_members(base)?;
    if (nbase == 1 || join_make_dims(root, base, sh)?)
        && shape_ok(root, base, output_rel, extra, sh, rows)?
    {
        return Ok(true);
    }
    if nbase == 1 {
        return Ok(false);
    }
    let (fact, elem, rte, series) = (sh.fact, sh.elem, sh.rte, sh.series);
    // SAFETY: zero-initialized `CSiftAggJoinShape` is valid.
    *sh = unsafe { core::mem::zeroed() };
    sh.fact = fact;
    sh.elem = elem;
    sh.rte = rte;
    sh.series = series;
    let in_relids = join_host::structs::relation(input_rel)?[1];
    Ok(join_one_dim(root, in_relids, sh)? && shape_ok(root, base, output_rel, extra, sh, rows)?)
}

fn plan_dims(root: u64, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    let frelid = (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32;
    let nd = sh.nd.max(0) as usize;
    for d in 0..nd {
        let jd = &mut sh.dim[d];
        let mut probe_attno = [0i16; SIFT_STAR_MAX_KEYS];
        let mut has_kexpr = false;
        for k in 0..jd.nkeys.max(0) as usize {
            let v = pg_plain_var(u64_p(jd.probe[k]))?;
            if v != 0 && jd.kexpr[k].is_null() {
                let (vno, vatt, _, _, _, _, _) = pg_var_info(v)?;
                if vno == frelid {
                    probe_attno[k] = vatt;
                }
            }
            has_kexpr |= !jd.kexpr[k].is_null();
        }
        if bms_num_members(u64_pm(jd.rels))? == 1 && !jd.lateral {
            jd.path = p_u64(
                join_host::ext::dimension_paths(
                    root,
                    u64_pm(sh.fact),
                    1,
                    &[
                        u64_pm(jd.rel),
                        u64::from(jd.mode),
                        jd.nkeys as u64,
                        u64_p(probe_attno.as_ptr()),
                        u64_p(jd.key.as_ptr()),
                    ],
                )?[0],
            );
        } else if jd.path.is_null() {
            jd.path = p_u64(join_host::structs::relation_paths(u64_pm(jd.rel))?[2]);
        }
        if has_kexpr {
            let cur_pt = join_host::structs::tail::path_keys(u64_pm(jd.path))?[0];
            let target = join_host::sort(cur_pt, 0, 1, &[])?[0];
            for k in 0..jd.nkeys.max(0) as usize {
                if !jd.kexpr[k].is_null() {
                    let exprs = join_host::sort(target, 0, 5, &[])?[0];
                    jd.kpos[k] = (list_len(exprs)? + 1) as c_int;
                    join_host::prepare_expression(target, u64_p(jd.kexpr[k]), 1)?[0];
                }
            }
            join_host::prepare_expression(root, target, 2)?[0];
            jd.path =
                p_u64(join_host::sort(root, u64_pm(jd.rel), 2, &[u64_pm(jd.path), target])?[0]);
        }
    }
    join_host::ext::tail::pg_expression(root, u64_pm(sh), 5, &[])?[0];
    Ok(())
}

#[derive(Copy, Clone)]
struct JoinStmt {
    input_rel: u64,
    extra: u64,
    group_exprs: u64,
    sh: *const CSiftAggJoinShape,
    topk: u32,
    charge: *mut f64,
    lift_rows: f64,
    cut: u64,
}

fn has_join_conds(x: &CSiftAggExt) -> bool {
    if !x.resid.is_null() || !x.jexpr.is_null() || !x.kexpr.is_null() {
        return true;
    }
    for d in 0..x.ndims.max(0) as usize {
        if !x.on[d].is_null() {
            return true;
        }
    }
    false
}

pub fn cb_join_compile(arg: *mut c_void, p: u64) -> Result<u64, SiftError> {
    // SAFETY: `arg` is a valid `*const JoinStmt` from `try_fact`.
    let js = unsafe { &*arg.cast::<JoinStmt>() };
    // SAFETY: `js.sh` is a valid `*const CSiftAggJoinShape`.
    let sh = unsafe { &*js.sh };
    let p3 = join_host::structs::tail::aggregate_flags(p)?;
    let allow_tests = star_allow_row_tests(
        js.topk,
        (p3[0] & 1) != 0,
        ((p3[0] >> 3) & 1) != 0,
        ((p3[0] >> 4) & 1) != 0,
    );
    join_host::ext::tail::set_element(p, js.input_rel, 2, &[(p3[0] >> 5) & 1, u64_p(sh.sub_qual)])?
        [0];
    if !join_seed_dims(p, u64_p(sh), js.extra, allow_tests)? {
        return Ok(0);
    }
    let compiled = if js.topk > 0 {
        join_rows_quiet(p, u64_p(sh))?
            && join_host::ext::plan_inputs(p, u64::from(js.topk), 5, &[])?[0] != 0
    } else {
        join_host::ext::plan_inputs(p, js.extra, 4, &[js.group_exprs])?[0] != 0
    };
    if !compiled || !join_seed_resid(p, u64_p(sh))? {
        return Ok(0);
    }
    let x_ptr = join_host::structs::tail::aggregate_plan(p)?[3];
    // SAFETY: `x_ptr` is a valid `CSiftAggExt*`.
    let x = unsafe { &*pc_u64::<CSiftAggExt>(x_ptr) };
    if has_join_conds(x)
        && join_host::ext::ordered_quals(p, 0, 7, &[])?[0] == 0
        && join_host::ext::query_errors(p, u64::from(SIFT_AGG_REFUSE_JSON_ORDER), 8, &[0])?[0] == 0
    {
        return Ok(0);
    }
    if !join_raise_order_ok(p, u64_p(sh), js.cut)? {
        return Ok(0);
    }
    Ok(u64::from(
        !x.unnest || join_host::ext::unnest_tests(p, 0, 0, &[])?[0] != 0,
    ))
}

pub fn cb_join_add(arg: *mut c_void, p: u64) -> Result<(), SiftError> {
    // SAFETY: `arg` is a valid `*const JoinStmt` from `try_fact`.
    let js = unsafe { &*arg.cast::<JoinStmt>() };
    // SAFETY: `js.sh` is a valid `*const CSiftAggJoinShape`.
    let sh = unsafe { &*js.sh };
    let p0 = join_host::structs::tail::aggregate_plan(p)?;
    let p1 = join_host::structs::tail::element_plan(p)?;
    let (xt0, xs) = join_lookup_cost(p0[0], sh, js.input_rel)?;
    let mut children = 0u64;
    let nd = sh.nd.max(0) as usize;
    let mut ctot = [0.0f64; SIFT_STAR_MAX_DIMS];
    let mut cdim = [0.0f64; SIFT_STAR_MAX_DIMS];
    let frelid = (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32;
    join_host::ext::tail::set_element(p, 1.0f64.to_bits(), 4, &[0])?[0];
    for d in 0..nd {
        let jd = &sh.dim[d];
        let child =
            join_host::ext::dimension_paths(p, d as u64, 2, &[u64_pm(jd.rel), u64_pm(jd.path)])?[0];
        children = list_append(children, child)?;
        ctot[d] = f64::from_bits(join_host::structs::tail::path_costs(child)?[2]);
        cdim[d] = if js.topk > 0 {
            f64::from_bits(join_host::ext::join_rules(p0[0], child, 3, &[u64_pm(sh.fact)])?[0])
        } else {
            0.0
        };
        if join_key_prune_eligible(
            jd.lateral,
            jd.mode as u8,
            !sh.elem.is_null(),
            !jd.on.is_null(),
        ) {
            for k in 0..jd.nkeys.max(0) as usize {
                let fvar = if jd.kexpr[k].is_null() {
                    pg_plain_var(u64_p(jd.probe[k]))?
                } else {
                    0
                };
                if fvar != 0
                    && pg_var_info(fvar)?.0 == frelid
                    && !jd.key[k].is_null()
                    && bms_is_member(u64_pm(jd.rels), pg_var_info(u64_p(jd.key[k]))?.0)?
                {
                    join_key_prune_one(p, fvar, u64_pm(jd.rel), u64_p(jd.key[k]))?;
                }
            }
        }
    }
    let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel)?[0]);
    if js.topk == 0 {
        join_host::ext::tail::join_callbacks(p, in_rows.to_bits(), 4, &[])?[0];
    } else {
        join_host::ext::tail::join_callbacks(p, 0, 5, &[])?[0];
    }
    let elem_cost = if !sh.elem.is_null() {
        if !sh.series.is_null() {
            f64::from_bits(join_host::ext::unnest(in_rows.to_bits(), 0, 3, &[])?[0])
        } else {
            f64::from_bits(join_host::ext::unnest(p, js.input_rel, 4, &[])?[0])
        }
    } else {
        0.0
    };
    let xt = join_add_total_cost(
        xt0,
        !sh.elem.is_null(),
        elem_cost,
        js.topk,
        &ctot[..nd],
        &cdim[..nd],
    );
    // SAFETY: `p1[0]` is `&p->spec`.
    let sp_ext = unsafe { (&*pc_u64::<CSiftAggSpec>(p1[0])).ext };
    let dead_dim_idx = if !sp_ext.is_null() && unsafe { (&*sp_ext).unnest } {
        join_host::ext::ordered_quals(u64_pm(sp_ext), 0, 6, &[])?[0] as i64 as i32
    } else {
        -1
    };
    let (dead_tot, dead_start) = if dead_dim_idx >= 0 && (dead_dim_idx as usize) < nd {
        join_dim_lookup_cost(p0[0], sh, js.input_rel, dead_dim_idx as usize)?
    } else {
        (0.0, 0.0)
    };
    join_host::ext::tail::set_element(
        p,
        js.lift_rows.to_bits(),
        3,
        &[
            i64::from(dead_dim_idx) as u64,
            dead_start.to_bits(),
            dead_tot.to_bits(),
        ],
    )?[0];
    join_add_result(
        p,
        js.topk,
        js.extra,
        js.group_exprs,
        children,
        xs,
        xt,
        in_rows,
    )
}

fn try_fact(
    root: u64,
    output_rel: u64,
    fact: u64,
    elem: u64,
    stmt: &JoinStmt,
) -> Result<(), SiftError> {
    // SAFETY: zero-initialized `CSiftAggJoinShape` is valid.
    let mut sh: CSiftAggJoinShape = unsafe { core::mem::zeroed() };
    sh.fact = p_u64(fact);
    sh.elem = p_u64(elem);
    let mut js = *stmt;
    let base = join_host::ext::plan_inputs(root, js.input_rel, 0, &[])?[0];
    note_try_fact();
    if elem != 0 {
        let ok_un = join_host::ext::unnest(root, fact, 0, &[elem, u64_pm(&mut sh.rte)])?[0] != 0;
        let ok_ser = !ok_un
            && join_host::ext::unnest(root, fact, 1, &[elem, u64_pm(&mut sh.series)])?[0] != 0;
        if !ok_un && !ok_ser {
            return Ok(());
        }
    }
    if !shape_of(
        root,
        js.input_rel,
        output_rel,
        js.extra,
        base,
        &mut sh,
        js.topk > 0,
    )? || (js.topk > 0 && !join_rows_shape_ok(root, &sh)?)
    {
        return Ok(());
    }
    if js.topk == 0 {
        let (ok, need_split) = join_prep_test_dim(root, output_rel, js.input_rel, u64_pm(&mut sh))?;
        if !ok && need_split {
            let (rte, series) = (sh.rte, sh.series);
            // SAFETY: zero-initialized `CSiftAggJoinShape` is valid.
            sh = unsafe { core::mem::zeroed() };
            sh.fact = p_u64(fact);
            sh.elem = p_u64(elem);
            sh.rte = rte;
            sh.series = series;
            sh.split_semi = true;
            if !shape_of(
                root,
                js.input_rel,
                output_rel,
                js.extra,
                base,
                &mut sh,
                false,
            )? {
                return Ok(());
            }
            let _ = join_prep_test_dim(root, output_rel, js.input_rel, u64_pm(&mut sh))?;
        }
    }
    plan_dims(root, &mut sh)?;
    let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel)?[0]);
    let guess = join_guessed_keys(root, &sh, in_rows)?;
    let skew = join_skew_keys(root, &sh, in_rows)?;
    js.lift_rows = join_charge_and_lift(fact, output_rel, guess, skew, in_rows, js.charge)?;
    js.sh = &raw const sh;
    join_host::ext::tail::join_callbacks(root, fact, 0, &[output_rel, u64_p(&js)])?[0];
    Ok(())
}

fn try_facts(root: u64, output_rel: u64, js: &JoinStmt) -> Result<(), SiftError> {
    let base = join_host::ext::plan_inputs(root, js.input_rel, 0, &[])?[0];
    let nrels = bms_num_members(base)?;
    if nrels < 1 || nrels > 2 + SIFT_STAR_MAX_DIMS || join_placeholder_in_quals(root, base)? {
        return Ok(());
    }
    let (lat_fns, lat_non_subq) = join_collect_lateral(root, base, js.topk > 0)?;
    let lat_fn_ids = bms_members(lat_fns)?;
    let res = (|| -> Result<(), SiftError> {
        for f in bms_members(base)? {
            let fact = join_host::structs::planner_relation(root, u64::from(f))?[0];
            if fact == 0
                || (nrels == 1
                    && (js.topk > 0
                        || join_host::ext::exists(fact, output_rel, 9, &[js.extra])?[0] == 0))
            {
                continue;
            }
            let plan_ok = join_host::ext::plan_inputs(root, fact, 1, &[])?[0] != 0;
            if (!plan_ok && join_host::ext::plan_inputs(root, fact, 2, &[])?[0] == 0)
                || join_demotes_lateral_fact(root, base, fact)?
            {
                continue;
            }
            if !join_fact_needs_elem(root, lat_non_subq, f as i32)? {
                try_fact(root, output_rel, fact, 0, js)?;
            }
            if plan_ok {
                for &e in &lat_fn_ids {
                    if e == f {
                        continue;
                    }
                    let erel = join_host::structs::planner_relation(root, u64::from(e))?[0];
                    if erel == 0 {
                        continue;
                    }
                    let lrels = bms_members(join_host::structs::relation_subquery(erel)?[1])?;
                    if lrels.len() == 1 && lrels[0] == f {
                        try_fact(root, output_rel, fact, erel, js)?;
                    }
                }
            }
        }
        Ok(())
    })();
    bms_free(lat_fns)?;
    bms_free(lat_non_subq)?;
    res
}

// ---- External C-ABI exports (6 symbols called by non-owned C files) ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_role(sh: *const CSiftAggJoinShape, v: *const c_void) -> c_int {
    pg_call_ret(ROLE_NONE, || join_role(u64_p(sh), u64_p(v)))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_expr_role(sh: *const CSiftAggJoinShape, e: *const c_void) -> c_int {
    pg_call_ret(ROLE_NONE, || {
        // SAFETY: caller passes valid `SiftAggJoinShape*`.
        expr_role_impl(unsafe { &*sh }, u64_p(e), false)
    })
}

/// # Safety
/// `d` must be a valid writable `SiftAggJoinDim*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_add_key_expr_mode(
    d: *mut CSiftAggJoinDim,
    probe: *const c_void,
    key: *const c_void,
    kexpr: *const c_void,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: caller guarantees `d` is valid and writable.
        add_key_expr_mode(
            unsafe { &mut *d },
            u64_p(probe),
            u64_p(key),
            u64_p(kexpr),
            opno,
            inputcollid,
            null_safe,
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_unique_on_keys(
    root: *mut sift_abi::HostPlannerInfo,
    d: *const CSiftAggJoinDim,
) -> bool {
    pg_call_ret(false, || unique_on_keys(u64_pm(root), u64_p(d)))
}

pub extern "C" fn sift_agg_join_rows_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    k: u32,
    cut: *mut c_void,
) {
    pg_call(|| {
        let stmt = JoinStmt {
            input_rel: u64_pm(input_rel),
            extra: 0,
            group_exprs: 0,
            sh: core::ptr::null(),
            topk: k,
            charge: core::ptr::null_mut(),
            lift_rows: 0.0,
            cut: u64_pm(cut),
        };
        try_facts(u64_pm(root), u64_pm(output_rel), &stmt)
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_lookup_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    group_exprs: *mut sift_abi::PgList,
) {
    pg_call(|| {
        let r = u64_pm(root);
        let in_r = u64_pm(input_rel);
        let out_r = u64_pm(output_rel);
        let ex = u64_pm(extra);
        let ge = u64_pm(group_exprs);
        let is_jrel = (join_host::structs::relation(in_r)?[0] & 0xff) == 1;
        if !is_jrel && join_host::ext::exists(in_r, out_r, 9, &[ex])?[0] == 0 {
            return Ok(());
        }
        let sz = join_host::structs::planner(r)?[2] as usize;
        let mut charge = vec![1.0f64; sz.max(1)];
        let cut = join_cut_rels(r, out_r)?;
        if is_jrel {
            join_host::ext::tail::join_callbacks(
                r,
                in_r,
                3,
                &[out_r, ex, ge, u64_pm(charge.as_mut_ptr()), cut],
            )?[0];
        }
        if join_host::ext::plan_inputs(r, out_r, 3, &[])?[0] != 0 {
            let stmt = JoinStmt {
                input_rel: in_r,
                extra: ex,
                group_exprs: ge,
                sh: core::ptr::null(),
                topk: 0,
                charge: charge.as_mut_ptr(),
                lift_rows: 0.0,
                cut,
            };
            try_facts(r, out_r, &stmt)?;
        }
        Ok(())
    });
}
