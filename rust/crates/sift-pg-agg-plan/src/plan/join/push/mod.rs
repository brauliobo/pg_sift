#[cfg(feature = "host-pg")]
pub mod exec;
use crate::abi::consts::BTEQUAL_STRATEGY;
use crate::plan::abi::star::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::plan::consts::INDEX_VAR;
use crate::plan::consts::{
    BTREE_AM_OID, FIRST_NORMAL_OBJECT_ID, OID_TIMESTAMPTZ_WORD as OID_TIMESTAMPTZ,
    RELOPT_BASEREL_ID as RELOPT_BASEREL, RELOPT_JOINREL_ID as RELOPT_JOINREL,
};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    CSiftAggKey, ExprCbHeader, bms_is_member, bms_members, bms_num_members, list_len,
    list_make_ptrs, list_member_oid, list_nth, pg_call, pg_copy_object, pg_cost_gucs, pg_expr_type,
    pg_node_tag, pg_var_info,
};
use crate::plan::pb::cost;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_cost::join_push::{
    PushChargeProbeCostArgs, PushPathCostsArgs, PushProbeStep, push_charge_probe_cost,
    push_classify_join_vars, push_now_fn_ok, push_now_ts_bounds_ok, push_now_ts_op_kind,
    push_path_costs, push_probe_step, push_query_eligible, push_rows_max, push_skew_charge,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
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
fn plain_table(root: *mut sift_abi::PgNode, rel: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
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
    Ok(
        join_host::ext::rte_stored(rte.3 as usize as *mut sift_abi::PgNode)? != 0
            && join_host::ext::rel_security_ok(root, rel)? != 0,
    )
}
fn join_vars(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    j: &mut PushJoin,
) -> Result<bool, SiftError> {
    let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
    let dim_relid = (join_host::structs::relation(j.dim)?[0] >> 32) as u32;
    let va = pg_var_info(a)?;
    let vb = pg_var_info(b)?;
    let dir = push_classify_join_vars(fact_relid, dim_relid, va.0, va.2, vb.0, vb.2);
    if dir == 0 {
        return Ok(false);
    }
    let (f_attno, f_type, d_ptr, d_type) = if dir == 1 {
        (va.1, va.2, b, vb.2)
    } else {
        (vb.1, vb.2, a, va.2)
    };
    let opf = key_family(f_type)?;
    j.opno = join_host::family_member(
        u64::from(opf),
        u64::from(f_type),
        u64::from(d_type),
        BTEQUAL_STRATEGY,
    )? as u32;
    j.fact_attno = f_attno;
    j.dim_var = pg_copy_object(d_ptr)? as usize as *mut sift_abi::PgNode;
    Ok(j.opno != 0)
}
fn class_vars(ec: *mut sift_abi::PgNode, j: &mut PushJoin) -> Result<bool, SiftError> {
    let eci = join_host::structs::equivalence(ec)?;
    let has_volatile = (eci[0] & 2) != 0;
    let members = eci[1] as usize as *mut sift_abi::PgNode;
    let opfamilies = eci[2];
    let sources = eci[3] as usize as *mut sift_abi::PgNode;
    if has_volatile || list_len(members.cast())? != 2 {
        return Ok(false);
    }
    let nsrc = list_len(sources.cast())?;
    for i in 0..nsrc {
        let ri = list_nth(sources.cast(), i)?.cast::<c_void>();
        let clause =
            join_host::structs::restriction(ri.cast(), 0)?[0] as usize as *mut sift_abi::PgNode;
        if pg_node_tag(clause)? != 4 {
            return Ok(false);
        }
        let opno = join_host::structs::operator(clause)?[0] as u32;
        if opno >= FIRST_NORMAL_OBJECT_ID {
            return Ok(false);
        }
    }
    let a = join_host::structs::member(list_nth(members.cast(), 0)?.cast())?[0] as usize
        as *mut sift_abi::PgNode;
    let b = join_host::structs::member(list_nth(members.cast(), 1)?.cast())?[0] as usize
        as *mut sift_abi::PgNode;
    if pg_node_tag(a)? != 1 || pg_node_tag(b)? != 1 {
        return Ok(false);
    }
    let atype = pg_var_info(a)?.2;
    if !list_member_oid(opfamilies, key_family(atype)?)? {
        return Ok(false);
    }
    join_vars(a, b, j)
}
fn find_join(root: *mut sift_abi::PgNode, j: &mut PushJoin) -> Result<bool, SiftError> {
    let r53 = join_host::structs::planner_relids(root)?;
    let join_info_list = r53[2] as usize as *mut sift_abi::PgNode;
    let eq_classes = r53[3] as usize as *mut sift_abi::PgNode;
    let dim_ji = join_host::structs::relation_paths(j.dim)?[3] as usize as *mut sift_abi::PgNode;
    let fact_ji =
        join_host::structs::relation_paths(j.fact.cast())?[3] as usize as *mut sift_abi::PgNode;
    let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
    let dim_relid = (join_host::structs::relation(j.dim)?[0] >> 32) as u32;
    let mut clauses = list_len(dim_ji.cast())?;
    j.semi_rhs = if !join_info_list.is_null() && list_len(join_info_list.cast())? > 0 {
        join_host::structs::tail::join_sides(list_nth(join_info_list.cast(), 0)?.cast(), 0)?[1]
            as usize as *mut sift_abi::PgNode
    } else {
        ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    j.semi = !j.semi_rhs.is_null();
    let mut joining = ptr::null_mut();
    let nec = list_len(eq_classes.cast())?;
    for i in 0..nec {
        let ec = list_nth(eq_classes.cast(), i)?.cast::<c_void>();
        let eci = join_host::structs::equivalence(ec.cast())?;
        let has_const = (eci[0] & 1) != 0;
        let ec_relids = join_host::equivalenceclass_ec_relids(ec.cast())?;
        if !has_const
            && bms_is_member(ec_relids.cast(), fact_relid)?
            && bms_is_member(ec_relids.cast(), dim_relid)?
        {
            joining = ec;
            clauses += 1;
        }
    }
    if clauses != 1 || list_len(fact_ji.cast())? != list_len(dim_ji.cast())? {
        return Ok(false);
    }
    if joining.is_null() {
        let op = join_host::structs::restriction(list_nth(dim_ji.cast(), 0)?.cast(), 0)?[0] as usize
            as *mut sift_abi::PgNode;
        if !j.semi || pg_node_tag(op)? != 4 {
            return Ok(false);
        }
        let opi = join_host::structs::operator(op)?;
        let opno = opi[0] as u32;
        let nargs = (opi[1] & 0xffff_ffff) as u32;
        let a0 = opi[2] as usize as *mut sift_abi::PgNode;
        let a1 = opi[3] as usize as *mut sift_abi::PgNode;
        if nargs != 2
            || opno >= FIRST_NORMAL_OBJECT_ID
            || pg_node_tag(a0)? != 1
            || pg_node_tag(a1)? != 1
        {
            return Ok(false);
        }
        let strat = join_host::operator_strategy(
            u64::from(opno),
            u64::from(key_family(pg_expr_type(a0)?)?),
        )? as i64;
        if strat != BTEQUAL_STRATEGY as i64 {
            return Ok(false);
        }
        return join_vars(a0, a1, j);
    }
    class_vars(joining.cast(), j)
}
struct CompileFactArgs<'a0, 'a1, 'a2, 'a3> {
    root: *mut sift_abi::PgNode,
    j: &'a0 PushJoin,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    int_col: &'a1 mut i32,
    spec: &'a2 mut CSiftAggSpec,
    scan_tlist: &'a3 mut u64,
}
fn compile_fact(
    CompileFactArgs {
        root,
        j,
        out,
        extra,
        ix,
        int_col,
        spec,
        scan_tlist,
    }: CompileFactArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    if ix.is_null() {
        let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
        let relid = join_host::complex::tail::planner_rte_info(root, u64::from(fact_relid))?.1;
        *int_col = i32::from(j.fact_attno) - 1;
        let ops = join_host::complex::tail::store_ops_for_oid(relid, 1)?;
        if ops.0 == 0
            || ops.1 == 0
            || join_host::ext::tail::scope_route_explain_choice(
                ops.0,
                relid,
                1,
                j.fact_attno as i64 as u64,
            )? == 0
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
    }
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
        || join_host::ext::tail::scope_route_explain_choice(
            ops.0,
            ixoid,
            0,
            (*int_col + 1) as i64 as u64,
        )? == 0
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
    root: *mut sift_abi::HostPlannerInfo,
    j: &PushJoin,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> Result<(), SiftError> {
    unsafe {
        let mut spec: CSiftAggSpec = core::mem::zeroed();
        let (mut scan_tlist, mut int_col) = (0u64, 0i32);
        let having = join_host::grouppathextradata_havingqual(extra)?;
        let fact_relid = (join_host::structs::relation(j.fact.cast())?[0] >> 32) as u32;
        let fact_oid =
            join_host::complex::tail::planner_rte_info(root.cast(), u64::from(fact_relid))?.1;
        if !compile_fact(CompileFactArgs {
            root: root.cast(),
            j,
            out,
            extra,
            ix: ix.cast(),
            int_col: &mut int_col,
            spec: &mut spec,
            scan_tlist: &mut scan_tlist,
        })? || spec.text_indexoid != 0
        {
            return Ok(());
        }
        let groups = if spec.nkeys == 0 {
            1.0
        } else {
            let gexprs = join_host::ext::group_exprs_of(root.cast())?.cast::<sift_abi::PgList>();
            cost::card_group_estimate_rs(root, j.fact, ix, gexprs, j.rows)?
        };
        let (open, scan) = if !ix.is_null() {
            let ix63 = join_host::structs::tail::index(ix.cast())?;
            let ixoid = ix63[0];
            let ops = join_host::complex::tail::store_ops_for_oid(ixoid, 0)?;
            let att =
                join_host::complex::array_or_attribute_type(fact_oid, j.fact_attno as i64 as u64)?;
            let fvar = join_host::complex::make_var(
                u64::from(fact_relid),
                j.fact_attno as i64 as u64,
                att.0,
                att.1,
                att.2,
            )?[0] as usize as *mut sift_abi::PgNode;
            let ks = join_host::complex::tail::lead_heap_att(
                root.cast(),
                j.fact.cast(),
                fvar,
                j.dim,
                ix.cast(),
                j.dim_var,
            )?;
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
                    join_host::ext::tail::ScopeRouteProbeArgs {
                        a: ops.0 as usize as *mut sift_abi::PgNode,
                        b: root.cast(),
                        value0: j.fact.cast(),
                        value1: j.dim,
                        value2: ix.cast(),
                        value3: j.fact_attno as i64 as u64,
                        value4: dvar_att as i64 as u64,
                        value5: (&raw mut ord).cast(),
                        value6: (&raw mut keys).cast(),
                        value7: (&raw mut summary_oid).cast(),
                    },
                )? != 0;
                if routed {
                    let r_ptr = join_host::context_zero(
                        ptr::null_mut(),
                        size_of::<CSiftAggScopeRoute>() as u64,
                    )?;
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
            (&raw const spec).cast_mut().cast(),
            groups.to_bits(),
            j.rows.to_bits(),
        )?);
        let dp67 = join_host::structs::tail::path_costs(j.dim_path)?;
        let dim_rows = f64::from_bits(dp67[0]);
        let dim_total = f64::from_bits(dp67[2]);
        let fact_rows = f64::from_bits(join_host::structs::relation_size(j.fact.cast())?[0]);
        let aggs_row_cost = f64::from_bits(join_host::ext::aggs_row_cost(
            root.cast(),
            (&raw const spec).cast_mut().cast(),
        )?);
        let gucs = pg_cost_gucs()?;
        let having_sel = if having == 0 {
            1.0
        } else {
            f64::from_bits(join_host::ext::quals_sel(
                root.cast(),
                having as usize as *mut sift_abi::PgNode,
            )?)
        };
        let (startup, total, est_rows) = push_path_costs(PushPathCostsArgs {
            dim_total,
            dim_rows,
            open,
            scan,
            spill,
            fact_rows,
            key_runs: spec.key_runs as i32,
            key_share: spec.key_share,
            agg_row_cost: aggs_row_cost,
            join_rows: j.rows,
            cpu_op_cost: gucs.cpu_operator_cost,
            groups,
            having_sel,
        });
        let fact_att_ty =
            join_host::complex::array_or_attribute_type(fact_oid, j.fact_attno as i64 as u64)?.3;
        let dim_vtype = pg_var_info(j.dim_var)?.2;
        let dim_arr_ty = join_host::complex::array_type(u64::from(dim_vtype))?;
        let lhs = join_host::complex::make_var(
            u64::from(INDEX_VAR),
            (int_col + 1) as i64 as u64,
            fact_att_ty,
            (-1i32) as i64 as u64,
            0,
        )?[0] as usize as *mut sift_abi::PgNode;
        let rhs = join_host::null_const(dim_arr_ty)?;
        let q = join_host::complex::make_or_copy(u64::from(j.opno), lhs, rhs)?;
        let spec_packed = join_host::ext::spec_pack((&raw const spec).cast_mut().cast())?;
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
pub fn push_small_side(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let hash_budget = join_host::ext::budgets(0)?[0];
    let max_rows = push_rows_max(hash_budget);
    if !plain_table(root, rel)? {
        return Ok(false);
    }
    let cheapest = join_host::structs::relation_paths(rel)?[2];
    let rows = f64::from_bits(join_host::structs::relation_size(rel)?[0]);
    Ok(cheapest != 0 && rows <= max_rows)
}
fn is_values_path(mut p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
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
fn unwrap_unary_path(p: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p0 = join_host::complex::tail::path_info(p)?;
    let tag = (p0[0] & 0xff) as u32;
    if matches!(tag, 16 | 26 | 27 | 15 | 29 | 18 | 25 | 7 | 24 | 19) {
        return join_host::subpath(p, 1).map(|v| v[0] as usize as *mut sift_abi::PgNode);
    }
    Ok(ptr::null_mut())
}
fn fact_probe(
    mut p: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    loops: &mut f64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (mut descended_values, mut descended_join) = (false, false);
    *loops = 1.0;
    let fact_relid = (join_host::structs::relation(fact)?[0] >> 32) as u32;
    loop {
        let sub = unwrap_unary_path(p)?;
        if !sub.is_null() {
            p = sub;
            continue;
        }
        let p0 = join_host::complex::tail::path_info(p)?;
        let tag = (p0[0] & 0xff) as u32;
        if tag == 3 || tag == 4 {
            let jp = join_host::structs::tail::join_path(p)?;
            let op = jp[2] as usize as *mut sift_abi::PgNode;
            let ip = jp[3] as usize as *mut sift_abi::PgNode;
            let op_par = if !op.is_null() {
                join_host::complex::tail::path_info(op)?[2] as usize as *mut sift_abi::PgNode
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            let ip_par = if !ip.is_null() {
                join_host::complex::tail::path_info(ip)?[2] as usize as *mut sift_abi::PgNode
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            if !op_par.is_null()
                && bms_is_member(
                    join_host::structs::relation(op_par)?[1] as usize as *mut sift_abi::PgBitmapset,
                    fact_relid,
                )?
            {
                p = op;
            } else if !ip_par.is_null()
                && bms_is_member(
                    join_host::structs::relation(ip_par)?[1] as usize as *mut sift_abi::PgBitmapset,
                    fact_relid,
                )?
            {
                p = ip;
            } else {
                return Ok(ptr::null_mut());
            }
            let st = PushProbeStep {
                kind: 1,
                flags: 0,
                outer_rows: 0.0,
            };
            let _ = push_probe_step(&st, &mut descended_values, &mut descended_join, loops);
        } else if tag == 2 {
            let jp = join_host::structs::tail::join_path(p)?;
            let op = jp[2] as usize as *mut sift_abi::PgNode;
            let ip = jp[3] as usize as *mut sift_abi::PgNode;
            let ip_info = if !ip.is_null() {
                join_host::complex::tail::path_info(ip)?
            } else {
                [0; 4]
            };
            let inner = if (ip_info[0] & 0xff) == 7 {
                ip_info[1] as usize as *mut sift_abi::PgNode
            } else {
                ip
            };
            let in_info = if !inner.is_null() {
                join_host::complex::tail::path_info(inner)?
            } else {
                [0; 4]
            };
            let in_tag = (in_info[0] & 0xff) as u32;
            let iprobe = (in_tag == 20 || in_tag == 21)
                && in_info[3] != 0
                && in_info[2] as usize as *mut sift_abi::PgNode == fact;
            let op_par = if !op.is_null() {
                join_host::complex::tail::path_info(op)?[2] as usize as *mut sift_abi::PgNode
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            let op_kind = if !op_par.is_null() {
                (join_host::structs::relation(op_par)?[0] & 0xff) as u32
            } else {
                u32::MAX
            };
            let op_has_fact = !op_par.is_null()
                && bms_is_member(
                    join_host::structs::relation(op_par)?[1] as usize as *mut sift_abi::PgBitmapset,
                    fact_relid,
                )?;
            let ip_par = ip_info[2] as usize as *mut sift_abi::PgNode;
            let ip_has_fact = !ip_par.is_null()
                && bms_is_member(
                    join_host::structs::relation(ip_par)?[1] as usize as *mut sift_abi::PgBitmapset,
                    fact_relid,
                )?;
            let flags = u8::from(iprobe)
                | (u8::from(op_kind == RELOPT_JOINREL) << 1)
                | (u8::from(op_kind == RELOPT_BASEREL) << 2)
                | (u8::from(op_has_fact) << 3)
                | (u8::from(ip_has_fact) << 4)
                | (u8::from(is_values_path(op)?) << 5)
                | (u8::from(is_values_path(ip)?) << 6);
            let outer_rows = if !op.is_null() {
                f64::from_bits(join_host::structs::tail::path_costs(op)?[0])
            } else {
                1.0
            };
            let st = PushProbeStep {
                kind: 2,
                flags,
                outer_rows,
            };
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
pub fn skew_charge(
    root: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    att: i16,
    small: *mut sift_abi::PgNode,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let hash_budget = join_host::ext::budgets(0)?[0];
    let small_rows = f64::from_bits(join_host::structs::relation_size(small)?[0]);
    let fact_rows = f64::from_bits(join_host::structs::relation_size(fact)?[0]);
    let skew = f64::from_bits(join_host::ext::key_skew(root, fact, att as i64 as u64)?);
    Ok(push_skew_charge(
        small_rows,
        hash_budget,
        skew,
        fact_rows,
        input_rows,
    ))
}
pub fn charge_probes(
    fact: *mut sift_abi::PgNode,
    g: f64,
    charged: &mut f64,
    out: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if g <= *charged {
        return Ok(());
    }
    let pathlist = join_host::structs::relation_paths(out)?[0] as usize as *mut sift_abi::PgNode;
    let np = list_len(pathlist.cast())?;
    let fact_allvis = f64::from_bits(join_host::structs::relation_partitions(fact, 0)?[2]);
    let gucs = pg_cost_gucs()?;
    for i in 0..np {
        let p = list_nth(pathlist.cast(), i)?.cast::<c_void>();
        let mut loops = 1.0;
        let probe = fact_probe(p.cast(), fact, &mut loops)?;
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
        let (ns, nt) = push_charge_probe_cost(PushChargeProbeCostArgs {
            g,
            charged: *charged,
            is_btree_ios_allvis: btree_ios,
            loops,
            probe_rows: pr_rows,
            ix_pages,
            ix_tuples,
            page_cost,
            cpu_index_tuple_cost: gucs.cpu_index_tuple_cost,
            cpu_tuple_cost: gucs.cpu_tuple_cost,
            startup: f64::from_bits(p67[1]),
            total: f64::from_bits(p67[2]),
        });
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
pub fn cb_mutate_strip_safe_now(ctx: *mut sift_abi::PgNode, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let root = unsafe { (*ctx.cast::<StripNowCtx>()).root };
    let tag = pg_node_tag(n as usize as *mut sift_abi::PgNode)?;
    let (fid, args) = if tag == 4 {
        let opno = join_host::structs::operator(n as usize as *mut sift_abi::PgNode)?[0];
        let fid = join_host::structs::operator_info(opno, ptr::null_mut())?[0] as u32;
        (
            fid,
            join_host::op_args(n as usize as *mut sift_abi::PgNode)?,
        )
    } else if tag == 5 {
        let f34 = join_host::structs::function(n as usize as *mut sift_abi::PgNode)?;
        (
            (f34[0] & 0xffff_ffff) as u32,
            f34[2] as usize as *mut sift_abi::PgNode,
        )
    } else {
        (0u32, ptr::null_mut())
    };
    let kind = push_now_ts_op_kind(fid, list_len(args.cast())? as i32);
    if kind != 0 {
        let mut ts_arg = list_nth(args.cast(), usize::from(kind == 3))?.cast::<c_void>();
        let iv_arg = list_nth(args.cast(), usize::from(kind != 3))?.cast::<c_void>();
        while !ts_arg.is_null() && pg_node_tag(ts_arg.cast())? == 6 {
            ts_arg = (join_host::relabeltype_arg(ts_arg.cast())? as usize as *mut sift_abi::PgNode)
                .cast();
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
                let rtable =
                    join_host::structs::query_flags(parse)?[1] as usize as *mut sift_abi::PgNode;
                let plist = list_make_ptrs(&[parse])?;
                let iv =
                    join_host::complex::tail::interval_day_bounds(iv_arg.cast(), rtable, plist)?;
                if iv.0 != 0 && push_now_ts_bounds_ok(kind == 2, now_ts, iv.1 as i64, iv.2 as i64) {
                    let ty = join_host::complex::type_layout(OID_TIMESTAMPTZ)?;
                    return join_host::make_const(OID_TIMESTAMPTZ, ty.0, now_ts as u64, ty.1)
                        .map(|v| u64_p(v[0]));
                }
            }
        }
    }
    join_host::mutate(n, ctx, 0, &[]).map(|v| v[0])
}
fn fact_rinfos_may_raise(
    root: *mut sift_abi::PgNode,
    rinfos: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let n = list_len(rinfos.cast())?;
    let mut ctx = StripNowCtx {
        hdr: ExprCbHeader {
            step: cb_mutate_strip_safe_now,
        },
        root: root.cast(),
    };
    for i in 0..n {
        let ri = list_nth(rinfos.cast(), i)?.cast::<c_void>();
        let r48 = join_host::structs::restriction(ri.cast(), 0)?;
        let pseudoconst = ((r48[1] >> 3) & 1) != 0;
        if pseudoconst {
            continue;
        }
        let clause = r48[0];
        if join_host::ext::planned_qual_may_raise(root, clause)? != 0 {
            let stripped = cb_mutate_strip_safe_now((&raw mut ctx).cast(), clause)?;
            if join_host::ext::planned_qual_may_raise(root, stripped)? != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub extern "C" fn sift_agg_join_push_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut c_void,
    extra: *mut c_void,
) {
    pg_call(|| {
        let (r, irel, orel, ex) = (
            root.cast::<c_void>(),
            input_rel.cast::<c_void>(),
            out,
            extra,
        );
        let parse = join_host::structs::planner(r.cast())?[0];
        let q42 = join_host::structs::query_flags(parse)?[0];
        let gsets = join_host::structs::query_clauses(parse)?[3];
        let r53 = join_host::structs::planner_relids(r.cast())?;
        let jinfo = r53[2] as usize as *mut sift_abi::PgNode;
        let njinfo = list_len(jinfo.cast())? as i32;
        let first_semi = njinfo > 0
            && (join_host::structs::tail::special_join(list_nth(jinfo.cast(), 0)?.cast())?[0]
                as u32)
                == JOIN_SEMI_CODE;
        let ir58 = join_host::structs::relation(irel.cast())?;
        let ir_relids = ir58[1] as usize as *mut sift_abi::PgNode;
        let nrels = bms_num_members(ir_relids.cast())? as i32;
        let out_target = join_host::structs::relation_partitions(orel.cast(), 0)?[3];
        let gucs = pg_cost_gucs()?;
        let has_rls = join_host::ext::query_has_rls_root(r.cast())? != 0;
        if !push_query_eligible(sift_cost::join_push::PushQueryEligibleArgs {
            enable_agg: gucs.sift_enable_agg,
            without_sift_agg: gucs.sift_planning_without_sift_agg,
            has_aggs: ((q42 >> 8) & 1) != 0,
            has_rls,
            has_distinct_on: ((q42 >> 13) & 1) != 0,
            has_target_srfs: ((q42 >> 10) & 1) != 0,
            has_window_funcs: ((q42 >> 9) & 1) != 0,
            has_grouping_sets: gsets != 0,
            nrels,
            has_reltarget: out_target != 0,
            njoins: njinfo,
            first_is_semi: first_semi,
        }) {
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
            let fact_rinfos =
                join_host::structs::relation(fact)?[2] as usize as *mut sift_abi::PgNode;
            if !plain_table(r.cast(), fact)?
                || join_host::ext::reads_other_score(r.cast(), u64::from(fi))? != 0
                || fact_rinfos_may_raise(r.cast(), fact_rinfos)?
                || !push_small_side(r.cast(), dim)?
                || !find_join(r.cast(), &mut j)?
            {
                continue;
            }
            let dim_ok = if j.semi {
                bms_is_member(j.semi_rhs.cast(), di)?
            } else {
                let dcoll = pg_var_info(j.dim_var)?.5;
                let key = CSiftAggKey {
                    expr: j.dim_var.cast_const().cast(),
                    opno: j.opno,
                    collid: dcoll,
                    null_safe: false,
                };
                join_host::ext::rel_unique_on(dim, 1, (&raw const key).cast_mut().cast())? != 0
            };
            if !dim_ok {
                continue;
            }
            let mode = u64::from(if j.semi {
                SAGG_J_SEMI_EQUI
            } else {
                SAGG_J_INNER_EQUI
            });
            let att = j.fact_attno;
            let dvar_ptr = j.dim_var.cast_const();
            j.dim_path = join_host::ext::dim_path(
                r.cast(),
                fact,
                dim,
                mode,
                1,
                (&raw const att).cast_mut().cast(),
                (&raw const dvar_ptr).cast_mut().cast(),
            )?;
            let mut charged = 1.0;
            let guess = f64::from_bits(join_host::ext::lookup_keys_guess(
                r.cast(),
                fact,
                j.fact_attno as i64 as u64,
                dim,
            )?);
            if guess <= 1.0 {
                let g = skew_charge(r.cast(), fact, j.fact_attno, dim, input_rows)?;
                charge_probes(fact, g, &mut charged, orel.cast())?;
            }
            add_push_path(r.cast(), &j, orel.cast(), ex.cast(), ptr::null_mut())?;
            let ixs =
                join_host::structs::relation_subquery(fact)?[2] as usize as *mut sift_abi::PgNode;
            let nix = list_len(ixs.cast())?;
            for i in 0..nix {
                add_push_path(
                    r.cast(),
                    &j,
                    orel.cast(),
                    ex.cast(),
                    list_nth(ixs.cast(), i)?,
                )?;
            }
        }
        Ok(())
    });
}
