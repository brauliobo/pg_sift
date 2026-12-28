use super::*;
use crate::hooks::{
    date_ts_pair, join_add_result, join_charge_and_lift, join_collect_lateral, join_cut_rels,
    join_dim_rel_ok, join_dim_rel_passes, join_fact_needs_elem, join_key_prune_one,
    join_placeholder_in_quals, join_prep_test_dim, join_raise_order_ok, join_rows_quiet,
    join_seed_dims, join_seed_resid, note_try_fact,
};
use crate::plan::abi::join::{
    CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::plan::host::client;
use crate::plan::host::fields;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    bms_free, bms_is_member, bms_members, bms_num_members, list_append, list_len, list_nth, p_u64,
    pg_call, pg_call_ret, pg_expr_type, pg_node_tag, pg_plain_var, pg_pull_varnos, pg_var_info,
};
use crate::plan::join::push::push_small_side;
use crate::plan::join::shape::{
    join_chain_dims, join_demotes_lateral_fact, join_dim_lookup_cost, join_elem_keys_late,
    join_elem_nest_ok, join_guessed_keys, join_lookup_cost, join_make_dims, join_one_dim,
    join_outer_covered_ok, join_rows_shape_ok, join_skew_keys,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_cost::join_plan::{
    ROLE_FACT, ROLE_NONE, join_add_total_cost, join_int_key, join_key_prune_eligible,
    validate_join_shape,
};
use sift_cost::star::plan::star_allow_row_tests;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_base::zero::FromZeros;
fn shape_ok(
    root: *mut sift_abi::PgNode,
    base: u64,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<bool, SiftError> {
    if !dim_rels_ok(root, sh)?
        || !equivalence_keys(root, base as usize as *mut sift_abi::PgNode, sh)?
        || (!sh.series.is_null() && join_host::ext::series_quals(ptr::from_mut(sh).cast())? == 0)
    {
        return Ok(false);
    }
    join_chain_dims(root, sh, rows)?;
    if !join_clauses(root, base, sh)? {
        return Ok(false);
    }
    if !rows {
        join_host::ext::tail::exists_collect_filter_dims(
            root,
            output_rel,
            extra,
            ptr::from_mut(sh).cast(),
        )?;
    }
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        if !sh.dim[i].lateral
            && !join_dim_rel_passes(
                u64_p(root),
                u64_p(sh.dim[i].rel),
                sh.nd,
                sh.dim[i].mode,
                !sh.dim[i].on.is_null(),
            )?
        {
            return Ok(false);
        }
    }
    if join_host::ext::exists_main_unique(root, ptr::from_mut(sh).cast())? == 0
        || list_len(sh.resid)? > 64
    {
        return Ok(false);
    }
    join_elem_keys_late(root, sh)?;
    let preagg_am = join_host::ext::catalog()?[1] as u32;
    let mut has_preagg = false;
    if preagg_am != 0 {
        let ixs = join_host::structs::relation_subquery(sh.fact.cast())?[2] as usize
            as *mut sift_abi::PgNode;
        let nix = list_len(ixs.cast())?;
        for i in 0..nix {
            if (join_host::structs::tail::index(list_nth(ixs.cast(), i)?.cast())?[1] as u32)
                == preagg_am
            {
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
            let pr = d.probe[k].cast_mut();
            let pty = pg_expr_type(pr.cast())?;
            let pcls = join_host::ext::aggregate_class(u64::from(pty), 0)?[0] as u32;
            if d.null_safe[k]
                || !d.kexpr[k].is_null()
                || pg_node_tag(pr.cast())? != 1
                || join_role(ptr::from_ref(sh).cast_mut().cast(), pr.cast())? != ROLE_FACT
                || !join_int_key(pcls, pty)
                || (d.mode == SAGG_J_SEMI_EQUI
                    && date_ts_pair(pty, pg_var_info(d.key[k].cast_mut().cast())?.2))
            {
                k_needs = true;
            }
        }
        let is_base = (join_host::structs::relation(d.rel.cast())?[0] & 0xff) == 0;
        ir.dims[i].flags = u32::from(!d.on.is_null())
            | (u32::from(d.lateral) << 1)
            | (u32::from(d.closing) << 2)
            | (u32::from(is_base) << 3)
            | (u32::from(join_dim_rel_ok(u64_p(root), u64_p(d.rel), sh.nd)?) << 4)
            | (u32::from(d.mode == SAGG_J_SEMI_EQUI && push_small_side(root, d.rel.cast())?) << 5)
            | (u32::from(k_needs) << 6);
    }
    let nr = list_len(sh.resid)?;
    let mut rvars = Vec::with_capacity(nr);
    for i in 0..nr {
        let ri = list_nth(sh.resid, i)?.cast::<sift_abi::PgNode>();
        let cl = join_host::structs::restriction(ri, 0)?[0] as usize as *mut sift_abi::PgNode;
        rvars.push(bms_relmask(
            pg_pull_varnos(root, cl)? as usize as *mut sift_abi::PgNode
        )?);
    }
    Ok(validate_join_shape(&ir, &rvars))
}
fn shape_of(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    base: u64,
    sh: &mut CSiftAggJoinShape,
    rows: bool,
) -> Result<bool, SiftError> {
    let nbase = bms_num_members(base as usize as *mut sift_abi::PgBitmapset)?;
    if (nbase == 1 || join_make_dims(root, base as usize as *mut sift_abi::PgNode, sh)?)
        && shape_ok(root, base, output_rel, extra, sh, rows)?
    {
        return Ok(true);
    }
    if nbase == 1 {
        return Ok(false);
    }
    let (fact, elem, rte, series) = (sh.fact, sh.elem, sh.rte, sh.series);
    *sh = FromZeros::new_zeroed();
    sh.fact = fact;
    sh.elem = elem;
    sh.rte = rte;
    sh.series = series;
    let in_relids = join_host::structs::relation(input_rel)?[1];
    Ok(join_one_dim(root, in_relids, sh)? && shape_ok(root, base, output_rel, extra, sh, rows)?)
}
fn plan_dims(root: *mut sift_abi::PgNode, sh: &mut CSiftAggJoinShape) -> Result<(), SiftError> {
    let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
    let nd = sh.nd.max(0) as usize;
    for d in 0..nd {
        let jd = &mut sh.dim[d];
        let mut probe_attno = [0i16; SIFT_STAR_MAX_KEYS];
        let mut has_kexpr = false;
        for k in 0..jd.nkeys.max(0) as usize {
            let v = pg_plain_var(jd.probe[k].cast_mut().cast())?;
            if !v.is_null() && jd.kexpr[k].is_null() {
                let (vno, vatt, _, _, _, _, _) = pg_var_info(v)?;
                if vno == frelid {
                    probe_attno[k] = vatt;
                }
            }
            has_kexpr |= !jd.kexpr[k].is_null();
        }
        if bms_num_members(jd.rels)? == 1 && !jd.lateral {
            jd.path = join_host::ext::dim_path(
                root,
                sh.fact.cast(),
                jd.rel.cast(),
                u64::from(jd.mode),
                jd.nkeys as u64,
                probe_attno.as_ptr().cast_mut().cast(),
                jd.key.as_ptr().cast_mut().cast(),
            )?
            .cast();
        } else if jd.path.is_null() {
            jd.path = p_u64(join_host::structs::relation_paths(jd.rel.cast())?[2]);
        }
        if has_kexpr {
            let cur_pt = join_host::structs::tail::path_keys(jd.path.cast())?[0] as usize
                as *mut sift_abi::PgNode;
            let target = join_host::copy_target(cur_pt)?;
            for k in 0..jd.nkeys.max(0) as usize {
                if !jd.kexpr[k].is_null() {
                    let exprs =
                        join_host::pathtarget_exprs(target)? as usize as *mut sift_abi::PgNode;
                    jd.kpos[k] = (list_len(exprs.cast())? + 1) as i32;
                    join_host::add_column(target, jd.kexpr[k].cast_mut().cast())?;
                }
            }
            join_host::cost_target(root, target)?;
            jd.path = join_host::project_path(root, jd.rel.cast(), jd.path.cast(), target)?.cast();
        }
    }
    join_host::ext::tail::dim_keys_join(root, ptr::from_mut(sh).cast())?;
    Ok(())
}
#[derive(Copy, Clone)]
struct JoinStmt {
    input_rel: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    sh: *const CSiftAggJoinShape,
    topk: u32,
    charge: *mut f64,
    lift_rows: f64,
    cut: *mut sift_abi::PgNode,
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
pub fn cb_join_compile(
    arg: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe {
        let js = &*arg.cast::<JoinStmt>();
        let sh = &*js.sh;
        let p3 = join_host::structs::tail::aggregate_flags(p)?;
        let allow_tests = star_allow_row_tests(
            js.topk,
            (p3[0] & 1) != 0,
            ((p3[0] >> 3) & 1) != 0,
            ((p3[0] >> 4) & 1) != 0,
        );
        join_host::ext::tail::set_plan_input(
            p,
            js.input_rel,
            (p3[0] >> 5) & 1,
            sh.sub_qual.cast_mut().cast(),
        )?;
        if !join_seed_dims(
            u64_p(p),
            u64_p(ptr::from_ref(sh).cast_mut().cast::<sift_abi::PgNode>()),
            u64_p(js.extra),
            allow_tests,
        )? {
            return Ok(0);
        }
        let compiled = if js.topk > 0 {
            join_rows_quiet(
                u64_p(p),
                u64_p(ptr::from_ref(sh).cast_mut().cast::<sift_abi::PgNode>()),
            )? && join_host::ext::rows_compile(p, u64::from(js.topk))? != 0
        } else {
            join_host::ext::compile_on(p, js.extra, js.group_exprs)? != 0
        };
        if !compiled
            || !join_seed_resid(
                u64_p(p),
                u64_p(ptr::from_ref(sh).cast_mut().cast::<sift_abi::PgNode>()),
            )?
        {
            return Ok(0);
        }
        let x_ptr =
            join_host::structs::tail::aggregate_plan(p)?[3] as usize as *mut sift_abi::PgNode;
        let x = &*x_ptr.cast::<CSiftAggExt>();
        if has_join_conds(x)
            && join_host::ext::json_cast_order_ok(p)? == 0
            && join_host::ext::refused_at(p)? == 0
        {
            return Ok(0);
        }
        if !join_raise_order_ok(
            u64_p(p),
            u64_p(ptr::from_ref(sh).cast_mut().cast::<sift_abi::PgNode>()),
            u64_p(js.cut),
        )? {
            return Ok(0);
        }
        Ok(u64::from(
            !x.unnest || join_host::ext::unnest_ready(p)? != 0,
        ))
    }
}
pub fn cb_join_add(arg: *mut sift_abi::PgNode, p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let js = &*arg.cast::<JoinStmt>();
        let sh = &*js.sh;
        let p0 = join_host::structs::tail::aggregate_plan(p)?;
        let (xt0, xs) =
            join_lookup_cost(p0[0] as usize as *mut sift_abi::PgNode, sh, js.input_rel)?;
        let mut children = 0u64;
        let nd = sh.nd.max(0) as usize;
        let mut ctot = [0.0f64; SIFT_STAR_MAX_DIMS];
        let mut cdim = [0.0f64; SIFT_STAR_MAX_DIMS];
        let frelid = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
        join_host::ext::tail::set_plan_key_share(p, 1.0f64.to_bits(), 0)?;
        for d in 0..nd {
            let jd = &sh.dim[d];
            let child =
                join_host::ext::dim_project_pexprs(p, d as u64, jd.rel.cast(), jd.path.cast())?;
            children = list_append(children, u64_p(child))?;
            ctot[d] = f64::from_bits(join_host::structs::tail::path_costs(child)?[2]);
            cdim[d] = if js.topk > 0 {
                f64::from_bits(join_host::ext::dim_cost(
                    p0[0] as usize as *mut sift_abi::PgNode,
                    child,
                    sh.fact.cast(),
                )?)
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
                        pg_plain_var(jd.probe[k].cast_mut().cast())?
                    } else {
                        ptr::null_mut::<c_void>().cast()
                    };
                    if !fvar.is_null()
                        && pg_var_info(fvar)?.0 == frelid
                        && !jd.key[k].is_null()
                        && bms_is_member(jd.rels, pg_var_info(jd.key[k].cast_mut().cast())?.0)?
                    {
                        join_key_prune_one(
                            u64_p(p),
                            u64_p(fvar),
                            u64_p(jd.rel),
                            u64_p(jd.key[k].cast_mut()),
                        )?;
                    }
                }
            }
        }
        let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel)?[0]);
        if js.topk == 0 {
            join_host::ext::tail::scope_route_price(p, in_rows.to_bits())?;
        } else {
            join_host::ext::tail::scope_route_attach(p)?;
        }
        let elem_cost = if !sh.elem.is_null() {
            if !sh.series.is_null() {
                f64::from_bits(join_host::ext::series_cost(in_rows.to_bits())?)
            } else {
                f64::from_bits(join_host::ext::unnest_pairs_cost(p, js.input_rel)?)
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
        let sp_ext = (&*client::fd_addr(p, fields::FD_AGGPLAN_SPEC).cast::<CSiftAggSpec>()).ext;
        let dead_dim_idx = if !sp_ext.is_null() && (&*sp_ext).unnest {
            join_host::ext::two_dead_left_dim(sp_ext.cast())? as i64 as i32
        } else {
            -1
        };
        let (dead_tot, dead_start) = if dead_dim_idx >= 0 && (dead_dim_idx as usize) < nd {
            join_dim_lookup_cost(
                p0[0] as usize as *mut sift_abi::PgNode,
                sh,
                js.input_rel,
                dead_dim_idx as usize,
            )?
        } else {
            (0.0, 0.0)
        };
        join_host::ext::tail::set_plan_dead_dimension(
            p,
            js.lift_rows.to_bits(),
            i64::from(dead_dim_idx) as u64,
            dead_start.to_bits(),
            dead_tot.to_bits(),
        )?;
        join_add_result(
            u64_p(p),
            js.topk,
            u64_p(js.extra),
            u64_p(js.group_exprs),
            children,
            xs,
            xt,
            in_rows,
        )
    }
}
fn try_fact(
    root: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    elem: *mut sift_abi::PgNode,
    stmt: &JoinStmt,
) -> Result<(), SiftError> {
    {
        let mut sh: CSiftAggJoinShape = FromZeros::new_zeroed();
        sh.fact = fact.cast();
        sh.elem = elem.cast();
        let mut js = *stmt;
        let base = join_host::ext::plan_base_relids(root, js.input_rel)?;
        note_try_fact();
        if !elem.is_null() {
            let ok_un =
                join_host::ext::unnest_rte_joined(root, fact, elem, (&raw mut sh.rte).cast())? != 0;
            let ok_ser = !ok_un
                && join_host::ext::series_rte(root, fact, elem, (&raw mut sh.series).cast())? != 0;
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
            let (ok, need_split) = join_prep_test_dim(
                u64_p(root),
                u64_p(output_rel),
                u64_p(js.input_rel),
                u64_p((&raw mut sh).cast::<sift_abi::PgNode>()),
            )?;
            if !ok && need_split {
                let (rte, series) = (sh.rte, sh.series);
                sh = FromZeros::new_zeroed();
                sh.fact = fact.cast();
                sh.elem = elem.cast();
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
                let _ = join_prep_test_dim(
                    u64_p(root),
                    u64_p(output_rel),
                    u64_p(js.input_rel),
                    u64_p((&raw mut sh).cast::<sift_abi::PgNode>()),
                )?;
            }
        }
        plan_dims(root, &mut sh)?;
        let in_rows = f64::from_bits(join_host::structs::relation_size(js.input_rel)?[0]);
        let guess = join_guessed_keys(root, &sh, in_rows)?;
        let skew = join_skew_keys(root, &sh, in_rows)?;
        js.lift_rows = join_charge_and_lift(
            u64_p(fact),
            u64_p(output_rel),
            guess,
            skew,
            in_rows,
            js.charge,
        )?;
        js.sh = &raw const sh;
        join_host::ext::tail::add_fact_paths(
            root,
            fact,
            output_rel,
            (&raw const js).cast_mut().cast(),
        )?;
        Ok(())
    }
}
fn try_facts(
    root: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    js: &JoinStmt,
) -> Result<(), SiftError> {
    let base = join_host::ext::plan_base_relids(root, js.input_rel)?;
    let nrels = bms_num_members(base as usize as *mut sift_abi::PgBitmapset)?;
    if nrels < 1 || nrels > 2 + SIFT_STAR_MAX_DIMS || join_placeholder_in_quals(u64_p(root), base)?
    {
        return Ok(());
    }
    let (lat_fns, lat_non_subq) = join_collect_lateral(u64_p(root), base, js.topk > 0)?;
    let lat_fn_ids = bms_members(lat_fns as usize as *mut sift_abi::PgNode)?;
    let res = (|| -> Result<(), SiftError> {
        for f in bms_members(base as usize as *mut sift_abi::PgNode)? {
            let fact = join_host::structs::planner_relation(root, u64::from(f))?[0];
            if fact.is_null()
                || (nrels == 1
                    && (js.topk > 0
                        || join_host::ext::exists_in_stmt(fact, output_rel, js.extra)? == 0))
            {
                continue;
            }
            let plan_ok = join_host::ext::plan_fact_ok(root, fact)? != 0;
            if (!plan_ok && join_host::ext::partitioned_rel_ok(root, fact)? == 0)
                || join_demotes_lateral_fact(root, base as usize as *mut sift_abi::PgNode, fact)?
            {
                continue;
            }
            if !join_fact_needs_elem(u64_p(root), lat_non_subq, f as i32)? {
                try_fact(root, output_rel, fact, ptr::null_mut(), js)?;
            }
            if plan_ok {
                for &e in &lat_fn_ids {
                    if e == f {
                        continue;
                    }
                    let erel = join_host::structs::planner_relation(root, u64::from(e))?[0];
                    if erel.is_null() {
                        continue;
                    }
                    let lrels = bms_members(
                        join_host::structs::relation_subquery(erel)?[1] as usize
                            as *mut sift_abi::PgNode,
                    )?;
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
pub extern "C" fn sift_agg_join_role(
    sh: *const CSiftAggJoinShape,
    v: *const sift_abi::PgNode,
) -> c_int {
    pg_call_ret(ROLE_NONE, || join_role(sh.cast_mut().cast(), v.cast_mut()))
}
pub extern "C" fn sift_agg_join_expr_role(
    sh: *const CSiftAggJoinShape,
    e: *const sift_abi::PgNode,
) -> c_int {
    pg_call_ret(ROLE_NONE, || {
        expr_role_impl(unsafe { &*sh }, e.cast_mut(), false)
    })
}
pub unsafe extern "C" fn sift_agg_join_add_key_expr_mode(
    d: *mut CSiftAggJoinDim,
    probe: *const sift_abi::PgNode,
    key: *const sift_abi::PgNode,
    kexpr: *const sift_abi::PgNode,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> bool {
    pg_call_ret(false, || {
        add_key_expr_mode(
            unsafe { &mut *d },
            probe.cast_mut(),
            key.cast_mut(),
            kexpr.cast_mut(),
            opno,
            inputcollid,
            null_safe,
        )
    })
}
pub extern "C" fn sift_agg_join_unique_on_keys(
    root: *mut sift_abi::HostPlannerInfo,
    d: *const CSiftAggJoinDim,
) -> bool {
    pg_call_ret(false, || unique_on_keys(root.cast(), d.cast_mut().cast()))
}
pub extern "C" fn sift_agg_join_rows_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    k: u32,
    cut: *mut sift_abi::PgNode,
) {
    pg_call(|| {
        let stmt = JoinStmt {
            input_rel: input_rel.cast(),
            extra: ptr::null_mut(),
            group_exprs: ptr::null_mut(),
            sh: ptr::null(),
            topk: k,
            charge: ptr::null_mut(),
            lift_rows: 0.0,
            cut: cut,
        };
        try_facts(root.cast(), output_rel.cast(), &stmt)
    });
}
pub(crate) fn lookup_paths_impl(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    let r = root.cast::<sift_abi::PgNode>();
    let in_r = input_rel.cast::<sift_abi::PgNode>();
    let out_r = output_rel.cast::<sift_abi::PgNode>();
    let ex = extra;
    let ge = group_exprs.cast::<sift_abi::PgNode>();
    let is_jrel = (join_host::structs::relation(in_r)?[0] & 0xff) == 1;
    if !is_jrel && join_host::ext::exists_in_stmt(in_r, out_r, ex)? == 0 {
        return Ok(());
    }
    let sz = join_host::structs::planner(r)?[2] as usize;
    let need = sz.max(1);
    let mut stack_charge = [1.0f64; 64];
    let mut heap_charge = if need > 64 {
        vec![1.0f64; need]
    } else {
        Vec::new()
    };
    let charge_ptr = if need > 64 {
        heap_charge.as_mut_ptr()
    } else {
        stack_charge.as_mut_ptr()
    };
    let cut = join_cut_rels(u64_p(r), u64_p(out_r))? as usize as *mut sift_abi::PgNode;
    if is_jrel {
        join_host::ext::tail::star_upper_paths(r, in_r, out_r, ex, ge, charge_ptr.cast(), cut)?;
    }
    if join_host::ext::plan_query_ok(r, out_r)? != 0 {
        let stmt = JoinStmt {
            input_rel: in_r,
            extra: ex,
            group_exprs: ge,
            sh: ptr::null(),
            topk: 0,
            charge: charge_ptr,
            lift_rows: 0.0,
            cut,
        };
        try_facts(r, out_r, &stmt)?;
    }
    Ok(())
}
pub extern "C" fn sift_agg_lookup_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgList,
) {
    pg_call(|| lookup_paths_impl(root, input_rel, output_rel, extra, group_exprs));
}
