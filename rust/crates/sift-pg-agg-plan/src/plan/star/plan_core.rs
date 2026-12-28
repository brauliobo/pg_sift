use crate::hooks::pg_fields;
use crate::plan::consts::SIFT_AGG_JOINED_DIM;
use crate::plan::consts::{JOIN_LEFT, JOIN_SEMI};
use crate::plan::consts::{SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM};
use crate::plan::host::inspect;
use crate::plan::s1::ast;
use crate::plan::s1::host::S1Io;
use crate::plan::s1::star_plan;
use crate::plan::star::plan::{HoistCtx, dim_nulling_step, hoist_dim_expr, hoist_step};
use crate::plan::star::run::star_budget_for;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_cost::star::plan::{
    StarAddCostsArgs, StarClassifyClauseKeyArgs, StarJoinedColPlanArgs, StarResolveColumnArgs,
    star_add_costs, star_add_key_slot, star_allow_row_tests, star_classify_clause_key,
    star_dim_fits, star_dim_of, star_empty_none_mask_bits, star_join_step, star_joined_col_plan,
    star_path_dominates, star_resolve_column, star_sort_facts,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_core::sys::crt::host_cb as native_ast;
const SAGG_EMPTY_UNKNOWN: u32 = 4;
use crate::abi::consts::BMS_MULTIPLE;
use crate::abi::consts::JOIN_FULL;
use sift_pg_base::abi::sift_types::CSiftAggKey;
#[derive(Copy, Clone, Default)]
struct StarDim {
    rel: *mut sift_abi::PgNode,
    path: *mut sift_abi::PgNode,
    left: bool,
    limited: bool,
    sparse: bool,
    span: f64,
    guard_dims: u32,
    guard_any_row: u32,
    nkeys: u32,
    fatt: [i16; STAR_MAX_KEYS],
    datt: [i16; STAR_MAX_KEYS],
    fvar: [*mut sift_abi::PgNode; STAR_MAX_KEYS],
    dvar: [*mut PgNode; STAR_MAX_KEYS],
    kopno: [u32; STAR_MAX_KEYS],
    kcoll: [u32; STAR_MAX_KEYS],
}
struct StarGoal {
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgNode,
    topk: u32,
    charge: *mut sift_abi::PgNode,
    cut: u64,
}
struct StarStmt<'a> {
    dims: &'a mut [StarDim],
    nd: usize,
    goal: &'a StarGoal,
    input_rel: *mut sift_abi::PgNode,
    input_rows: f64,
    lift_rows: f64,
    empty_reads: u32,
    dim_empty_none: u32,
    cut_equi_only: bool,
}
struct ClauseKeyCtx<'a> {
    fact: u32,
    dim_rtis: &'a [u32],
    left_mask: u32,
    dims: &'a mut [StarDim],
}
fn add_key(
    d: &mut StarDim,
    f: *mut PgNode,
    v: *mut PgNode,
    opno: u32,
    coll: u32,
) -> Result<bool, SiftError> {
    let fvp = pg_fields::var_info(f.cast_const());
    let vvp = pg_fields::var_info(v.cast_const());
    let fatt = ((fvp >> 16) & 0xffff) as i16;
    let datt = ((vvp >> 16) & 0xffff) as i16;
    let ft = pg_fields::var_type(f.cast_const()) as u32;
    let vt = pg_fields::var_type(v.cast_const()) as u32;
    let agree = star_plan::key_types_agree(u64::from(ft), u64::from(vt), u64::from(coll))? != 0;
    let res = star_add_key_slot(&mut d.nkeys, &mut d.fatt, &mut d.datt, fatt, datt, agree);
    if res == 0 {
        return Ok(false);
    }
    if res == 2 {
        let k = (d.nkeys - 1) as usize;
        d.fvar[k] = f.cast();
        d.dvar[k] = v;
        d.kopno[k] = opno;
        d.kcoll[k] = coll;
    }
    Ok(true)
}
fn equivalence_keys(
    root: *mut sift_abi::PgNode,
    base: *mut sift_abi::PgNode,
    fact: u32,
    dim_rtis: &[u32],
    dims: &mut [StarDim],
) -> Result<bool, SiftError> {
    let ecs = star_plan::plannerinfo_eq_classes(root)?.cast::<PgList>();
    let nec = pg_fields::length(ecs.cast_const()) as i64;
    for ei in 0..nec {
        let ec = pg_fields::nth(ecs.cast_const(), ei);
        let eci = star_plan::ec_equates(ec)?;
        if eci.0 == 0 {
            continue;
        }
        let (members, coll, std_ops) = (eci.1 as usize as *mut PgList, eci.2 as u32, eci.3 != 0);
        let nm = pg_fields::length(members.cast_const()) as i64;
        let (mut rels, mut fvar, mut computed) = (
            ptr::null_mut::<sift_abi::PgNode>(),
            ptr::null_mut::<sift_abi::PgNode>(),
            false,
        );
        for mi in 0..nm {
            let em = pg_fields::nth(members.cast_const(), mi);
            let mo = star_plan::plain_var(em)?;
            if mo.1 != 0 {
                continue;
            }
            let vr = ast::bms_intersect(
                ast::varnos(root, mo.3 as usize as *mut sift_abi::PgNode)?,
                base,
            )?;
            rels = ast::bms_add_members(rels.cast(), vr)?.cast();
            if mo.0 == 0 && ast::members_empty(vr)? == 0 {
                computed = true;
            }
            if mo.0 != 0
                && fvar.is_null()
                && (pg_fields::var_info(mo.0 as *const _) & 0xffff) as u32 == fact
            {
                fvar = (mo.0 as usize as *mut sift_abi::PgNode).cast();
            }
        }
        if ast::membership(rels.cast())? != BMS_MULTIPLE {
            continue;
        }
        if computed || fvar.is_null() || !std_ops {
            return Ok(false);
        }
        for mi in 0..nm {
            let em = pg_fields::nth(members.cast_const(), mi);
            let mi_out = star_plan::plain_var(em)?;
            let v = mi_out.0 as usize as *mut PgNode;
            if v.is_null() || mi_out.1 != 0 {
                continue;
            }
            let vno = (pg_fields::var_info(v.cast_const()) & 0xffff) as u32;
            let d = star_dim_of(dim_rtis, vno);
            if d >= 0 && !dims[d as usize].left {
                let eq_opr = mi_out.2 as u32;
                if !add_key(&mut dims[d as usize], fvar.cast(), v, eq_opr, coll)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}
fn seed_dims(p: *mut sift_abi::PgNode, dims: &[StarDim]) -> Result<bool, SiftError> {
    let x_u64 = star_plan::ext_new(p)?;
    let x = unsafe { &mut *x_u64.cast::<CSiftAggExt>() };
    x.ndims = dims.len() as c_int;
    for (d, dim) in dims.iter().enumerate() {
        let xd = &mut x.dim[d];
        xd.mode = if dim.left {
            SAGG_J_LEFT_EQUI
        } else {
            SAGG_J_INNER_EQUI
        };
        xd.nkeys = dim.nkeys as c_int;
        for k in 0..(dim.nkeys as usize) {
            let out = star_plan::plan_read_column(p, dim.fvar[k], dim.rel, dim.dvar[k].cast())?;
            if out.0 == 0 {
                return Ok(false);
            }
            xd.fatt[k] = out.1 as i32;
            xd.ftype[k] = (out.1 >> 32) as u32;
            xd.ktype[k] = pg_fields::var_type((dim.dvar[k]).cast_const()) as u32;
            xd.kcol[k] = ((pg_fields::var_info((dim.dvar[k]).cast_const()) >> 16) & 0xffff) as i16;
        }
        let mut keys = [CSiftAggKey::default(); STAR_MAX_KEYS];
        for k in 0..(dim.nkeys as usize) {
            keys[k] = CSiftAggKey {
                expr: dim.dvar[k].cast(),
                opno: dim.kopno[k],
                collid: dim.kcoll[k],
                null_safe: false,
            };
        }
        let _ = star_plan::membership(
            p,
            dim.rel,
            keys.as_ptr().cast_mut().cast(),
            u64::from(dim.nkeys),
        )?;
        xd.span = dim.span;
        xd.plan_rows = f64::from_bits(star_plan::relation_estimates(dim.rel)?.0);
        xd.sparse = dim.sparse;
        xd.guard_dims = dim.guard_dims;
        xd.guard_any_row = dim.guard_any_row;
    }
    Ok(true)
}
fn star_compile(p: *mut sift_abi::PgNode, s: &StarStmt<'_>) -> Result<bool, SiftError> {
    let flags = star_plan::features(p)?;
    let is_table = (flags & 1) != 0;
    let rows_morsels = (flags & 2) != 0;
    let unnest_raise = (flags & 4) != 0;
    if s.cut_equi_only && !unnest_raise {
        return Ok(false);
    }
    let allow_tests = star_allow_row_tests(s.goal.topk, is_table, rows_morsels, unnest_raise);
    let tests = allow_tests && !is_table && star_plan::unnest_exists_seed(p, s.goal.extra)? != 0;
    let _ = star_plan::star_plan_features(p, s.input_rel)?;
    if !seed_dims(p, &s.dims[..s.nd])? {
        return Ok(false);
    }
    let ok = star_plan::unnest_exists_compile(
        p,
        s.goal.extra,
        s.goal.group_exprs,
        u64::from(s.goal.topk),
        u64::from(tests) | (u64::from(s.cut_equi_only) << 1),
        u64::from(s.empty_reads) | (u64::from(s.dim_empty_none) << 32),
    )? != 0;
    Ok(ok)
}
fn star_add(p: *mut sift_abi::PgNode, s: &StarStmt<'_>) -> Result<(), SiftError> {
    let mut found = [false; SIFT_STAR_MAX_DIMS];
    let mut dense = [false; SIFT_STAR_MAX_DIMS];
    let mut dcost = [0.0f64; SIFT_STAR_MAX_DIMS];
    let mut crows = [0.0f64; SIFT_STAR_MAX_DIMS];
    let mut children = ptr::null_mut::<sift_abi::PgNode>();
    let _ = star_plan::set_aggplan_spec_key_share_fields(p)?;
    for d in 0..s.nd {
        let dim = &s.dims[d];
        let child = dim_project_pexprs(p, d as c_int, dim.rel, dim.path)?;
        children = ast::append(children.cast(), child)?.cast();
        let ci = star_plan::found_planned(
            p,
            child,
            dim.rel,
            if !dim.left && dim.nkeys == 1 {
                dim.fvar[0]
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            },
            if !dim.left && dim.nkeys == 1 {
                dim.dvar[0].cast::<c_void>().cast()
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            },
            d as i64,
        )?;
        found[d] = ci.0 != 0;
        dcost[d] = f64::from_bits(ci.1);
        crows[d] = f64::from_bits(ci.2);
        dense[d] = dim.span > 0.0;
    }
    let meta = star_plan::scope_route_price(
        p,
        s.lift_rows.to_bits(),
        s.input_rows.to_bits(),
        u64::from(s.goal.topk),
    )?;
    let cpu_op = f64::from_bits(meta.0);
    let row_tests = meta.1 != 0;
    let rt_cost = f64::from_bits(meta.2);
    let key_share = f64::from_bits(meta.3);
    let (xs, xt) = star_add_costs(StarAddCostsArgs {
        found: &found[..s.nd],
        dim_costs: &dcost[..s.nd],
        child_rows: &crows[..s.nd],
        dense: &dense[..s.nd],
        input_rows: s.input_rows,
        cpu_operator_cost: cpu_op,
        row_tests,
        unnest_exists_cost: rt_cost,
        key_share,
    });
    let mut io24_f: [f64; 4] = [s.input_rows, 0.0, 0.0, 0.0];
    star_plan::add_star_path(
        p,
        s.goal.extra,
        s.goal.group_exprs,
        children.cast(),
        xs.to_bits(),
        xt.to_bits(),
        i64::from(s.goal.topk),
        &mut io24_f,
    )?;
    Ok(())
}
fn dims_dominated(
    root: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    dims: &[StarDim],
    output_rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let pre = star_plan::planner_settings(fact, output_rel)?;
    if !pre.0.is_null() {
        return Ok(false);
    }
    let ixl = pre.1.cast::<PgList>();
    for i in 0..(pg_fields::length(ixl.cast_const()) as i64) {
        if star_plan::store_ops_for_oid(pg_fields::nth(ixl.cast_const(), i))? != 0 {
            return Ok(false);
        }
    }
    let mut reads = 0.0f64;
    for dim in dims {
        reads += f64::from_bits(star_plan::dim_cost(root, dim.path, fact)?);
    }
    let pl = pre.2.cast::<PgList>();
    for i in 0..(pg_fields::length(pl.cast_const()) as i64) {
        let p = pg_fields::nth(pl.cast_const(), i);
        let pi = star_plan::path_total(root, p)?;
        if star_path_dominates(
            reads,
            (pi.0 & 1) != 0,
            (pi.0 & 2) != 0,
            f64::from_bits(pi.1),
            (pi.0 & 4) != 0,
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn try_fact(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    base: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    nd: usize,
    goal: &StarGoal,
) -> Result<(), SiftError> {
    if star_plan::join_fact_ok(root, fact)? == 0 {
        return Ok(());
    }
    let budget = star_budget_for(nd as c_int)?;
    let mut dims = [StarDim::default(); SIFT_STAR_MAX_DIMS];
    let mut dim_rtis = [0u32; SIFT_STAR_MAX_DIMS];
    let fact_rti = star_plan::relation_estimates(fact)?.1 as u32;
    let (mut r, mut idx) = (-1i64, 0usize);
    loop {
        r = ast::next(base, r)? as i64;
        if r < 0 {
            break;
        }
        let rel = inspect::simple_rel(root, r);
        if rel == fact {
            continue;
        }
        let rd = star_plan::dim_rel_readable_lim(root, rel)?;
        if rd.1 == 0 {
            return Ok(());
        }
        dim_rtis[idx] = star_plan::relation_estimates(rel)?.1 as u32;
        dims[idx].rel = rel;
        dims[idx].limited = rd.0 != 0;
        idx += 1;
    }
    let jlist = star_plan::plannerinfo_join_info_list(root)?.cast::<PgList>();
    let mut left_mask = 0u32;
    for i in 0..(pg_fields::length(jlist.cast_const()) as i64) {
        let sji = star_plan::star_plan_membership(pg_fields::nth(jlist.cast_const(), i))?;
        if !star_join_step(
            &dim_rtis[..nd],
            (sji.0 & 0xff) == JOIN_LEFT,
            ((sji.0 >> 8) & 1) != 0,
            sji.1 as u32,
            &mut left_mask,
        ) {
            return Ok(());
        }
    }
    for d in 0..nd {
        dims[d].left = ((left_mask >> d) & 1) != 0;
    }
    if !equivalence_keys(root, base, fact_rti, &dim_rtis[..nd], &mut dims[..nd])? {
        return Ok(());
    }
    let mut cctx = ClauseKeyCtx {
        fact: fact_rti,
        dim_rtis: &dim_rtis[..nd],
        left_mask,
        dims: &mut dims[..nd],
    };
    if star_plan::join_for_clauses(root, base, (&mut cctx as *mut ClauseKeyCtx<'_>).cast())? == 0 {
        return Ok(());
    }
    let sh = star_plan::tail::alloc_zero(fact, nd as u64)?;
    let gdims = star_plan::tail::star_plan_alloc_zero()?;
    let mut d_rels = [ptr::null_mut(); SIFT_STAR_MAX_DIMS];
    let mut d_modes = [0u32; SIFT_STAR_MAX_DIMS];
    for d in 0..nd {
        d_rels[d] = dims[d].rel.cast();
        d_modes[d] = if dims[d].left {
            SAGG_J_LEFT_EQUI
        } else {
            SAGG_J_INNER_EQUI
        };
        let _ = star_plan::tail::set_aggjoinshape_dim_fields(
            sh,
            d as u64,
            dims[d].rel,
            u64::from(d_modes[d]),
            u64::from(dims[d].nkeys),
        )?;
        let _ = star_plan::tail::set_aggguarddim_rels_fields(
            (gdims) as usize as u64,
            d as u64,
            dims[d].rel,
            u64::from(d_modes[d]),
            u64::from(dims[d].nkeys),
        )?;
        for k in 0..(dims[d].nkeys as usize) {
            let op_coll = u64::from(dims[d].kopno[k]) | (u64::from(dims[d].kcoll[k]) << 32);
            let _ = star_plan::tail::aggjoinshape_dim_fields(
                sh,
                d as u64,
                k as u64,
                dims[d].dvar[k].cast(),
                dims[d].fvar[k],
                op_coll,
            )?;
            let _ = star_plan::tail::aggguarddim_keys(
                (gdims) as usize as u64,
                d as u64,
                k as u64,
                dims[d].dvar[k].cast(),
            )?;
        }
    }
    let er = star_plan::tail::join_fact_empty_reads(root, output_rel, goal.cut, fact, sh)?;
    let empty_reads = er.0 as u32;
    let cut_equi_only = er.1 != 0;
    let none_rels = er.2 as usize as *mut sift_abi::PgNode;
    let mut none_bits = [0u64; 4];
    let (mut overflow, mut rti) = (false, -1i64);
    loop {
        rti = ast::next(none_rels, rti)? as i64;
        if rti < 0 {
            break;
        }
        if rti < 256 {
            none_bits[(rti >> 6) as usize] |= 1u64 << (rti & 63);
        } else {
            overflow = true;
            break;
        }
    }
    let _ = ast::bms_free(none_rels)?;
    if empty_reads == SAGG_EMPTY_UNKNOWN || overflow {
        return Ok(());
    }
    let Some(dim_empty_none) = star_empty_none_mask_bits(&dim_rtis[..nd], left_mask, &none_bits)
    else {
        return Ok(());
    };
    let mut atts = [0i16; SIFT_STAR_MAX_DIMS];
    for d in 0..nd {
        if dims[d].nkeys == 0 {
            return Ok(());
        }
        let gr =
            star_plan::tail::join_dim_quals_raise(root, output_rel, dims[d].rel, gdims, nd as u64)?;
        if gr.0 == 0 {
            return Ok(());
        }
        dims[d].guard_dims = gr.1 as u32;
        dims[d].guard_any_row = gr.2 as u32;
        let db = star_plan::tail::var_type(
            root,
            dims[d].rel,
            dims[d].dvar[0].cast(),
            dims[d].fvar[0],
            budget,
            u64::from(d_modes[d]) | (u64::from(dims[d].nkeys) << 32),
        )?;
        let dense_bytes = f64::from_bits(db.0);
        dims[d].span = f64::from_bits(db.1);
        dims[d].sparse = db.2 != 0;
        if !star_dim_fits(dense_bytes, dims[d].limited, budget) {
            if dims[d].limited {
                let _ = star_plan::tail::relopt_rows(dims[d].rel)?;
            }
            return Ok(());
        }
        dims[d].path = star_plan::tail::dim_path(
            root,
            fact,
            dims[d].rel,
            dims[d].fatt.as_ptr().cast_mut().cast(),
            dims[d].dvar.as_ptr().cast_mut().cast(),
            u64::from(d_modes[d]) | (u64::from(dims[d].nkeys) << 32),
        )?;
        atts[d] = if dims[d].left || dims[d].nkeys != 1 {
            0
        } else {
            dims[d].fatt[0]
        };
    }
    let input_rows = f64::from_bits(star_plan::relation_estimates(input_rel)?.0);
    let lift_rows = star_plan::tail::star_lift_rows(
        root,
        fact,
        output_rel,
        &atts[..nd],
        &d_rels[..nd],
        goal.charge,
        input_rows,
    )?;
    if dims_dominated(root, fact, &dims[..nd], output_rel)? {
        return Ok(());
    }
    let mut stmt = StarStmt {
        dims: &mut dims[..nd],
        nd,
        goal,
        input_rel,
        input_rows,
        lift_rows,
        empty_reads,
        dim_empty_none,
        cut_equi_only,
    };
    let _ = star_plan::tail::fact_paths(
        root,
        fact,
        output_rel,
        (&mut stmt as *mut StarStmt<'_>).cast(),
    )?;
    Ok(())
}
fn try_facts(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
    goal: &StarGoal,
) -> Result<(), SiftError> {
    let info = star_plan::tail::plan_base_relids(root, input_rel)?;
    let base = info.0 as usize as *mut sift_abi::PgNode;
    let nrels = ast::count(base)? as usize;
    if nrels < 2 || nrels > 1 + SIFT_STAR_MAX_DIMS || info.3 != 0 {
        return Ok(());
    }
    let (ph_list, ji_list) = (
        info.1 as usize as *mut PgList,
        info.2 as usize as *mut PgList,
    );
    for pi in 0..(pg_fields::length(ph_list.cast_const()) as i64) {
        let phi = star_plan::tail::placeholderinfo_ph_eval_at_fields(pg_fields::nth(
            ph_list.cast_const(),
            pi,
        ))?;
        if ast::plain_var(phi.0)?.is_null() {
            for si in 0..(pg_fields::length(ji_list.cast_const()) as i64) {
                let sji =
                    star_plan::star_plan_membership(pg_fields::nth(ji_list.cast_const(), si))?;
                let jt = sji.0 & 0xff;
                if (jt != JOIN_SEMI && ast::overlaps(phi.1, sji.2)? != 0)
                    || (jt == JOIN_FULL && ast::overlaps(phi.1, sji.3)? != 0)
                {
                    return Ok(());
                }
            }
        }
    }
    let mut rtis = [0u32; 1 + SIFT_STAR_MAX_DIMS];
    let mut tups = [0.0f64; 1 + SIFT_STAR_MAX_DIMS];
    let (mut n, mut r) = (0usize, -1i64);
    loop {
        r = ast::next(base, r)? as i64;
        if r < 0 {
            break;
        }
        let rel = inspect::simple_rel(root, r);
        rtis[n] = r as u32;
        tups[n] = f64::from_bits(star_plan::relation_estimates(rel)?.3);
        n += 1;
    }
    star_sort_facts(&mut rtis[..n], &mut tups[..n]);
    for &rti in &rtis[..n] {
        let fact = inspect::simple_rel(root, i64::from(rti));
        try_fact(root, input_rel, base, output_rel, fact, n - 1, goal)?;
    }
    Ok(())
}
fn dim_project_pexprs(
    p: *mut sift_abi::PgNode,
    d: c_int,
    dim_rel: *mut sift_abi::PgNode,
    child: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pi = star_plan::aggplan_spec_ext_fields(p)?;
    let x_ptr = pi.1.cast::<CSiftAggExt>();
    if x_ptr.is_null() || d < 0 {
        return Ok(child);
    }
    let x = unsafe { &mut *x_ptr };
    if d >= x.ndims {
        return Ok(child);
    }
    let npay = x.dim[d as usize].npay.max(0) as usize;
    let mut any = false;
    for c in 0..npay {
        if !star_plan::dim_payload_expr(p, d as u64, c as u64)?.is_null() {
            any = true;
            break;
        }
    }
    if !any {
        return Ok(child);
    }
    let target = star_plan::tail::copy_target(child)?;
    for c in 0..npay {
        let pe = star_plan::dim_payload_expr(p, d as u64, c as u64)?;
        if !pe.is_null() {
            x.dim[d as usize].pres[c] = star_plan::tail::copy(target, pe)? as c_int;
        }
    }
    Ok(star_plan::tail::cost_target(pi.0, dim_rel, target, child)?)
}
pub fn star_upper_paths_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (root, input_rel, output_rel, extra, group_exprs, charge) = (
        r.subject as usize as *mut sift_abi::PgNode,
        r.input as usize as *mut sift_abi::PgNode,
        r.context as usize as *mut sift_abi::PgNode,
        r.target as usize as *mut sift_abi::PgNode,
        r.data as usize as *mut sift_abi::PgNode,
        r.callback as usize as *mut sift_abi::PgNode,
    );
    let cut = r.mode as u64;
    let info = star_plan::tail::plan_base_relids(root, input_rel)?;
    let nrels = ast::count(info.0 as usize as *mut sift_abi::PgNode)? as i64;
    let lat = (info.3 & 1) as i64;
    let refuse_n = if nrels > 1 + (SIFT_STAR_MAX_DIMS as i64) + lat {
        nrels
    } else {
        0
    };
    if star_plan::tail::plan_query_ok(root, output_rel, refuse_n)? == 0 {
        return Ok(());
    }
    let goal = StarGoal {
        extra,
        group_exprs,
        topk: 0,
        charge,
        cut,
    };
    try_facts(root, input_rel, output_rel, &goal)?;
    Ok(())
}
pub fn star_rows_paths_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let goal = StarGoal {
        extra: ptr::null_mut(),
        group_exprs: ptr::null_mut(),
        topk: r.mode as u32,
        charge: ptr::null_mut(),
        cut: r.target,
    };
    try_facts(
        r.subject as usize as *mut sift_abi::PgNode,
        r.input as usize as *mut sift_abi::PgNode,
        r.context as usize as *mut sift_abi::PgNode,
        &goal,
    )?;
    Ok(())
}
pub fn dim_project_pexprs_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = (dim_project_pexprs(
        r.subject as usize as *mut sift_abi::PgNode,
        r.mode as c_int,
        r.input as usize as *mut sift_abi::PgNode,
        r.context as usize as *mut sift_abi::PgNode,
    )?) as usize as u64;
    Ok(())
}
pub fn star_joined_col_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (p, e, out_ptr) = (
            r.subject as usize as *mut sift_abi::PgNode,
            r.input as usize as *mut PgNode,
            r.context as usize as *mut CSiftAggCol,
        );
        let out = &mut *out_ptr;
        if hoist_dim_expr(p, e, r.mode != 0, out)? {
            r.out[0] = 1;
            return Ok(());
        }
        let info = star_plan::expression_info(p, e.cast(), u64::from(r.mode != 0))?;
        let fl = info.0 as u32;
        let restype = (info.0 >> 32) as u32;
        let (ok, unord, last_ord, jrow, scale) = star_joined_col_plan(StarJoinedColPlanArgs {
            piped: (fl & 1) != 0,
            derive_raises: (fl & 2) != 0,
            gen_raises: (fl & 4) != 0,
            raises: (fl & 8) != 0,
            plan_ok: (fl & 16) != 0,
            has_vars: (fl & 32) != 0,
            is_native: (fl & 64) != 0,
            key_generic_ok: (fl & 128) != 0,
            jexpr_order: (info.1 & 0xffff_ffff) as i32,
            jexpr_last_order: (info.1 >> 32) as i32,
            jexpr_unordered: (fl & 256) != 0,
            jexpr_row: (fl & 512) != 0,
            jexpr_nonempty: (fl & 1024) != 0,
            jexpr_may_raise: (fl & 2048) != 0,
        });
        if !ok {
            return Ok(());
        }
        let slot_out = star_plan::pair_expr(
            p,
            e.cast(),
            u64::from(unord) | (u64::from(jrow) << 1),
            last_ord as u32 as u64,
        )?;
        if slot_out.0 == 0 {
            return Ok(());
        }
        *out = mem::zeroed();
        out.typid = restype;
        out.scale = scale;
        out.src = SAGG_SRC_DIM;
        out.dim = SIFT_AGG_JOINED_DIM;
        out.slot = slot_out.1 as c_int;
        out.collid = native_ast::collation(e.cast_const())? as u32;
        r.out[0] = 1;
    }
    Ok(())
}
pub fn compile_snap_entry(r: &mut S1Io) -> Result<(), SiftError> {
    crate::plan::star::plan::star_compile_snap(
        r.subject as usize as *mut sift_abi::PgNode,
        r.input as usize as *mut sift_abi::PgNode,
    )?;
    Ok(())
}
pub fn compile_restore_entry(r: &mut S1Io) -> Result<(), SiftError> {
    crate::plan::star::plan::star_compile_restore(
        r.subject as usize as *mut sift_abi::PgNode,
        r.input as usize as *mut sift_abi::PgNode,
    )?;
    Ok(())
}
pub fn group_key_resno_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] =
        star_plan::tail::query_target_list(r.subject as usize as *mut sift_abi::PgNode, r.mode)?;
    Ok(())
}
pub fn star_column_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (p, e, out_ptr) = (
            r.subject as usize as *mut sift_abi::PgNode,
            r.input as usize as *mut sift_abi::PgNode,
            r.context as usize as *mut CSiftAggCol,
        );
        let v = ast::plain_var(e)?.cast::<PgNode>();
        if !v.is_null()
            && star_plan::series_column(p, v.cast(), r.context as usize as *mut sift_abi::PgNode)?
                != 0
        {
            r.out[0] = 1;
            return Ok(());
        }
        let pi = star_plan::aggplan_spec_ext_fields(p)?;
        let (x_u64, dim_rels) = (pi.1, pi.2.cast::<PgList>());
        if x_u64.is_null() || v.is_null() {
            return Ok(());
        }
        let vtype = pg_fields::var_type(v.cast_const()) as u32;
        if (native_ast::typlen(u32::from(vtype))? as i64) == -2 {
            return Ok(());
        }
        let x = &mut *x_u64.cast::<CSiftAggExt>();
        let vp = pg_fields::var_info(v.cast_const());
        let vno = (vp & 0xffff) as u32;
        let vatt = ((vp >> 16) & 0xffff) as i16;
        let mut d = -1i32;
        for i in 0..x.ndims {
            let dr = pg_fields::nth(dim_rels.cast_const(), i64::from(i));
            let rids = star_plan::relation_estimates(dr)?.2;
            if ast::member(rids, i64::from(vno))? != 0 {
                d = i;
            }
        }
        if d < 0 {
            return Ok(());
        }
        let dr = pg_fields::nth(dim_rels.cast_const(), i64::from(d));
        if star_plan::in_target(dr, v.cast())? == 0 {
            return Ok(());
        }
        let varno = if star_plan::relation_estimates(dr)?.1 == 0 {
            vno
        } else {
            0
        };
        let native = ast::type_native(u64::from(vtype))?.0 != 0;
        let cls = native_ast::type_class(u32::from(vtype))? as u32;
        let xd = &mut x.dim[d as usize];
        let (nk, np) = (xd.nkeys.max(0) as usize, xd.npay.max(0) as usize);
        let (act, val, scale) = star_resolve_column(StarResolveColumnArgs {
            mode: xd.mode as u8,
            nkeys: nk,
            kcol: &xd.kcol[..nk],
            kvarno: &xd.kvarno[..nk],
            fsrc: &xd.fsrc[..nk],
            kx: &xd.kx[..nk],
            kres: &xd.kres[..nk],
            null_safe: xd.null_safe,
            ftype: &xd.ftype[..nk],
            ktype: &xd.ktype[..nk],
            fatt: &xd.fatt[..nk],
            npay: np,
            pcol: &xd.pcol[..np],
            pvarno: &xd.pvarno[..np],
            var_attno: vatt,
            var_type: vtype,
            varno,
            var_cls: cls,
            is_native: native,
        });
        if act == 0 {
            return Ok(());
        }
        let out = &mut *out_ptr;
        *out = mem::zeroed();
        if act == 1 {
            out.attno = val;
            out.typid = vtype;
            out.src = SAGG_SRC_ATTR;
            r.out[0] = 1;
            return Ok(());
        }
        if act == 3 {
            let _ = star_plan::set_dim_payload_expr(p, d as u64, val as u64, ptr::null_mut())?;
            xd.pcol[val as usize] = vatt;
            xd.ptype[val as usize] = vtype;
            xd.pvarno[val as usize] = varno;
            xd.pres[val as usize] = 0;
            xd.npay += 1;
        }
        out.typid = vtype;
        out.scale = scale;
        out.src = SAGG_SRC_DIM;
        out.dim = d;
        out.slot = val;
        r.out[0] = 1;
    }
    Ok(())
}
pub fn star_clause_callback_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        match r.mode {
            1 => {
                let cctx = &mut *(r.input as usize as *mut ClauseKeyCtx<'_>);
                let ci = star_plan::tail::join_key_op(r.subject as usize as *mut sift_abi::PgNode)?;
                let fl = ci.0 as u32;
                let (a, b, opno_coll) = (
                    ci.1 as usize as *mut PgNode,
                    ci.2 as usize as *mut PgNode,
                    ci.3,
                );
                let avno = if !a.is_null() {
                    (pg_fields::var_info(a.cast_const()) & 0xffff) as u32
                } else {
                    0
                };
                let bvno = if !b.is_null() {
                    (pg_fields::var_info(b.cast_const()) & 0xffff) as u32
                } else {
                    0
                };
                let (act, dim, sw) = star_classify_clause_key(StarClassifyClauseKeyArgs {
                    fact_rti: cctx.fact,
                    dim_relids: cctx.dim_rtis,
                    left_mask: cctx.left_mask,
                    is_clone: (fl & 1) != 0,
                    is_key_op: (fl & 2) != 0,
                    is_pushed_down: (fl & 4) != 0,
                    a_valid: !a.is_null(),
                    a_varno: avno,
                    b_valid: !b.is_null(),
                    b_varno: bvno,
                    a_in_outer: (fl & 32) != 0,
                    b_in_outer: (fl & 64) != 0,
                });
                r.out[0] = u64::from(
                    act == 1
                        || (act == 2
                            && add_key(
                                &mut cctx.dims[dim as usize],
                                if sw { b } else { a },
                                if sw { a } else { b },
                                opno_coll as u32,
                                (opno_coll >> 32) as u32,
                            )?),
                );
            }
            2 => {
                let s = &*(r.input as usize as *const StarStmt<'_>);
                r.out[0] = u64::from(star_compile(
                    r.subject as usize as *mut sift_abi::PgNode,
                    s,
                )?);
            }
            3 => {
                let s = &*(r.input as usize as *const StarStmt<'_>);
                star_add(r.subject as usize as *mut sift_abi::PgNode, s)?;
            }
            5 => {
                let hc = &mut *(r.input as usize as *mut HoistCtx);
                r.out[0] = hoist_step(r.subject as usize as *mut sift_abi::PgNode, hc)?;
            }
            6 => {
                r.out[0] = dim_nulling_step(
                    r.subject as usize as *mut sift_abi::PgNode,
                    r.input as usize as *mut sift_abi::PgNode,
                )?;
            }
            _ => {
                let _ = ptr::null::<sift_abi::PgNode>();
            }
        };
    }
    Ok(())
}
