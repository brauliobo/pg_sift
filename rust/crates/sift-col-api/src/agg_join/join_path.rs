//! Pure-Rust logic for `src/agg/join/path.c`:
//! Sift Hash Join classification, key-family checking, resolvability,
//! gather-materialize inner rewrite, cost modeling, and parallel path planning.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::GJ_ANTI;
use crate::agg_join::host::GJ_INNER;
use crate::agg_join::host::GJ_LEFT;
use crate::agg_join::host::GJ_SEMI;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::NTAG_VAR;
use crate::agg_join::host::PG_JOIN_ANTI;
use crate::agg_join::host::PG_JOIN_FULL;
use crate::agg_join::host::PG_JOIN_INNER;
use crate::agg_join::host::PG_JOIN_LEFT;
use crate::agg_join::host::PG_JOIN_RIGHT;
use crate::agg_join::host::PG_JOIN_SEMI;
use crate::agg_join::host::PIPE_MAX_COLS;
use crate::agg_join::host::PTAG_CUSTOM;
use crate::agg_join::host::PTAG_GATHER;
use crate::agg_join::host::PTAG_GATHER_MERGE;
use crate::agg_join::host::PTAG_NEST;
use crate::agg_join::host::PTAG_PROJ;
use crate::agg_join::host::PTAG_SUBQUERY;
use crate::agg_join::host::SSJ_ANTI;
use crate::agg_join::host::SSJ_FULL;
use crate::agg_join::host::SSJ_INNER;
use crate::agg_join::host::SSJ_LEFT;
use crate::agg_join::host::SSJ_OTHER;
use crate::agg_join::host::SSJ_RIGHT;
use crate::agg_join::host::SSJ_SEMI;
use crate::agg_join::rels::join_expr_in_targets;
use crate::agg_join::rels::target_has;
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::VARCHAROID;

// Module-local ext ops for path.c
pub(crate) const JP_EXT_KEY_PAIR_CHECK: u32 = 260;
pub(crate) const JP_EXT_RINFO_JOIN_RELIDS: u32 = 261;
pub(crate) const JP_EXT_CHECK_SUBLINK: u32 = 262;
pub(crate) const JP_EXT_PATH_GATHER_CHECK: u32 = 263;
pub(crate) const JP_EXT_MAT_NEST_STEP: u32 = 264;
pub(crate) const JP_EXT_JOIN_PATHS_GATE: u32 = 265;
pub(crate) const JP_EXT_JOIN_SHAPE_CHECK: u32 = 266;
pub(crate) const JP_EXT_MAKE_AND_ADD: u32 = 267;
pub(crate) const JP_EXT_PAR_CANDIDATE: u32 = 268;
pub(crate) const JP_EXT_PATH_TARGET_EXPRS: u32 = 269;

#[inline]
pub const fn shape_type(jt: i32) -> u32 {
    match jt {
        PG_JOIN_INNER => SSJ_INNER,
        PG_JOIN_LEFT => SSJ_LEFT,
        PG_JOIN_RIGHT => SSJ_RIGHT,
        PG_JOIN_SEMI => SSJ_SEMI,
        PG_JOIN_ANTI => SSJ_ANTI,
        PG_JOIN_FULL => SSJ_FULL,
        _ => SSJ_OTHER,
    }
}

#[inline]
pub const fn key_family(t: u32) -> u32 {
    match t {
        INT2OID | INT4OID => INT8OID,
        FLOAT4OID => FLOAT8OID,
        VARCHAROID => TEXTOID,
        _ => t,
    }
}

#[inline]
pub const fn is_outer_join(jt: i32) -> bool {
    matches!(
        jt,
        PG_JOIN_LEFT | PG_JOIN_FULL | PG_JOIN_RIGHT | PG_JOIN_ANTI
    )
}

