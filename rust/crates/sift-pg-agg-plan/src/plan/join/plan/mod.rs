//! Live Rust implementation of general join planning (`agg_plan_join_plan.c`),
//! backed directly by `#![forbid(unsafe_code)]` `sift_cost::{join_plan, star_plan}`
//! and `agg::plan::join::shape`.

#[cfg(feature = "host-pg")]
pub mod lookup;

use crate::plan::host::join as join_host;
use core::ffi::c_void;

use sift_cost::join_plan::{
    EcMemberIr, JoinDimIr, JoinShapeIr, ROLE_ELEM, ROLE_FACT, ROLE_NONE, RelMask,
    classify_other_clause, eval_equivalence_class, join_can_place_key, join_subqual_cost_ok,
    jsonb_array_key_types_ok,
};
use sift_cost::star::cost::STAR_MAX_DIMS;
use sift_host::SiftError;

use crate::hooks::{
    date_ts_pair, join_dim_rel_ok, join_dim_rel_readable, join_ec_equates, join_for_clauses_rs,
    join_key_op, join_key_types_agree, join_make_periods_rs, join_place_bound, join_place_period,
    join_std_ec_ops,
};
use crate::plan::abi::join::{
    CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_KEYS,
};
use crate::plan::consts::{F_JSONB_EQ, OID_BOOL};
use crate::plan::join::pg::C_COLLATION_OID;
use crate::plan::join::pg::CSiftAggKey;
use crate::plan::join::pg::F_JSONB_BUILD_ARRAY_ANY;
use crate::plan::join::pg::FIRST_NORMAL_OID;
use crate::plan::join::pg::TEXT_EQUAL_OP;
use crate::plan::join::pg::bms_intersect;
use crate::plan::join::pg::bms_is_member;
use crate::plan::join::pg::bms_is_subset;
use crate::plan::join::pg::bms_mask_u64x4;
use crate::plan::join::pg::bms_members;
use crate::plan::join::pg::bms_num_members;
use crate::plan::join::pg::bms_singleton;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_concat_unique_ptr;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::list_nth_oid;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_equal;
use crate::plan::join::pg::pg_expr_type;
use crate::plan::join::pg::pg_expr_type_mod_coll;
use crate::plan::join::pg::pg_node_tag;
use crate::plan::join::pg::pg_plain_var;
use crate::plan::join::pg::pg_pull_var_clause;
use crate::plan::join::pg::pg_pull_varnos;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;

pub use crate::plan::consts::SAGG_J_SEMI_EQUI;
pub use crate::plan::consts::SIFT_AGG_REFUSE_JSON_ORDER;

fn bms_relmask(bms: u64) -> Result<RelMask, SiftError> {
    Ok(RelMask {
        w: bms_mask_u64x4(bms)?,
    })
}

