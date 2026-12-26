//! Live Rust implementation of `src/host_pg/agg_plan_join_push.c` backed by safe
//! `sift_cost::join_push` and thin PG leaf primitives in `join_pg_leaf`.

mod exec;
pub(crate) use exec::{cb_push_group_next, push_cscan_exec, push_plan_path};

use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_abi::agg::SAGG_C_I64;
use sift_cost::join_push::{
    PushProbeStep, push_charge_probe_cost, push_classify_join_vars, push_now_fn_ok,
    push_now_ts_bounds_ok, push_now_ts_op_kind, push_path_costs, push_probe_step,
    push_query_eligible, push_rows_max, push_skew_charge,
};
use sift_host::SiftError;

use crate::agg_core::plan::star_abi::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_ajsp_ffi::join_pg_leaf::{
    CSiftAggKey, ExprCbHeader, FIRST_NORMAL_OID, INDEX_VAR, bms_is_member, bms_members,
    bms_num_members, jpg, jpg_in, jpg4, list_len, list_make_ptrs, list_member_oid, list_nth, p_u64,
    pc_u64, pg_call, pg_copy_object, pg_cost_gucs, pg_expr_type, pg_node_tag, pg_var_info, u64_p,
    u64_pm,
};
use crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute;

#[allow(unused_imports)]
use crate::abi::consts::BTEQUAL_STRATEGY;
use crate::agg_core::plan::consts::BTREE_AM_OID;
const FIRST_NORMAL_OBJECT_ID: u32 = FIRST_NORMAL_OID;
const OID_TIMESTAMPTZ: u64 = 1184;
const RELOPT_BASEREL: u32 = 0;
const RELOPT_JOINREL: u32 = 1;
const JOIN_SEMI_CODE: u32 = 4;

struct PushJoin {
    fact: u64,
    dim: u64,
    dim_path: u64,
    dim_var: u64,
    fact_attno: i16,
    opno: u32,
    semi: bool,
    semi_rhs: u64,
    rows: f64,
}

fn key_family(t: u32) -> Result<u32, SiftError> {
    Ok(jpg4(503, u64::from(t), 0, 1, &[])?[0] as u32)
}

fn plain_table(root: u64, rel: u64) -> Result<bool, SiftError> {
    let r58 = jpg4(58, rel, 0, 0, &[])?;
    let reloptkind = (r58[0] & 0xff) as u32;
    let has_lat = ((r58[0] >> 16) & 1) != 0;
    let relid = (r58[0] >> 32) as u32;
    if reloptkind != RELOPT_BASEREL || has_lat {
        return Ok(false);
    }
    let rte = jpg4(504, root, u64::from(relid), 0, &[0])?;
    let inh = ((rte[0] >> 8) & 1) != 0;
    let has_tsample = ((rte[0] >> 12) & 1) != 0;
    if inh || has_tsample {
        return Ok(false);
    }
    Ok(jpg(130, rte[3], 0, 2)? != 0 && jpg(121, root, rel, 6)? != 0)
}

fn join_vars(a: u64, b: u64, j: &mut PushJoin) -> Result<bool, SiftError> {
    let fact_relid = (jpg4(58, j.fact, 0, 0, &[])?[0] >> 32) as u32;
    let dim_relid = (jpg4(58, j.dim, 0, 0, &[])?[0] >> 32) as u32;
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
    j.opno = jpg_in(
        18,
        u64::from(opf),
        u64::from(f_type),
        0,
        &[u64::from(d_type), BTEQUAL_STRATEGY],
    )? as u32;
    j.fact_attno = f_attno;
    j.dim_var = pg_copy_object(d_ptr)?;
    Ok(j.opno != 0)
}

fn class_vars(ec: u64, j: &mut PushJoin) -> Result<bool, SiftError> {
    let eci = jpg4(50, ec, 0, 0, &[])?;
    let has_volatile = (eci[0] & 2) != 0;
    let members = eci[1];
    let opfamilies = eci[2];
    let sources = eci[3];
    if has_volatile || list_len(members)? != 2 {
        return Ok(false);
    }
    let nsrc = list_len(sources)?;
    for i in 0..nsrc {
        let ri = list_nth(sources, i)?;
        let clause = jpg4(48, ri, 0, 0, &[])?[0];
        if pg_node_tag(clause)? != 4 {
            return Ok(false);
        }
        let opno = jpg4(33, clause, 0, 0, &[])?[0] as u32;
        if opno >= FIRST_NORMAL_OBJECT_ID {
            return Ok(false);
        }
    }
    let a = jpg4(51, list_nth(members, 0)?, 0, 0, &[])?[0];
    let b = jpg4(51, list_nth(members, 1)?, 0, 0, &[])?[0];
    if pg_node_tag(a)? != 1 || pg_node_tag(b)? != 1 {
        return Ok(false);
    }
    let atype = pg_var_info(a)?.2;
    if !list_member_oid(opfamilies, key_family(atype)?)? {
        return Ok(false);
    }
    join_vars(a, b, j)
}