#[derive(Clone, Copy, Debug)]
pub struct JoinPathCostIn {
    pub build_bytes: f64,
    pub hash_mem_bytes: u64,
    pub nparts: f64,
    pub probe_bytes: f64,
    pub blcksz: f64,
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub disable_cost: f64,
    pub nequi: i32,
    pub vec_child: bool,
    pub dis_hj: bool,
    pub op_startup: f64,
    pub op_total: f64,
    pub op_rows: f64,
    pub ip_total: f64,
    pub ip_rows: f64,
    pub out_rows: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct JoinPathCostOut {
    pub startup: f64,
    pub total: f64,
}

pub fn compute_join_path_costs(c: &JoinPathCostIn) -> JoinPathCostOut {
    let half_mem = (c.hash_mem_bytes / 2) as f64;
    let spilled = if c.build_bytes > half_mem {
        1.0 - 1.0 / c.nparts
    } else {
        0.0
    };
    let spill_build = c.seq_page_cost * spilled * (c.build_bytes / c.blcksz);
    let spill_probe = c.seq_page_cost * spilled * (c.probe_bytes / c.blcksz);
    let cpu_f = if c.vec_child || spilled > 0.0 {
        0.65
    } else {
        2.5
    };
    let dis = if c.dis_hj { c.disable_cost } else { 0.0 };
    let key_cost = c.cpu_tuple_cost * cpu_f + c.cpu_operator_cost * (c.nequi as f64);
    let startup = dis + c.op_startup + c.ip_total + key_cost * c.ip_rows + spill_build;
    let total = startup
        + (c.op_total - c.op_startup)
        + key_cost * c.op_rows
        + c.cpu_tuple_cost * cpu_f * c.out_rows
        + spill_build
        + 2.0 * spill_probe;
    JoinPathCostOut { startup, total }
}

fn gathers_sift_groups<H: JoinHost>(h: &H, mut p: u64) -> Result<bool, H::Error> {
    if p == 0 {
        return Ok(false);
    }
    if h.path_info(p)?.tag == PTAG_SUBQUERY {
        p = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0];
    }
    while p != 0 && h.path_info(p)?.tag == PTAG_PROJ {
        p = h.path_whole_input(p)?;
    }
    if p == 0 {
        return Ok(false);
    }
    let tag = h.path_info(p)?.tag;
    let worker = if tag == PTAG_GATHER || tag == PTAG_GATHER_MERGE {
        h.path_whole_input(p)?
    } else {
        0
    };
    if worker == 0 || h.path_info(worker)?.tag != PTAG_CUSTOM {
        return Ok(false);
    }
    Ok(h.ext(JP_EXT_PATH_GATHER_CHECK, worker, 0, 0, &[], &[], &mut [])?[0] != 0)
}

pub(crate) fn direct_vec_child<H: JoinHost>(h: &H, mut p: u64) -> Result<bool, H::Error> {
    while p != 0 && h.path_info(p)?.tag == PTAG_PROJ {
        p = h.path_whole_input(p)?;
    }
    if p != 0 && h.path_info(p)?.tag == PTAG_GATHER {
        p = h.path_whole_input(p)?;
    }
    if p == 0 || h.path_info(p)?.tag != PTAG_CUSTOM {
        return Ok(false);
    }
    Ok(h.ext(JP_EXT_PATH_GATHER_CHECK, p, 1, 0, &[], &[], &mut [])?[0] != 0)
}

