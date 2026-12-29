use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
pub mod exec;
use crate::hooks::{child_resno, target_has};
use crate::plan::consts::OID_INT8;
use crate::plan::host::join as join_host;
use crate::plan::ir::shape_refuse::{SiftAsofShape, SiftAsofSpec, sift_shape_asof};
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    bms_is_member, bms_overlap, list_append, list_append_int, list_append_unique_ptr, list_concat,
    list_copy, list_len, list_make_ints, list_make_ptrs, list_nth, list_nth_int, pg_call,
    pg_cost_gucs, pg_expr_type, pg_node_tag, pg_var_info,
};
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_host::SiftError;
use sift_pg_agg_abi::input::CSiftAggInput;
use sift_planner::join::asof_exec::{
    asof_classify_strategies, asof_plan_costs, asof_plan_gate_ok, asof_type_ok,
};
const SSJ_INNER: c_int = 0;
const SSJ_LEFT: c_int = 1;
const SSJ_FULL: c_int = 3;
struct Idiom {
    shape: SiftAsofShape,
    dim_k: u64,
    dim_ts: u64,
    fact_k: u64,
    fact_ts: u64,
    payload: u64,
    projected: *mut sift_abi::PgNode,
    sub_attno: *mut sift_abi::PgNode,
}
fn is_dim_var(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() || pg_node_tag(n)? != 1 {
        return Ok(false);
    }
    let (vno, _, _, lvl, _, _, _) = pg_var_info(n)?;
    Ok(vno == 1 && lvl == 0)
}
fn describe(outerrel: *mut sift_abi::PgNode, sub: u64, id: &mut Idiom) -> Result<bool, SiftError> {
    let q0 = join_host::structs::query_flags(sub)?;
    let q1 = join_host::structs::query_clauses(sub)?;
    let q2 = join_host::structs::query_limits(sub)?;
    let q3 = join_host::structs::query_tree(sub)?;
    id.shape.single_table = list_len(q0[1] as usize as *mut sift_abi::PgList)? == 1
        && q1[1] == 0
        && ((q0[0] >> 8) & 1) == 0
        && ((q0[0] >> 9) & 1) == 0
        && q1[2] == 0
        && q2[3] == 0
        && ((q0[0] >> 10) & 1) == 0
        && q3[0].is_null()
        && q1[3] == 0
        && q2[0] == 0
        && ((q0[0] >> 14) & 1) == 0
        && q0[3] != 0
        && list_len(q3[1].cast())? == 1
        && pg_node_tag(list_nth(q3[1].cast(), 0)?.cast())? == 34;
    if !id.shape.single_table {
        return Ok(true);
    }
    let rte = list_nth(q0[1] as usize as *mut sift_abi::PgList, 0)?.cast::<c_void>();
    let rte0 = join_host::complex::tail::rte_info(rte.cast())?;
    id.shape.single_table = join_host::ext::rte_stored(rte.cast())? != 0
        && join_host::complex::transaction_info(rte0.1)?.0 == 0
        && ((rte0.0 >> 12) & 1) == 0;
    let lim = join_host::eval_const(ptr::null_mut(), q2[1])?;
    id.shape.limit_one = !lim.is_null() && pg_node_tag(lim)? == 2 && {
        let ci = join_host::structs::constant(lim)?;
        (ci[0] >> 32) == 0
            && (ci[0] as u32) == OID_INT8
            && (ci[2] as i64) == 1
            && ((q0[0] >> 16) & 0xff) == 0
    };
    id.shape.has_offset = q2[2] != 0;
    let outer_relids = join_host::structs::relation(outerrel)?[1] as usize as *mut sift_abi::PgNode;
    let ands = join_host::ands_implicit(q3[2])?;
    let nands = list_len(ands.cast())?;
    for i in 0..nands {
        let q = list_nth(ands.cast(), i)?.cast::<c_void>();
        let (mut l, mut r) = (0u64, 0u64);
        let (mut kind, mut ts_cmp) = (0u8, 0u32);
        if pg_node_tag(q.cast())? == 4 {
            let oe = join_host::structs::operator(q.cast())?;
            if (oe[1] & 0xffff_ffff) == 2 {
                l = oe[2];
                r = oe[3];
                let mut opno = oe[0] as u32;
                if pg_node_tag(l as usize as *mut sift_abi::PgNode)? == 1 {
                    let lv = pg_var_info(l as usize as *mut sift_abi::PgNode)?;
                    if lv.3 == 1
                        && bms_is_member(outer_relids.cast(), lv.0)?
                        && is_dim_var(r as usize as *mut sift_abi::PgNode)?
                    {
                        mem::swap(&mut l, &mut r);
                        opno = join_host::structs::operator_info(u64::from(opno), ptr::null_mut())?
                            [1] as u32;
                    }
                }
                if opno != 0
                    && is_dim_var(l as usize as *mut sift_abi::PgNode)?
                    && pg_node_tag(r as usize as *mut sift_abi::PgNode)? == 1
                {
                    let rv = pg_var_info(r as usize as *mut sift_abi::PgNode)?;
                    let lt = pg_expr_type(l as usize as *mut sift_abi::PgNode)?;
                    if rv.3 == 1
                        && bms_is_member(outer_relids.cast(), rv.0)?
                        && lt == pg_expr_type(r as usize as *mut sift_abi::PgNode)?
                        && asof_type_ok(lt)
                    {
                        let slist = join_host::ext::op_strategies(u64::from(opno))?;
                        let ns = list_len(slist.cast())?.min(16);
                        let mut strats = [0i32; 16];
                        for k in 0..ns {
                            strats[k] = list_nth_int(slist.cast(), k)?;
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
    id.shape.nsort = list_len(q1[0] as usize as *mut sift_abi::PgList)? as i32;
    if id.shape.nsort == 1 && id.dim_ts != 0 {
        let sgc = list_nth(q1[0] as usize as *mut sift_abi::PgList, 0)?.cast::<c_void>();
        let sgci = join_host::structs::sort_group(sgc.cast(), q0[2])?;
        let eq = join_host::complex::equality_operator(sgci[2])?;
        let ord = eq.0 != 0;
        let rev = eq.1 != 0;
        let dim_ts_att = pg_var_info(id.dim_ts as usize as *mut sift_abi::PgNode)?.1;
        id.shape.sort_on_ts = is_dim_var(sgci[0])? && pg_var_info(sgci[0])?.1 == dim_ts_att && ord;
        id.shape.sort_desc = ord && rev;
    }
    id.shape.types_ok = id.dim_k != 0
        && id.dim_ts != 0
        && asof_type_ok(pg_var_info(id.dim_k as usize as *mut sift_abi::PgNode)?.2)
        && asof_type_ok(pg_var_info(id.dim_ts as usize as *mut sift_abi::PgNode)?.2);
    let ntl = list_len(q0[2] as usize as *mut sift_abi::PgList)?;
    for i in 0..ntl {
        let te = list_nth(q0[2] as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
        let ti = join_host::structs::target(te.cast())?;
        let junk = ti[2] != 0;
        if !junk && !is_dim_var(ti[0] as usize as *mut sift_abi::PgNode)? {
            return Ok(false);
        }
        id.payload = list_append(id.payload, if junk { 0 } else { ti[0] })?;
        let att = if junk {
            0
        } else {
            i32::from(pg_var_info(ti[0] as usize as *mut sift_abi::PgNode)?.1)
        };
        id.sub_attno = list_append_int(id.sub_attno, att)?;
    }
    Ok(true)
}
fn sorted_input(
    inp: &mut CSiftAggInput,
    id: &Idiom,
    oid: u32,
    is_table: bool,
) -> Result<bool, SiftError> {
    let ks = join_host::ext::input_add_var(ptr::from_mut(inp).cast(), id.dim_k)? as i64 as i32;
    let ts = join_host::ext::input_add_var(ptr::from_mut(inp).cast(), id.dim_ts)? as i64 as i32;
    if ks < 0 || ts < 0 {
        return Ok(false);
    }
    let atts = [
        i32::from(inp.col[ks as usize].attno),
        i32::from(inp.col[ts as usize].attno),
    ];
    if join_host::ext::rel_sorted_by(
        u64::from(oid),
        u64::from(is_table),
        atts.as_ptr().cast_mut().cast(),
    )? == 0
    {
        return Ok(false);
    }
    let np = list_len((id.projected).cast())?;
    for i in 0..np {
        let v = list_nth((id.projected).cast(), i)?.cast::<c_void>();
        if (join_host::ext::input_add_value(ptr::from_mut(inp).cast(), v.cast())? as i64 as i32) < 0
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn sift_agg_asof_paths(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: c_int,
    extra: *mut sift_abi::handles::JoinPathExtraData,
) {
    let extra: *mut sift_abi::PgNode = extra.cast();
    unsafe {
        pg_call(|| {
            let (r, jr, or, ir, ex) = (
                root.cast::<c_void>(),
                joinrel.cast::<c_void>(),
                outerrel.cast::<c_void>(),
                innerrel.cast::<c_void>(),
                extra,
            );
            let gucs = pg_cost_gucs()?;
            let r0 = join_host::structs::planner(r.cast())?;
            let q0 = join_host::structs::query_flags(r0[0])?;
            let fact = join_host::structs::relation_paths(or.cast())?[2];
            let or0 = join_host::structs::relation(or.cast())?;
            let ir0 = join_host::structs::relation(ir.cast())?;
            let ir3 = join_host::structs::relation_subquery(ir.cast())?;
            let fact_param = fact != 0
                && join_host::complex::tail::path_info(fact as usize as *mut sift_abi::PgNode)?[3]
                    != 0;
            let lat_ov = bms_overlap(ir3[1], or0[1])?;
            let fail = u32::from(!gucs.sift_enable_agg)
                | (u32::from((q0[0] & 0xff) != 1) << 1)
                | (u32::from(((q0[0] >> 14) & 1) != 0) << 2)
                | (u32::from(fact == 0) << 3)
                | (u32::from(fact_param) << 4)
                | (u32::from((ir0[0] & 0xff) != 0) << 5)
                | (u32::from(ir3[0] == 0) << 6)
                | (u32::from(!lat_ov) << 7)
                | (u32::from(((or0[0] >> 16) & 1) != 0) << 8);
            if !asof_plan_gate_ok(fail) {
                return Ok(());
            }
            let ir_id = (ir0[0] >> 32) as u32;
            let rte0 = join_host::complex::tail::planner_rte_info(r.cast(), u64::from(ir_id))?;
            if (rte0.0 & 0xff) != 1 {
                return Ok(());
            }
            let subq = join_host::complex::tail::rte_children(r.cast(), u64::from(ir_id))?.0;
            let mut id = Idiom {
                shape: FromZeros::new_zeroed(),
                dim_k: 0,
                dim_ts: 0,
                fact_k: 0,
                fact_ts: 0,
                payload: 0,
                projected: ptr::null_mut(),
                sub_attno: ptr::null_mut(),
            };
            id.shape.join_type = match jointype {
                1 => SSJ_LEFT,
                0 => SSJ_INNER,
                _ => SSJ_FULL,
            };
            id.shape.on_true = join_host::structs::tail::join_extra(ex)?[0] == 0 && ir0[2] == 0;
            let drte0 = join_host::complex::tail::planner_rte_info(
                ir3[0] as usize as *mut sift_abi::PgNode,
                1,
            )?;
            let mut spec = SiftAsofSpec::default();
            let fact_pt =
                join_host::structs::tail::path_keys(fact as usize as *mut sift_abi::PgNode)?[0];
            let ok_shape = describe(or.cast(), subq, &mut id)?
                && sift_shape_asof(&id.shape, &mut spec) == 0
                && join_host::ext::root_rte_has_rls(
                    ir3[0] as usize as *mut sift_abi::PgNode,
                    drte0.3 as usize as *mut sift_abi::PgNode,
                )? == 0
                && target_has(fact_pt, id.fact_k)?
                && target_has(fact_pt, id.fact_ts)?;
            if !ok_shape {
                return Ok(());
            }
            let jr_exprs =
                join_host::structs::relation(jr.cast())?[3] as usize as *mut sift_abi::PgNode;
            let nsub = list_len(id.sub_attno.cast())?;
            for i in 0..list_len(jr_exprs.cast())? {
                let e = list_nth(jr_exprs.cast(), i)?.cast::<c_void>();
                if pg_node_tag(e.cast())? != 1 {
                    return Ok(());
                }
                let (vno, vatt, _, lvl, _, _, _) = pg_var_info(e.cast())?;
                if lvl != 0 {
                    return Ok(());
                }
                if vno == ir_id {
                    if vatt < 1
                        || (vatt as usize) > nsub
                        || list_nth_int(id.sub_attno.cast(), (vatt - 1) as usize)? == 0
                    {
                        return Ok(());
                    }
                    id.projected = list_append_unique_ptr(
                        id.projected,
                        list_nth(
                            id.payload as usize as *mut sift_abi::PgList,
                            (vatt - 1) as usize,
                        )?
                        .cast(),
                    )?;
                } else if !target_has(fact_pt, u64_p(e))? {
                    return Ok(());
                }
            }
            let (mut host_oid, mut host_is_table, mut found_host) = (0u32, false, false);
            let mut inp: CSiftAggInput = FromZeros::new_zeroed();
            if join_host::ext::rel_ordered(drte0.1, 1)? != 0 {
                let tbl = join_host::open_table(drte0.1)?;
                join_host::ext::tail::input_init_table((&raw mut inp).cast(), tbl)?;
                join_host::close_table(tbl, sift_pg_base::pg::LockMode::NO_LOCK)?;
                found_host = sorted_input(&mut inp, &id, drte0.1 as u32, true)?;
                host_oid = drte0.1 as u32;
                host_is_table = true;
            }
            let dim_rel = join_host::base_rel(ir3[0] as usize as *mut sift_abi::PgNode, 1)?;
            if !found_host {
                let ixs = join_host::structs::relation_subquery(dim_rel)?[2] as usize
                    as *mut sift_abi::PgNode;
                for i in 0..list_len(ixs.cast())? {
                    let ix = list_nth(ixs.cast(), i)?.cast::<c_void>();
                    let ix0 = join_host::structs::tail::index(ix.cast())?;
                    if ((ix0[2] >> 32) & 3) == 0 && join_host::ext::rel_ordered(ix0[0], 0)? != 0 {
                        join_host::ext::tail::input_init_info((&raw mut inp).cast(), ix.cast())?;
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
            let f1 = join_host::structs::tail::path_costs(fact as usize as *mut sift_abi::PgNode)?;
            let dim_tuples = f64::from_bits(join_host::structs::relation_size(dim_rel)?[1]);
            let jr_rows = f64::from_bits(join_host::structs::relation_size(jr.cast())?[0]);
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
                let orte = join_host::complex::tail::planner_rte_info(r.cast(), or_id)?.3 as usize
                    as *mut sift_abi::PgNode;
                join_host::ext::rte_stored(orte)? != 0
                    && join_host::ext::root_rte_has_rls(r.cast(), orte)? == 0
            };
            let head = list_make_ints(&[
                spec.dir,
                i32::from(spec.strict),
                i32::from(jointype == 1),
                host_oid as i32,
                ir_id as i32,
                i32::from(host_is_table),
            ])?;
            let vars = list_make_ptrs(&[id.dim_k, id.dim_ts, id.fact_k, id.fact_ts])?;
            let la_node = join_host::make_integer(u64::from(lookahead))?;
            let priv_l = list_make_ptrs(&[head, u64_p(vars), u64_p(id.sub_attno), la_node])?;
            let cpaths = list_make_ptrs(&[fact])?;
            let cp = join_host::complex::tail::cost_join_cb(
                jr.cast(),
                startup.to_bits(),
                total.to_bits(),
                jr_rows.to_bits(),
                priv_l,
                cpaths,
            )?;
            join_host::add_path(jr.cast(), cp)?;
            Ok(())
        });
    }
}
pub fn asof_plan_path(
    root: *mut sift_abi::PgNode,
    _rel: *mut sift_abi::PgNode,
    best: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgNode,
    _clauses: *mut sift_abi::PgNode,
    custom_plans: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = join_host::ext::tail::custom_path(best)?;
    let priv_l = cp[2] as usize as *mut sift_abi::PgNode;
    let head = list_nth(priv_l.cast(), 0)?.cast::<c_void>();
    let vars = list_nth(priv_l.cast(), 1)?.cast::<c_void>();
    let sub_attno = list_nth(priv_l.cast(), 2)?.cast::<c_void>();
    let la_val = join_host::integer_value(list_nth(priv_l.cast(), 3)?.cast())? as i64 as i32;
    let fact = list_nth(custom_plans.cast(), 0)?.cast::<c_void>();
    let ftl = join_host::structs::tail::plan(fact.cast())?[1];
    let (dk, dt, fk, ft) = (
        list_nth(vars.cast(), 0)?.cast::<c_void>(),
        list_nth(vars.cast(), 1)?.cast::<c_void>(),
        list_nth(vars.cast(), 2)?.cast::<c_void>(),
        list_nth(vars.cast(), 3)?.cast::<c_void>(),
    );
    let dkv = pg_var_info(dk.cast())?;
    let dtv = pg_var_info(dt.cast())?;
    let tail_ints = list_make_ints(&[
        i32::from(dkv.1),
        i32::from(dtv.1),
        child_resno(ftl, u64_p(fk))?,
        child_resno(ftl, u64_p(ft))?,
        dkv.2 as i32,
        dtv.2 as i32,
        list_len(tlist.cast())? as i32,
    ])?;
    let mut ints = list_concat(list_copy(head.cast())?, tail_ints)?;
    let ir_id = list_nth_int(head.cast(), 4)? as u32;
    for i in 0..list_len(tlist.cast())? {
        let te_expr = join_host::structs::target(list_nth(tlist.cast(), i)?.cast())?[0];
        let (vno, vatt, _, _, _, _, _) = pg_var_info(te_expr as usize as *mut sift_abi::PgNode)?;
        let pair = if vno == ir_id {
            list_make_ints(&[1, list_nth_int(sub_attno.cast(), (vatt - 1) as usize)?])?
        } else {
            list_make_ints(&[0, child_resno(ftl, te_expr)?])?
        };
        ints = list_concat(ints, pair)?;
    }
    ints = u64_p(list_append_int(
        ints as usize as *mut sift_abi::PgNode,
        la_val,
    )?);
    join_host::complex::tail::register_relation_oid(
        root,
        list_nth_int(head.cast(), 3)? as u32 as u64,
    )?;
    let cpriv = list_make_ptrs(&[ints])?;
    join_host::complex::tail::custom_scan_plan(
        1,
        tlist,
        ptr::null_mut(),
        cp[3],
        custom_plans,
        tlist,
        cpriv,
        0,
    )
    .map(|v| v[0])
}