fn find_join(root: u64, j: &mut PushJoin) -> Result<bool, SiftError> {
    let r53 = jpg4(53, root, 0, 0, &[])?;
    let join_info_list = r53[2];
    let eq_classes = r53[3];
    let dim_ji = jpg4(60, j.dim, 0, 0, &[])?[3];
    let fact_ji = jpg4(60, j.fact, 0, 0, &[])?[3];
    let fact_relid = (jpg4(58, j.fact, 0, 0, &[])?[0] >> 32) as u32;
    let dim_relid = (jpg4(58, j.dim, 0, 0, &[])?[0] >> 32) as u32;

    let mut clauses = list_len(dim_ji)?;
    j.semi_rhs = if join_info_list != 0 && list_len(join_info_list)? > 0 {
        jpg4(66, list_nth(join_info_list, 0)?, 0, 0, &[])?[1]
    } else {
        0
    };
    j.semi = j.semi_rhs != 0;

    let mut joining = 0u64;
    let nec = list_len(eq_classes)?;
    for i in 0..nec {
        let ec = list_nth(eq_classes, i)?;
        let eci = jpg4(50, ec, 0, 0, &[])?;
        let has_const = (eci[0] & 1) != 0;
        let ec_relids = jpg(19, ec, 0, 3)?;
        if !has_const
            && bms_is_member(ec_relids, fact_relid)?
            && bms_is_member(ec_relids, dim_relid)?
        {
            joining = ec;
            clauses += 1;
        }
    }
    if clauses != 1 || list_len(fact_ji)? != list_len(dim_ji)? {
        return Ok(false);
    }
    if joining == 0 {
        let op = jpg4(48, list_nth(dim_ji, 0)?, 0, 0, &[])?[0];
        if !j.semi || pg_node_tag(op)? != 4 {
            return Ok(false);
        }
        let opi = jpg4(33, op, 0, 0, &[])?;
        let opno = opi[0] as u32;
        let nargs = (opi[1] & 0xffff_ffff) as u32;
        let a0 = opi[2];
        let a1 = opi[3];
        if nargs != 2
            || opno >= FIRST_NORMAL_OBJECT_ID
            || pg_node_tag(a0)? != 1
            || pg_node_tag(a1)? != 1
        {
            return Ok(false);
        }
        let strat = jpg(
            18,
            u64::from(opno),
            u64::from(key_family(pg_expr_type(a0)?)?),
            1,
        )? as i64;
        if strat != BTEQUAL_STRATEGY as i64 {
            return Ok(false);
        }
        return join_vars(a0, a1, j);
    }
    class_vars(joining, j)
}