pub(crate) fn materialize_inner<H: JoinHost>(
    h: &H,
    root: u64,
    joinrel: u64,
    outerrel: u64,
    innerrel: u64,
    jointype: i32,
    extra: u64,
) -> Result<(), H::Error> {
    let gate = h.ext(
        JP_EXT_MAT_NEST_STEP,
        joinrel,
        innerrel,
        0,
        &[extra],
        &[],
        &mut [],
    )?;
    if gate[0] == 0 {
        return Ok(());
    }
    let inner_pl = gate[1];
    let join_pl = gate[2];
    let inner_unique = gate[3] != 0;

    let mut has_gather = false;
    for ip in h.list_ptrs(inner_pl)? {
        if !h.path_info(ip)?.has_param_info && gathers_sift_groups(h, ip)? {
            has_gather = true;
            break;
        }
    }
    if !has_gather {
        return Ok(());
    }
    let mut to_mat: Vec<u64> = Vec::new();
    for path in h.list_ptrs(join_pl)? {
        let pi = h.path_info(path)?;
        if pi.tag != PTAG_NEST {
            continue;
        }
        let ch = h.pg(AggJoinOp::PathChildren as u32, path, 0, 0)?;
        let op = ch[0];
        let ip = ch[1];
        let ji = h.pg(
            crate::agg_join::host::AggJoinOp::PathJoinInfo as u32,
            path,
            0,
            0,
        )?;
        let jt = (ji[0] & 0xffff_ffff) as i32;
        let iu = (ji[0] >> 32) != 0;
        let opi = h.path_info(op)?;
        let ipi = h.path_info(ip)?;
        if jt != jointype
            || iu != inner_unique
            || opi.parent != outerrel
            || ipi.parent != innerrel
            || ipi.has_param_info
            || !gathers_sift_groups(h, ip)?
        {
            continue;
        }
        to_mat.push(path);
    }
    if !to_mat.is_empty() {
        let _ = h.ext(
            JP_EXT_MAT_NEST_STEP,
            root,
            joinrel,
            100 + jointype,
            &[&[innerrel, extra][..], &to_mat].concat(),
            &[],
            &mut [],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn resolvable<H: JoinHost>(
    h: &H,
    joinrel: u64,
    op: u64,
    ip: u64,
    jtype: u32,
    okeys: &[u64],
    ikeys: &[u64],
    resid: &[u64],
    post: &[u64],
) -> Result<bool, H::Error> {
    let allow_inner = jtype != GJ_SEMI && jtype != GJ_ANTI;
    let ot = h.ext(JP_EXT_PATH_TARGET_EXPRS, op, 0, 0, &[], &[], &mut [])?[0];
    let it = h.ext(JP_EXT_PATH_TARGET_EXPRS, ip, 0, 0, &[], &[], &mut [])?[0];
    let jt = h.ext(JP_EXT_PATH_TARGET_EXPRS, joinrel, 1, 0, &[], &[], &mut [])?[0];
    let jexprs = h.list_ptrs(jt)?;
    if h.list_len(ot)? > PIPE_MAX_COLS
        || h.list_len(it)? > PIPE_MAX_COLS
        || jexprs.len() > PIPE_MAX_COLS
    {
        return Ok(false);
    }
    for e in jexprs {
        if h.node_tag(e)? != NTAG_VAR {
            return Ok(false);
        }
        let vi = h.pg(AggJoinOp::VarInfo as u32, e, 0, 0)?;
        let varno = (vi[0] & 0xffff_ffff) as u32;
        let varattno = (vi[0] >> 32) as i32;
        let lvl = (vi[1] >> 32) as u32;
        if lvl != 0 {
            return Ok(false);
        }
        if !target_has(h, ot, varno, varattno)?
            && (!allow_inner || !target_has(h, it, varno, varattno)?)
        {
            return Ok(false);
        }
    }
    for &k in okeys {
        if !join_expr_in_targets(h, k, ot, 0, false)? {
            return Ok(false);
        }
    }
    for &k in ikeys {
        if !join_expr_in_targets(h, k, it, 0, false)? {
            return Ok(false);
        }
    }
    for &q in resid {
        if !join_expr_in_targets(h, q, ot, it, true)? {
            return Ok(false);
        }
    }
    for &q in post {
        if !join_expr_in_targets(h, q, ot, it, allow_inner)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn join_paths<H: JoinHost>(
    h: &H,
    root: u64,
    joinrel: u64,
    outerrel: u64,
    innerrel: u64,
    jointype: i32,
    extra: u64,
) -> Result<(), H::Error> {
    let stype = shape_type(jointype);
    let gate = h.ext(
        JP_EXT_JOIN_PATHS_GATE,
        root,
        joinrel,
        jointype,
        &[outerrel, innerrel, extra, stype as u64],
        &[],
        &mut [],
    )?;
    if gate[0] == 0 {
        return Ok(());
    }
    let op = gate[1];
    let ip = gate[2];
    let restrictlist = gate[3];

    let outer_rels = h.bms_read(
        h.pg(
            crate::agg_join::host::AggJoinOp::RelInfo as u32,
            outerrel,
            0,
            0,
        )?[1],
    )?;
    let inner_rels = h.bms_read(
        h.pg(
            crate::agg_join::host::AggJoinOp::RelInfo as u32,
            innerrel,
            0,
            0,
        )?[1],
    )?;

    let mut okeys = Vec::new();
    let mut ikeys = Vec::new();
    let mut resid = Vec::new();
    let mut post = Vec::new();
    let mut nequi = 0i32;
    let mut nother = 0i32;

    for ri in h.list_ptrs(restrictlist)? {
        let rm = h.ext(
            JP_EXT_RINFO_JOIN_RELIDS,
            ri,
            joinrel,
            jointype,
            &[],
            &[],
            &mut [],
        )?;
        let clause = rm[0];
        let is_pushed_outer = (rm[1] & 1) != 0;
        let hash_op = (rm[1] >> 32) as u32;
        if is_outer_join(jointype) && is_pushed_outer {
            nother += 1;
            post.push(clause);
            continue;
        }
        let l_rels = h.bms_read(rm[2])?;
        let r_rels = h.bms_read(rm[3])?;
        if h.node_tag(clause)? != NTAG_OPEXPR
            || hash_op == 0
            || hash_op >= FIRST_NORMAL_OID
            || l_rels.is_empty()
            || r_rels.is_empty()
        {
            nother += 1;
            resid.push(clause);
            continue;
        }
        let oi = h.pg(AggJoinOp::OpexprInfo as u32, clause, 0, 0)?;
        let opno = oi[0] as u32;
        let nargs = (oi[1] & 0xffff_ffff) as u32;
        let coll = (oi[1] >> 32) as u32;
        if nargs != 2 || opno >= FIRST_NORMAL_OID {
            nother += 1;
            resid.push(clause);
            continue;
        }
        let (l, r) = if l_rels.is_subset(&inner_rels) && r_rels.is_subset(&outer_rels) {
            (oi[3], oi[2])
        } else if l_rels.is_subset(&outer_rels) && r_rels.is_subset(&inner_rels) {
            (oi[2], oi[3])
        } else {
            nother += 1;
            resid.push(clause);
            continue;
        };
        let l_ok = h.pg(AggJoinOp::ContainVolatile as u32, l, 0, 0)?[0] == 0
            && h.ext(JP_EXT_CHECK_SUBLINK, l, 0, 0, &[], &[], &mut [])?[0] == 0;
        let r_ok = h.pg(AggJoinOp::ContainVolatile as u32, r, 0, 0)?[0] == 0
            && h.ext(JP_EXT_CHECK_SUBLINK, r, 0, 0, &[], &[], &mut [])?[0] == 0;
        let lt = h.pg(AggJoinOp::ExprType as u32, l, 0, 0)?[0] as u32;
        let rt = h.pg(AggJoinOp::ExprType as u32, r, 0, 0)?[0] as u32;
        let pair_ok = l_ok
            && r_ok
            && key_family(lt) == key_family(rt)
            && h.ext(
                JP_EXT_KEY_PAIR_CHECK,
                lt as u64,
                rt as u64,
                coll as i32,
                &[],
                &[],
                &mut [],
            )?[0]
                != 0;
        if !pair_ok {
            nother += 1;
            resid.push(clause);
            continue;
        }
        okeys.push(l);
        ikeys.push(r);
        nequi += 1;
    }

    let sc = h.ext(
        JP_EXT_JOIN_SHAPE_CHECK,
        root,
        joinrel,
        stype as i32,
        &[op, ip, restrictlist, nequi as u64, nother as u64],
        &[],
        &mut [],
    )?;
    if sc[0] == 0 {
        return Ok(());
    }
    let jtype = sc[1] as u32;
    let build_bytes_bits = sc[2];
    let can_parallel = sc[3] != 0;

    let okeys_l = h.list_make_ptrs(&okeys)?;
    let ikeys_l = h.list_make_ptrs(&ikeys)?;
    let resid_l = h.list_make_ptrs(&resid)?;
    let post_l = h.list_make_ptrs(&post)?;

    if resolvable(h, joinrel, op, ip, jtype, &okeys, &ikeys, &resid, &post)? {
        let vc = direct_vec_child(h, op)? || direct_vec_child(h, ip)?;
        let _ = h.ext(
            JP_EXT_MAKE_AND_ADD,
            root,
            joinrel,
            (jointype & 0xff) | (if vc { 1 << 8 } else { 0 }),
            &[
                op,
                ip,
                jtype as u64,
                restrictlist,
                okeys_l,
                ikeys_l,
                resid_l,
                post_l,
                build_bytes_bits,
                nequi as u64,
            ],
            &[0],
            &mut [],
        )?;
    }

    if can_parallel && matches!(jtype, GJ_INNER | GJ_LEFT | GJ_SEMI | GJ_ANTI) {
        let pc = h.ext(
            JP_EXT_PAR_CANDIDATE,
            outerrel,
            innerrel,
            0,
            &[op, ip],
            &[],
            &mut [],
        )?;
        let pop = pc[0];
        let pip = pc[1];
        let pworkers = pc[2] as i32;
        if pop != 0
            && pip != 0
            && pworkers > 0
            && resolvable(h, joinrel, pop, pip, jtype, &okeys, &ikeys, &resid, &post)?
        {
            let vc = direct_vec_child(h, pop)? || direct_vec_child(h, pip)?;
            let _ = h.ext(
                JP_EXT_MAKE_AND_ADD,
                root,
                joinrel,
                (jointype & 0xff) | (if vc { 1 << 8 } else { 0 }) | (1 << 9),
                &[
                    pop,
                    pip,
                    jtype as u64,
                    restrictlist,
                    okeys_l,
                    ikeys_l,
                    resid_l,
                    post_l,
                    build_bytes_bits,
                    nequi as u64,
                ],
                &[pworkers],
                &mut [],
            )?;
        }
    }
    Ok(())
}
