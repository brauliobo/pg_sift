#[cfg(feature = "host-pg")]
pub mod exec;
use crate::abi::consts::BTEQUAL_STRATEGY;
use crate::plan::abi::star::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::plan::consts::INDEX_VAR;
use crate::plan::consts::{
    BTREE_AM_OID, FIRST_NORMAL_OBJECT_ID, OID_TIMESTAMPTZ_WORD as OID_TIMESTAMPTZ, RELOPT_BASEREL_ID as RELOPT_BASEREL,
    RELOPT_JOINREL_ID as RELOPT_JOINREL,
};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    CSiftAggKey, ExprCbHeader, ExprMutate, bms_is_member, bms_members, bms_num_members, list_first, list_len,
    list_make_ptrs, list_member_oid, list_nth, pg_copy_object, pg_cost_gucs, pg_expr_type, pg_node_tag, pg_var_info,
};
use crate::plan::pb::cost;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use core::ffi::{c_int, c_void};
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
    fact: *mut sift_abi::HostRelOptInfo,
    dim: *mut sift_abi::PgNode,
    dim_path: *mut sift_abi::PgNode,
    dim_var: *mut sift_abi::PgNode,
    fact_attno: i16,
    opno: u32,
    semi: bool,
    semi_rhs: *mut sift_abi::PgNode,
    rows: f64,
}
fn key_family(t: u32) -> Result<u32, SiftError> {
    Ok(join_host::complex::type_cache(u64::from(t))?.0 as u32)
}
fn plain_table(root_r: PgRef<'_, sys::Node>, rel_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let (root, rel): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) = (root_r.as_ptr().cast(), rel_r.as_ptr().cast());
    let r58 = join_host::structs::relation(rel)?;
    let reloptkind = (r58[0] & 0xff) as u32;
    let has_lat = ((r58[0] >> 16) & 1) != 0;
    let relid = (r58[0] >> 32) as u32;
    if reloptkind != RELOPT_BASEREL || has_lat {
        return Ok(false);
    }
    let rte = join_host::complex::tail::planner_rte_info(root, u64::from(relid))?;
    let inh = ((rte.0 >> 8) & 1) != 0;
    let has_tsample = ((rte.0 >> 12) & 1) != 0;
    if inh || has_tsample {
        return Ok(false);
    }
    Ok(join_host::ext::rte_stored(crate::pg::node_ptr(rte.3))? != 0 && join_host::ext::rel_security_ok(root, rel)? != 0)
}
fn join_vars(a_r: PgRef<'_, sys::Node>, b_r: PgRef<'_, sys::Node>, j: &mut PushJoin) -> Result<bool, SiftError> {
    let (a, b): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) = (a_r.as_ptr().cast(), b_r.as_ptr().cast());
    let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
    let dim_relid = (join_host::structs::relation(j.dim)?[0] >> 32) as u32;
    let va = pg_var_info(a)?;
    let vb = pg_var_info(b)?;
    let dir = push_classify_join_vars(fact_relid, dim_relid, va.0, va.2, vb.0, vb.2);
    if dir == 0 {
        return Ok(false);
    }
    let (f_attno, f_type, d_ptr, d_type) = if dir == 1 { (va.1, va.2, b, vb.2) } else { (vb.1, vb.2, a, va.2) };
    let opf = key_family(f_type)?;
    j.opno = join_host::family_member(u64::from(opf), u64::from(f_type), u64::from(d_type), BTEQUAL_STRATEGY)? as u32;
    j.fact_attno = f_attno;
    j.dim_var = crate::pg::node_ptr(pg_copy_object(d_ptr)?);
    Ok(j.opno != 0)
}
fn class_vars(ec: PgRef<'_, sys::Node>, j: &mut PushJoin) -> Result<bool, SiftError> {
    let eci = join_host::structs::equivalence(ec.as_ptr().cast())?;
    let has_volatile = (eci[0] & 2) != 0;
    let members = crate::pg::node_ptr(eci[1]);
    let opfamilies = eci[2];
    let sources = crate::pg::node_ptr(eci[3]);
    if has_volatile || list_len(members.cast())? != 2 {
        return Ok(false);
    }
    let (sources_l, a, b) = unsafe {
        let a = crate::pg::node_ptr(join_host::structs::member(list_first(members.cast())?.cast())?[0]);
        let b = crate::pg::node_ptr(join_host::structs::member(list_nth(members.cast(), 1)?.cast())?[0]);
        (
            PgListRef::<sys::Node>::from_raw(sources.cast()),
            PgRef::<sys::Node>::from_raw(a.cast()),
            PgRef::<sys::Node>::from_raw(b.cast()),
        )
    };
    for ri in sources_l.iter().flatten() {
        let clause = crate::pg::node_ptr(join_host::structs::restriction(ri.as_ptr().cast(), 0)?[0]);
        if pg_node_tag(clause)? != 4 {
            return Ok(false);
        }
        let opno = join_host::structs::operator(clause)?[0] as u32;
        if opno >= FIRST_NORMAL_OBJECT_ID {
            return Ok(false);
        }
    }
    let (Some(ar), Some(br)) = (a, b) else {
        return Ok(false);
    };
    if pg_node_tag(ar.as_ptr().cast())? != 1 || pg_node_tag(br.as_ptr().cast())? != 1 {
        return Ok(false);
    }
    let atype = pg_var_info(ar.as_ptr().cast())?.2;
    if !list_member_oid(opfamilies, key_family(atype)?)? {
        return Ok(false);
    }
    join_vars(ar, br, j)
}
fn find_join(root: PgRef<'_, sys::Node>, j: &mut PushJoin) -> Result<bool, SiftError> {
    let r53 = join_host::structs::planner_relids_ptrs(root.as_ptr().cast());
    let join_info_list = r53[2];
    let eq_classes = r53[3];
    let dim_ji = join_host::structs::relation_paths_ptrs(j.dim)[3];
    let fact_ji = join_host::structs::relation_paths_ptrs(j.fact.cast())[3];
    let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
    let dim_relid = (join_host::structs::relation(j.dim)?[0] >> 32) as u32;
    let mut clauses = list_len(dim_ji.cast())?;
    j.semi_rhs = if !join_info_list.is_null() && list_len(join_info_list.cast())? > 0 {
        crate::pg::node_ptr(join_host::structs::tail::join_sides(list_first(join_info_list.cast())?.cast(), 0)?[1])
    } else {
        ptr::null_mut()
    };
    j.semi = !j.semi_rhs.is_null();
    let mut joining: Option<PgRef<'_, sys::Node>> = None;
    unsafe {
        for ec in PgListRef::<sys::Node>::from_raw(eq_classes.cast()).iter().flatten() {
            let eci = join_host::structs::equivalence(ec.as_ptr().cast())?;
            let has_const = (eci[0] & 1) != 0;
            let ec_relids = join_host::equivalenceclass_ec_relids(ec.as_ptr().cast())?;
            if !has_const && bms_is_member(ec_relids.cast(), fact_relid)? && bms_is_member(ec_relids.cast(), dim_relid)?
            {
                joining = Some(ec);
                clauses += 1;
            }
        }
        if clauses != 1 || list_len(fact_ji.cast())? != list_len(dim_ji.cast())? {
            return Ok(false);
        }
        let Some(ec) = joining else {
            let op = crate::pg::node_ptr(join_host::structs::restriction(list_first(dim_ji.cast())?.cast(), 0)?[0]);
            if !j.semi || pg_node_tag(op)? != 4 {
                return Ok(false);
            }
            let opi = join_host::structs::operator(op)?;
            let opno = opi[0] as u32;
            let nargs = (opi[1] & 0xffff_ffff) as u32;
            let a0 = crate::pg::node_ptr(opi[2]);
            let a1 = crate::pg::node_ptr(opi[3]);
            if nargs != 2 || opno >= FIRST_NORMAL_OBJECT_ID || pg_node_tag(a0)? != 1 || pg_node_tag(a1)? != 1 {
                return Ok(false);
            }
            let strat =
                join_host::operator_strategy(u64::from(opno), u64::from(key_family(pg_expr_type(a0)?)?))? as i64;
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
#[allow(clippy::too_many_arguments)]
fn compile_fact(
    root_r: PgRef<'_, sys::Node>,
    j: &PushJoin,
    out_r: PgRef<'_, sys::Node>,
    extra_r: Option<PgRef<'_, sys::Node>>,
    ix_r: Option<PgRef<'_, sift_abi::HostIndexOptInfo>>,
    int_col: &mut i32,
    spec: &mut CSiftAggSpec,
    scan_tlist: &mut u64,
) -> Result<bool, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let out: *mut sift_abi::PgNode = out_r.as_ptr().cast();
    let extra: *mut sift_abi::PgNode = extra_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    let Some(ix_ref) = ix_r else {
        let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
        let relid = join_host::complex::tail::planner_rte_info(root, u64::from(fact_relid))?.1;
        *int_col = i32::from(j.fact_attno) - 1;
        let ops = join_host::complex::tail::store_ops_for_oid(relid, 1)?;
        if ops.0 == 0
            || ops.1 == 0
            || join_host::ext::tail::scope_route_explain_choice(ops.0, relid, 1, j.fact_attno as i64 as u64)? == 0
        {
            return Ok(false);
        }
        let ok = join_host::ext::compile_fact(
            root,
            j.fact.cast(),
            out,
            ptr::null_mut(),
            extra,
            ptr::from_mut(spec).cast(),
            ptr::from_mut(scan_tlist).cast(),
        )? != 0;
        return Ok(ok);
    };
    let ix: *mut sift_abi::PgNode = ix_ref.as_ptr().cast();
    if join_host::ext::index_owned(ix)? == 0 {
        return Ok(false);
    }
    let ix63 = join_host::structs::tail::index(ix)?;
    let ixoid = ix63[0];
    let ncols = ((ix63[2] >> 16) & 0xffff) as usize;
    *int_col = -1;
    for i in 0..ncols {
        let att = join_host::structs::tail::index_size(ix, i as u64)?[2] as i64 as i16;
        if att == j.fact_attno {
            *int_col = i as i32;
            break;
        }
    }
    if *int_col < 0 {
        return Ok(false);
    }
    let ops = join_host::complex::tail::store_ops_for_oid(ixoid, 0)?;
    if ops.0 == 0
        || ops.1 == 0
        || join_host::ext::tail::scope_route_explain_choice(ops.0, ixoid, 0, (*int_col + 1) as i64 as u64)? == 0
    {
        return Ok(false);
    }
    let ok = join_host::ext::compile_fact(
        root,
        j.fact.cast(),
        out,
        ix,
        extra,
        ptr::from_mut(spec).cast(),
        ptr::from_mut(scan_tlist).cast(),
    )? != 0;
    Ok(ok)
}
fn add_push_path(
    root_r: PgRef<'_, sys::PlannerInfo>,
    j: &PushJoin,
    out_r: PgRef<'_, sys::Node>,
    extra_r: Option<PgRef<'_, sys::Node>>,
    ix_r: Option<PgRef<'_, sift_abi::HostIndexOptInfo>>,
) -> Result<(), SiftError> {
    let root: *mut sift_abi::HostPlannerInfo = root_r.as_ptr().cast();
    let out: *mut sift_abi::PgNode = out_r.as_ptr().cast();
    let extra: *mut sift_abi::PgNode = extra_r.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
    let ix = ix_r.map_or(ptr::null_mut(), PgRef::as_ptr);
    unsafe {
        let mut spec: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let (mut scan_tlist, mut int_col) = (0u64, 0i32);
        let having = join_host::grouppathextradata_havingqual(extra)?;
        let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
        let fact_oid = join_host::complex::tail::planner_rte_info(root.cast(), u64::from(fact_relid))?.1;
        let Some(root_n) = PgRef::from_raw(root.cast()) else {
            return Ok(());
        };
        if !compile_fact(root_n, j, out_r, extra_r, ix_r, &mut int_col, &mut spec, &mut scan_tlist)?
            || spec.text_indexoid != 0
        {
            return Ok(());
        }
        let groups = if spec.keys.count() == 0 {
            1.0
        } else {
            let gexprs = join_host::ext::group_exprs_of(root.cast())?.cast::<sift_abi::PgList>();
            cost::card_group_estimate_rs(root, j.fact, ix, gexprs, j.rows)?
        };
        let (open, scan) = if !ix.is_null() {
            let ix63 = join_host::structs::tail::index(ix.cast())?;
            let ixoid = ix63[0];
            let ops = join_host::complex::tail::store_ops_for_oid(ixoid, 0)?;
            let att = join_host::complex::array_or_attribute_type(fact_oid, j.fact_attno as i64 as u64)?;
            let fvar = crate::pg::node_ptr(
                join_host::complex::make_var(u64::from(fact_relid), j.fact_attno as i64 as u64, att.0, att.1, att.2)?
                    [0],
            );
            let ks =
                join_host::complex::tail::lead_heap_att(root.cast(), j.fact.cast(), fvar, j.dim, ix.cast(), j.dim_var)?;
            spec.key_share = f64::from_bits(ks.0);
            spec.key_runs = f64::from_bits(ks.1);
            let cs = join_host::complex::tail::agg_cost(
                root.cast(),
                j.fact.cast(),
                ix.cast(),
                (&raw mut spec).cast(),
                groups.to_bits(),
            )?;
            if ops.0 != 0 && ops.2 != 0 {
                let mut ord: c_int = 0;
                let (mut keys, mut summary_oid) = (ptr::null_mut::<sift_abi::PgNode>(), 0u32);
                let dvar_att = pg_var_info(j.dim_var)?.1;
                let routed = join_host::ext::tail::scope_route_probe(
                    crate::pg::node_ptr(ops.0),
                    root.cast(),
                    j.fact.cast(),
                    j.dim,
                    ix.cast(),
                    j.fact_attno as i64 as u64,
                    dvar_att as i64 as u64,
                    (&raw mut ord).cast(),
                    (&raw mut keys).cast(),
                    (&raw mut summary_oid).cast(),
                )? != 0;
                if routed {
                    let r_ptr = join_host::context_zero(ptr::null_mut(), size_of::<CSiftAggScopeRoute>() as u64)?;
                    let route = &mut *r_ptr.cast::<CSiftAggScopeRoute>();
                    route.once = j.semi;
                    route.ord = ord;
                    route.keys = keys.cast();
                    route.summary_oid = summary_oid;
                    spec.route = r_ptr.cast();
                }
            }
            (f64::from_bits(cs.0), f64::from_bits(cs.1))
        } else {
            let cs = join_host::complex::tail::table_spec_cost(
                root.cast(),
                j.fact.cast(),
                fact_oid,
                (&raw mut spec).cast(),
                groups.to_bits(),
            )?;
            (f64::from_bits(cs.0), f64::from_bits(cs.1))
        };
        let spill = f64::from_bits(join_host::complex::tail::group_spill_cost(
            (&raw const spec) as *mut sift_abi::PgNode,
            groups.to_bits(),
            j.rows.to_bits(),
        )?);
        let dp67 = join_host::structs::tail::path_costs(j.dim_path)?;
        let dim_rows = f64::from_bits(dp67[0]);
        let dim_total = f64::from_bits(dp67[2]);
        let fact_rows = f64::from_bits(join_host::structs::relation_size(j.fact.cast())?[0]);
        let aggs_row_cost =
            f64::from_bits(join_host::ext::aggs_row_cost(root.cast(), (&raw const spec) as *mut sift_abi::PgNode)?);
        let gucs = pg_cost_gucs()?;
        let having_sel = if having == 0 {
            1.0
        } else {
            f64::from_bits(join_host::ext::quals_sel(root.cast(), crate::pg::node_ptr(having))?)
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
        let dim_vtype = pg_var_info(j.dim_var)?.2;
        let dim_arr_ty = join_host::complex::array_type(u64::from(dim_vtype))?;
        let lhs = crate::pg::node_ptr(
            join_host::complex::make_var(
                u64::from(INDEX_VAR),
                (int_col + 1) as i64 as u64,
                fact_att_ty,
                (-1i32) as i64 as u64,
                0,
            )?[0],
        );
        let rhs = join_host::null_const(dim_arr_ty)?;
        let q = join_host::complex::make_or_copy(u64::from(j.opno), lhs, rhs)?;
        let spec_packed = join_host::ext::spec_pack((&raw const spec).cast())?;
        let dvar_cp = pg_copy_object(j.dim_var)?;
        let semi_node = join_host::boolean_node(u64::from(j.semi))?;
        let join_priv = list_make_ptrs(&[u64_p(q), dvar_cp, u64_p(semi_node)])?;
        let cpriv = list_make_ptrs(&[u64_p(spec_packed), scan_tlist, having, u64_p(join_priv)])?;
        let cpaths = list_make_ptrs(&[u64_p(j.dim_path)])?;
        let cp = join_host::complex::tail::cost_join_cb_0_3_5(
            out,
            startup.to_bits(),
            total.to_bits(),
            est_rows.to_bits(),
            cpriv,
            cpaths,
        )?;
        join_host::ext::tail::order_push_paths(root.cast(), out, cp)?;
        join_host::add_path(out, cp)?;
        Ok(())
    }
}
pub fn push_small_side(root: PgRef<'_, sys::Node>, rel: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let hash_budget = join_host::ext::budgets(0)?[0];
    let max_rows = push_rows_max(hash_budget);
    if !plain_table(root, rel)? {
        return Ok(false);
    }
    let rel_p: *mut sift_abi::PgNode = rel.as_ptr().cast();
    let cheapest = join_host::structs::relation_paths_ptrs(rel_p)[2];
    let rows = f64::from_bits(join_host::structs::relation_size(rel_p)?[0]);
    Ok(!cheapest.is_null() && rows <= max_rows)
}
fn is_values_path(p: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(p_r) = p else {
        return Ok(false);
    };
    let mut p: *mut sift_abi::PgNode = p_r.as_ptr().cast();
    let mut p0 = join_host::complex::tail::path_info(p)?[0];
    if (p0 & 0xff) == 25 {
        p = join_host::structs::tail::materialpath_subpath(p)?;
        if p.is_null() {
            return Ok(false);
        }
        p0 = join_host::complex::tail::path_info(p)?[0];
    }
    Ok(((p0 >> 17) & 1) != 0)
}
fn unwrap_unary_path(p: PgRef<'_, sys::Node>) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pp: *mut sift_abi::PgNode = p.as_ptr().cast();
    let p0 = join_host::complex::tail::path_info(pp)?;
    let tag = (p0[0] & 0xff) as u32;
    if matches!(tag, 16 | 26 | 27 | 15 | 29 | 18 | 25 | 7 | 24 | 19) {
        return join_host::subpath(pp, 1).map(|v| crate::pg::node_ptr(v[0]));
    }
    Ok(ptr::null_mut())
}
fn fact_probe(
    p_r: PgRef<'_, sys::Node>,
    fact_r: PgRef<'_, sys::Node>,
    loops: &mut f64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut p: *mut sift_abi::PgNode = p_r.as_ptr().cast();
    let fact: *mut sift_abi::PgNode = fact_r.as_ptr().cast();
    let (mut descended_values, mut descended_join) = (false, false);
    *loops = 1.0;
    let fact_relid = (join_host::structs::relation(fact)?[0] >> 32) as u32;
    unsafe {
        loop {
            let Some(pr) = PgRef::from_raw(p.cast()) else {
                return Ok(ptr::null_mut());
            };
            let sub = unwrap_unary_path(pr)?;
            if !sub.is_null() {
                p = sub;
                continue;
            }
            let p0 = join_host::complex::tail::path_info(p)?;
            let tag = (p0[0] & 0xff) as u32;
            if tag == 3 || tag == 4 {
                let jp = join_host::structs::tail::join_path(p)?;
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
                    && bms_is_member(
                        crate::pg::u64_ptr::<sift_abi::PgBitmapset>(join_host::structs::relation(op_par)?[1]),
                        fact_relid,
                    )?
                {
                    p = op;
                } else if !ip_par.is_null()
                    && bms_is_member(
                        crate::pg::u64_ptr::<sift_abi::PgBitmapset>(join_host::structs::relation(ip_par)?[1]),
                        fact_relid,
                    )?
                {
                    p = ip;
                } else {
                    return Ok(ptr::null_mut());
                }
                let st = PushProbeStep { kind: 1, flags: 0, outer_rows: 0.0 };
                let _ = push_probe_step(&st, &mut descended_values, &mut descended_join, loops);
            } else if tag == 2 {
                let jp = join_host::structs::tail::join_path(p)?;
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
                let op_kind =
                    if !op_par.is_null() { (join_host::structs::relation(op_par)?[0] & 0xff) as u32 } else { u32::MAX };
                let op_has_fact = !op_par.is_null()
                    && bms_is_member(
                        crate::pg::u64_ptr::<sift_abi::PgBitmapset>(join_host::structs::relation(op_par)?[1]),
                        fact_relid,
                    )?;
                let ip_par = crate::pg::node_ptr(ip_info[2]);
                let ip_has_fact = !ip_par.is_null()
                    && bms_is_member(
                        crate::pg::u64_ptr::<sift_abi::PgBitmapset>(join_host::structs::relation(ip_par)?[1]),
                        fact_relid,
                    )?;
                let (op_r, ip_r) = (PgRef::from_raw(op.cast()), PgRef::from_raw(ip.cast()));
                let flags = u8::from(iprobe)
                    | (u8::from(op_kind == RELOPT_JOINREL) << 1)
                    | (u8::from(op_kind == RELOPT_BASEREL) << 2)
                    | (u8::from(op_has_fact) << 3)
                    | (u8::from(ip_has_fact) << 4)
                    | (u8::from(is_values_path(op_r)?) << 5)
                    | (u8::from(is_values_path(ip_r)?) << 6);
                let outer_rows =
                    if !op.is_null() { f64::from_bits(join_host::structs::tail::path_costs(op)?[0]) } else { 1.0 };
                let st = PushProbeStep { kind: 2, flags, outer_rows };
                let act = push_probe_step(&st, &mut descended_values, &mut descended_join, loops);
                match act {
                    1 => return Ok(inner),
                    2 => p = op,
                    3 => p = ip,
                    _ => return Ok(ptr::null_mut()),
                }
            } else {
                return Ok(ptr::null_mut());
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
    let small_rows = f64::from_bits(join_host::structs::relation_size(small.as_ptr().cast())?[0]);
    let fact_rows = f64::from_bits(join_host::structs::relation_size(fact.as_ptr().cast())?[0]);
    let skew = f64::from_bits(join_host::ext::key_skew(root.as_ptr().cast(), fact.as_ptr().cast(), att as i64 as u64)?);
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
    let fact: *mut sift_abi::PgNode = fact_r.as_ptr().cast();
    let pathlist = join_host::structs::relation_paths_ptrs(out_r.as_ptr().cast())[0];
    let fact_allvis = f64::from_bits(join_host::structs::relation_partitions(fact, 0)?[2]);
    let gucs = pg_cost_gucs()?;
    for p_r in unsafe { PgListRef::<sys::Node>::from_raw(pathlist.cast()) }.iter().flatten() {
        let p: *mut sift_abi::PgNode = p_r.as_ptr().cast();
        let mut loops = 1.0;
        let probe = fact_probe(p_r, fact_r, &mut loops)?;
        if probe.is_null() {
            continue;
        }
        let pr504 = join_host::complex::tail::path_info(probe)?;
        let is_ios = ((pr504[0] >> 18) & 1) != 0;
        let (mut btree_ios, mut ix_pages, mut ix_tuples, mut page_cost) = (false, 0.0, 1.0, 0.0);
        if is_ios && fact_allvis == 1.0 {
            let ix = join_host::complex::tail::index_path_clauses(probe)?.1;
            if !ix.is_null() {
                let ix63 = join_host::structs::tail::index(ix)?;
                if ix63[1] as u32 == BTREE_AM_OID {
                    btree_ios = true;
                    let ix64 = join_host::structs::tail::index_size(ix, 0)?;
                    ix_pages = f64::from_bits(ix64[0]);
                    ix_tuples = f64::from_bits(ix64[1]);
                    page_cost = f64::from_bits(join_host::complex::tail::page_costs(ix63[3])?);
                }
            }
        }
        let pr_rows = f64::from_bits(join_host::structs::tail::path_costs(probe)?[0]);
        let p67 = join_host::structs::tail::path_costs(p.cast())?;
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
            f64::from_bits(p67[1]),
            f64::from_bits(p67[2]),
        );
        join_host::structs::tail::set_path_costs(p.cast(), ns.to_bits(), nt.to_bits())?;
    }
    *charged = g;
    Ok(())
}
#[repr(C)]
struct StripNowCtx {
    hdr: ExprCbHeader,
    root: *mut c_void,
}
impl ExprMutate for StripNowCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        let root = self.root;
        let tag = pg_node_tag(crate::pg::node_ptr(n))?;
        let (fid, args) = if tag == 4 {
            let opno = join_host::structs::operator(crate::pg::node_ptr(n))?[0];
            let fid = join_host::structs::operator_info(opno, ptr::null_mut())?[0] as u32;
            (fid, join_host::op_args(crate::pg::node_ptr(n))?)
        } else if tag == 5 {
            let f34 = join_host::structs::function(crate::pg::node_ptr(n))?;
            ((f34[0] & 0xffff_ffff) as u32, crate::pg::node_ptr(f34[2]))
        } else {
            (0u32, ptr::null_mut())
        };
        let kind = push_now_ts_op_kind(fid, list_len(args.cast())? as i32);
        if kind != 0 {
            let mut ts_arg = list_nth(args.cast(), usize::from(kind == 3))?.cast::<sift_abi::PgNode>();
            let iv_arg = list_nth(args.cast(), usize::from(kind != 3))?.cast::<sift_abi::PgNode>();
            while !ts_arg.is_null() && pg_node_tag(ts_arg.cast())? == 6 {
                ts_arg = crate::pg::node_ptr(join_host::relabeltype_arg(ts_arg.cast())?).cast();
            }
            let ts_ok = if !ts_arg.is_null() && pg_node_tag(ts_arg.cast())? == 5 {
                let f34 = join_host::structs::function(ts_arg.cast())?;
                push_now_fn_ok((f34[0] & 0xffff_ffff) as u32, f34[1] as i32)
            } else if !ts_arg.is_null() && pg_node_tag(ts_arg.cast())? == 32 {
                join_host::sqlvaluefunction_op(ts_arg.cast())? != 0
            } else {
                false
            };
            if ts_ok {
                let tx = join_host::complex::transaction_info(0)?;
                let now_ok = tx.2 != 0;
                let now_ts = tx.3 as i64;
                if now_ok {
                    let parse = join_host::structs::planner(root.cast())?[0];
                    let rtable = crate::pg::node_ptr(join_host::structs::query_flags(parse)?[1]);
                    let plist = list_make_ptrs(&[parse])?;
                    let iv = join_host::complex::tail::interval_day_bounds(iv_arg.cast(), rtable, plist)?;
                    if iv.0 != 0 && push_now_ts_bounds_ok(kind == 2, now_ts, iv.1 as i64, iv.2 as i64) {
                        let ty = join_host::complex::type_layout(OID_TIMESTAMPTZ)?;
                        return join_host::make_const(OID_TIMESTAMPTZ, ty.0, now_ts as u64, ty.1).map(|v| u64_p(v[0]));
                    }
                }
            }
        }
        join_host::mutate(n, ptr::from_mut(self).cast(), 0, &[]).map(|v| v[0])
    }
}
fn fact_rinfos_may_raise(
    root_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    rinfos: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<bool, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let mut ctx = StripNowCtx { hdr: ExprCbHeader::for_mutate::<StripNowCtx>(), root: root.cast() };
    for ri in rinfos.iter().flatten() {
        let r48 = join_host::structs::restriction(ri.as_ptr().cast(), 0)?;
        let pseudoconst = ((r48[1] >> 3) & 1) != 0;
        if pseudoconst {
            continue;
        }
        let clause = r48[0];
        if join_host::ext::planned_qual_may_raise(root, clause)? != 0 {
            let stripped = ctx.step(clause)?;
            if join_host::ext::planned_qual_may_raise(root, stripped)? != 0 {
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
    let (r, irel, orel): (
        *mut sift_abi::HostPlannerInfo,
        *mut sift_abi::HostRelOptInfo,
        *mut sift_abi::HostRelOptInfo,
    ) = (root.as_ptr().cast(), input_rel.as_ptr().cast(), out.as_ptr().cast());
    let parse = join_host::structs::planner(r.cast())?[0];
    let q42 = join_host::structs::query_flags(parse)?[0];
    let gsets = join_host::structs::query_clauses(parse)?[3];
    let r53 = join_host::structs::planner_relids_ptrs(r.cast());
    let jinfo = r53[2];
    let njinfo = list_len(jinfo.cast())? as i32;
    let first_semi = njinfo > 0
        && (join_host::structs::tail::special_join(list_first(jinfo.cast())?.cast())?[0] as u32) == JOIN_SEMI_CODE;
    let ir58 = join_host::structs::relation(irel.cast())?;
    let ir_relids = crate::pg::node_ptr(ir58[1]);
    let nrels = bms_num_members(ir_relids.cast())? as i32;
    let out_target = join_host::structs::relation_partitions(orel.cast(), 0)?[3];
    let gucs = pg_cost_gucs()?;
    let has_rls = join_host::ext::query_has_rls_root(r.cast())? != 0;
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
    let members = bms_members(ir_relids)?;
    if members.len() < 2 {
        return Ok(());
    }
    let (a, b) = (members[0], members[1]);
    let input_rows = f64::from_bits(join_host::structs::relation_size(irel.cast())?[0]);
    for swap in 0..2 {
        let (fi, di) = if swap == 0 { (a, b) } else { (b, a) };
        let fact = join_host::structs::planner_relation(r.cast(), u64::from(fi))?[0];
        let dim = join_host::structs::planner_relation(r.cast(), u64::from(di))?[0];
        if fact.is_null() || dim.is_null() {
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
        let fact_rinfos_ptr = crate::pg::node_ptr(join_host::structs::relation(fact)?[2]);
        let (fact_rinfos, root_n, fact_r, dim_r, out_n, ixs_list) = unsafe {
            (
                PgListRef::from_raw(fact_rinfos_ptr.cast()),
                PgRef::from_raw(r.cast()),
                PgRef::from_raw(fact.cast()),
                PgRef::from_raw(dim.cast()),
                PgRef::from_raw(orel.cast()),
                PgListRef::<sift_abi::HostIndexOptInfo>::from_raw(
                    join_host::structs::relation_subquery_ptrs(fact)[2].cast(),
                ),
            )
        };
        let (Some(root_n), Some(fact_r), Some(dim_r), Some(out_n)) = (root_n, fact_r, dim_r, out_n) else {
            return Ok(());
        };
        if !plain_table(root_n, fact_r)?
            || join_host::ext::reads_other_score(r.cast(), u64::from(fi))? != 0
            || fact_rinfos_may_raise(root_n, fact_rinfos)?
            || !push_small_side(root_n, dim_r)?
            || !find_join(root_n, &mut j)?
        {
            continue;
        }
        let dim_ok = if j.semi {
            bms_is_member(j.semi_rhs.cast(), di)?
        } else {
            let dcoll = pg_var_info(j.dim_var)?.5;
            let key =
                CSiftAggKey { expr: j.dim_var.cast_const().cast(), opno: j.opno, collid: dcoll, null_safe: false };
            join_host::ext::rel_unique_on(dim, 1, (&raw const key) as *mut sift_abi::PgNode)? != 0
        };
        if !dim_ok {
            continue;
        }
        let mode = u64::from(if j.semi { SAGG_J_SEMI_EQUI } else { SAGG_J_INNER_EQUI });
        let att = j.fact_attno;
        let dvar_ptr = j.dim_var.cast_const();
        j.dim_path = join_host::ext::dim_path(
            r.cast(),
            fact,
            dim,
            mode,
            1,
            (&raw const att) as *mut sift_abi::PgNode,
            (&raw const dvar_ptr) as *mut sift_abi::PgNode,
        )?;
        let mut charged = 1.0;
        let guess = f64::from_bits(join_host::ext::lookup_keys_guess(r.cast(), fact, j.fact_attno as i64 as u64, dim)?);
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