fn compile_fact(
    root: u64,
    j: &PushJoin,
    out: u64,
    extra: u64,
    ix: u64,
    int_col: &mut i32,
    spec: &mut CSiftAggSpec,
    scan_tlist: &mut u64,
) -> Result<bool, SiftError> {
    if ix == 0 {
        let fact_relid = (jpg4(58, j.fact, 0, 0, &[])?[0] >> 32) as u32;
        let relid = jpg4(504, root, u64::from(fact_relid), 0, &[0])?[1];
        *int_col = i32::from(j.fact_attno) - 1;
        let ops = jpg4(507, relid, 1, 7, &[0])?;
        if ops[0] == 0
            || ops[1] == 0
            || jpg_in(
                144,
                ops[0],
                relid,
                5,
                &[1, j.fact_attno as i64 as u64, u64::from(SAGG_C_I64)],
            )? == 0
        {
            return Ok(false);
        }
        let ok = jpg_in(
            139,
            root,
            j.fact,
            6,
            &[out, 0, extra, u64_pm(spec), u64_pm(scan_tlist)],
        )? != 0;
        return Ok(ok);
    }
    if jpg(130, ix, 0, 1)? == 0 {
        return Ok(false);
    }
    let ix63 = jpg4(63, ix, 0, 0, &[])?;
    let ixoid = ix63[0];
    let ncols = ((ix63[2] >> 16) & 0xffff) as usize;
    *int_col = -1;
    for i in 0..ncols {
        let att = jpg4(64, ix, i as u64, 0, &[])?[2] as i64 as i16;
        if att == j.fact_attno {
            *int_col = i as i32;
            break;
        }
    }
    if *int_col < 0 {
        return Ok(false);
    }
    let ops = jpg4(507, ixoid, 0, 7, &[0])?;
    if ops[0] == 0
        || ops[1] == 0
        || jpg_in(
            144,
            ops[0],
            ixoid,
            5,
            &[0, (*int_col + 1) as i64 as u64, u64::from(SAGG_C_I64)],
        )? == 0
    {
        return Ok(false);
    }
    let ok = jpg_in(
        139,
        root,
        j.fact,
        6,
        &[out, ix, extra, u64_pm(spec), u64_pm(scan_tlist)],
    )? != 0;
    Ok(ok)
}

