use crate::ile::unique_key::UniqueIndexKey;
use crate::pg::PlanIndexOpt;
use crate::pg::{planner_node, planner_operator};
use crate::plan::host::client;
use crate::plan::host::pg::RelationPaths;
use sift_abi::{HostIndexOptInfo, HostRelOptInfo, PgNode};
use sift_pg_base::pg::borrow::PgRefOpt;
#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
mod fold;
use crate::abi::consts::BTEQUAL_STRATEGY;
use crate::ile::bounds::Facts;
use crate::plan::abi::star::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::plan::consts::{
    BTREE_AM_OID, FIRST_NORMAL_OBJECT_ID, INDEX_VAR, OID_TIMESTAMPTZ_WORD as OID_TIMESTAMPTZ,
    RELOPT_BASEREL_ID as RELOPT_BASEREL, RELOPT_JOINREL_ID as RELOPT_JOINREL,
};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{ExprMutate, bms_members, list_member_oid, pg_cost_gucs, pg_var_info, u64_p};
use crate::plan::pb::{cost, host_ref};
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_cost::join_push::{
    PushProbeStep, push_charge_probe_cost, push_classify_join_vars, push_now_fn_ok, push_now_ts_bounds_ok,
    push_now_ts_op_kind, push_path_costs, push_probe_step, push_query_eligible, push_rows_max, push_skew_charge,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
const JOIN_SEMI_CODE: u32 = 4;
struct PushJoin {
    fact: *mut HostRelOptInfo,
    dim: *mut PgNode,
    dim_path: *mut PgNode,
    dim_var: *mut PgNode,
    fact_attno: i16,
    opno: u32,
    semi: bool,
    semi_rhs: *mut PgNode,
    rows: f64,
}
fn key_family(t: u32) -> Result<u32, SiftError> {
    Ok(join_host::complex::type_cache(u64::from(t))?.0 as u32)
}
fn plain_table(root_r: PgRef<'_, sys::Node>, rel_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let (root, rel): (*mut PgNode, *mut PgNode) = (root_r.as_ptr().cast(), rel_r.as_ptr().cast());
    let r58 = join_host::structs::relation(planner_node(&rel))?;
    let reloptkind = (r58[0] & 0xff) as u32;
    let has_lat = ((r58[0] >> 16) & 1) != 0;
    let relid = (r58[0] >> 32) as u32;
    if reloptkind != RELOPT_BASEREL || has_lat {
        return Ok(false);
    }
    let entry = join_host::complex::tail::planner_entry(root_r.cast(), u64::from(relid));
    Ok(crate::plan::host::inlines::sift_agg_rte_stored(entry)
        && entry.is_some_and(|r| !r.inh() && r.tablesample().is_none())
        && crate::ile::safety::rel_security_ok_impl(
            crate::pg::required_node(&root.cast())?,
            crate::pg::planner_node(&rel.cast()),
        )?)
}
fn join_vars(a_r: PgRef<'_, sys::Node>, b_r: PgRef<'_, sys::Node>, j: &mut PushJoin) -> Result<bool, SiftError> {
    let (a, b): (*mut PgNode, *mut PgNode) = (a_r.as_ptr().cast(), b_r.as_ptr().cast());
    let fact_relid = (join_host::structs::relation(planner_node(&j.fact.cast()))?[0] >> 32) as u32;
    let dim_relid = (join_host::structs::relation(planner_node(&j.dim.cast()))?[0] >> 32) as u32;
    let va = pg_var_info(crate::pg::planner_node(&a))?;
    let vb = pg_var_info(crate::pg::planner_node(&b))?;
    let dir = push_classify_join_vars(fact_relid, dim_relid, va.0, va.2, vb.0, vb.2);
    if dir == 0 {
        return Ok(false);
    }
    let (f_attno, f_type, d_ptr, d_type) = if dir == 1 { (va.1, va.2, b, vb.2) } else { (vb.1, vb.2, a, va.2) };
    let opf = key_family(f_type)?;
    j.opno = crate::plan::host::pg::family_member(
        u64::from(opf),
        u64::from(f_type),
        u64::from(d_type),
        BTEQUAL_STRATEGY as i64,
    )? as u32;
    j.fact_attno = f_attno;
    j.dim_var = crate::plan::host::pg::ast_copy(d_ptr)?;
    Ok(j.opno != 0)
}
fn class_vars(ec: PgRef<'_, sys::Node>, j: &mut PushJoin) -> Result<bool, SiftError> {
    let eci = join_host::structs::equivalence(planner_node(&ec.as_ptr().cast()))?;
    let has_volatile = (eci[0] & 2) != 0;
    let members = crate::pg::node_ptr(eci[1]);
    let opfamilies = eci[2];
    let sources = crate::pg::node_ptr(eci[3]);
    if has_volatile || (client::list_length(members.cast()) as usize) != 2 {
        return Ok(false);
    }
    let (sources_l, a, b) = unsafe {
        let a = crate::pg::node_ptr(
            join_host::structs::member(sift_pg_base::pg::borrow::PgRef::from_raw(
                client::list_node(members.cast(), 0).cast(),
            ))?[0],
        );
        let b = crate::pg::node_ptr(
            join_host::structs::member(sift_pg_base::pg::borrow::PgRef::from_raw(
                client::list_node(members.cast(), 1).cast(),
            ))?[0],
        );
        (
            PgListRef::<sys::Node>::from_raw(sources.cast()),
            PgRef::<sys::Node>::from_raw(a.cast()),
            PgRef::<sys::Node>::from_raw(b.cast()),
        )
    };
    for ri in sources_l.iter().flatten() {
        let clause = crate::pg::node_ptr(join_host::structs::restriction(planner_node(&ri.as_ptr().cast()), 0)?[0]);
        if (join_host::jpg_node_tag(clause)? as u32) != 4 {
            return Ok(false);
        }
        let opno = join_host::structs::operator(planner_operator(&clause))?[0] as u32;
        if opno >= FIRST_NORMAL_OBJECT_ID {
            return Ok(false);
        }
    }
    let (Some(ar), Some(br)) = (a, b) else {
        return Ok(false);
    };
    if (join_host::jpg_node_tag(ar.as_ptr().cast())? as u32) != 1
        || (join_host::jpg_node_tag(br.as_ptr().cast())? as u32) != 1
    {
        return Ok(false);
    }
    let atype = pg_var_info(crate::pg::planner_node(&ar.as_ptr().cast()))?.2;
    if !list_member_oid(opfamilies, key_family(atype)?)? {
        return Ok(false);
    }
    join_vars(ar, br, j)
}
fn find_join(root: PgRef<'_, sys::Node>, j: &mut PushJoin) -> Result<bool, SiftError> {
    let r53_ptr = root.as_ptr().cast();
    let r53 = join_host::structs::planner_relids_ptrs(planner_node(&r53_ptr));
    let join_info_list = r53[2].as_ptr();
    let eq_classes = r53[3].as_ptr();
    let dim_ji = join_host::structs::relation_paths_ptrs(planner_node(&j.dim.cast()))[3];
    let fact_ji = join_host::structs::relation_paths_ptrs(planner_node(&j.fact.cast()))[3];
    let fact_relid = (join_host::structs::relation(planner_node(&j.fact.cast()))?[0] >> 32) as u32;
    let dim_relid = (join_host::structs::relation(planner_node(&j.dim.cast()))?[0] >> 32) as u32;
    let mut clauses = client::list_length(dim_ji.cast()) as usize;
    j.semi_rhs = if !join_info_list.is_null() && (client::list_length(join_info_list.cast()) as usize) > 0 {
        crate::pg::node_ptr(
            join_host::structs::tail::join_sides(planner_node(&client::list_node(join_info_list.cast(), 0).cast()), 0)?
                [1],
        )
    } else {
        ptr::null_mut()
    };
    j.semi = !j.semi_rhs.is_null();
    let mut joining: Option<PgRef<'_, sys::Node>> = None;
    unsafe {
        for ec in PgListRef::<sys::Node>::from_raw(eq_classes.cast()).of::<sys::EquivalenceClass>() {
            let relids = ec.ec_relids();
            if !ec.ec_has_const() && relids.contains(fact_relid) && relids.contains(dim_relid) {
                joining = Some(ec.node());
                clauses += 1;
            }
        }
        if clauses != 1
            || (client::list_length(fact_ji.cast()) as usize) != (client::list_length(dim_ji.cast()) as usize)
        {
            return Ok(false);
        }
        let Some(ec) = joining else {
            let op = crate::pg::node_ptr(
                join_host::structs::restriction(
                    sift_pg_base::pg::borrow::PgRef::from_raw(client::list_node(dim_ji.cast(), 0).cast()),
                    0,
                )?[0],
            );
            if !j.semi || (join_host::jpg_node_tag(op)? as u32) != 4 {
                return Ok(false);
            }
            let opi = join_host::structs::operator(sift_pg_base::pg::borrow::PgRef::from_raw(op.cast()))?;
            let opno = opi[0] as u32;
            let nargs = (opi[1] & 0xffff_ffff) as u32;
            let a0 = crate::pg::node_ptr(opi[2]);
            let a1 = crate::pg::node_ptr(opi[3]);
            if nargs != 2
                || opno >= FIRST_NORMAL_OBJECT_ID
                || (join_host::jpg_node_tag(a0)? as u32) != 1
                || (join_host::jpg_node_tag(a1)? as u32) != 1
            {
                return Ok(false);
            }
            let strat = crate::plan::host::pg::operator_strategy(
                u64::from(opno),
                u64::from(key_family(crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&a0))?.0)?),
            )? as i64;
            if strat != BTEQUAL_STRATEGY as i64 {
                return Ok(false);
            }
            let (Some(a0r), Some(a1r)) = (PgRef::from_raw(a0.cast()), PgRef::from_raw(a1.cast())) else {
                return Ok(false);
            };
            return join_vars(a0r, a1r, j);
        };
        class_vars(ec, j)
    }
}
fn compile_fact<'a>(
    root_r: PgRef<'a, sys::PlannerInfo>,
    j: &PushJoin,
    out_r: PgRef<'_, sys::Node>,
    extra_r: Option<PgRef<'_, sys::Node>>,
    ix_r: PlanIndexOpt<'_>,
    spec: &mut CSiftAggSpec,
) -> Result<Option<(i32, PgListRef<'a, sys::Node>)>, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let out: *mut PgNode = out_r.as_ptr().cast();
    let extra: *mut PgNode = extra_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    let (oid, col) = if let Some(ix_ref) = ix_r {
        let ix: *mut PgNode = ix_ref.as_ptr().cast();
        if !crate::plan::rewrites::plan::index_owned_impl(unsafe { PgRef::from_raw(ix.cast()) })? {
            return Ok(None);
        }
        let ix63 = join_host::structs::tail::index(planner_node(&ix))?;
        let ixoid = ix63[0];
        let ncols = ((ix63[2] >> 16) & 0xffff) as usize;
        let mut col = None;
        for i in 0..ncols {
            let att = join_host::structs::tail::index_size(planner_node(&ix), i as u64)?[2] as i64 as i16;
            if att == j.fact_attno {
                col = Some(i as i32 + 1);
                break;
            }
        }
        let Some(col) = col else {
            return Ok(None);
        };
        (ixoid, col)
    } else {
        let fact_relid = (join_host::structs::relation(planner_node(&j.fact.cast()))?[0] >> 32) as u32;
        let relid = join_host::complex::tail::planner_entry(Some(root_r), u64::from(fact_relid))
            .map_or(0, |r| u64::from(r.relid()));
        (relid, i32::from(j.fact_attno))
    };
    let table = u64::from(ix_r.is_none());
    let ops = join_host::complex::tail::store_ops_for_oid(oid, table)?;
    if ops.0 == 0
        || ops.1 == 0
        || !join_host::ext::tail::scope_route_explain_choice(
            unsafe { &*crate::pg::u64_ptr(ops.0) },
            oid,
            ix_r.is_none(),
            col,
        )?
    {
        return Ok(None);
    }
    unsafe {
        use crate::plan::bridge::pg::planner;
        let mut scan_tlist = ptr::null_mut::<sys::List>();
        let mut a5 = ptr::from_mut(spec).cast();
        let mut a6 = (&raw mut scan_tlist).cast();
        let mut ok = 0;
        planner::call_host(|e| {
            planner::sift_pg_plan_agg_source_open(
                root,
                j.fact.cast(),
                out,
                ix_r.map_or(ptr::null_mut(), |ix| ix.as_ptr().cast()),
                extra,
                &mut a5,
                &mut a6,
                &mut ok,
                e,
            )
        })?;
        Ok((ok != 0).then(|| (col, PgListRef::from_raw(scan_tlist))))
    }
}
fn add_push_path(
    root_r: PgRef<'_, sys::PlannerInfo>,
    j: &PushJoin,
    out_r: PgRef<'_, sys::Node>,
    extra_r: Option<PgRef<'_, sys::Node>>,
    ix_r: PlanIndexOpt<'_>,
) -> Result<(), SiftError> {
    let root: *mut sift_abi::HostPlannerInfo = root_r.as_ptr().cast();
    let out: *mut PgNode = out_r.as_ptr().cast();
    let extra: *mut PgNode = extra_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    let ix = ix_r.map_or(ptr::null_mut(), PgRef::as_ptr);
    unsafe {
        let mut spec: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let having = join_host::grouppathextradata_havingqual(extra)?;
        let fact_relid =
            (join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(j.fact.cast()))?[0] >> 32) as u32;
        let fact_oid = join_host::complex::tail::planner_entry(Some(root_r), u64::from(fact_relid))
            .map_or(0, |r| u64::from(r.relid()));
        let Some((col, scan_tlist)) = compile_fact(root_r, j, out_r, extra_r, ix_r, &mut spec)? else {
            return Ok(());
        };
        if spec.text_indexoid != 0 {
            return Ok(());
        }
        let groups = if spec.keys.count() == 0 {
            1.0
        } else {
            let gexprs = crate::plan::pb::core::group_exprs_of_rs(PgRef::from_raw(root.cast()))?;
            cost::card_group_estimate_rs(
                PgRef::from_raw(root),
                PgRef::from_raw(j.fact),
                PgRef::from_raw(ix),
                gexprs,
                j.rows,
            )?
        };
        let (open, scan) = if !ix.is_null() {
            let ix63 = join_host::structs::tail::index(sift_pg_base::pg::borrow::PgRef::from_raw(ix.cast()))?;
            let ixoid = ix63[0];
            let ops = join_host::complex::tail::store_ops_for_oid(ixoid, 0)?;
            let att = join_host::complex::array_or_attribute_type(fact_oid, j.fact_attno as i64 as u64)?;
            let fvar = crate::pg::node_ptr(
                join_host::complex::make_var(u64::from(fact_relid), j.fact_attno as i64 as u64, att.0, att.1, att.2)?
                    [0],
            );
            let ks = join_host::complex::tail::lead_heap_att(
                PgRef::from_raw(root.cast()),
                PgRef::from_raw(j.fact.cast()),
                PgRef::from_raw(fvar),
                PgRef::from_raw(j.dim),
                PgRef::from_raw(ix.cast()),
                PgRef::from_raw(j.dim_var),
            )?;
            spec.key_share = f64::from_bits(ks.0);
            spec.key_runs = f64::from_bits(ks.1);
            let cs = join_host::complex::tail::agg_cost(
                PgRef::from_raw(root.cast()),
                PgRef::from_raw(j.fact.cast()),
                PgRef::from_raw(ix.cast()),
                PgRef::from_raw((&raw mut spec).cast()),
                groups.to_bits(),
            )?;
            if ops.0 != 0 && ops.2 != 0 {
                let dvar_att = pg_var_info(crate::pg::planner_node(&j.dim_var))?.1;
                if let Some((ord, keys, summary_oid)) = join_host::ext::tail::scope_route_probe(
                    &*crate::pg::u64_ptr(ops.0),
                    root_r,
                    sift_pg_base::pg::planner::live(j.fact)?,
                    sift_pg_base::pg::planner::live(j.dim)?,
                    sift_pg_base::pg::planner::live(ix)?,
                    j.fact_attno,
                    dvar_att,
                )? {
                    let r_ptr = join_host::context_zero(ptr::null_mut(), size_of::<CSiftAggScopeRoute>() as u64)?;
                    let route = &mut *r_ptr.cast::<CSiftAggScopeRoute>();
                    route.once = j.semi;
                    route.ord = ord;
                    route.keys = keys.map_or(ptr::null_mut(), PgRef::as_ptr);
                    route.summary_oid = summary_oid;
                    spec.route = r_ptr.cast();
                }
            }
            (f64::from_bits(cs.0), f64::from_bits(cs.1))
        } else {
            let cs = join_host::complex::tail::table_spec_cost(
                PgRef::from_raw(root.cast()),
                PgRef::from_raw(j.fact.cast()),
                fact_oid,
                PgRef::from_raw((&raw mut spec).cast()),
                groups.to_bits(),
            )?;
            (f64::from_bits(cs.0), f64::from_bits(cs.1))
        };
        let spill = f64::from_bits(join_host::complex::tail::group_spill_cost(
            PgRef::from_raw((&raw const spec) as *mut PgNode),
            groups.to_bits(),
            j.rows.to_bits(),
        )?);
        let dp67 = join_host::structs::tail::path_costs(sift_pg_base::pg::borrow::PgRef::from_raw(j.dim_path.cast()))?;
        let dim_rows = f64::from_bits(dp67[0]);
        let dim_total = f64::from_bits(dp67[2]);
        let fact_rows = f64::from_bits(
            join_host::structs::relation_size(sift_pg_base::pg::borrow::PgRef::from_raw(j.fact.cast()))?[0],
        );
        let aggs_row_cost = crate::plan::pb::cost_scan::aggs_row_cost_rs(PgRef::from_raw(root.cast()), &spec)?;
        let gucs = pg_cost_gucs()?;
        let having_sel = if having == 0 {
            1.0
        } else {
            let (planner_root, quals) =
                (PgRef::from_raw(root.cast()), PgListRef::from_raw(crate::pg::node_ptr(having).cast()));
            crate::plan::pb::cost_scan::quals_sel_rs(planner_root, quals, 0)?
        };
        let (startup, total, est_rows) = push_path_costs(
            dim_total,
            dim_rows,
            open,
            scan,
            spill,
            fact_rows,
            spec.key_runs as i32,
            spec.key_share,
            aggs_row_cost,
            j.rows,
            gucs.cpu_operator_cost,
            groups,
            having_sel,
        );
        let fact_att_ty = join_host::complex::array_or_attribute_type(fact_oid, j.fact_attno as i64 as u64)?.3;
        let dim_vtype = pg_var_info(crate::pg::planner_node(&j.dim_var))?.2;
        let dim_arr_ty = crate::plan::host::pg::type_array(u64::from(dim_vtype) as u32)?;
        let lhs = crate::pg::node_ptr(
            join_host::complex::make_var(
                u64::from(INDEX_VAR),
                col as i64 as u64,
                fact_att_ty,
                (-1i32) as i64 as u64,
                0,
            )?[0],
        );
        let rhs = crate::plan::host::pg::null_const(dim_arr_ty, -1, 0)?;
        let q = join_host::complex::make_or_copy(u64::from(j.opno), PgRef::from_raw(lhs), PgRef::from_raw(rhs))?;
        let spec_packed = crate::ile::host_spec::pack_spec(&spec)?.as_ptr().cast::<PgNode>();
        let dvar_cp = crate::plan::bridge::pg::copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(j.dim_var))?;
        let semi_node = join_host::boolean_node(u64::from(j.semi))?;
        let join_priv = join_host::complex::make_list(&[u64_p(q), dvar_cp, u64_p(semi_node)])?[0];
        let cpriv =
            join_host::complex::make_list(&[u64_p(spec_packed), u64_p(scan_tlist.as_ptr()), having, u64_p(join_priv)])?
                [0];
        let cpaths = join_host::complex::make_list(&[u64_p(j.dim_path)])?[0];
        let cp = join_host::complex::tail::join_custom_path(
            3,
            sift_pg_base::pg::planner::live(out)?,
            [startup, total, est_rows],
            PgListRef::from_raw(cpriv.cast()),
            PgListRef::from_raw(cpaths.cast()),
            0,
            false,
            false,
            0,
        )?;
        crate::plan::tail::order_paths::sift_agg_order_push_paths(PgRef::from_raw(root.cast()), &cp)?;
        let mut lists = RelationPaths::new(cp.owner());
        cp.publish(&mut lists)
    }
}
pub fn push_small_side(root: PgRef<'_, sys::Node>, rel: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let hash_budget = join_host::ext::budgets(0)?[0];
    let max_rows = push_rows_max(hash_budget);
    if !plain_table(root, rel)? {
        return Ok(false);
    }
    let rel_p: *mut PgNode = rel.as_ptr().cast();
    let cheapest = join_host::structs::relation_paths_ptrs(planner_node(&rel_p))[2];
    let rows = f64::from_bits(join_host::structs::relation_size(planner_node(&rel_p))?[0]);
    Ok(!cheapest.is_null() && rows <= max_rows)
}
fn is_values_path(p: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(p_r) = p else {
        return Ok(false);
    };
    let mut p: *mut PgNode = p_r.as_ptr().cast();
    let mut p0 = join_host::complex::tail::path_info(p)?[0];
    if (p0 & 0xff) == 25 {
        p = join_host::structs::tail::materialpath_subpath(planner_node(&p))?.as_ptr();
        if p.is_null() {
            return Ok(false);
        }
        p0 = join_host::complex::tail::path_info(p)?[0];
    }
    Ok(((p0 >> 17) & 1) != 0)
}
fn unwrap_unary_path(p: PgRef<'_, sys::Node>) -> Result<Option<PgRef<'_, sys::Node>>, SiftError> {
    let pp: *mut PgNode = p.as_ptr().cast();
    let p0 = join_host::complex::tail::path_info(pp)?;
    let tag = (p0[0] & 0xff) as u32;
    if matches!(tag, 16 | 26 | 27 | 15 | 29 | 18 | 25 | 7 | 24 | 19) {
        return join_host::structs::path_whole_sub(planner_node(&pp), 1)
            .map(|v| unsafe { PgRef::from_raw(crate::pg::u64_ptr(v)) });
    }
    Ok(None)
}
fn fact_probe<'pg>(
    p_r: PgRef<'pg, sys::Path>,
    fact_r: PgRef<'_, sys::Node>,
    loops: &mut f64,
) -> Result<Option<PgRef<'pg, sys::Path>>, SiftError> {
    let mut p: *mut PgNode = p_r.as_ptr().cast();
    let fact: *mut PgNode = fact_r.as_ptr().cast();
    let (mut descended_values, mut descended_join) = (false, false);
    *loops = 1.0;
    let fact_relid = (join_host::structs::relation(planner_node(&fact))?[0] >> 32) as u32;
    unsafe {
        loop {
            let Some(pr) = PgRef::from_raw(p.cast()) else {
                return Ok(None);
            };
            if let Some(sub) = unwrap_unary_path(pr)? {
                p = sub.as_ptr().cast();
                continue;
            }
            let p0 = join_host::complex::tail::path_info(p)?;
            let tag = (p0[0] & 0xff) as u32;
            if tag == 3 || tag == 4 {
                let jp = join_host::structs::tail::join_path(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?;
                let op = crate::pg::node_ptr(jp[2]);
                let ip = crate::pg::node_ptr(jp[3]);
                let op_par = if !op.is_null() {
                    crate::pg::node_ptr(join_host::complex::tail::path_info(op)?[2])
                } else {
                    ptr::null_mut()
                };
                let ip_par = if !ip.is_null() {
                    crate::pg::node_ptr(join_host::complex::tail::path_info(ip)?[2])
                } else {
                    ptr::null_mut()
                };
                if !op_par.is_null()
                    && client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(
                        join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(op_par.cast()))?[1],
                    ))
                    .member(fact_relid as i32)
                {
                    p = op;
                } else if !ip_par.is_null()
                    && client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(
                        join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(ip_par.cast()))?[1],
                    ))
                    .member(fact_relid as i32)
                {
                    p = ip;
                } else {
                    return Ok(None);
                }
                let st = PushProbeStep { kind: 1, flags: 0, outer_rows: 0.0 };
                let _ = push_probe_step(&st, &mut descended_values, &mut descended_join, loops);
            } else if tag == 2 {
                let jp = join_host::structs::tail::join_path(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?;
                let op = crate::pg::node_ptr(jp[2]);
                let ip = crate::pg::node_ptr(jp[3]);
                let ip_info = if !ip.is_null() { join_host::complex::tail::path_info(ip)? } else { [0; 4] };
                let inner = if (ip_info[0] & 0xff) == 7 { crate::pg::node_ptr(ip_info[1]) } else { ip };
                let in_info = if !inner.is_null() { join_host::complex::tail::path_info(inner)? } else { [0; 4] };
                let in_tag = (in_info[0] & 0xff) as u32;
                let iprobe =
                    (in_tag == 20 || in_tag == 21) && in_info[3] != 0 && crate::pg::node_ptr(in_info[2]) == fact;
                let op_par = if !op.is_null() {
                    crate::pg::node_ptr(join_host::complex::tail::path_info(op)?[2])
                } else {
                    ptr::null_mut()
                };
                let op_kind = if !op_par.is_null() {
                    (join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(op_par.cast()))?[0] & 0xff)
                        as u32
                } else {
                    u32::MAX
                };
                let op_has_fact = !op_par.is_null()
                    && client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(
                        join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(op_par.cast()))?[1],
                    ))
                    .member(fact_relid as i32);
                let ip_par = crate::pg::node_ptr(ip_info[2]);
                let ip_has_fact = !ip_par.is_null()
                    && client::bitmap(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(
                        join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(ip_par.cast()))?[1],
                    ))
                    .member(fact_relid as i32);
                let (op_r, ip_r) = (PgRef::from_raw(op.cast()), PgRef::from_raw(ip.cast()));
                let flags = u8::from(iprobe)
                    | (u8::from(op_kind == RELOPT_JOINREL) << 1)
                    | (u8::from(op_kind == RELOPT_BASEREL) << 2)
                    | (u8::from(op_has_fact) << 3)
                    | (u8::from(ip_has_fact) << 4)
                    | (u8::from(is_values_path(op_r)?) << 5)
                    | (u8::from(is_values_path(ip_r)?) << 6);
                let outer_rows = if !op.is_null() {
                    f64::from_bits(
                        join_host::structs::tail::path_costs(sift_pg_base::pg::borrow::PgRef::from_raw(op.cast()))?[0],
                    )
                } else {
                    1.0
                };
                let st = PushProbeStep { kind: 2, flags, outer_rows };
                let act = push_probe_step(&st, &mut descended_values, &mut descended_join, loops);
                match act {
                    1 => return Ok(PgRef::from_raw(inner.cast())),
                    2 => p = op,
                    3 => p = ip,
                    _ => return Ok(None),
                }
            } else {
                return Ok(None);
            }
        }
    }
}
pub fn skew_charge(
    root: PgRef<'_, sys::Node>,
    fact: PgRef<'_, sys::Node>,
    att: i16,
    small: PgRef<'_, sys::Node>,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let hash_budget = join_host::ext::budgets(0)?[0];
    let small_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&small.as_ptr().cast()))?[0]);
    let fact_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&fact.as_ptr().cast()))?[0]);
    let (planner_root, fact_rel) =
        (host_ref(root.cast::<sys::PlannerInfo>()), host_ref(fact.cast::<sys::RelOptInfo>()));
    let skew = crate::plan::pb::price::key_skew_or_excess(planner_root, fact_rel, att as i16, None)?;
    Ok(push_skew_charge(small_rows, hash_budget, skew, fact_rows, input_rows))
}
pub fn charge_probes(
    fact_r: PgRef<'_, sys::Node>,
    g: f64,
    charged: &mut f64,
    out_r: PgRef<'_, sys::Node>,
) -> Result<(), SiftError> {
    if g <= *charged {
        return Ok(());
    }
    let fact: *mut PgNode = fact_r.as_ptr().cast();
    let pathlist = join_host::structs::relation_paths_ptrs(planner_node(&out_r.as_ptr().cast()))[0];
    let fact_allvis = f64::from_bits(join_host::structs::relation_partitions(planner_node(&fact), 0)?[2]);
    let gucs = pg_cost_gucs()?;
    for p_r in unsafe { PgListRef::<sys::Path>::from_raw(pathlist.cast()) }.iter().flatten() {
        let mut loops = 1.0;
        let Some(path) = fact_probe(p_r, fact_r, &mut loops)? else { continue };
        let probe = path.as_ptr().cast();
        let pr504 = join_host::complex::tail::path_info(probe)?;
        let is_ios = ((pr504[0] >> 18) & 1) != 0;
        let (mut btree_ios, mut ix_pages, mut ix_tuples, mut page_cost) = (false, 0.0, 1.0, 0.0);
        if is_ios && fact_allvis == 1.0 {
            let ix = join_host::complex::tail::index_path_clauses(probe)?.1;
            if !ix.is_null() {
                let ix63 = join_host::structs::tail::index(planner_node(&ix))?;
                if ix63[1] as u32 == BTREE_AM_OID {
                    btree_ios = true;
                    let ix64 = join_host::structs::tail::index_size(planner_node(&ix), 0)?;
                    ix_pages = f64::from_bits(ix64[0]);
                    ix_tuples = f64::from_bits(ix64[1]);
                    page_cost = f64::from_bits(join_host::complex::tail::page_costs(ix63[3])?);
                }
            }
        }
        let pr_rows = f64::from_bits(join_host::structs::tail::path_costs(planner_node(&probe))?[0]);
        let (ns, nt) = push_charge_probe_cost(
            g,
            *charged,
            btree_ios,
            loops,
            pr_rows,
            ix_pages,
            ix_tuples,
            page_cost,
            gucs.cpu_index_tuple_cost,
            gucs.cpu_tuple_cost,
            p_r.startup_cost(),
            p_r.total_cost(),
        );
        sift_pg_base::pg::planner::set_costs(p_r, ns, nt);
    }
    *charged = g;
    Ok(())
}
#[repr(C)]
struct StripNowCtx {
    root: *mut c_void,
}
impl ExprMutate for StripNowCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        let root = self.root;
        let tag = join_host::jpg_node_tag(crate::pg::node_ptr(n))? as u32;
        let (fid, args) = if tag == 4 {
            let opno = join_host::structs::operator(planner_operator(&crate::pg::node_ptr(n)))?[0];
            let fid = crate::plan::host::pg::operator_info(opno)?.function as u32;
            (fid, crate::plan::host::client::read::op_args(crate::pg::node_ptr(n)).cast::<sift_abi::PgNode>())
        } else if tag == 5 {
            let f34 = join_host::structs::function(planner_node(&crate::pg::node_ptr(n)))?;
            ((f34[0] & 0xffff_ffff) as u32, crate::pg::node_ptr(f34[2]))
        } else {
            (0u32, ptr::null_mut())
        };
        let kind = push_now_ts_op_kind(fid, client::list_length(args.cast()) as i32);
        if kind != 0 {
            let mut ts_arg = client::list_node(args.cast(), usize::from(kind == 3) as i64).cast::<PgNode>();
            let iv_arg = client::list_node(args.cast(), usize::from(kind != 3) as i64).cast::<PgNode>();
            while !ts_arg.is_null() && (join_host::jpg_node_tag(ts_arg.cast())? as u32) == 6 {
                ts_arg = crate::pg::node_ptr(join_host::relabeltype_arg(ts_arg.cast())?).cast();
            }
            let ts_ok = if !ts_arg.is_null() && (join_host::jpg_node_tag(ts_arg.cast())? as u32) == 5 {
                let f34 = join_host::structs::function(planner_node(&ts_arg))?;
                push_now_fn_ok((f34[0] & 0xffff_ffff) as u32, f34[1] as i32)
            } else if !ts_arg.is_null() && (join_host::jpg_node_tag(ts_arg.cast())? as u32) == 32 {
                join_host::sqlvaluefunction_op(ts_arg.cast())? != 0
            } else {
                false
            };
            if ts_ok {
                let tx = join_host::complex::transaction_info(0)?;
                let now_ok = tx.2 != 0;
                let now_ts = tx.3 as i64;
                if now_ok {
                    let parse = join_host::structs::planner(planner_node(&root.cast()))?[0];
                    let rtable = crate::pg::node_ptr(join_host::structs::query_flags(parse)?[1]);
                    let plist = join_host::complex::make_list(&[parse])?[0];
                    // SAFETY: the interval, the range table and the list belong to the query, which is live.
                    let (interval, entries, queries) = unsafe {
                        let [entries, queries] =
                            [rtable, plist.cast()].map(|list| PgListRef::from_raw(list.cast_const().cast()));
                        (PgRef::from_raw(iv_arg.cast()), entries, queries)
                    };
                    let days = Facts { quals: None, entries, queries }.interval_days(interval)?;
                    if days.is_some_and(|days| push_now_ts_bounds_ok(kind == 2, now_ts, days.low, days.high)) {
                        let ty = join_host::complex::type_layout(OID_TIMESTAMPTZ)?;
                        return join_host::make_const(OID_TIMESTAMPTZ, ty.0, now_ts as u64, ty.1).map(|v| u64_p(v[0]));
                    }
                }
            }
        }
        join_host::mutate_expr(n, self)
    }
}
fn fact_rinfos_may_raise(
    root_r: PgRef<'_, sift_pg_sys::pg::Node>,
    rinfos: PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<bool, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let mut ctx = StripNowCtx { root: root.cast() };
    for ri in rinfos.iter().flatten() {
        let r48 = join_host::structs::restriction(planner_node(&ri.as_ptr().cast()), 0)?;
        let pseudoconst = ((r48[1] >> 3) & 1) != 0;
        if pseudoconst {
            continue;
        }
        let clause = r48[0];
        if crate::ile::safety::planned_expr_may_raise_after_impl(
            crate::pg::required_node(&root.cast())?,
            crate::pg::planner_node(&crate::pg::node_ptr(clause)),
            None,
        )? {
            let stripped = ctx.step(clause)?;
            if crate::ile::safety::planned_expr_may_raise_after_impl(
                crate::pg::required_node(&root.cast())?,
                crate::pg::planner_node(&crate::pg::node_ptr(stripped)),
                None,
            )? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(crate) fn join_push_paths_impl(
    root: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    out: PgRef<'_, sys::RelOptInfo>,
    extra: Option<PgRef<'_, sys::Node>>,
) -> Result<(), SiftError> {
    let (r, irel, orel): (*mut sift_abi::HostPlannerInfo, *mut HostRelOptInfo, *mut HostRelOptInfo) =
        (root.as_ptr().cast(), input_rel.as_ptr().cast(), out.as_ptr().cast());
    let parse = join_host::structs::planner(planner_node(&r.cast()))?[0];
    let q42 = join_host::structs::query_flags(parse)?[0];
    let gsets = join_host::structs::query_clauses(parse)?[3];
    let r53_ptr = r.cast();
    let r53 = join_host::structs::planner_relids_ptrs(planner_node(&r53_ptr));
    let jinfo = r53[2].as_ptr();
    let njinfo = client::list_length(jinfo.cast()) as i32;
    let first_semi = njinfo > 0
        && (join_host::structs::tail::special_join(planner_node(&client::list_node(jinfo.cast(), 0).cast()))?[0]
            as u32)
            == JOIN_SEMI_CODE;
    let ir58 = join_host::structs::relation(planner_node(&irel.cast()))?;
    let ir_relids = crate::pg::node_ptr(ir58[1]);
    let nrels = client::bitmap(ir_relids.cast()).count() as i32;
    let out_target = join_host::structs::relation_partitions(planner_node(&orel.cast()), 0)?[3];
    let gucs = pg_cost_gucs()?;
    let has_rls = crate::ile::safety::query_has_rls_root_impl(planner_node(&r.cast()))?;
    if !push_query_eligible(
        gucs.sift_enable_agg,
        gucs.sift_planning_without_sift_agg,
        ((q42 >> 8) & 1) != 0,
        has_rls,
        ((q42 >> 13) & 1) != 0,
        ((q42 >> 10) & 1) != 0,
        ((q42 >> 9) & 1) != 0,
        gsets != 0,
        nrels,
        out_target != 0,
        njinfo,
        first_semi,
    ) {
        return Ok(());
    }
    let members = bms_members(client::bitmap(ir_relids.cast()));
    if members.len() < 2 {
        return Ok(());
    }
    let (a, b) = (members[0], members[1]);
    let input_rows = f64::from_bits(join_host::structs::relation_size(planner_node(&irel.cast()))?[0]);
    for swap in 0..2 {
        let (fi, di) = if swap == 0 { (a, b) } else { (b, a) };
        let fact = root.rel(fi).as_ptr().cast::<sift_abi::PgNode>();
        let Some(dim_rel) = root.rel(di as u32) else { continue };
        let dim = dim_rel.as_ptr().cast::<PgNode>();
        if fact.is_null() {
            continue;
        }
        let mut j = PushJoin {
            fact: fact.cast(),
            dim,
            dim_path: ptr::null_mut(),
            dim_var: ptr::null_mut(),
            fact_attno: 0,
            opno: 0,
            semi: false,
            semi_rhs: ptr::null_mut(),
            rows: input_rows,
        };
        let fact_rinfos_ptr = crate::pg::node_ptr(join_host::structs::relation(planner_node(&fact))?[2]);
        let (fact_rinfos, root_n, fact_r, dim_r, out_n, ixs_list) = unsafe {
            (
                PgListRef::from_raw(fact_rinfos_ptr.cast()),
                PgRef::from_raw(r.cast()),
                PgRef::from_raw(fact.cast()),
                PgRef::from_raw(dim.cast()),
                PgRef::from_raw(orel.cast()),
                PgListRef::<HostIndexOptInfo>::from_raw(
                    join_host::structs::relation_subquery_ptrs(PgRef::from_raw(fact.cast()))[2].as_ptr().cast(),
                ),
            )
        };
        let (Some(root_n), Some(fact_r), Some(dim_r), Some(out_n)) = (root_n, fact_r, dim_r, out_n) else {
            return Ok(());
        };
        if !plain_table(root_n, fact_r)?
            || crate::plan::pb::gsets::reads_other_score_rs(root_n.cast(), fi)?
            || fact_rinfos_may_raise(root_n, fact_rinfos)?
            || !push_small_side(root_n, dim_r)?
            || !find_join(root_n, &mut j)?
        {
            continue;
        }
        let dim_ok = if j.semi {
            client::bitmap(j.semi_rhs.cast()).member(di as i32)
        } else {
            let dcoll = pg_var_info(crate::pg::planner_node(&j.dim_var))?.5;
            let key = UniqueIndexKey {
                // SAFETY: the join keeps the dimension column.
                expr: unsafe { PgRef::from_raw(j.dim_var.cast_const().cast()) },
                opno: j.opno,
                collid: dcoll,
                null_safe: false,
            };
            crate::ile::unique_key::rel_unique_on_impl(dim_rel, &[key])?
        };
        if !dim_ok {
            continue;
        }
        let mode = if j.semi { SAGG_J_SEMI_EQUI } else { SAGG_J_INNER_EQUI };
        unsafe {
            use sift_pg_base::pg::planner::live;
            let keys = [(j.fact_attno, PgRef::from_raw(j.dim_var.cast()))];
            crate::ile::dim_keys::sift_agg_dim_path(live(r)?, live(fact)?, live(dim)?, mode, &keys, |path| {
                j.dim_path = path.as_ptr().cast()
            })?
        }

        let mut charged = 1.0;
        // SAFETY: the planner state, the fact relation and the dimension are live.
        let (planner_root, fact_rel, lookup) =
            unsafe { (PgRef::from_raw(r.cast()), PgRef::from_raw(fact.cast()), PgRef::from_raw(dim.cast())) };
        let guess = crate::plan::pb::cost::lookup_keys_guess_rs(planner_root, fact_rel, j.fact_attno as i16, lookup)?;
        if guess <= 1.0 {
            let g = skew_charge(root_n, fact_r, j.fact_attno, dim_r, input_rows)?;
            charge_probes(fact_r, g, &mut charged, out_n)?;
        }
        add_push_path(root, &j, out_n, extra, None)?;
        for ix in ixs_list.iter().flatten() {
            add_push_path(root, &j, out_n, extra, Some(ix))?;
        }
    }
    Ok(())
}
