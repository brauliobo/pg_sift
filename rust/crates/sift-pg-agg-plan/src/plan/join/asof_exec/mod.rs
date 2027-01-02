use crate::pg::{NodeOpt, node_ptr, planner_ints, planner_list, planner_node, planner_operator, required_node};
use crate::plan::host::client;
use crate::plan::host::pg::RelationPaths;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
mod sort;
use crate::plan::consts::OID_INT8;
use crate::plan::host::join as join_host;
use crate::plan::ir::shape_refuse::{SiftAsofShape, SiftAsofSpec, sift_shape_asof};
use crate::plan::join::pg::{
    bms_overlap, list_append, list_append_unique_ptr, list_make_ints, pg_call, pg_cost_gucs, pg_var_info, u64_p,
};
use crate::plan::join::search::exports::{child_resno, child_targets, target_has};
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_host::SiftError;
use sift_pg_agg_abi::input::CSiftAggInput;
use sift_planner::join::asof_exec::{asof_classify_strategies, asof_plan_costs, asof_plan_gate_ok, asof_type_ok};
const SSJ_INNER: c_int = 0;
const SSJ_LEFT: c_int = 1;
const SSJ_FULL: c_int = 3;
struct Idiom {
    shape: SiftAsofShape,
    dim_k: *mut PgNode,
    dim_ts: *mut PgNode,
    fact_k: *mut PgNode,
    fact_ts: *mut PgNode,
    payload: *mut PgList,
    projected: *mut PgNode,
    sub_attno: *mut PgNode,
}
fn is_dim_var(n: Option<PgRef<'_, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    let np: *mut PgNode = n.as_ptr().cast();
    if (join_host::jpg_node_tag(planner_node(&np.cast()))? as u32) != 1 {
        return Ok(false);
    }
    let (vno, _, _, lvl, _, _, _) = pg_var_info(planner_node(&np))?;
    Ok(vno == 1 && lvl == 0)
}
fn describe(outerrel: NodeOpt<'_>, sub: u64, id: &mut Idiom) -> Result<bool, SiftError> {
    let q0 = join_host::structs::query_flags(sub)?;
    let q1 = join_host::structs::query_clauses(sub)?;
    let q2 = join_host::structs::query_limits(sub)?;
    let q3_ptr = node_ptr(sub);
    let q3 = join_host::structs::query_tree(planner_node(&q3_ptr));
    let rtable = crate::pg::u64_ptr::<PgList>(q0[1]);
    id.shape.single_table = (client::list_length(rtable) as usize) == 1
        && q1[1] == 0
        && ((q0[0] >> 8) & 1) == 0
        && ((q0[0] >> 9) & 1) == 0
        && q1[2] == 0
        && q2[3] == 0
        && ((q0[0] >> 10) & 1) == 0
        && q3[0].is_none()
        && q1[3] == 0
        && q2[0] == 0
        && ((q0[0] >> 14) & 1) == 0
        && q0[3] != 0
        && (client::list_length(q3[1].as_ptr().cast()) as usize) == 1
        && (join_host::jpg_node_tag(planner_node(&(client::list_node(q3[1].as_ptr().cast(), 0)).cast()))? as u32) == 34;
    if !id.shape.single_table {
        return Ok(true);
    }
    let rte = client::list_node(rtable, 0);
    let entry = unsafe { PgRef::from_raw(rte.cast()) };
    id.shape.single_table = crate::plan::host::inlines::sift_agg_rte_stored(entry)
        && join_host::complex::transaction_info(entry.map_or(0, |r| u64::from(r.relid())))?.0 == 0
        && entry.is_none_or(|r| r.tablesample().is_none());
    let lim = crate::plan::host::pg::ast_eval_const(node_ptr(q2[1]), core::ptr::null_mut())?;
    id.shape.limit_one = !lim.is_null() && (join_host::jpg_node_tag(planner_node(&lim.cast()))? as u32) == 2 && {
        let ci = join_host::structs::constant(planner_node(&lim))?;
        (ci[0] >> 32) == 0 && (ci[0] as u32) == OID_INT8 && (ci[2] as i64) == 1 && ((q0[0] >> 16) & 0xff) == 0
    };
    id.shape.has_offset = q2[2] != 0;
    let outer_relids = node_ptr(join_host::structs::relation(planner_node(&outerrel.as_ptr().cast()))?[1]);
    let ands = join_host::ands_implicit(q3[2].as_ptr())?;
    for q in client::list_ptrs(ands.cast()) {
        let (mut l, mut r) = (ptr::null_mut(), ptr::null_mut());
        let (mut kind, mut ts_cmp) = (0u8, 0u32);
        if (join_host::jpg_node_tag(planner_node(&q.cast()))? as u32) == 4 {
            let oe = join_host::structs::operator(planner_operator(&q))?;
            if (oe[1] & 0xffff_ffff) == 2 {
                l = node_ptr(oe[2]);
                r = node_ptr(oe[3]);
                let mut opno = oe[0] as u32;
                if (join_host::jpg_node_tag(planner_node(&l.cast()))? as u32) == 1 {
                    let lv = pg_var_info(planner_node(&l))?;
                    if lv.3 == 1
                        && client::bitmap(outer_relids.cast()).member(lv.0 as i32)
                        && is_dim_var(unsafe { PgRef::from_raw(r.cast()) })?
                    {
                        mem::swap(&mut l, &mut r);
                        opno = crate::plan::host::pg::operator_info(u64::from(opno))?.commutator as u32;
                    }
                }
                if opno != 0
                    && is_dim_var(unsafe { PgRef::from_raw(l.cast()) })?
                    && (join_host::jpg_node_tag(planner_node(&r.cast()))? as u32) == 1
                {
                    let rv = pg_var_info(planner_node(&r))?;
                    let lt = crate::plan::join::pg::pg_expr_type_mod_coll(planner_node(&l))?.0;
                    if rv.3 == 1
                        && client::bitmap(outer_relids.cast()).member(rv.0 as i32)
                        && lt == crate::plan::join::pg::pg_expr_type_mod_coll(planner_node(&r))?.0
                        && asof_type_ok(lt)
                    {
                        let slist = join_host::ext::op_strategies(u64::from(opno))?;
                        let iter = slist.iter();
                        let ns = iter.len().min(16);
                        let mut strats = [0i32; 16];
                        for (slot, s) in strats[..ns].iter_mut().zip(iter) {
                            *slot = s;
                        }
                        let (ck, cmp) = asof_classify_strategies(&strats[..ns]);
                        kind = ck;
                        ts_cmp = cmp;
                    }
                }
            }
        }
        if kind == 1 {
            id.shape.nkey_eq += 1;
            id.dim_k = l;
            id.fact_k = r;
        } else if kind == 2 {
            id.shape.nts_cmp += 1;
            id.shape.ts_cmp = ts_cmp as i32;
            id.dim_ts = l;
            id.fact_ts = r;
        } else {
            id.shape.nother += 1;
        }
    }
    let sort_clause = crate::pg::u64_ptr::<PgList>(q1[0]);
    id.shape.nsort = client::list_length(sort_clause) as i32;
    if id.shape.nsort == 1 && !id.dim_ts.is_null() {
        let sgc = client::list_node(sort_clause, 0);
        let expr = crate::plan::host::pg::sort_expression(sgc.cast(), node_ptr(q0[2]))?;
        let order = crate::plan::host::rewrite::sort_group_fields(planner_node(&sgc.cast()))[2];
        let eq = crate::plan::host::pg::equality_operator(order)?;
        let ord = eq.eq != 0;
        let rev = eq.reverse != 0;
        let dim_ts_att = pg_var_info(planner_node(&id.dim_ts))?.1;
        id.shape.sort_on_ts = is_dim_var(unsafe { PgRef::from_raw(expr.cast()) })?
            && pg_var_info(planner_node(&expr))?.1 == dim_ts_att
            && ord;
        id.shape.sort_desc = ord && rev;
    }
    id.shape.types_ok = !id.dim_k.is_null()
        && !id.dim_ts.is_null()
        && asof_type_ok(pg_var_info(planner_node(&id.dim_k))?.2)
        && asof_type_ok(pg_var_info(planner_node(&id.dim_ts))?.2);
    for te in client::list_ptrs(crate::pg::u64_const::<PgList>(q0[2]).cast()) {
        let ti = join_host::structs::target_fields(planner_node(&te));
        let junk = ti.2 != 0;
        let t_expr = ti.0.as_ptr();
        if !junk && !is_dim_var(unsafe { PgRef::from_raw(t_expr.cast()) })? {
            return Ok(false);
        }
        id.payload =
            crate::pg::u64_ptr::<PgList>(list_append(u64_p(id.payload), if junk { 0 } else { u64_p(t_expr) })?);
        let att = if junk { 0 } else { i32::from(pg_var_info(planner_node(&t_expr))?.1) };
        id.sub_attno = crate::plan::host::pg::append_int(id.sub_attno, i64::from(att))?;
    }
    Ok(true)
}
fn sorted_input(inp: &mut CSiftAggInput, id: &Idiom, oid: u32, is_table: bool) -> Result<bool, SiftError> {
    unsafe {
        let ks = sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_add_var(inp, id.dim_k.cast()))?;
        let ts = sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_add_var(inp, id.dim_ts.cast()))?;
        if ks < 0 || ts < 0 {
            return Ok(false);
        }
        let atts = [i32::from(inp.col[ks as usize].attno), i32::from(inp.col[ts as usize].attno)];
        if !crate::ile::util::rel_sorted_by_impl(oid, is_table, &atts)? {
            return Ok(false);
        }
        for v in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(id.projected.cast()) {
            if sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_add_value(inp, v.cast()))? < 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn sift_agg_asof_paths(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    joinrel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    outerrel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    innerrel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    jointype: c_int,
    extra: Option<PgRef<'_, sift_pg_sys::pg::JoinPathExtraData>>,
) {
    let extra: *mut PgNode = extra.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    pg_call(|| {
        let (r, jr, or, ir, ex) = (
            root.as_ptr().cast::<c_void>(),
            joinrel.as_ptr().cast::<c_void>(),
            outerrel.as_ptr().cast::<c_void>(),
            innerrel.as_ptr().cast::<c_void>(),
            extra,
        );
        let gucs = pg_cost_gucs()?;
        let r0 = join_host::structs::planner(planner_node(&r.cast()))?;
        let q0 = join_host::structs::query_flags(r0[0])?;
        let fact = join_host::structs::relation_paths_ptrs(planner_node(&or.cast()))[2];
        let or0 = join_host::structs::relation(planner_node(&or.cast()))?;
        let ir0 = join_host::structs::relation(planner_node(&ir.cast()))?;
        let ir3_ptr = ir.cast();
        let ir3 = join_host::structs::relation_subquery_ptrs(planner_node(&ir3_ptr));
        let subroot = ir3[0].as_ptr();
        let fact_param = !fact.is_null() && join_host::complex::tail::path_info(planner_node(&fact.cast()))?[3] != 0;
        let lat_ov = bms_overlap(u64_p(ir3[1].as_ptr()), or0[1])?;
        let fail = u32::from(!gucs.sift_enable_agg)
            | (u32::from((q0[0] & 0xff) != 1) << 1)
            | (u32::from(((q0[0] >> 14) & 1) != 0) << 2)
            | (u32::from(fact.is_null()) << 3)
            | (u32::from(fact_param) << 4)
            | (u32::from((ir0[0] & 0xff) != 0) << 5)
            | (u32::from(subroot.is_null()) << 6)
            | (u32::from(!lat_ov) << 7)
            | (u32::from(((or0[0] >> 16) & 1) != 0) << 8);
        if !asof_plan_gate_ok(fail) {
            return Ok(());
        }
        let ir_id = (ir0[0] >> 32) as u32;
        let planner = Some(root);
        let entry = join_host::complex::tail::planner_entry(planner, u64::from(ir_id));
        if entry.map_or(0, |r| r.rtekind().0) != 1 {
            return Ok(());
        }
        let subq = entry.and_then(|r| r.subquery()).map_or(0, |q| crate::plan::join::pg::u64_p(q.as_ptr()));
        let mut id = Idiom {
            shape: FromZeros::new_zeroed(),
            dim_k: ptr::null_mut(),
            dim_ts: ptr::null_mut(),
            fact_k: ptr::null_mut(),
            fact_ts: ptr::null_mut(),
            payload: ptr::null_mut(),
            projected: ptr::null_mut(),
            sub_attno: ptr::null_mut(),
        };
        id.shape.join_type = match jointype {
            1 => SSJ_LEFT,
            0 => SSJ_INNER,
            _ => SSJ_FULL,
        };
        let (ex_r, subroot_r, or_r) =
            unsafe { (PgRef::from_raw(ex.cast()), PgRef::from_raw(subroot.cast()), PgRef::from_raw(or.cast())) };
        id.shape.on_true = join_host::structs::tail::join_extra(ex_r)?[0] == 0 && ir0[2] == 0;
        let dim_entry = join_host::complex::tail::planner_entry(subroot_r, 1);
        let dim_oid = dim_entry.map_or(0, |r| u64::from(r.relid()));
        let mut spec = SiftAsofSpec::default();
        let fact_pt = outerrel.cheapest_total_path().and_then(|p| p.pathtarget()).map_or(PgListRef::NIL, |t| t.exprs());
        let has = |v| -> Result<bool, SiftError> {
            let (rel, att, ..) = pg_var_info(planner_node(&v))?;
            Ok(target_has(fact_pt, rel, att))
        };
        let ok_shape = describe(or_r, subq, &mut id)?
            && sift_shape_asof(&id.shape, &mut spec) == 0
            && !crate::ile::safety::root_rte_has_rls_impl(planner_node(&subroot), dim_entry)?
            && has(id.fact_k)?
            && has(id.fact_ts)?;
        if !ok_shape {
            return Ok(());
        }
        let jr_exprs = node_ptr(join_host::structs::relation(planner_node(&jr.cast()))?[3]);
        let nsub = client::list_length(id.sub_attno.cast()) as usize;
        for e in client::list_ptrs((jr_exprs).cast()) {
            if (join_host::jpg_node_tag(planner_node(&e.cast()))? as u32) != 1 {
                return Ok(());
            }
            let (vno, vatt, _, lvl, _, _, _) = pg_var_info(planner_node(&e.cast()))?;
            if lvl != 0 {
                return Ok(());
            }
            if vno == ir_id {
                if vatt < 1
                    || (vatt as usize) > nsub
                    || (client::list_int(planner_ints(&(id.sub_attno as *mut PgNode)), i64::from(vatt - 1)) as i32) == 0
                {
                    return Ok(());
                }
                id.projected =
                    list_append_unique_ptr(id.projected, client::list_node(id.payload, i64::from(vatt - 1)).cast())?;
            } else if !target_has(fact_pt, vno, vatt) {
                return Ok(());
            }
        }
        let (mut host_oid, mut host_is_table, mut found_host) = (0u32, false, false);
        let mut inp: CSiftAggInput = FromZeros::new_zeroed();
        if join_host::ext::rel_ordered(dim_oid, 1)? != 0 {
            let tbl = crate::plan::host::pg::table_open(dim_oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            unsafe {
                sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_init_table(&raw mut inp, tbl.cast()))?
            };
            crate::plan::host::pg::table_close(tbl, sift_pg_base::pg::LockMode::NO_LOCK)?;
            found_host = sorted_input(&mut inp, &id, dim_oid as u32, true)?;
            host_oid = dim_oid as u32;
            host_is_table = true;
        }
        let dim_rel = crate::plan::host::pg::base_rel(subroot, 1)?;
        if !found_host {
            let ixs = join_host::structs::relation_subquery_ptrs(planner_node(&dim_rel))[2].as_ptr();
            for ix in client::list_ptrs((ixs).cast()) {
                let ix0 = join_host::structs::tail::index(planner_node(&ix))?;
                if ((ix0[2] >> 32) & 3) == 0 && join_host::ext::rel_ordered(ix0[0], 0)? != 0 {
                    unsafe {
                        sift_pg_base::pg::pg_try_call(|| {
                            join_host::ext::sift_agg_input_init_info(&raw mut inp, ix.cast())
                        })?
                    };
                    if sorted_input(&mut inp, &id, ix0[0] as u32, false)? {
                        found_host = true;
                        host_oid = ix0[0] as u32;
                        host_is_table = false;
                        break;
                    }
                }
            }
        }
        if !found_host {
            return Ok(());
        }
        let f1 = join_host::structs::tail::path_costs(planner_node(&fact))?;
        let dim_tuples = f64::from_bits(join_host::structs::relation_size(planner_node(&dim_rel))?[1]);
        let jr_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&jr.cast()))?[0]);
        let (startup, total) = asof_plan_costs(
            f64::from_bits(f1[0]),
            f64::from_bits(f1[2]),
            dim_tuples,
            jr_rows,
            gucs.cpu_operator_cost,
            gucs.cpu_tuple_cost,
            gucs.cpu_index_tuple_cost,
        );
        let or_id = or0[0] >> 32;
        let lookahead = (or0[0] & 0xff) == 0 && or0[2] == 0 && {
            let outer = join_host::complex::tail::planner_entry(planner, or_id);
            crate::plan::host::inlines::sift_agg_rte_stored(outer)
                && !crate::ile::safety::root_rte_has_rls_impl(planner_node(&r.cast()), outer)?
        };
        let head = list_make_ints(&[
            spec.dir,
            i32::from(spec.strict),
            i32::from(jointype == 1),
            host_oid as i32,
            ir_id as i32,
            i32::from(host_is_table),
        ])?;
        let vars =
            join_host::complex::make_list(&[u64_p(id.dim_k), u64_p(id.dim_ts), u64_p(id.fact_k), u64_p(id.fact_ts)])?
                .as_ptr()
                .cast::<PgNode>();
        let la_node = join_host::make_integer(u64::from(lookahead))?;
        let priv_l = join_host::complex::make_list(&[head, u64_p(vars), u64_p(id.sub_attno), la_node])?
            .as_ptr()
            .cast::<PgNode>();
        let cpaths = join_host::complex::make_list(&[u64_p(fact)])?.as_ptr().cast::<PgNode>();
        unsafe {
            join_host::complex::tail::join_custom_path(
                1,
                sift_pg_base::pg::planner::live(jr)?,
                [startup, total, jr_rows],
                PgListRef::from_raw(priv_l.cast()),
                PgListRef::from_raw(cpaths.cast()),
                -1,
                false,
                false,
                0,
            )
        }?
        .publish(&mut RelationPaths::new(required_node(&jr.cast())?))
    });
}
pub fn asof_plan_path<'pg>(
    root_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    _rel: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    best_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    tlist_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
    _clauses: PgListRef<'pg, sift_pg_sys::pg::Node>,
    custom_plans_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let (root, tlist, custom_plans) =
        (root_r.as_ptr().cast::<PgNode>(), tlist_r.as_ptr().cast::<PgNode>(), custom_plans_r.as_ptr().cast::<PgNode>());
    let (_, cp) = join_host::ext::tail::custom_path(best_r)?;
    let priv_l = cp.custom_private().map_or(ptr::null_mut(), |n| n.as_ptr().cast::<PgNode>());
    let head = client::list_node(priv_l.cast(), 0).cast::<c_void>();
    let vars = client::list_node(priv_l.cast(), 1).cast::<c_void>();
    let sub_attno = client::list_node(priv_l.cast(), 2).cast::<c_void>();
    let la_val = crate::plan::host::inspect::integer_value(planner_node(&(client::list_node(priv_l.cast(), 3)).cast()))
        as i64 as i32;
    let ftl = child_targets(custom_plans_r, 0)?;
    let (dk, dt, fk, ft) = (
        client::list_node(vars.cast(), 0).cast::<c_void>(),
        client::list_node(vars.cast(), 1).cast::<c_void>(),
        client::list_node(vars.cast(), 2).cast::<c_void>(),
        client::list_node(vars.cast(), 3).cast::<c_void>(),
    );
    let dkv = pg_var_info(planner_node(&dk.cast()))?;
    let dtv = pg_var_info(planner_node(&dt.cast()))?;
    let fk = pg_var_info(planner_node(&fk.cast()))?;
    let ft = pg_var_info(planner_node(&ft.cast()))?;
    let tail_ints = list_make_ints(&[
        i32::from(dkv.1),
        i32::from(dtv.1),
        child_resno(ftl, fk.0, fk.1),
        child_resno(ftl, ft.0, ft.1),
        dkv.2 as i32,
        dtv.2 as i32,
        tlist_r.len() as i32,
    ])?;
    use crate::plan::host::pg;
    let mut ints = pg::concat(pg::copy_list(head.cast())?, crate::pg::node_ptr(tail_ints))?;
    let ir_id = (client::list_int(planner_ints(&(head as *mut PgNode)), 4) as i32) as u32;
    for item in tlist_r.iter().flatten() {
        let te_expr = join_host::structs::target_fields(planner_node(&item.as_ptr().cast())).0.as_ptr();
        let (vno, vatt, _, _, _, _, _) = pg_var_info(planner_node(&te_expr))?;
        let pair = if vno == ir_id {
            list_make_ints(&[
                1,
                (client::list_int(planner_ints(&(sub_attno as *mut PgNode)), i64::from(vatt - 1)) as i32),
            ])?
        } else {
            list_make_ints(&[0, child_resno(ftl, vno, vatt)])?
        };
        ints = pg::concat(ints, crate::pg::node_ptr(pair))?;
    }
    ints = pg::append_int(ints, i64::from(la_val))?;
    join_host::complex::tail::register_relation_oid(
        planner_node(&root),
        client::list_int(planner_ints(&(head as *mut PgNode)), 3),
    )?;
    let cpriv = join_host::complex::make_list(&[u64_p(ints)])?.as_ptr().cast::<PgNode>();
    join_host::complex::tail::custom_scan_plan(
        1,
        planner_list(&tlist.cast()),
        Default::default(),
        u64::from(cp.flags()),
        planner_list(&custom_plans.cast()),
        planner_list(&tlist.cast()),
        planner_list(&cpriv.cast()),
        0,
    )
    .map(crate::pg::opt_abi)
}
