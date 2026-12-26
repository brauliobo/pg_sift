//! Live Rust planner & CustomScan executor for ASOF Join (`agg_plan_join_asof_run.c`),
//! backed directly by `#![forbid(unsafe_code)]` `sift_planner::{join_asof_exec, join_exec}`.

mod exec;
pub(crate) use exec::{asof_cscan_exec, cb_dim_next, cb_dim_retain};

use core::ffi::{c_int, c_void};

use sift_host::SiftError;
use sift_planner::join_asof_exec::{
    asof_classify_strategies, asof_plan_costs, asof_plan_gate_ok, asof_type_ok,
};

use crate::agg_plan_ffi::shape_refuse::{SiftAsofShape, SiftAsofSpec, sift_shape_asof};
use crate::agg1_exec_ffi::abi::CSiftAggInput;
use crate::r3_ajsp_ffi::join_pg_leaf::{
    OID_INT8, bms_is_member, bms_overlap, jpg, jpg_in, jpg4, list_append, list_append_int,
    list_append_unique_ptr, list_concat, list_copy, list_len, list_make_ints, list_make_ptrs,
    list_nth, list_nth_int, pg_call, pg_cost_gucs, pg_expr_type, pg_node_tag, pg_var_info, u64_p,
    u64_pm,
};
use crate::tbc_rest_ffi::agg_join_ffi::exports::{child_resno, target_has};

pub(super) use crate::agg_core::plan::consts::SIFT_AGG_MAX_COLS;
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
    projected: u64,
    sub_attno: u64,
}

fn is_dim_var(n: u64) -> Result<bool, SiftError> {
    if n == 0 || pg_node_tag(n)? != 1 {
        return Ok(false);
    }
    let (vno, _, _, lvl, _, _, _) = pg_var_info(n)?;
    Ok(vno == 1 && lvl == 0)
}

