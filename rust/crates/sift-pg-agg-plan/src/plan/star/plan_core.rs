//! Full Rust implementation of `agg_plan_star_plan.c` (938 LOC), backed by
//! safe `sift_cost::star_plan` and flat PG AST/Planner leaf primitives (`op 40`).

use core::ffi::{c_int, c_void};

use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_cost::star::plan::star_add_costs;
use sift_cost::star::plan::star_add_key_slot;
use sift_cost::star::plan::star_allow_row_tests;
use sift_cost::star::plan::star_classify_clause_key;
use sift_cost::star::plan::star_dim_fits;
use sift_cost::star::plan::star_dim_of;
use sift_cost::star::plan::star_empty_none_mask_bits;
use sift_cost::star::plan::star_join_step;
use sift_cost::star::plan::star_joined_col_plan;
use sift_cost::star::plan::star_path_dominates;
use sift_cost::star::plan::star_resolve_column;
use sift_cost::star::plan::star_sort_facts;
use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::plan::s1::host::{S1Io, pg_list_op, s1_ast_6, s1_ast_q, s1_bms};
use crate::plan::star::run::star_budget_for;
use sift_pg_agg_abi::agg::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::plan::star::plan::{HoistCtx, dim_nulling_step, hoist_dim_expr, hoist_step};

use crate::plan::consts::SIFT_AGG_JOINED_DIM;
use crate::plan::consts::{JOIN_LEFT, JOIN_SEMI};
use crate::plan::consts::{SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM};
const SAGG_EMPTY_UNKNOWN: u32 = 4;
#[allow(unused_imports)]
use crate::abi::consts::BMS_MULTIPLE;
#[allow(unused_imports)]
use crate::abi::consts::JOIN_FULL;

use sift_pg_base::abi::sift_types::CSiftAggKey;

#[derive(Copy, Clone, Default)]
struct StarDim {
    rel: u64,
    path: u64,
    left: bool,
    limited: bool,
    sparse: bool,
    span: f64,
    guard_dims: u32,
    guard_any_row: u32,
    nkeys: u32,
    fatt: [i16; STAR_MAX_KEYS],
    datt: [i16; STAR_MAX_KEYS],
    fvar: [u64; STAR_MAX_KEYS],
    dvar: [u64; STAR_MAX_KEYS],
    kopno: [u32; STAR_MAX_KEYS],
    kcoll: [u32; STAR_MAX_KEYS],
}

struct StarGoal {
    extra: u64,
    group_exprs: u64,
    topk: u32,
    charge: u64,
    cut: u64,
}

struct StarStmt<'a> {
    dims: &'a mut [StarDim],
    nd: usize,
    goal: &'a StarGoal,
    input_rel: u64,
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

fn add_key(d: &mut StarDim, f: u64, v: u64, opno: u32, coll: u32) -> Result<bool, SiftError> {
    let fvp = pg_op(10, f, 0, 0)?;
    let vvp = pg_op(10, v, 0, 0)?;
    let fatt = ((fvp >> 16) & 0xffff) as i16;
    let datt = ((vvp >> 16) & 0xffff) as i16;
    let ft = pg_op(10, f, 0, 1)? as u32;
    let vt = pg_op(10, v, 0, 1)? as u32;
    let agree = s1_ast_6(
        40,
        [u64::from(ft), u64::from(vt), u64::from(coll), 0, 0, 0],
        1,
        0,
    )?[0]
        != 0;
    let res = star_add_key_slot(&mut d.nkeys, &mut d.fatt, &mut d.datt, fatt, datt, agree);
    if res == 0 {
        return Ok(false);
    }
    if res == 2 {
        let k = (d.nkeys - 1) as usize;
        d.fvar[k] = f;
        d.dvar[k] = v;
        d.kopno[k] = opno;
        d.kcoll[k] = coll;
    }
    Ok(true)
}