pub fn shape_ir_basic(sh: &CSiftAggJoinShape) -> Result<JoinShapeIr, SiftError> {
    let mut test_elem_relids = [0u32; 16];
    let mut n_test_elems = 0u32;
    let ntd = list_len(u64_pm(sh.test_dims))?;
    for i in 0..ntd {
        let td_ptr = list_nth(u64_pm(sh.test_dims), i)?;
        // SAFETY: `td_ptr` is a valid `CSiftAggExistsTestDim*`.
        let td = unsafe { &*pc_u64::<CSiftAggExistsTestDim>(td_ptr) };
        if !td.elem_rel.is_null() && (n_test_elems as usize) < 16 {
            test_elem_relids[n_test_elems as usize] =
                (join_host::structs::relation(u64_pm(td.elem_rel))?[0] >> 32) as u32;
            n_test_elems += 1;
        }
    }
    let mut dims = [JoinDimIr::default(); STAR_MAX_DIMS];
    let nd = (sh.nd.max(0) as usize).min(STAR_MAX_DIMS);
    for i in 0..nd {
        let d = &sh.dim[i];
        dims[i] = JoinDimIr {
            rels: bms_relmask(u64_pm(d.rels))?,
            under: bms_relmask(u64_pm(d.under))?,
            ojrelid: d.ojrelid,
            mode: d.mode as u8,
            nkeys: d.nkeys as u8,
            flags: 0,
        };
    }
    Ok(JoinShapeIr {
        fact_relid: (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32,
        elem_relid: if sh.elem.is_null() {
            0
        } else {
            (join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32) as u32
        },
        test_elem_relids,
        n_test_elems,
        nd: sh.nd as u32,
        nmain: sh.nmain as u32,
        flags: 0,
        dims,
    })
}

pub fn join_role(sh_ptr: u64, v: u64) -> Result<i32, SiftError> {
    // SAFETY: `sh_ptr` is a valid `CSiftAggJoinShape*`.
    let sh = unsafe { &*pc_u64::<CSiftAggJoinShape>(sh_ptr) };
    let varno = pg_var_info(v)?.0;
    let fact_id = (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32;
    if varno == fact_id {
        return Ok(ROLE_FACT);
    }
    if !sh.elem.is_null()
        && varno == (join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32) as u32
    {
        return Ok(ROLE_ELEM);
    }
    let ntd = list_len(u64_pm(sh.test_dims))?;
    for i in 0..ntd {
        let td_ptr = list_nth(u64_pm(sh.test_dims), i)?;
        // SAFETY: `td_ptr` is a valid `CSiftAggExistsTestDim*`.
        let td = unsafe { &*pc_u64::<CSiftAggExistsTestDim>(td_ptr) };
        if !td.elem_rel.is_null()
            && varno == (join_host::structs::relation(u64_pm(td.elem_rel))?[0] >> 32) as u32
        {
            return Ok(ROLE_ELEM);
        }
    }
    for i in 0..sh.nd.max(0) as usize {
        if bms_is_member(u64_pm(sh.dim[i].rels), varno)? {
            return Ok(i as i32);
        }
    }
    Ok(ROLE_NONE)
}

pub fn expr_role_impl(sh: &CSiftAggJoinShape, e: u64, single: bool) -> Result<i32, SiftError> {
    let agg_win = !single
        && (join_host::expression_flags(e, 5)?[0] != 0
            || join_host::expression_flags(e, 6)?[0] != 0);
    if agg_win {
        return Ok(ROLE_NONE);
    }
    let ir = shape_ir_basic(sh)?;
    let mut vm = RelMask::default();
    let mut bad_lvl = false;
    let vars = pg_pull_var_clause(e)?;
    let nv = list_len(vars)?;
    for i in 0..nv {
        let (varno, _, _, lvl, _, _, _) = pg_var_info(list_nth(vars, i)?)?;
        if lvl != 0 || varno >= 256 {
            bad_lvl = true;
        } else {
            vm.w[(varno >> 6) as usize] |= 1u64 << (varno & 63);
        }
    }
    Ok(if single {
        ir.single_role(&vm, bad_lvl)
    } else {
        ir.expr_role(&vm, bad_lvl, agg_win)
    })
}

fn same_probe(a: u64, b: u64) -> Result<bool, SiftError> {
    if pg_node_tag(a)? == 1 && pg_node_tag(b)? == 1 {
        let va = pg_var_info(a)?;
        let vb = pg_var_info(b)?;
        return Ok(va.0 == vb.0 && va.1 == vb.1);
    }
    pg_equal(a, b)
}

pub fn add_key_expr_mode(
    d: &mut CSiftAggJoinDim,
    probe: u64,
    key: u64,
    kexpr: u64,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let nk = d.nkeys.max(0) as usize;
    let (kvarno, kvaratt, kvtype, _, _, _, _) = pg_var_info(key)?;
    for k in 0..nk {
        let key_eq = if kexpr != 0 {
            true
        } else {
            let dk = pg_var_info(u64_p(d.key[k]))?;
            dk.0 == kvarno && dk.1 == kvaratt
        };
        if d.null_safe[k] == null_safe
            && same_probe(u64_p(d.probe[k]), probe)?
            && pg_equal(u64_p(d.kexpr[k]), kexpr)?
            && key_eq
        {
            return Ok(true);
        }
    }
    if nk >= SIFT_STAR_MAX_KEYS
        || opno >= FIRST_NORMAL_OID
        || !join_key_types_agree(pg_expr_type(probe)?, kvtype, inputcollid)?
    {
        return Ok(false);
    }
    d.probe[nk] = pc_u64(probe);
    d.kexpr[nk] = pc_u64(kexpr);
    d.kcoll[nk] = inputcollid;
    d.kopno[nk] = opno;
    d.null_safe[nk] = null_safe;
    d.key[nk] = pc_u64(key);
    d.nkeys += 1;
    Ok(true)
}

fn dim_key_of(sh: &CSiftAggJoinShape, e: u64) -> Result<(i32, u64, u64), SiftError> {
    let d = expr_role_impl(sh, e, false)?;
    let pv = pg_plain_var(e)?;
    if pv != 0 {
        return Ok((join_role(u64_p(sh), pv)?, pv, 0));
    }
    if d < 0 || join_host::ext::plain_var(0, e, 2)?[0] == 0 || expr_role_impl(sh, e, true)? != d {
        return Ok((ROLE_NONE, 0, 0));
    }
    let first_rel = bms_members(u64_pm(sh.dim[d as usize].rels))?
        .first()
        .copied()
        .unwrap_or(0);
    let (ty, tmod, coll) = pg_expr_type_mod_coll(e)?;
    let v = join_host::complex::ast(
        u64::from(first_rel),
        0,
        2,
        &[u64::from(ty), tmod as u32 as u64, u64::from(coll), 0],
    )?[0];
    Ok((d, v, e))
}

pub fn dim_rels_ok(root: u64, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        let rels = u64_pm(sh.dim[i].rels);
        let mems = bms_members(rels)?;
        let rel = if mems.len() == 1 {
            join_host::structs::planner_relation(root, u64::from(mems[0]))?[0]
        } else {
            join_host::base_relation(root, rels, 1, &[])?[0]
        };
        if rel != 0 && join_host::structs::relation_subquery(rel)?[1] != 0 {
            let r0 = join_host::structs::relation(rel)?[0];
            if (r0 & 0xff) != 0
                || join_host::ext::dimension_paths(root, rel, 3, &[r0 >> 32, u64_pm(sh), i as u64])?
                    [0]
                    == 0
                || !join_dim_rel_ok(root, u64_pm(sh.dim[i].rel), sh.nd)?
            {
                return Ok(false);
            }
        } else if rel == 0 || !join_dim_rel_readable(root, rel)? {
            return Ok(false);
        } else {
            sh.dim[i].rel = p_u64(rel);
        }
        let dr0 = join_host::structs::relation(u64_pm(sh.dim[i].rel))?[0];
        let dr_id = (dr0 >> 32) as u32;
        let is_plain_rel = ((dr0 >> 8) & 0xff) == 0 && dr_id != 0;
        let key_relid = if is_plain_rel {
            let rte0 = join_host::complex::tail::range_table(root, u64::from(dr_id), 0, &[0])?;
            let inh = ((rte0[0] >> 8) & 1) != 0;
            let rk = ((rte0[0] >> 16) & 0xff) as u8;
            let inh_parent =
                inh && rk == b'r' && join_host::complex::type_info(rte0[1], 0, 8, &[])?[0] != 0;
            if !inh_parent { dr_id } else { 0 }
        } else {
            0
        };
        sh.dim[i].key_relid = key_relid;
    }
    Ok(true)
}

fn class_equality(ec: u64, probe: u64, key: u64, kexpr: u64) -> Result<u32, SiftError> {
    let ktype = if kexpr != 0 {
        pg_expr_type(kexpr)?
    } else {
        pg_var_info(key)?.2
    };
    let ptype = pg_expr_type(probe)?;
    let opfs = join_host::structs::equivalence(ec)?[2];
    let n = list_len(opfs)?;
    for i in 0..n {
        let opf = list_nth_oid(opfs, i)?;
        if opf < FIRST_NORMAL_OID {
            let eq = join_host::operator_family(
                u64::from(opf),
                u64::from(ptype),
                0,
                &[u64::from(ktype), 3],
            )?[0] as u32;
            if eq != 0 && eq < FIRST_NORMAL_OID {
                return Ok(eq);
            }
        }
    }
    Ok(0)
}

pub fn equivalence_keys(
    root: u64,
    base: u64,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let ir = shape_ir_basic(sh)?;
    let ecs = join_host::structs::planner_relids(root)?[3];
    let nec = list_len(ecs)?;
    for i in 0..nec {
        let ec = list_nth(ecs, i)?;
        let eci = join_host::structs::equivalence(ec)?;
        if (eci[0] & 7) != 0 || !join_ec_equates(ec)? {
            continue;
        }
        let ec_coll = (eci[0] >> 32) as u32;
        let mut mems = Vec::new();
        let mut mexprs = Vec::new();
        let mut mkeys = Vec::new();
        let mut mkexprs = Vec::new();
        let mut best: Option<(usize, i32)> = None;
        let nmem = list_len(eci[1])?;
        for j in 0..nmem {
            let em = list_nth(eci[1], j)?;
            let emi = join_host::structs::member(em)?;
            if emi[1] != 0 {
                continue;
            }
            if mems.len() >= 64 {
                return Ok(false);
            }
            let e = emi[0];
            let pv = pg_plain_var(e)?;
            let vr = bms_intersect(pg_pull_varnos(root, e)?, base)?;
            let mx = if pv != 0 { pv } else { e };
            let role = if bms_num_members(vr)? == 0 {
                ROLE_NONE
            } else {
                expr_role_impl(sh, e, false)?
            };
            let (dkr, mkey, mkex) = dim_key_of(sh, e)?;
            let sr = expr_role_impl(sh, e, true)?;
            let idx = mems.len();
            if role != ROLE_NONE && best.is_none_or(|(_, br)| role < br) {
                best = Some((idx, role));
            }
            mexprs.push(mx);
            mkeys.push(mkey);
            mkexprs.push(mkex);
            mems.push(EcMemberIr {
                var_in_base: bms_relmask(vr)?,
                role,
                dim_key_role: dkr,
                single_role: sr,
                is_plain_var: pv != 0,
                probe_pgexpr_ok: pv != 0 || join_host::ext::plain_var(0, mx, 2)?[0] != 0,
                matches_probe_later: false,
            });
        }
        if let Some((bi, _)) = best {
            for (idx, m) in mems.iter_mut().enumerate() {
                m.matches_probe_later = idx != bi && pg_equal(mexprs[idx], mexprs[bi])?;
            }
        }
        let mut kdims = [0i32; 64];
        let mut kmems = [0i32; 64];
        let (mut act, mut pi, _, mut nk) =
            eval_equivalence_class(&ir, join_std_ec_ops(ec)?, &mems, &mut kdims, &mut kmems);
        if act == 3 {
            let mut types_ok = true;
            for k in 0..nk {
                let pty = pg_expr_type(mexprs[pi as usize])?;
                let kty = pg_var_info(mkeys[kmems[k] as usize])?.2;
                if !join_key_types_agree(pty, kty, ec_coll)? {
                    types_ok = false;
                    break;
                }
            }
            if !types_ok {
                let r = eval_equivalence_class(&ir, false, &mems, &mut kdims, &mut kmems);
                act = r.0;
                pi = r.1;
                nk = r.3;
            }
        }
        if act == 0 {
            return Ok(false);
        }
        if act == 2 {
            sh.resid = p_u64(list_concat_unique_ptr(u64_pm(sh.resid), eci[3])?);
        } else if act == 3 {
            for k in 0..nk {
                let d = kdims[k] as usize;
                let mi = kmems[k] as usize;
                let eq = class_equality(ec, mexprs[pi as usize], mkeys[mi], mkexprs[mi])?;
                if !add_key_expr_mode(
                    &mut sh.dim[d],
                    mexprs[pi as usize],
                    mkeys[mi],
                    mkexprs[mi],
                    eq,
                    ec_coll,
                    false,
                )? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn place_key(
    sh: &mut CSiftAggJoinShape,
    ri: u64,
    arg: u64,
    other: u64,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(ri, 0)?;
    let r1 = join_host::structs::restriction_relids(ri, 0)?;
    let req = bms_relmask(r0[3])?;
    let cl = bms_relmask(r0[2])?;
    let ou = bms_relmask(r1[0])?;
    let stripped = join_host::ext::result_type(0, 0, arg)?[2];
    let col = pg_plain_var(stripped)?;
    let probe = if col != 0 { col } else { stripped };
    let other_s = join_host::ext::result_type(0, 0, other)?[2];
    let (d, key, kexpr) = dim_key_of(sh, other_s)?;
    let prole = expr_role_impl(sh, probe, false)?;
    let p_ok = col != 0 || join_host::ext::plain_var(0, probe, 2)?[0] != 0;
    if !join_can_place_key(&ir, ((r0[1] >> 2) & 1) != 0, &req, &cl, &ou, prole, p_ok, d) {
        return Ok(false);
    }
    add_key_expr_mode(
        &mut sh.dim[d as usize],
        probe,
        key,
        kexpr,
        opno,
        inputcollid,
        null_safe,
    )
}

fn place_jsonb_array_key(sh: &mut CSiftAggJoinShape, ri: u64) -> Result<bool, SiftError> {
    let op = join_host::structs::restriction(ri, 0)?[0];
    if pg_node_tag(op)? != 4 {
        return Ok(false);
    }
    let oe = join_host::structs::operator(op)?;
    if join_host::structs::operator_info(oe[0], 0)?[0] as u32 != F_JSONB_EQ
        || pg_node_tag(oe[2])? != 5
        || pg_node_tag(oe[3])? != 5
    {
        return Ok(false);
    }
    let fa = join_host::structs::function(oe[2])?;
    let fb = join_host::structs::function(oe[3])?;
    let n = fa[1] as usize;
    if (fa[0] as u32) != F_JSONB_BUILD_ARRAY_ANY
        || (fa[0] >> 32) != 0
        || (fb[0] as u32) != F_JSONB_BUILD_ARRAY_ANY
        || (fb[0] >> 32) != 0
        || n == 0
        || n != (fb[1] as usize)
        || n > 32
    {
        return Ok(false);
    }
    let mut at = [0u32; 32];
    let mut bt = [0u32; 32];
    let mut dt = [false; 32];
    let mut ag = [false; 32];
    for i in 0..n {
        at[i] = pg_expr_type(list_nth(fa[2], i)?)?;
        bt[i] = pg_expr_type(list_nth(fb[2], i)?)?;
        dt[i] = date_ts_pair(at[i], bt[i]);
        ag[i] = join_key_types_agree(at[i], bt[i], C_COLLATION_OID)?;
    }
    if !jsonb_array_key_types_ok(&at[..n], &bt[..n], &dt[..n], &ag[..n]) {
        return Ok(false);
    }
    let ca = join_host::complex::build_expr(oe[2], 0, 2, &[])?[0];
    let cb = join_host::complex::build_expr(oe[3], 0, 2, &[])?[0];
    Ok(
        place_key(sh, ri, ca, cb, TEXT_EQUAL_OP, C_COLLATION_OID, false)?
            || place_key(sh, ri, cb, ca, TEXT_EQUAL_OP, C_COLLATION_OID, false)?,
    )
}

fn place_other(root: u64, sh_ptr: u64, ri: u64) -> Result<bool, SiftError> {
    // SAFETY: `sh_ptr` is a valid mutable `CSiftAggJoinShape*`.
    let sh = unsafe { &mut *p_u64::<CSiftAggJoinShape>(sh_ptr) };
    let (op, null_safe) = join_key_op(ri)?;
    if op != 0 {
        let oe = join_host::structs::operator(op)?;
        let opno = oe[0] as u32;
        let coll = (oe[1] >> 32) as u32;
        if (!null_safe && place_jsonb_array_key(sh, ri)?)
            || place_key(sh, ri, oe[2], oe[3], opno, coll, null_safe)?
            || place_key(sh, ri, oe[3], oe[2], opno, coll, null_safe)?
        {
            return Ok(true);
        }
    }
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(ri, 0)?;
    let r1 = join_host::structs::restriction_relids(ri, 0)?;
    let is_pd = ((r0[1] >> 2) & 1) != 0;
    let is_true = pg_node_tag(r0[0])? == 2 && {
        let ci = join_host::structs::constant(r0[0])?;
        (ci[0] >> 32) == 0 && (ci[0] as u32) == OID_BOOL && ci[2] != 0
    };
    let pd_raises = is_pd && join_host::ext::planned_errors(root, r0[0], 0, &[])?[0] != 0;
    let (act, dim) = classify_other_clause(
        &ir,
        is_pd,
        is_true,
        pd_raises,
        &bms_relmask(r0[3])?,
        &bms_relmask(r0[2])?,
        &bms_relmask(r1[0])?,
    );
    match act {
        1 => Ok(true),
        2 => {
            let d = &mut sh.dim[dim as usize];
            d.on = p_u64(list_append(u64_pm(d.on), ri)?);
            Ok(true)
        }
        3 => {
            sh.resid = p_u64(list_append(u64_pm(sh.resid), ri)?);
            Ok(true)
        }
        _ => Ok(false),
    }
}

struct JoinClauseCtx {
    root: u64,
    sh: u64,
    seen: u64,
    exists: u64,
}

fn place_join_clause_cb(ri: u64, arg: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: `arg` is a valid `*mut JoinClauseCtx`.
    let ctx = unsafe { &mut *arg.cast::<JoinClauseCtx>() };
    // SAFETY: `ctx.sh` is a valid `CSiftAggJoinShape*`.
    let sh = unsafe { &*pc_u64::<CSiftAggJoinShape>(ctx.sh) };
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(ri, 0)?;
    ctx.seen = list_append(ctx.seen, ri)?;
    if join_host::ext::exists(ctx.root, ctx.sh, 0, &[ri])?[0] != 0
        || (!sh.elem.is_null() && join_host::ext::exists(ctx.root, ctx.sh, 1, &[ri])?[0] != 0)
    {
        ctx.exists = list_append(ctx.exists, ri)?;
        return Ok(true);
    }
    Ok(((r0[1] >> 4) & 1) != 0
        || ir.within_one_dim(&bms_relmask(r0[3])?)
        || join_place_period(ctx.sh, ri)?
        || join_place_bound(ctx.root, ctx.sh, ri)?
        || place_other(ctx.root, ctx.sh, ri)?)
}

pub fn join_clauses(root: u64, base: u64, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let sh_ptr = u64_pm(sh);
    let mut ctx = JoinClauseCtx {
        root,
        sh: sh_ptr,
        seen: 0,
        exists: 0,
    };
    if !join_for_clauses_rs(
        root,
        base,
        place_join_clause_cb,
        (&raw mut ctx).cast::<c_void>(),
    )? || !join_make_periods_rs(root, sh_ptr, place_other, ctx.seen)?
    {
        return Ok(false);
    }
    let nex = list_len(ctx.exists)?;
    for i in 0..nex {
        let ri = list_nth(ctx.exists, i)?;
        let cl = join_host::structs::restriction(ri, 0)?[0];
        if !(join_host::ext::exists(root, sh_ptr, 2, &[ri])?[0] != 0
            || (!sh.elem.is_null()
                && !sh.semi
                && join_host::ext::exists(root, sh_ptr, 3, &[ri])?[0] != 0)
            || (join_host::ext::exists(cl, 0, 4, &[])?[0] != 0
                && join_host::ext::exists(root, sh_ptr, 5, &[ri])?[0] != 0))
        {
            return Ok(false);
        }
    }
    let fbri = join_host::structs::relation(u64_pm(sh.fact))?[2];
    let nfb = list_len(fbri)?;
    for i in 0..nfb {
        let ri = list_nth(fbri, i)?;
        let mut trial = *sh;
        if sh.elem.is_null()
            && join_host::ext::exists(root, u64_pm(&mut trial), 2, &[ri])?[0] != 0
            && join_host::ext::exists(root, u64_p(&trial), 7, &[])?[0] != 0
        {
            *sh = trial;
            sh.sub_qual = pc_u64(ri);
        } else if !sh.elem.is_null()
            && !sh.semi
            && join_host::ext::exists(root, u64_pm(&mut trial), 3, &[ri])?[0] != 0
        {
            *sh = trial;
        }
    }
    if !sh.sub_qual.is_null() {
        let sq = u64_p(sh.sub_qual);
        let sq_cl = join_host::structs::restriction(sq, 0)?[0];
        let sqc = join_host::complex::tail::cost(root, sq_cl, 0, &[1])?;
        for i in 0..nfb {
            let ri = list_nth(fbri, i)?;
            let r0 = join_host::structs::restriction(ri, 0)?;
            if ri != sq
                && ((r0[1] >> 3) & 1) == 0
                && join_host::ext::node_errors(r0[0], 0, 0)?[0] != 0
            {
                let cc = join_host::complex::tail::cost(root, r0[0], 0, &[1])?;
                if !join_subqual_cost_ok(
                    f64::from_bits(sqc[0]),
                    f64::from_bits(sqc[1]),
                    f64::from_bits(cc[0]),
                    f64::from_bits(cc[1]),
                ) {
                    return Ok(false);
                }
            }
        }
    }
    if !sh.test_dims.is_null() {
        for i in 0..nfb {
            let ri = list_nth(fbri, i)?;
            let r0 = join_host::structs::restriction(ri, 0)?;
            if ((r0[1] >> 3) & 1) == 0
                && join_host::ext::exists(u64_pm(sh.test_dims), ri, 8, &[])?[0] == 0
                && join_host::ext::exists(r0[0], 0, 4, &[])?[0] == 0
                && join_host::ext::planned_errors(root, r0[0], 0, &[])?[0] != 0
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn unique_on_keys(root: u64, d_ptr: u64) -> Result<bool, SiftError> {
    // SAFETY: `d_ptr` is a valid `CSiftAggJoinDim*`.
    let d = unsafe { &*pc_u64::<CSiftAggJoinDim>(d_ptr) };
    let nk = d.nkeys.max(0) as usize;
    let mut keys = [CSiftAggKey::default(); SIFT_STAR_MAX_KEYS];
    let krel_bms = bms_singleton(d.key_relid)?;
    for k in 0..nk {
        let key = if !d.kexpr[k].is_null() {
            u64_p(d.kexpr[k])
        } else {
            u64_p(d.key[k])
        };
        if bms_is_subset(pg_pull_varnos(root, key)?, krel_bms)? {
            keys[k] = CSiftAggKey {
                expr: pc_u64(key),
                opno: d.kopno[k],
                collid: d.kcoll[k],
                null_safe: d.null_safe[k],
            };
        }
    }
    let brel = join_host::base_relation(root, u64::from(d.key_relid), 0, &[])?[0];
    Ok(join_host::ext::relation_checks(brel, nk as u64, 6, &[u64_p(keys.as_ptr())])?[0] != 0)
}