fn describe(outerrel: u64, sub: u64, id: &mut Idiom) -> Result<bool, SiftError> {
    let q0 = jpg4(42, sub, 0, 0, &[])?;
    let q1 = jpg4(43, sub, 0, 0, &[])?;
    let q2 = jpg4(44, sub, 0, 0, &[])?;
    let q3 = jpg4(45, sub, 0, 0, &[])?;
    id.shape.single_table = list_len(q0[1])? == 1
        && q1[1] == 0
        && ((q0[0] >> 8) & 1) == 0
        && ((q0[0] >> 9) & 1) == 0
        && q1[2] == 0
        && q2[3] == 0
        && ((q0[0] >> 10) & 1) == 0
        && q3[0] == 0
        && q1[3] == 0
        && q2[0] == 0
        && ((q0[0] >> 14) & 1) == 0
        && q0[3] != 0
        && list_len(q3[1])? == 1
        && pg_node_tag(list_nth(q3[1], 0)?)? == 34;
    if !id.shape.single_table {
        return Ok(true);
    }
    let rte = list_nth(q0[1], 0)?;
    let rte0 = jpg4(504, rte, 0, 0, &[2])?;
    id.shape.single_table = jpg(130, rte, 0, 2)? != 0
        && jpg4(503, rte0[1], 0, 8, &[])?[0] == 0
        && ((rte0[0] >> 12) & 1) == 0;
    let lim = jpg(11, 0, q2[1], 3)?;
    id.shape.limit_one = lim != 0 && pg_node_tag(lim)? == 2 && {
        let ci = jpg4(32, lim, 0, 0, &[])?;
        (ci[0] >> 32) == 0
            && (ci[0] as u32) == OID_INT8
            && (ci[2] as i64) == 1
            && ((q0[0] >> 16) & 0xff) == 0
    };
    id.shape.has_offset = q2[2] != 0;
    let outer_relids = jpg4(58, outerrel, 0, 0, &[])?[1];
    let ands = jpg(11, q3[2], 0, 4)?;
    let nands = list_len(ands)?;
    for i in 0..nands {
        let q = list_nth(ands, i)?;
        let (mut l, mut r) = (0u64, 0u64);
        let mut kind = 0u8;
        let mut ts_cmp = 0u32;
        if pg_node_tag(q)? == 4 {
            let oe = jpg4(33, q, 0, 0, &[])?;
            if (oe[1] & 0xffff_ffff) == 2 {
                l = oe[2];
                r = oe[3];
                let mut opno = oe[0] as u32;
                if pg_node_tag(l)? == 1 {
                    let lv = pg_var_info(l)?;
                    if lv.3 == 1 && bms_is_member(outer_relids, lv.0)? && is_dim_var(r)? {
                        core::mem::swap(&mut l, &mut r);
                        opno = jpg4(39, u64::from(opno), 0, 0, &[])?[1] as u32;
                    }
                }
                if opno != 0 && is_dim_var(l)? && pg_node_tag(r)? == 1 {
                    let rv = pg_var_info(r)?;
                    let lt = pg_expr_type(l)?;
                    if rv.3 == 1
                        && bms_is_member(outer_relids, rv.0)?
                        && lt == pg_expr_type(r)?
                        && asof_type_ok(lt)
                    {
                        let slist = jpg(129, u64::from(opno), 0, 2)?;
                        let ns = list_len(slist)?.min(16);
                        let mut strats = [0i32; 16];
                        for k in 0..ns {
                            strats[k] = list_nth_int(slist, k)?;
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
            id.shape.ts_cmp = ts_cmp as c_int;
            id.dim_ts = l;
            id.fact_ts = r;
        } else {
            id.shape.nother += 1;
        }
    }
    id.shape.nsort = list_len(q1[0])? as c_int;
    if id.shape.nsort == 1 && id.dim_ts != 0 {
        let sgc = list_nth(q1[0], 0)?;
        let sgci = jpg4(41, sgc, q0[2], 0, &[])?;
        let eq = jpg4(503, sgci[2], 0, 7, &[])?;
        let ord = eq[0] != 0;
        let rev = eq[1] != 0;
        let dim_ts_att = pg_var_info(id.dim_ts)?.1;
        id.shape.sort_on_ts = is_dim_var(sgci[0])? && pg_var_info(sgci[0])?.1 == dim_ts_att && ord;
        id.shape.sort_desc = ord && rev;
    }
    id.shape.types_ok = id.dim_k != 0
        && id.dim_ts != 0
        && asof_type_ok(pg_var_info(id.dim_k)?.2)
        && asof_type_ok(pg_var_info(id.dim_ts)?.2);
    let ntl = list_len(q0[2])?;
    for i in 0..ntl {
        let te = list_nth(q0[2], i)?;
        let ti = jpg4(40, te, 0, 0, &[])?;
        let junk = ti[2] != 0;
        if !junk && !is_dim_var(ti[0])? {
            return Ok(false);
        }
        id.payload = list_append(id.payload, if junk { 0 } else { ti[0] })?;
        let att = if junk {
            0
        } else {
            i32::from(pg_var_info(ti[0])?.1)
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
    let ks = jpg_in(141, u64_pm(inp), id.dim_k, 5, &[0])? as i64 as i32;
    let ts = jpg_in(141, u64_pm(inp), id.dim_ts, 5, &[0])? as i64 as i32;
    if ks < 0 || ts < 0 {
        return Ok(false);
    }
    let atts = [
        i32::from(inp.col[ks as usize].attno),
        i32::from(inp.col[ts as usize].attno),
    ];
    if jpg_in(
        130,
        u64::from(oid),
        u64::from(is_table),
        5,
        &[u64_p(atts.as_ptr()), 2],
    )? == 0
    {
        return Ok(false);
    }
    let np = list_len(id.projected)?;
    for i in 0..np {
        let v = list_nth(id.projected, i)?;
        if (jpg_in(141, u64_pm(inp), v, 5, &[1])? as i64 as i32) < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Planner entrypoint for ASOF Join (`sift_agg_asof_paths`, called by `bm25/planner/planner.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_asof_paths(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
) {
    pg_call(|| {
        let (r, jr, or, ir, ex) = (
            u64_pm(root),
            u64_pm(joinrel),
            u64_pm(outerrel),
            u64_pm(innerrel),
            u64_pm(extra),
        );
        let gucs = pg_cost_gucs()?;
        let r0 = jpg4(52, r, 0, 0, &[])?;
        let q0 = jpg4(42, r0[0], 0, 0, &[])?;
        let fact = jpg4(60, or, 0, 0, &[])?[2];
        let or0 = jpg4(58, or, 0, 0, &[])?;
        let ir0 = jpg4(58, ir, 0, 0, &[])?;
        let ir3 = jpg4(61, ir, 0, 0, &[])?;
        let fact_param = fact != 0 && jpg4(504, fact, 0, 3, &[])?[3] != 0;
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
        let rte0 = jpg4(504, r, u64::from(ir_id), 0, &[0])?;
        if (rte0[0] & 0xff) != 1 {
            return Ok(());
        }
        let subq = jpg4(504, r, u64::from(ir_id), 1, &[0])?[0];
        let mut id = Idiom {
            // SAFETY: zero-initialized `CSiftAsofShape` is valid.
            shape: unsafe { core::mem::zeroed() },
            dim_k: 0,
            dim_ts: 0,
            fact_k: 0,
            fact_ts: 0,
            payload: 0,
            projected: 0,
            sub_attno: 0,
        };
        id.shape.join_type = match jointype {
            1 => SSJ_LEFT,
            0 => SSJ_INNER,
            _ => SSJ_FULL,
        };
        id.shape.on_true = jpg4(77, ex, 0, 0, &[])?[0] == 0 && ir0[2] == 0;
        let drte0 = jpg4(504, ir3[0], 1, 0, &[0])?;
        let mut spec: SiftAsofSpec = unsafe { core::mem::zeroed() };
        let fact_pt = jpg4(68, fact, 0, 0, &[])?[0];
        // SAFETY: `id.shape` and `spec` are valid stack locals.
        let ok_shape = describe(or, subq, &mut id)?
            && unsafe { sift_shape_asof(&id.shape, &mut spec) } == 0
            && jpg(121, ir3[0], drte0[3], 5)? == 0
            && target_has(fact_pt, id.fact_k)?
            && target_has(fact_pt, id.fact_ts)?;
        if !ok_shape {
            return Ok(());
        }
        let jr_exprs = jpg4(58, jr, 0, 0, &[])?[3];
        let nsub = list_len(id.sub_attno)?;
        for i in 0..list_len(jr_exprs)? {
            let e = list_nth(jr_exprs, i)?;
            if pg_node_tag(e)? != 1 {
                return Ok(());
            }
            let (vno, vatt, _, lvl, _, _, _) = pg_var_info(e)?;
            if lvl != 0 {
                return Ok(());
            }
            if vno == ir_id {
                if vatt < 1
                    || (vatt as usize) > nsub
                    || list_nth_int(id.sub_attno, (vatt - 1) as usize)? == 0
                {
                    return Ok(());
                }
                id.projected = list_append_unique_ptr(
                    id.projected,
                    list_nth(id.payload, (vatt - 1) as usize)?,
                )?;
            } else if !target_has(fact_pt, e)? {
                return Ok(());
            }
        }
        let mut host_oid = 0u32;
        let mut host_is_table = false;
        let mut found_host = false;
        // SAFETY: zero-initialized `CSiftAggInput` is valid.
        let mut inp: CSiftAggInput = unsafe { core::mem::zeroed() };
        if jpg(130, drte0[1], 1, 4)? != 0 {
            let tbl = jpg(104, drte0[1], 0, 0)?;
            jpg(149, u64_pm(&mut inp), tbl, 1)?;
            jpg(108, tbl, 0, 0)?;
            found_host = sorted_input(&mut inp, &id, drte0[1] as u32, true)?;
            host_oid = drte0[1] as u32;
            host_is_table = true;
        }
        let dim_rel = jpg(20, ir3[0], 1, 0)?;
        if !found_host {
            let ixs = jpg4(61, dim_rel, 0, 0, &[])?[2];
            for i in 0..list_len(ixs)? {
                let ix = list_nth(ixs, i)?;
                let ix0 = jpg4(63, ix, 0, 0, &[])?;
                if ((ix0[2] >> 32) & 3) == 0 && jpg(130, ix0[0], 0, 4)? != 0 {
                    jpg(149, u64_pm(&mut inp), ix, 2)?;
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
        let f1 = jpg4(67, fact, 0, 0, &[])?;
        let dim_tuples = f64::from_bits(jpg4(59, dim_rel, 0, 0, &[])?[1]);
        let jr_rows = f64::from_bits(jpg4(59, jr, 0, 0, &[])?[0]);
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
            let orte = jpg4(504, r, or_id, 0, &[0])?[3];
            jpg(130, orte, 0, 2)? != 0 && jpg(121, r, orte, 5)? == 0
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
        let la_node = jpg(14, u64::from(lookahead), 0, 2)?;
        let priv_l = list_make_ptrs(&[head, vars, id.sub_attno, la_node])?;
        let cpaths = list_make_ptrs(&[fact])?;
        let cp = jpg_in(
            505,
            jr,
            1,
            5,
            &[
                startup.to_bits(),
                total.to_bits(),
                jr_rows.to_bits(),
                priv_l,
                cpaths,
                (-1i64) as u64,
            ],
        )?;
        jpg(105, jr, cp, 3)?;
        Ok(())
    });
}

pub(crate) fn asof_plan_path(
    root: u64,
    _rel: u64,
    best: u64,
    tlist: u64,
    _clauses: u64,
    custom_plans: u64,
) -> Result<u64, SiftError> {
    let cp = jpg4(153, best, 0, 0, &[])?;
    let priv_l = cp[2];
    let head = list_nth(priv_l, 0)?;
    let vars = list_nth(priv_l, 1)?;
    let sub_attno = list_nth(priv_l, 2)?;
    let la_val = jpg(14, list_nth(priv_l, 3)?, 0, 3)? as i64 as i32;
    let fact = list_nth(custom_plans, 0)?;
    let ftl = jpg4(78, fact, 0, 0, &[])?[1];
    let (dk, dt, fk, ft) = (
        list_nth(vars, 0)?,
        list_nth(vars, 1)?,
        list_nth(vars, 2)?,
        list_nth(vars, 3)?,
    );
    let dkv = pg_var_info(dk)?;
    let dtv = pg_var_info(dt)?;
    let tail_ints = list_make_ints(&[
        i32::from(dkv.1),
        i32::from(dtv.1),
        child_resno(ftl, fk)?,
        child_resno(ftl, ft)?,
        dkv.2 as i32,
        dtv.2 as i32,
        list_len(tlist)? as i32,
    ])?;
    let mut ints = list_concat(list_copy(head)?, tail_ints)?;
    let ir_id = list_nth_int(head, 4)? as u32;
    for i in 0..list_len(tlist)? {
        let te_expr = jpg4(40, list_nth(tlist, i)?, 0, 0, &[])?[0];
        let (vno, vatt, _, _, _, _, _) = pg_var_info(te_expr)?;
        let pair = if vno == ir_id {
            list_make_ints(&[1, list_nth_int(sub_attno, (vatt - 1) as usize)?])?
        } else {
            list_make_ints(&[0, child_resno(ftl, te_expr)?])?
        };
        ints = list_concat(ints, pair)?;
    }
    ints = list_append_int(ints, la_val)?;
    jpg4(504, root, list_nth_int(head, 3)? as u32 as u64, 2, &[])?;
    let cpriv = list_make_ptrs(&[ints])?;
    jpg_in(
        505,
        0,
        1,
        6,
        &[tlist, 0, cp[3], custom_plans, tlist, cpriv, 0],
    )
}