fn equivalence_keys(
    root: u64,
    base: u64,
    fact: u32,
    dim_rtis: &[u32],
    dims: &mut [StarDim],
) -> Result<bool, SiftError> {
    let ecs = s1_ast_q(40, root, 0, 0, 0, 2)?[0];
    let nec = pg_op(1, ecs, 0, 0)? as i64;
    for ei in 0..nec {
        let ec = pg_op(2, ecs, 0, ei)?;
        let eci = s1_ast_q(40, ec, 0, 0, 0, 3)?;
        if eci[0] == 0 {
            continue;
        }
        let (members, coll, std_ops) = (eci[1], eci[2] as u32, eci[3] != 0);
        let nm = pg_op(1, members, 0, 0)? as i64;
        let (mut rels, mut fvar, mut computed) = (0u64, 0u64, false);
        for mi in 0..nm {
            let em = pg_op(2, members, 0, mi)?;
            let mo = s1_ast_q(40, em, 0, 0, 0, 4)?;
            if mo[1] != 0 {
                continue;
            }
            let vr = s1_bms(4, s1_bms(14, root, mo[3], 0)?, base, 0)?;
            rels = s1_bms(5, rels, vr, 0)?;
            if mo[0] == 0 && s1_bms(17, vr, 0, 0)? == 0 {
                computed = true;
            }
            if mo[0] != 0 && fvar == 0 && (pg_op(10, mo[0], 0, 0)? & 0xffff) as u32 == fact {
                fvar = mo[0];
            }
        }
        if s1_bms(7, rels, 0, 0)? != BMS_MULTIPLE {
            continue;
        }
        if computed || fvar == 0 || !std_ops {
            return Ok(false);
        }
        for mi in 0..nm {
            let em = pg_op(2, members, 0, mi)?;
            let mi_out = s1_ast_q(40, em, 0, 0, 0, 4)?;
            let v = mi_out[0];
            if v == 0 || mi_out[1] != 0 {
                continue;
            }
            let vno = (pg_op(10, v, 0, 0)? & 0xffff) as u32;
            let d = star_dim_of(dim_rtis, vno);
            if d >= 0 && !dims[d as usize].left {
                let eq_opr = mi_out[2] as u32;
                if !add_key(&mut dims[d as usize], fvar, v, eq_opr, coll)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn seed_dims(p: u64, dims: &[StarDim]) -> Result<bool, SiftError> {
    let x_u64 = s1_ast_6(40, [p, dims.len() as u64, 0, 0, 0, 0], 5, 0)?[0];
    // SAFETY: `x_u64` is a valid `CSiftAggExt*`.
    let x = unsafe { &mut *(x_u64 as usize as *mut CSiftAggExt) };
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
            let out = s1_ast_6(40, [p, dim.fvar[k], dim.rel, dim.dvar[k], 0, 0], 6, 0)?;
            if out[0] == 0 {
                return Ok(false);
            }
            xd.fatt[k] = out[1] as i32;
            xd.ftype[k] = (out[1] >> 32) as u32;
            xd.ktype[k] = pg_op(10, dim.dvar[k], 0, 1)? as u32;
            xd.kcol[k] = ((pg_op(10, dim.dvar[k], 0, 0)? >> 16) & 0xffff) as i16;
        }
        let mut keys = [CSiftAggKey::default(); STAR_MAX_KEYS];
        for k in 0..(dim.nkeys as usize) {
            keys[k] = CSiftAggKey {
                expr: dim.dvar[k] as *const c_void,
                opno: dim.kopno[k],
                collid: dim.kcoll[k],
                null_safe: false,
            };
        }
        let _ = s1_ast_q(
            40,
            p,
            dim.rel,
            keys.as_ptr() as usize as u64,
            u64::from(dim.nkeys),
            7,
        )?;
        xd.span = dim.span;
        xd.plan_rows = f64::from_bits(s1_ast_q(40, dim.rel, 0, 0, 0, 8)?[0]);
        xd.sparse = dim.sparse;
        xd.guard_dims = dim.guard_dims;
        xd.guard_any_row = dim.guard_any_row;
    }
    Ok(true)
}

fn star_compile(p: u64, s: &StarStmt<'_>) -> Result<bool, SiftError> {
    let flags = s1_ast_q(40, p, 0, 0, 0, 9)?[0];
    let is_table = (flags & 1) != 0;
    let rows_morsels = (flags & 2) != 0;
    let unnest_raise = (flags & 4) != 0;
    if s.cut_equi_only && !unnest_raise {
        return Ok(false);
    }
    let allow_tests = star_allow_row_tests(s.goal.topk, is_table, rows_morsels, unnest_raise);
    let tests = allow_tests && !is_table && s1_ast_q(40, p, s.goal.extra, 0, 0, 18)?[0] != 0;
    let _ = s1_ast_q(40, p, s.input_rel, 0, 0, 19)?;
    if !seed_dims(p, &s.dims[..s.nd])? {
        return Ok(false);
    }
    let ok = s1_ast_6(
        40,
        [
            p,
            s.goal.extra,
            s.goal.group_exprs,
            u64::from(s.goal.topk),
            u64::from(tests) | (u64::from(s.cut_equi_only) << 1),
            u64::from(s.empty_reads) | (u64::from(s.dim_empty_none) << 32),
        ],
        20,
        0,
    )?[0]
        != 0;
    Ok(ok)
}

fn star_add(p: u64, s: &StarStmt<'_>) -> Result<(), SiftError> {
    let mut found = [false; SIFT_STAR_MAX_DIMS];
    let mut dense = [false; SIFT_STAR_MAX_DIMS];
    let mut dcost = [0.0f64; SIFT_STAR_MAX_DIMS];
    let mut crows = [0.0f64; SIFT_STAR_MAX_DIMS];
    let mut children = 0u64;
    let _ = s1_ast_q(40, p, 0, 0, 0, 21)?;
    for d in 0..s.nd {
        let dim = &s.dims[d];
        let child = dim_project_pexprs(p, d as c_int, dim.rel, dim.path)?;
        children = pg_list_op(3, [children, child, 0, 0, 0, 0])?;
        let ci = s1_ast_6(
            40,
            [
                p,
                child,
                dim.rel,
                if !dim.left && dim.nkeys == 1 {
                    dim.fvar[0]
                } else {
                    0
                },
                if !dim.left && dim.nkeys == 1 {
                    dim.dvar[0]
                } else {
                    0
                },
                0,
            ],
            22,
            d as i64,
        )?;
        found[d] = ci[0] != 0;
        dcost[d] = f64::from_bits(ci[1]);
        crows[d] = f64::from_bits(ci[2]);
        dense[d] = dim.span > 0.0;
    }
    let meta = s1_ast_6(
        40,
        [
            p,
            s.lift_rows.to_bits(),
            s.input_rows.to_bits(),
            u64::from(s.goal.topk),
            0,
            0,
        ],
        23,
        0,
    )?;
    let cpu_op = f64::from_bits(meta[0]);
    let row_tests = meta[1] != 0;
    let rt_cost = f64::from_bits(meta[2]);
    let key_share = f64::from_bits(meta[3]);
    let (xs, xt) = star_add_costs(
        &found[..s.nd],
        &dcost[..s.nd],
        &crows[..s.nd],
        &dense[..s.nd],
        s.input_rows,
        cpu_op,
        row_tests,
        rt_cost,
        key_share,
    );
    let mut io24 = S1Io {
        a: [
            p,
            s.goal.extra,
            s.goal.group_exprs,
            children,
            xs.to_bits(),
            xt.to_bits(),
        ],
        i: [24, i64::from(s.goal.topk), 0, 0],
        f: [s.input_rows, 0.0, 0.0, 0.0],
        out: [0; 4],
    };
    let _ = crate::plan::s1::host::s1_ast(40, &mut io24)?;
    Ok(())
}

fn dims_dominated(
    root: u64,
    fact: u64,
    dims: &[StarDim],
    output_rel: u64,
) -> Result<bool, SiftError> {
    let pre = s1_ast_q(40, fact, output_rel, 0, 0, 26)?;
    if pre[0] != 0 {
        return Ok(false);
    }
    let ixl = pre[1];
    for i in 0..(pg_op(1, ixl, 0, 0)? as i64) {
        if s1_ast_q(40, pg_op(2, ixl, 0, i)?, 0, 0, 0, 25)?[0] != 0 {
            return Ok(false);
        }
    }
    let mut reads = 0.0f64;
    for dim in dims {
        reads += f64::from_bits(s1_ast_q(40, root, dim.path, fact, 0, 27)?[0]);
    }
    let pl = pre[2];
    for i in 0..(pg_op(1, pl, 0, 0)? as i64) {
        let p = pg_op(2, pl, 0, i)?;
        let pi = s1_ast_q(40, root, p, 0, 0, 28)?;
        if star_path_dominates(
            reads,
            (pi[0] & 1) != 0,
            (pi[0] & 2) != 0,
            f64::from_bits(pi[1]),
            (pi[0] & 4) != 0,
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn try_fact(
    root: u64,
    input_rel: u64,
    base: u64,
    output_rel: u64,
    fact: u64,
    nd: usize,
    goal: &StarGoal,
) -> Result<(), SiftError> {
    if s1_ast_q(40, root, fact, 0, 0, 29)?[0] == 0 {
        return Ok(());
    }
    let budget = star_budget_for(nd as c_int)?;
    let mut dims = [StarDim::default(); SIFT_STAR_MAX_DIMS];
    let mut dim_rtis = [0u32; SIFT_STAR_MAX_DIMS];
    let fact_rti = s1_ast_q(40, fact, 0, 0, 0, 8)?[1] as u32;
    let mut r = -1i64;
    let mut idx = 0usize;
    loop {
        r = s1_bms(3, base, 0, r)? as i64;
        if r < 0 {
            break;
        }
        let rel = s1_ast_6(40, [root, r as u64, 0, 0, 0, 0], 42, 0)?[0];
        if rel == fact {
            continue;
        }
        let rd = s1_ast_q(40, root, rel, 0, 0, 30)?;
        if rd[1] == 0 {
            return Ok(());
        }
        dim_rtis[idx] = s1_ast_q(40, rel, 0, 0, 0, 8)?[1] as u32;
        dims[idx].rel = rel;
        dims[idx].limited = rd[0] != 0;
        idx += 1;
    }
    let jlist = s1_ast_q(40, root, 0, 0, 0, 31)?[0];
    let mut left_mask = 0u32;
    for i in 0..(pg_op(1, jlist, 0, 0)? as i64) {
        let sji = s1_ast_q(40, pg_op(2, jlist, 0, i)?, 0, 0, 0, 32)?;
        if !star_join_step(
            &dim_rtis[..nd],
            (sji[0] & 0xff) == JOIN_LEFT,
            ((sji[0] >> 8) & 1) != 0,
            sji[1] as u32,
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
    if s1_ast_6(
        40,
        [
            root,
            base,
            (&mut cctx as *mut ClauseKeyCtx<'_>) as usize as u64,
            0,
            0,
            0,
        ],
        33,
        0,
    )?[0]
        == 0
    {
        return Ok(());
    }
    let sh = s1_ast_6(40, [fact, nd as u64, 0, 0, 0, 0], 34, 0)?[0];
    let gdims = s1_ast_6(40, [0; 6], 35, 0)?[0];
    let mut d_rels = [0u64; SIFT_STAR_MAX_DIMS];
    let mut d_modes = [0u32; SIFT_STAR_MAX_DIMS];
    for d in 0..nd {
        d_rels[d] = dims[d].rel;
        d_modes[d] = if dims[d].left {
            SAGG_J_LEFT_EQUI
        } else {
            SAGG_J_INNER_EQUI
        };
        let _ = s1_ast_6(
            40,
            [
                sh,
                d as u64,
                dims[d].rel,
                u64::from(d_modes[d]),
                u64::from(dims[d].nkeys),
                0,
            ],
            34,
            1,
        )?;
        let _ = s1_ast_6(
            40,
            [
                gdims,
                d as u64,
                dims[d].rel,
                u64::from(d_modes[d]),
                u64::from(dims[d].nkeys),
                0,
            ],
            35,
            1,
        )?;
        for k in 0..(dims[d].nkeys as usize) {
            let op_coll = u64::from(dims[d].kopno[k]) | (u64::from(dims[d].kcoll[k]) << 32);
            let _ = s1_ast_6(
                40,
                [
                    sh,
                    d as u64,
                    k as u64,
                    dims[d].dvar[k],
                    dims[d].fvar[k],
                    op_coll,
                ],
                34,
                2,
            )?;
            let _ = s1_ast_6(
                40,
                [gdims, d as u64, k as u64, dims[d].dvar[k], 0, 0],
                35,
                2,
            )?;
        }
    }
    let er = s1_ast_6(40, [root, output_rel, goal.cut, fact, sh, 0], 34, 3)?;
    let empty_reads = er[0] as u32;
    let cut_equi_only = er[1] != 0;
    let none_rels = er[2];
    let mut none_bits = [0u64; 4];
    let mut overflow = false;
    let mut rti = -1i64;
    loop {
        rti = s1_bms(3, none_rels, 0, rti)? as i64;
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
    let _ = s1_bms(2, none_rels, 0, 0)?;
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
        let gr = s1_ast_6(
            40,
            [root, output_rel, dims[d].rel, gdims, nd as u64, 0],
            35,
            3,
        )?;
        if gr[0] == 0 {
            return Ok(());
        }
        dims[d].guard_dims = gr[1] as u32;
        dims[d].guard_any_row = gr[2] as u32;
        let db = s1_ast_6(
            40,
            [
                root,
                dims[d].rel,
                dims[d].dvar[0],
                dims[d].fvar[0],
                budget,
                u64::from(d_modes[d]) | (u64::from(dims[d].nkeys) << 32),
            ],
            36,
            0,
        )?;
        let dense_bytes = f64::from_bits(db[0]);
        dims[d].span = f64::from_bits(db[1]);
        dims[d].sparse = db[2] != 0;
        if !star_dim_fits(dense_bytes, dims[d].limited, budget) {
            if dims[d].limited {
                let _ = s1_ast_q(40, dims[d].rel, 0, 0, 0, 37)?;
            }
            return Ok(());
        }
        dims[d].path = s1_ast_6(
            40,
            [
                root,
                fact,
                dims[d].rel,
                dims[d].fatt.as_ptr() as usize as u64,
                dims[d].dvar.as_ptr() as usize as u64,
                u64::from(d_modes[d]) | (u64::from(dims[d].nkeys) << 32),
            ],
            38,
            0,
        )?[0];
        atts[d] = if dims[d].left || dims[d].nkeys != 1 {
            0
        } else {
            dims[d].fatt[0]
        };
    }
    let input_rows = f64::from_bits(s1_ast_q(40, input_rel, 0, 0, 0, 8)?[0]);
    let mut io39 = S1Io {
        a: [
            root,
            fact,
            output_rel,
            atts.as_ptr() as usize as u64,
            d_rels.as_ptr() as usize as u64,
            goal.charge,
        ],
        i: [39, nd as i64, 0, 0],
        f: [input_rows, 0.0, 0.0, 0.0],
        out: [0; 4],
    };
    let lift_rows = f64::from_bits(crate::plan::s1::host::s1_ast(40, &mut io39)?);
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
    let _ = s1_ast_6(
        40,
        [
            root,
            fact,
            output_rel,
            (&mut stmt as *mut StarStmt<'_>) as usize as u64,
            0,
            0,
        ],
        40,
        0,
    )?;
    Ok(())
}

fn try_facts(root: u64, input_rel: u64, output_rel: u64, goal: &StarGoal) -> Result<(), SiftError> {
    let info = s1_ast_q(40, root, input_rel, 0, 0, 41)?;
    let base = info[0];
    let nrels = s1_bms(8, base, 0, 0)? as usize;
    if nrels < 2 || nrels > 1 + SIFT_STAR_MAX_DIMS || info[3] != 0 {
        return Ok(());
    }
    let (ph_list, ji_list) = (info[1], info[2]);
    for pi in 0..(pg_op(1, ph_list, 0, 0)? as i64) {
        let phi = s1_ast_q(40, pg_op(2, ph_list, 0, pi)?, 0, 0, 0, 49)?;
        if s1_bms(15, phi[0], 0, 0)? == 0 {
            for si in 0..(pg_op(1, ji_list, 0, 0)? as i64) {
                let sji = s1_ast_q(40, pg_op(2, ji_list, 0, si)?, 0, 0, 0, 32)?;
                let jt = sji[0] & 0xff;
                if (jt != JOIN_SEMI && s1_bms(6, phi[1], sji[2], 0)? != 0)
                    || (jt == JOIN_FULL && s1_bms(6, phi[1], sji[3], 0)? != 0)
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
        r = s1_bms(3, base, 0, r)? as i64;
        if r < 0 {
            break;
        }
        let rel = s1_ast_6(40, [root, r as u64, 0, 0, 0, 0], 42, 0)?[0];
        rtis[n] = r as u32;
        tups[n] = f64::from_bits(s1_ast_q(40, rel, 0, 0, 0, 8)?[3]);
        n += 1;
    }
    star_sort_facts(&mut rtis[..n], &mut tups[..n]);
    for &rti in &rtis[..n] {
        let fact = s1_ast_6(40, [root, u64::from(rti), 0, 0, 0, 0], 42, 0)?[0];
        try_fact(root, input_rel, base, output_rel, fact, n - 1, goal)?;
    }
    Ok(())
}

fn dim_project_pexprs(p: u64, d: c_int, dim_rel: u64, child: u64) -> Result<u64, SiftError> {
    let pi = s1_ast_6(40, [p, 0, 0, 0, 0, 0], 10, 0)?;
    let x_ptr = pi[1] as usize as *mut CSiftAggExt;
    if x_ptr.is_null() || d < 0 {
        return Ok(child);
    }
    // SAFETY: `x_ptr` is valid `CSiftAggExt`.
    let x = unsafe { &mut *x_ptr };
    if d >= x.ndims {
        return Ok(child);
    }
    let npay = x.dim[d as usize].npay.max(0) as usize;
    let mut any = false;
    for c in 0..npay {
        if s1_ast_6(40, [p, d as u64, c as u64, 0, 0, 0], 10, 3)?[0] != 0 {
            any = true;
            break;
        }
    }
    if !any {
        return Ok(child);
    }
    let target = s1_ast_6(40, [child, 0, 0, 0, 0, 0], 43, 0)?[0];
    for c in 0..npay {
        let pe = s1_ast_6(40, [p, d as u64, c as u64, 0, 0, 0], 10, 3)?[0];
        if pe != 0 {
            x.dim[d as usize].pres[c] = s1_ast_6(40, [target, pe, 0, 0, 0, 0], 43, 1)?[0] as c_int;
        }
    }
    Ok(s1_ast_6(40, [pi[0], dim_rel, target, child, 0, 0], 43, 2)?[0])
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match entry {
            // 170: sift_agg_star_upper_paths(root, input_rel, output_rel, extra, group_exprs, charge, cut)
            170 => {
                let (root, input_rel, output_rel, extra, group_exprs, charge) =
                    (r.a[0], r.a[1], r.a[2], r.a[3], r.a[4], r.a[5]);
                let cut = r.i[0] as u64;
                let info = s1_ast_q(40, root, input_rel, 0, 0, 41)?;
                let nrels = s1_bms(8, info[0], 0, 0)? as i64;
                let lat = (info[3] & 1) as i64;
                let refuse_n = if nrels > 1 + (SIFT_STAR_MAX_DIMS as i64) + lat {
                    nrels
                } else {
                    0
                };
                if s1_ast_6(40, [root, output_rel, 0, 0, 0, 0], 44, refuse_n)?[0] == 0 {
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
            }
            // 171: sift_agg_star_rows_paths(root, input_rel, output_rel, k, cut)
            171 => {
                let goal = StarGoal {
                    extra: 0,
                    group_exprs: 0,
                    topk: r.i[0] as u32,
                    charge: 0,
                    cut: r.a[3],
                };
                try_facts(r.a[0], r.a[1], r.a[2], &goal)?;
            }
            // 172: sift_agg_dim_project_pexprs(p, d, dim_rel, child)
            172 => r.out[0] = dim_project_pexprs(r.a[0], r.i[0] as c_int, r.a[1], r.a[2])?,
            // 173: sift_agg_star_joined_col(p, e, key, out)
            173 => {
                let (p, e, out_ptr) = (r.a[0], r.a[1], r.a[2] as usize as *mut CSiftAggCol);
                let out = &mut *out_ptr;
                if hoist_dim_expr(p, e, r.i[0] != 0, out)? {
                    r.out[0] = 1;
                    return Ok(());
                }
                let info = s1_ast_6(40, [p, e, u64::from(r.i[0] != 0), 0, 0, 0], 14, 0)?;
                let fl = info[0] as u32;
                let restype = (info[0] >> 32) as u32;
                let (ok, unord, last_ord, jrow, scale) = star_joined_col_plan(
                    (fl & 1) != 0,
                    (fl & 2) != 0,
                    (fl & 4) != 0,
                    (fl & 8) != 0,
                    (fl & 16) != 0,
                    (fl & 32) != 0,
                    (fl & 64) != 0,
                    (fl & 128) != 0,
                    (info[1] & 0xffff_ffff) as i32,
                    (info[1] >> 32) as i32,
                    (fl & 256) != 0,
                    (fl & 512) != 0,
                    (fl & 1024) != 0,
                    (fl & 2048) != 0,
                );
                if !ok {
                    return Ok(());
                }
                let slot_out = s1_ast_6(
                    40,
                    [
                        p,
                        e,
                        u64::from(unord) | (u64::from(jrow) << 1),
                        last_ord as u32 as u64,
                        0,
                        0,
                    ],
                    15,
                    0,
                )?;
                if slot_out[0] == 0 {
                    return Ok(());
                }
                *out = core::mem::zeroed();
                out.typid = restype;
                out.scale = scale;
                out.src = SAGG_SRC_DIM;
                out.dim = SIFT_AGG_JOINED_DIM;
                out.slot = slot_out[1] as c_int;
                out.collid = pg_op(6, e, 0, 2)? as u32;
                r.out[0] = 1;
            }
            // 174: sift_agg_compile_snap(p, snap_out), 175: sift_agg_compile_restore(p, snap), 176: group_key_resno(root, idx)
            174 => crate::plan::star::plan::star_compile_snap(r.a[0], r.a[1])?,
            175 => crate::plan::star::plan::star_compile_restore(r.a[0], r.a[1])?,
            176 => r.out[0] = s1_ast_6(40, [r.a[0], 0, 0, 0, 0, 0], 47, r.i[0])?[0],
            // 177: sift_agg_star_column(p, e, out)
            177 => {
                let (p, e, out_ptr) = (r.a[0], r.a[1], r.a[2] as usize as *mut CSiftAggCol);
                let v = s1_bms(15, e, 0, 0)?;
                if v != 0 && s1_ast_q(40, p, v, r.a[2], 0, 16)?[0] != 0 {
                    r.out[0] = 1;
                    return Ok(());
                }
                let pi = s1_ast_6(40, [p, 0, 0, 0, 0, 0], 10, 0)?;
                let (x_u64, dim_rels) = (pi[1], pi[2]);
                if x_u64 == 0 || v == 0 {
                    return Ok(());
                }
                let vtype = pg_op(10, v, 0, 1)? as u32;
                if (pg_op(25, u64::from(vtype), 0, 5)? as i64) == -2 {
                    return Ok(());
                }
                let x = &mut *(x_u64 as usize as *mut CSiftAggExt);
                let vp = pg_op(10, v, 0, 0)?;
                let vno = (vp & 0xffff) as u32;
                let vatt = ((vp >> 16) & 0xffff) as i16;
                let mut d = -1i32;
                for i in 0..x.ndims {
                    let dr = pg_op(2, dim_rels, 0, i64::from(i))?;
                    let rids = s1_ast_q(40, dr, 0, 0, 0, 8)?[2];
                    if s1_bms(0, rids, 0, i64::from(vno))? != 0 {
                        d = i;
                    }
                }
                if d < 0 {
                    return Ok(());
                }
                let dr = pg_op(2, dim_rels, 0, i64::from(d))?;
                if s1_ast_q(40, dr, v, 0, 0, 17)?[0] == 0 {
                    return Ok(());
                }
                let varno = if s1_ast_q(40, dr, 0, 0, 0, 8)?[1] == 0 {
                    vno
                } else {
                    0
                };
                let native = s1_ast_q(21, u64::from(vtype), 0, 0, 0, 0)?[0] != 0;
                let cls = pg_op(25, u64::from(vtype), 0, 10)? as u32;
                let xd = &mut x.dim[d as usize];
                let (nk, np) = (xd.nkeys.max(0) as usize, xd.npay.max(0) as usize);
                let (act, val, scale) = star_resolve_column(
                    xd.mode as u8,
                    nk,
                    &xd.kcol[..nk],
                    &xd.kvarno[..nk],
                    &xd.fsrc[..nk],
                    &xd.kx[..nk],
                    &xd.kres[..nk],
                    xd.null_safe,
                    &xd.ftype[..nk],
                    &xd.ktype[..nk],
                    &xd.fatt[..nk],
                    np,
                    &xd.pcol[..np],
                    &xd.pvarno[..np],
                    vatt,
                    vtype,
                    varno,
                    cls,
                    native,
                );
                if act == 0 {
                    return Ok(());
                }
                let out = &mut *out_ptr;
                *out = core::mem::zeroed();
                if act == 1 {
                    out.attno = val;
                    out.typid = vtype;
                    out.src = SAGG_SRC_ATTR;
                    r.out[0] = 1;
                    return Ok(());
                }
                if act == 3 {
                    let _ = s1_ast_6(40, [p, d as u64, val as u64, 0, 0, 0], 10, 4)?;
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
            // 178: internal callbacks from C leaf (`clause_key`, `star_compile_fn`, `star_add_fn`, `hoist_param_ok`)
            178 => match r.i[0] {
                1 => {
                    // `clause_key(ri, &cctx)`
                    let cctx = &mut *(r.a[1] as usize as *mut ClauseKeyCtx<'_>);
                    let ci = s1_ast_q(40, r.a[0], 0, 0, 0, 48)?;
                    let fl = ci[0] as u32;
                    let (a, b, opno_coll) = (ci[1], ci[2], ci[3]);
                    let avno = if a != 0 {
                        (pg_op(10, a, 0, 0)? & 0xffff) as u32
                    } else {
                        0
                    };
                    let bvno = if b != 0 {
                        (pg_op(10, b, 0, 0)? & 0xffff) as u32
                    } else {
                        0
                    };
                    let (act, dim, sw) = star_classify_clause_key(
                        cctx.fact,
                        cctx.dim_rtis,
                        cctx.left_mask,
                        (fl & 1) != 0,
                        (fl & 2) != 0,
                        (fl & 4) != 0,
                        a != 0,
                        avno,
                        b != 0,
                        bvno,
                        (fl & 32) != 0,
                        (fl & 64) != 0,
                    );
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
                    // `star_compile_fn(p, &stmt)`
                    let s = &*(r.a[1] as usize as *const StarStmt<'_>);
                    r.out[0] = u64::from(star_compile(r.a[0], s)?);
                }
                3 => {
                    // `star_add_fn(p, &stmt)`
                    let s = &*(r.a[1] as usize as *const StarStmt<'_>);
                    star_add(r.a[0], s)?;
                }
                5 => {
                    let hc = &mut *(r.a[1] as usize as *mut HoistCtx);
                    r.out[0] = hoist_step(r.a[0], hc)?;
                }
                6 => {
                    r.out[0] = dim_nulling_step(r.a[0], r.a[1])?;
                }
                _ => {
                    let _ = core::ptr::null::<c_void>();
                }
            },
            _ => {
                return Err(SiftError::InvalidParam {
                    msg: format!("s1_star_plan: unknown entry {entry}"),
                });
            }
        }
        Ok(())
    }
}