fn add_push_path(root: u64, j: &PushJoin, out: u64, extra: u64, ix: u64) -> Result<(), SiftError> {
    // SAFETY: `CSiftAggSpec` is a C POD struct filled by `sift_agg_compile_fact`.
    let mut spec: CSiftAggSpec = unsafe { core::mem::zeroed() };
    let mut scan_tlist = 0u64;
    let mut int_col = 0i32;
    let having = jpg(25, extra, 0, 4)?;
    let fact_relid = (jpg4(58, j.fact, 0, 0, &[])?[0] >> 32) as u32;
    let fact_oid = jpg4(504, root, u64::from(fact_relid), 0, &[0])?[1];

    if !compile_fact(
        root,
        j,
        out,
        extra,
        ix,
        &mut int_col,
        &mut spec,
        &mut scan_tlist,
    )? || spec.text_indexoid != 0
    {
        return Ok(());
    }
    let groups = if spec.nkeys == 0 {
        1.0
    } else {
        let gexprs = jpg(134, root, 0, 4)?;
        f64::from_bits(jpg_in(24, root, gexprs, 1, &[j.rows.to_bits()])?)
    };

    let (open, scan) = if ix != 0 {
        let ix63 = jpg4(63, ix, 0, 0, &[])?;
        let ixoid = ix63[0];
        let ops = jpg4(507, ixoid, 0, 7, &[0])?;
        let att = jpg4(503, fact_oid, j.fact_attno as i64 as u64, 4, &[])?;
        let fvar = jpg_in(
            501,
            u64::from(fact_relid),
            j.fact_attno as i64 as u64,
            2,
            &[att[0], att[1], att[2], 0],
        )?;
        let ks = jpg4(507, root, j.fact, 2, &[fvar, j.dim, 1, ix, 0, 0, j.dim_var])?;
        spec.key_share = f64::from_bits(ks[0]);
        spec.key_runs = f64::from_bits(ks[1]);
        let cs = jpg4(
            507,
            root,
            j.fact,
            3,
            &[ix, u64_pm(&raw mut spec), groups.to_bits(), 0],
        )?;
        if ops[0] != 0 && ops[3] != 0 {
            let mut ord: c_int = 0;
            let mut keys: u64 = 0;
            let mut summary_oid: u32 = 0;
            let dvar_att = pg_var_info(j.dim_var)?.1;
            let routed = jpg_in(
                144,
                ops[0],
                root,
                6,
                &[
                    j.fact,
                    j.dim,
                    ix,
                    j.fact_attno as i64 as u64,
                    dvar_att as i64 as u64,
                    u64_pm(&raw mut ord),
                    u64_pm(&raw mut keys),
                    u64_pm(&raw mut summary_oid),
                ],
            )? != 0;
            if routed {
                let r_ptr = jpg(103, 0, size_of::<CSiftAggScopeRoute>() as u64, 5)?;
                // SAFETY: `r_ptr` is newly zero-allocated `CSiftAggScopeRoute`.
                let route = unsafe { &mut *p_u64::<CSiftAggScopeRoute>(r_ptr) };
                route.once = j.semi;
                route.ord = ord;
                route.keys = p_u64(keys);
                route.summary_oid = summary_oid;
                spec.route = p_u64(r_ptr);
            }
        }
        (f64::from_bits(cs[0]), f64::from_bits(cs[1]))
    } else {
        let cs = jpg4(
            507,
            root,
            j.fact,
            3,
            &[fact_oid, u64_pm(&raw mut spec), groups.to_bits(), 1],
        )?;
        (f64::from_bits(cs[0]), f64::from_bits(cs[1]))
    };

    let spill = f64::from_bits(jpg_in(
        507,
        u64_p(&raw const spec),
        groups.to_bits(),
        11,
        &[j.rows.to_bits()],
    )?);
    let dp67 = jpg4(67, j.dim_path, 0, 0, &[])?;
    let dim_rows = f64::from_bits(dp67[0]);
    let dim_total = f64::from_bits(dp67[2]);
    let fact_rows = f64::from_bits(jpg4(59, j.fact, 0, 0, &[])?[0]);
    let aggs_row_cost = f64::from_bits(jpg(139, root, u64_p(&raw const spec), 7)?);
    let gucs = pg_cost_gucs()?;
    let having_sel = if having == 0 {
        1.0
    } else {
        f64::from_bits(jpg_in(134, root, having, 1, &[0])?)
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

    let fact_att_ty = jpg4(503, fact_oid, j.fact_attno as i64 as u64, 4, &[])?[3];
    let dim_vtype = pg_var_info(j.dim_var)?.2;
    let dim_arr_ty = jpg4(503, u64::from(dim_vtype), 0, 4, &[])?[0];
    let lhs = jpg_in(
        501,
        u64::from(INDEX_VAR),
        (int_col + 1) as i64 as u64,
        2,
        &[fact_att_ty, (-1i32) as i64 as u64, 0, 0],
    )?;
    let rhs = jpg(14, dim_arr_ty, 0, 0)?;
    let q = jpg_in(502, u64::from(j.opno), lhs, 3, &[rhs])?;

    let spec_packed = jpg(123, u64_p(&raw const spec), 0, 6)?;
    let dvar_cp = pg_copy_object(j.dim_var)?;
    let semi_node = jpg(14, u64::from(j.semi), 1, 2)?;
    let join_priv = list_make_ptrs(&[q, dvar_cp, semi_node])?;
    let cpriv = list_make_ptrs(&[spec_packed, scan_tlist, having, join_priv])?;
    let cpaths = list_make_ptrs(&[j.dim_path])?;
    let cp = jpg_in(
        505,
        out,
        3,
        5,
        &[
            startup.to_bits(),
            total.to_bits(),
            est_rows.to_bits(),
            cpriv,
            cpaths,
        ],
    )?;
    jpg_in(147, root, out, 6, &[cp])?;
    jpg(105, out, cp, 3)?;
    Ok(())
}

pub(crate) fn push_small_side(root: u64, rel: u64) -> Result<bool, SiftError> {
    let hash_budget = jpg4(128, 0, 0, 0, &[])?[0];
    let max_rows = push_rows_max(hash_budget);
    if !plain_table(root, rel)? {
        return Ok(false);
    }
    let cheapest = jpg4(60, rel, 0, 0, &[])?[2];
    let rows = f64::from_bits(jpg4(59, rel, 0, 0, &[])?[0]);
    Ok(cheapest != 0 && rows <= max_rows)
}

fn is_values_path(mut p: u64) -> Result<bool, SiftError> {
    if p == 0 {
        return Ok(false);
    }
    let mut p0 = jpg4(504, p, 0, 3, &[])?[0];
    if (p0 & 0xff) == 25 {
        p = jpg(97, p, 0, 3)?;
        if p == 0 {
            return Ok(false);
        }
        p0 = jpg4(504, p, 0, 3, &[])?[0];
    }
    Ok(((p0 >> 17) & 1) != 0)
}

fn unwrap_unary_path(p: u64) -> Result<u64, SiftError> {
    let p0 = jpg4(504, p, 0, 3, &[])?;
    let tag = (p0[0] & 0xff) as u32;
    if matches!(tag, 16 | 26 | 27 | 15 | 29 | 18 | 25 | 7 | 24 | 19) {
        return jpg(21, p, 1, 0);
    }
    Ok(0)
}

fn fact_probe(mut p: u64, fact: u64, loops: &mut f64) -> Result<u64, SiftError> {
    let mut descended_values = false;
    let mut descended_join = false;
    *loops = 1.0;
    let fact_relid = (jpg4(58, fact, 0, 0, &[])?[0] >> 32) as u32;
    loop {
        let sub = unwrap_unary_path(p)?;
        if sub != 0 {
            p = sub;
            continue;
        }
        let p0 = jpg4(504, p, 0, 3, &[])?;
        let tag = (p0[0] & 0xff) as u32;
        if tag == 3 || tag == 4 {
            let jp = jpg4(69, p, 0, 0, &[])?;
            let op = jp[2];
            let ip = jp[3];
            let op_par = if op != 0 {
                jpg4(504, op, 0, 3, &[])?[2]
            } else {
                0
            };
            let ip_par = if ip != 0 {
                jpg4(504, ip, 0, 3, &[])?[2]
            } else {
                0
            };
            if op_par != 0 && bms_is_member(jpg4(58, op_par, 0, 0, &[])?[1], fact_relid)? {
                p = op;
            } else if ip_par != 0 && bms_is_member(jpg4(58, ip_par, 0, 0, &[])?[1], fact_relid)? {
                p = ip;
            } else {
                return Ok(0);
            }
            let st = PushProbeStep {
                kind: 1,
                flags: 0,
                outer_rows: 0.0,
            };
            let _ = push_probe_step(&st, &mut descended_values, &mut descended_join, loops);
        } else if tag == 2 {
            let jp = jpg4(69, p, 0, 0, &[])?;
            let op = jp[2];
            let ip = jp[3];
            let ip_info = if ip != 0 {
                jpg4(504, ip, 0, 3, &[])?
            } else {
                [0; 4]
            };
            let inner = if (ip_info[0] & 0xff) == 7 {
                ip_info[1]
            } else {
                ip
            };
            let in_info = if inner != 0 {
                jpg4(504, inner, 0, 3, &[])?
            } else {
                [0; 4]
            };
            let in_tag = (in_info[0] & 0xff) as u32;
            let iprobe = (in_tag == 20 || in_tag == 21) && in_info[3] != 0 && in_info[2] == fact;
            let op_par = if op != 0 {
                jpg4(504, op, 0, 3, &[])?[2]
            } else {
                0
            };
            let op_kind = if op_par != 0 {
                (jpg4(58, op_par, 0, 0, &[])?[0] & 0xff) as u32
            } else {
                u32::MAX
            };
            let op_has_fact =
                op_par != 0 && bms_is_member(jpg4(58, op_par, 0, 0, &[])?[1], fact_relid)?;
            let ip_par = ip_info[2];
            let ip_has_fact =
                ip_par != 0 && bms_is_member(jpg4(58, ip_par, 0, 0, &[])?[1], fact_relid)?;
            let flags = u8::from(iprobe)
                | (u8::from(op_kind == RELOPT_JOINREL) << 1)
                | (u8::from(op_kind == RELOPT_BASEREL) << 2)
                | (u8::from(op_has_fact) << 3)
                | (u8::from(ip_has_fact) << 4)
                | (u8::from(is_values_path(op)?) << 5)
                | (u8::from(is_values_path(ip)?) << 6);
            let outer_rows = if op != 0 {
                f64::from_bits(jpg4(67, op, 0, 0, &[])?[0])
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
                _ => return Ok(0),
            }
        } else {
            return Ok(0);
        }
    }
}

pub(crate) fn skew_charge(
    root: u64,
    fact: u64,
    att: i16,
    small: u64,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let hash_budget = jpg4(128, 0, 0, 0, &[])?[0];
    let small_rows = f64::from_bits(jpg4(59, small, 0, 0, &[])?[0]);
    let fact_rows = f64::from_bits(jpg4(59, fact, 0, 0, &[])?[0]);
    let skew = f64::from_bits(jpg_in(132, root, fact, 2, &[att as i64 as u64])?);
    Ok(push_skew_charge(
        small_rows,
        hash_budget,
        skew,
        fact_rows,
        input_rows,
    ))
}

pub(crate) fn charge_probes(
    fact: u64,
    g: f64,
    charged: &mut f64,
    out: u64,
) -> Result<(), SiftError> {
    if g <= *charged {
        return Ok(());
    }
    let pathlist = jpg4(60, out, 0, 0, &[])?[0];
    let np = list_len(pathlist)?;
    let fact_allvis = f64::from_bits(jpg4(62, fact, 0, 0, &[])?[2]);
    let gucs = pg_cost_gucs()?;
    for i in 0..np {
        let p = list_nth(pathlist, i)?;
        let mut loops = 1.0;
        let probe = fact_probe(p, fact, &mut loops)?;
        if probe == 0 {
            continue;
        }
        let pr504 = jpg4(504, probe, 0, 3, &[])?;
        let is_ios = ((pr504[0] >> 18) & 1) != 0;
        let mut btree_ios = false;
        let mut ix_pages = 0.0;
        let mut ix_tuples = 1.0;
        let mut page_cost = 0.0;
        if is_ios && fact_allvis == 1.0 {
            let ix = jpg4(504, probe, 0, 5, &[])?[1];
            if ix != 0 {
                let ix63 = jpg4(63, ix, 0, 0, &[])?;
                if ix63[1] as u32 == BTREE_AM_OID {
                    btree_ios = true;
                    let ix64 = jpg4(64, ix, 0, 0, &[])?;
                    ix_pages = f64::from_bits(ix64[0]);
                    ix_tuples = f64::from_bits(ix64[1]);
                    page_cost = f64::from_bits(jpg(505, ix63[3], 0, 2)?);
                }
            }
        }
        let pr_rows = f64::from_bits(jpg4(67, probe, 0, 0, &[])?[0]);
        let p67 = jpg4(67, p, 0, 0, &[])?;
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
        jpg_in(98, p, ns.to_bits(), 5, &[nt.to_bits()])?;
    }
    *charged = g;
    Ok(())
}

#[repr(C)]
struct StripNowCtx {
    hdr: ExprCbHeader,
    root: u64,
}

pub(crate) fn cb_mutate_strip_safe_now(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    // SAFETY: `ctx` points to a stack-local `StripNowCtx`.
    let root = unsafe { (*ctx.cast::<StripNowCtx>()).root };
    let tag = pg_node_tag(n)?;
    let (fid, args) = if tag == 4 {
        let opno = jpg4(33, n, 0, 0, &[])?[0];
        let fid = jpg4(39, opno, 0, 0, &[])?[0] as u32;
        (fid, jpg(15, n, 0, 0)?)
    } else if tag == 5 {
        let f34 = jpg4(34, n, 0, 0, &[])?;
        ((f34[0] & 0xffff_ffff) as u32, f34[2])
    } else {
        (0u32, 0u64)
    };
    let kind = push_now_ts_op_kind(fid, list_len(args)? as i32);
    if kind != 0 {
        let mut ts_arg = list_nth(args, usize::from(kind == 3))?;
        let iv_arg = list_nth(args, usize::from(kind != 3))?;
        while ts_arg != 0 && pg_node_tag(ts_arg)? == 6 {
            ts_arg = jpg(15, ts_arg, 0, 2)?;
        }
        let ts_ok = if ts_arg != 0 && pg_node_tag(ts_arg)? == 5 {
            let f34 = jpg4(34, ts_arg, 0, 0, &[])?;
            push_now_fn_ok((f34[0] & 0xffff_ffff) as u32, f34[1] as i32)
        } else if ts_arg != 0 && pg_node_tag(ts_arg)? == 32 {
            jpg(15, ts_arg, 0, 1)? != 0
        } else {
            false
        };
        if ts_ok {
            let tx = jpg4(503, 0, 0, 8, &[])?;
            let now_ok = tx[2] != 0;
            let now_ts = tx[3] as i64;
            if now_ok {
                let parse = jpg4(52, root, 0, 0, &[])?[0];
                let rtable = jpg4(42, parse, 0, 0, &[])?[1];
                let plist = list_make_ptrs(&[parse])?;
                let iv = jpg4(507, iv_arg, rtable, 1, &[plist])?;
                if iv[0] != 0
                    && push_now_ts_bounds_ok(kind == 2, now_ts, iv[1] as i64, iv[2] as i64)
                {
                    let ty = jpg4(503, OID_TIMESTAMPTZ, 0, 0, &[])?;
                    return jpg_in(14, OID_TIMESTAMPTZ, 0, 1, &[ty[0], now_ts as u64, 0, ty[1]]);
                }
            }
        }
    }
    jpg(17, n, u64_pm(ctx), 0)
}

fn fact_rinfos_may_raise(root: u64, rinfos: u64) -> Result<bool, SiftError> {
    let n = list_len(rinfos)?;
    let mut ctx = StripNowCtx {
        hdr: ExprCbHeader { kind: 9 },
        root,
    };
    for i in 0..n {
        let ri = list_nth(rinfos, i)?;
        let r48 = jpg4(48, ri, 0, 0, &[])?;
        let pseudoconst = ((r48[1] >> 3) & 1) != 0;
        if pseudoconst {
            continue;
        }
        let clause = r48[0];
        if jpg(120, root, clause, 0)? != 0 {
            let stripped = cb_mutate_strip_safe_now((&raw mut ctx).cast(), clause)?;
            if jpg(120, root, stripped, 0)? != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_join_push_paths(
    root: *mut c_void,
    input_rel: *mut c_void,
    out: *mut c_void,
    extra: *mut c_void,
) {
    pg_call(|| {
        let (r, irel, orel, ex) = (u64_pm(root), u64_pm(input_rel), u64_pm(out), u64_pm(extra));
        let parse = jpg4(52, r, 0, 0, &[])?[0];
        let q42 = jpg4(42, parse, 0, 0, &[])?[0];
        let gsets = jpg4(43, parse, 0, 0, &[])?[3];
        let r53 = jpg4(53, r, 0, 0, &[])?;
        let jinfo = r53[2];
        let njinfo = list_len(jinfo)? as i32;
        let first_semi =
            njinfo > 0 && (jpg4(65, list_nth(jinfo, 0)?, 0, 0, &[])?[0] as u32) == JOIN_SEMI_CODE;
        let ir58 = jpg4(58, irel, 0, 0, &[])?;
        let ir_relids = ir58[1];
        let nrels = bms_num_members(ir_relids)? as i32;
        let out_target = jpg4(62, orel, 0, 0, &[])?[3];
        let gucs = pg_cost_gucs()?;
        let has_rls = jpg(121, r, 0, 4)? != 0;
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
        let input_rows = f64::from_bits(jpg4(59, irel, 0, 0, &[])?[0]);
        for swap in 0..2 {
            let (fi, di) = if swap == 0 { (a, b) } else { (b, a) };
            let fact = jpg4(57, r, u64::from(fi), 0, &[])?[0];
            let dim = jpg4(57, r, u64::from(di), 0, &[])?[0];
            if fact == 0 || dim == 0 {
                continue;
            }
            let mut j = PushJoin {
                fact,
                dim,
                dim_path: 0,
                dim_var: 0,
                fact_attno: 0,
                opno: 0,
                semi: false,
                semi_rhs: 0,
                rows: input_rows,
            };
            let fact_rinfos = jpg4(58, fact, 0, 0, &[])?[2];
            if !plain_table(r, fact)?
                || jpg(134, r, u64::from(fi), 5)? != 0
                || fact_rinfos_may_raise(r, fact_rinfos)?
                || !push_small_side(r, dim)?
                || !find_join(r, &mut j)?
            {
                continue;
            }
            let dim_ok = if j.semi {
                bms_is_member(j.semi_rhs, di)?
            } else {
                let dcoll = pg_var_info(j.dim_var)?.5;
                let key = CSiftAggKey {
                    expr: pc_u64(j.dim_var),
                    opno: j.opno,
                    collid: dcoll,
                    null_safe: false,
                };
                jpg_in(130, dim, 1, 6, &[u64_p(&raw const key)])? != 0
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
            let dvar_ptr = pc_u64::<c_void>(j.dim_var);
            j.dim_path = jpg_in(
                133,
                r,
                fact,
                1,
                &[
                    dim,
                    mode,
                    1,
                    u64_p(&raw const att),
                    u64_p(&raw const dvar_ptr),
                ],
            )?;
            let mut charged = 1.0;
            let guess =
                f64::from_bits(jpg_in(132, r, fact, 1, &[j.fact_attno as i64 as u64, dim])?);
            if guess <= 1.0 {
                let g = skew_charge(r, fact, j.fact_attno, dim, input_rows)?;
                charge_probes(fact, g, &mut charged, orel)?;
            }
            add_push_path(r, &j, orel, ex, 0)?;
            let ixs = jpg4(61, fact, 0, 0, &[])?[2];
            let nix = list_len(ixs)?;
            for i in 0..nix {
                add_push_path(r, &j, orel, ex, list_nth(ixs, i)?)?;
            }
        }
        Ok(())
    });
}
