use crate::ile::unique_key::UniqueIndexKey;
use crate::pg::{planner_node, planner_operator};
use crate::plan::host::client;
use sift_abi::{PgList, PgNode};
#[cfg(feature = "host-pg")]
pub mod lookup;
mod period;
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_KEYS};
pub use crate::plan::consts::SAGG_J_SEMI_EQUI;
use crate::plan::consts::{F_JSONB_EQ, OID_BOOL};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    C_COLLATION_OID, F_JSONB_BUILD_ARRAY_ANY, FIRST_NORMAL_OID, TEXT_EQUAL_OP, bms_intersect, bms_is_subset,
    bms_members, bms_singleton, list_append, p_u64, pg_expr_type_mod_coll, pg_var_info, u64_p,
};
use crate::plan::join::search::exports::{
    Dimension, date_ts_pair, join_dim_rel_ok, join_ec_equates, join_key_op, join_key_types_agree, join_std_ec_ops,
};
use core::ptr;
use sift_cost::join_plan::{
    EcMemberIr, JoinDimIr, JoinShapeIr, ROLE_ELEM, ROLE_FACT, ROLE_NONE, RelMask, classify_other_clause,
    eval_equivalence_class, join_can_place_key, join_subqual_cost_ok, jsonb_array_key_types_ok,
};
use sift_cost::star::cost::STAR_MAX_DIMS;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg as sys;
fn bms_relmask(bms: PgSet<'_>) -> RelMask {
    let mut w = [0u64; 4];
    for r in bms.iter() {
        if r < 256 {
            w[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
    }
    RelMask { w }
}
pub fn shape_ir_basic(sh: &CSiftAggJoinShape) -> Result<JoinShapeIr, SiftError> {
    let mut test_elem_relids = [0u32; 16];
    let mut n_test_elems = 0u32;
    let mut dims = [JoinDimIr::default(); STAR_MAX_DIMS];
    let nd = (sh.nd.max(0) as usize).min(STAR_MAX_DIMS);
    unsafe {
        for td_ptr in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsTestDim>(sh.test_dims.cast()) {
            let td = &*td_ptr;
            if !td.elem_rel.is_null() && (n_test_elems as usize) < 16 {
                test_elem_relids[n_test_elems as usize] =
                    (join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(td.elem_rel.cast()))?[0]
                        >> 32) as u32;
                n_test_elems += 1;
            }
        }
        for i in 0..nd {
            let d = &sh.dim[i];
            dims[i] = JoinDimIr {
                rels: bms_relmask(PgSet::from_raw(d.rels.cast())),
                under: bms_relmask(PgSet::from_raw(d.under.cast())),
                ojrelid: d.ojrelid,
                mode: d.mode as u8,
                nkeys: d.nkeys as u8,
                flags: 0,
            };
        }
    }
    Ok(JoinShapeIr {
        fact_relid: (join_host::structs::relation(planner_node(&sh.fact.cast()))?[0] >> 32) as u32,
        elem_relid: if sh.elem.is_null() {
            0
        } else {
            (join_host::structs::relation(planner_node(&sh.elem.cast()))?[0] >> 32) as u32
        },
        test_elem_relids,
        n_test_elems,
        nd: sh.nd as u32,
        nmain: sh.nmain as u32,
        flags: 0,
        dims,
    })
}
pub fn join_role(sh: &CSiftAggJoinShape, varno: u32) -> Result<i32, SiftError> {
    let fact_id = (join_host::structs::relation(planner_node(&sh.fact.cast()))?[0] >> 32) as u32;
    if varno == fact_id {
        return Ok(ROLE_FACT);
    }
    if !sh.elem.is_null() && varno == (join_host::structs::relation(planner_node(&sh.elem.cast()))?[0] >> 32) as u32 {
        return Ok(ROLE_ELEM);
    }
    unsafe {
        for td_ptr in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsTestDim>(sh.test_dims.cast()) {
            let elem_rel = (*td_ptr).elem_rel;
            if !elem_rel.is_null()
                && varno
                    == (join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(elem_rel.cast()))?[0]
                        >> 32) as u32
            {
                return Ok(ROLE_ELEM);
            }
        }
    }
    for i in 0..sh.nd.max(0) as usize {
        if client::bitmap(sh.dim[i].rels).member(varno as i32) {
            return Ok(i as i32);
        }
    }
    Ok(ROLE_NONE)
}
pub fn expr_role_impl(
    sh: &CSiftAggJoinShape,
    expr: Option<PgRef<'_, sys::Node>>,
    single: bool,
) -> Result<i32, SiftError> {
    let e = expr.as_ptr().cast();
    let agg_win = !single && (join_host::agg(e)? != 0 || join_host::window(e)? != 0);
    if agg_win {
        return Ok(ROLE_NONE);
    }
    let ir = shape_ir_basic(sh)?;
    let (mut vm, mut bad_lvl) = (RelMask::default(), false);
    let vars = crate::pg::node_ptr(join_host::variables(e, core::ptr::null_mut(), 1)?[0]);
    for v in client::list_ptrs(vars.cast()) {
        let (varno, _, _, lvl, _, _, _) = pg_var_info(crate::pg::planner_node(&v))?;
        if lvl != 0 || varno >= 256 {
            bad_lvl = true;
        } else {
            vm.w[(varno >> 6) as usize] |= 1u64 << (varno & 63);
        }
    }
    Ok(if single { ir.single_role(&vm, bad_lvl) } else { ir.expr_role(&vm, bad_lvl, agg_win) })
}
fn same_probe(a_r: PgRef<'_, sys::Node>, b_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let (a, b): (*mut PgNode, *mut PgNode) = (a_r.as_ptr().cast(), b_r.as_ptr().cast());
    if (join_host::jpg_node_tag(a)? as u32) == 1 && (join_host::jpg_node_tag(b)? as u32) == 1 {
        let va = pg_var_info(crate::pg::planner_node(&a))?;
        let vb = pg_var_info(crate::pg::planner_node(&b))?;
        return Ok(va.0 == vb.0 && va.1 == vb.1);
    }
    Ok(join_host::equal(a, b)? != 0)
}
pub fn add_key_expr_mode(
    d: &mut CSiftAggJoinDim,
    probe: Option<PgRef<'_, sys::Node>>,
    key: Option<PgRef<'_, sys::Var>>,
    kexpr: Option<PgRef<'_, sys::Node>>,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let nk = d.nkeys.max(0) as usize;
    let (kvarno, kvaratt, kvtype, _, _, _, _) = pg_var_info(key)?;
    for k in 0..nk {
        let key_eq = if kexpr.is_some() {
            true
        } else {
            let dk = pg_var_info(crate::pg::planner_node(&d.key[k].cast_mut().cast()))?;
            dk.0 == kvarno && dk.1 == kvaratt
        };
        let sp = match (unsafe { PgRef::from_raw(d.probe[k].cast()) }, probe) {
            (Some(a), Some(b)) => same_probe(a, b)?,
            _ => false,
        };
        if d.null_safe[k] == null_safe
            && sp
            && (join_host::equal(d.kexpr[k].cast_mut().cast(), kexpr.as_ptr().cast())? != 0)
            && key_eq
        {
            return Ok(true);
        }
    }
    if nk >= SIFT_STAR_MAX_KEYS
        || opno >= FIRST_NORMAL_OID
        || !join_key_types_agree(pg_expr_type_mod_coll(probe)?.0, kvtype, inputcollid)?
    {
        return Ok(false);
    }
    d.probe[nk] = probe.as_ptr().cast();
    d.kexpr[nk] = kexpr.as_ptr().cast();
    d.kcoll[nk] = inputcollid;
    d.kopno[nk] = opno;
    d.null_safe[nk] = null_safe;
    d.key[nk] = key.as_ptr().cast();
    d.nkeys += 1;
    Ok(true)
}
fn dim_key_of<'pg>(
    sh: &CSiftAggJoinShape,
    e_r: PgRef<'pg, sys::Node>,
) -> Result<(i32, Option<PgRef<'pg, sys::Var>>, Option<PgRef<'pg, sys::Node>>), SiftError> {
    let e = e_r.as_ptr().cast();
    if let Some(var) = crate::plan::bridge::ast_helpers::plain_var(e_r) {
        return Ok((join_role(sh, var.varno() as u32)?, Some(var), None));
    }
    let d = expr_role_impl(sh, Some(e_r), false)?;
    if d < 0
        || !crate::plan::expr::compile::pgexpr_plan_ok(ptr::null_mut(), e)?
        || expr_role_impl(sh, Some(e_r), true)? != d
    {
        return Ok((ROLE_NONE, None, None));
    }
    let first_rel = bms_members(client::bitmap((sh.dim[d as usize].rels).cast())).first().copied().unwrap_or(0);
    let (ty, tmod, coll) = pg_expr_type_mod_coll(crate::pg::planner_node(&e))?;
    let v = crate::pg::node_ptr(
        join_host::complex::make_var(u64::from(first_rel), 0, u64::from(ty), tmod as u32 as u64, u64::from(coll))?[0],
    );
    Ok((d, unsafe { PgRef::from_raw(v.cast()) }, Some(e_r)))
}
pub fn dim_rels_ok(planner: PgRef<'_, sys::PlannerInfo>, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    for i in 0..sh.nd.max(0) as usize {
        let rels = sh.dim[i].rels;
        let mems = bms_members(client::bitmap(rels.cast()));
        let rel = if mems.len() == 1 {
            planner.rel(mems[0])
        } else {
            let joined = join_host::join_rel(planner.as_ptr().cast(), rels.cast())?;
            // SAFETY: join_rel returns a relation owned by this planner.
            unsafe { PgRef::from_raw(joined.cast()) }
        };
        let Some(mut rel) = rel else { return Ok(false) };
        if !rel.lateral_relids().is_empty() {
            if rel.reloptkind() != sys::RelOptKind::RELOPT_BASEREL
                || !crate::ile::lat_plan::lateral_join_dim_impl(
                    planner,
                    planner,
                    None,
                    rel,
                    rel.relid(),
                    sh,
                    i as i32,
                    false,
                    None,
                    0,
                    sh.nd,
                )?
            {
                return Ok(false);
            }
            // SAFETY: lateral_join_dim_impl has set the new dimension relation.
            rel = unsafe { sift_pg_base::pg::planner::live(sh.dim[i].rel)? };
            if !join_dim_rel_ok(planner, rel, sh.nd)? {
                return Ok(false);
            }
        } else if !Dimension::inspect(planner, rel)?.readable {
            return Ok(false);
        } else {
            sh.dim[i].rel = rel.as_ptr().cast();
        }
        let dr_id = rel.relid();
        let is_plain_rel = rel.rtekind() == sys::RTEKind::RTE_RELATION && dr_id != 0;
        let key_relid = if is_plain_rel {
            let entry = planner.rte(dr_id);
            let inh = entry.is_some_and(|r| r.inh());
            let rk = entry.map_or(0, |r| r.relkind() as u8);
            let inh_parent = inh
                && rk == b'r'
                && join_host::complex::transaction_info(entry.map_or(0, |r| u64::from(r.relid())))?.0 != 0;
            if !inh_parent { dr_id } else { 0 }
        } else {
            0
        };
        sh.dim[i].key_relid = key_relid;
    }
    Ok(true)
}
fn class_equality(
    ec: PgRef<'_, sys::EquivalenceClass>,
    probe: PgRef<'_, sys::Node>,
    key: PgRef<'_, sys::Node>,
    kexpr: Option<PgRef<'_, sys::Node>>,
) -> Result<u32, SiftError> {
    let ktype = match kexpr {
        Some(ke) => crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&ke.as_ptr().cast()))?.0,
        None => pg_var_info(crate::pg::planner_node(&key.as_ptr().cast()))?.2,
    };
    let ptype = crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&probe.as_ptr().cast()))?.0;
    for opf in ec.ec_opfamilies().iter() {
        if opf < FIRST_NORMAL_OID {
            let eq =
                crate::plan::host::pg::family_member(u64::from(opf), u64::from(ptype), u64::from(ktype), 3)? as u32;
            if eq != 0 && eq < FIRST_NORMAL_OID {
                return Ok(eq);
            }
        }
    }
    Ok(0)
}
pub fn equivalence_keys(
    root_r: PgRef<'_, sys::Node>,
    base: PgSet<'_>,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let ir = shape_ir_basic(sh)?;
    let ecs = join_host::structs::planner_relids_ptrs(planner_node(&root))[3];
    unsafe {
        for ec in PgListRef::<sys::EquivalenceClass>::from_raw(ecs.cast()).iter().flatten() {
            let eci = join_host::structs::equivalence(sift_pg_base::pg::borrow::PgRef::from_raw(ec.as_ptr().cast()))?;
            if (eci[0] & 7) != 0 || !join_ec_equates(ec) {
                continue;
            }
            let ec_coll = (eci[0] >> 32) as u32;
            let (mut mems, mut mexprs, mut mkeys) = (Vec::new(), Vec::new(), Vec::new());
            let mut mkexprs = Vec::new();
            let mut best: Option<(usize, i32)> = None;
            for em in ec.ec_members().iter().flatten() {
                let emi = join_host::structs::member(sift_pg_base::pg::borrow::PgRef::from_raw(em.as_ptr().cast()))?;
                if emi[1] != 0 {
                    continue;
                }
                if mems.len() >= 64 {
                    return Ok(false);
                }
                let e = crate::pg::node_ptr(emi[0]);
                let Some(e_r) = PgRef::from_raw(e.cast()) else {
                    continue;
                };
                let pv = crate::plan::bridge::ast_helpers::plain_var(e_r);
                let vr =
                    crate::pg::node_ptr(bms_intersect(join_host::variables(root, e, 0)?[0], base.as_ptr().cast())?);
                let mx = pv.map(PgRef::node).unwrap_or(e_r);
                let role = if (client::bitmap(vr.cast()).count() as usize) == 0 {
                    ROLE_NONE
                } else {
                    expr_role_impl(sh, Some(e_r), false)?
                };
                let (dkr, mkey, mkex) = dim_key_of(sh, e_r)?;
                let sr = expr_role_impl(sh, Some(e_r), true)?;
                let idx = mems.len();
                if role != ROLE_NONE && best.is_none_or(|(_, br)| role < br) {
                    best = Some((idx, role));
                }
                mexprs.push(Some(mx));
                mkeys.push(mkey);
                mkexprs.push(mkex);
                mems.push(EcMemberIr {
                    var_in_base: bms_relmask(PgSet::from_raw(vr.cast())),
                    role,
                    dim_key_role: dkr,
                    single_role: sr,
                    is_plain_var: pv.is_some(),
                    probe_pgexpr_ok: pv.is_some()
                        || crate::plan::expr::compile::pgexpr_plan_ok(ptr::null_mut(), mx.as_ptr().cast())?,
                    matches_probe_later: false,
                });
            }
            if let Some((bi, _)) = best {
                for (idx, m) in mems.iter_mut().enumerate() {
                    m.matches_probe_later =
                        idx != bi && (join_host::equal(mexprs[idx].as_ptr().cast(), mexprs[bi].as_ptr().cast())? != 0);
                }
            }
            let mut kdims = [0i32; 64];
            let mut kmems = [0i32; 64];
            let (mut act, mut pi, _, mut nk) =
                eval_equivalence_class(&ir, join_std_ec_ops(ec), &mems, &mut kdims, &mut kmems);
            if act == 3 {
                let mut types_ok = true;
                for k in 0..nk {
                    let pty = crate::plan::join::pg::pg_expr_type_mod_coll(mexprs[pi as usize])?.0;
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
                sh.resid = crate::plan::host::pg::concat_unique(sh.resid.cast(), crate::pg::node_ptr(eci[3]))?.cast();
            } else if act == 3 {
                for k in 0..nk {
                    let d = kdims[k] as usize;
                    let mi = kmems[k] as usize;
                    let eq = match (mexprs[pi as usize], mkeys[mi]) {
                        (Some(pr), Some(kr)) => class_equality(ec, pr, kr.node(), mkexprs[mi])?,
                        _ => 0,
                    };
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
    }
    Ok(true)
}
fn place_key(
    sh: &mut CSiftAggJoinShape,
    ri_r: PgRef<'_, sys::RestrictInfo>,
    arg: u64,
    other: u64,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let ri: *mut PgNode = ri_r.as_ptr().cast();
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(planner_node(&ri), 0)?;
    let r1 = join_host::structs::restriction_relids(planner_node(&ri), 0)?;
    let stripped =
        sift_pg_base::pg::borrow::PgRefOpt::as_ptr(crate::plan::tail::rows_out::below_join_strip_mut(unsafe {
            crate::pg::borrow_node(crate::pg::node_ptr(arg))
        })?);
    let col = crate::plan::bridge::ast_helpers::plain_var_impl(crate::pg::opt_abi(
        crate::pg::planner_node::<sys::Node>(&stripped),
    ));
    let probe = if col.is_some() { col.as_ptr() } else { stripped };
    let other_s =
        sift_pg_base::pg::borrow::PgRefOpt::as_ptr(crate::plan::tail::rows_out::below_join_strip_mut(unsafe {
            crate::pg::borrow_node(crate::pg::node_ptr(other))
        })?);
    let (req, cl, ou, other_r) = unsafe {
        (
            bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r0[3]).cast())),
            bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r0[2]).cast())),
            bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r1[0]).cast())),
            PgRef::from_raw(other_s.cast()),
        )
    };
    let Some(other_r) = other_r else {
        return Ok(false);
    };
    let (d, key, kexpr) = dim_key_of(sh, other_r)?;
    let probe_r = planner_node(&probe);
    let prole = expr_role_impl(sh, probe_r, false)?;
    let p_ok = col.is_some() || crate::plan::expr::compile::pgexpr_plan_ok(ptr::null_mut(), probe)?;
    if !join_can_place_key(&ir, ((r0[1] >> 2) & 1) != 0, &req, &cl, &ou, prole, p_ok, d) {
        return Ok(false);
    }
    add_key_expr_mode(&mut sh.dim[d as usize], probe_r, key, kexpr, opno, inputcollid, null_safe)
}
fn place_jsonb_array_key(sh: &mut CSiftAggJoinShape, ri_r: PgRef<'_, sys::RestrictInfo>) -> Result<bool, SiftError> {
    let ri: *mut PgNode = ri_r.as_ptr().cast();
    let op = crate::pg::node_ptr(join_host::structs::restriction(planner_node(&ri), 0)?[0]);
    if (join_host::jpg_node_tag(op)? as u32) != 4 {
        return Ok(false);
    }
    let oe = join_host::structs::operator(planner_operator(&op))?;
    if crate::plan::host::pg::operator_info(oe[0])?.function as u32 != F_JSONB_EQ
        || (join_host::jpg_node_tag(crate::pg::node_ptr(oe[2]))? as u32) != 5
        || (join_host::jpg_node_tag(crate::pg::node_ptr(oe[3]))? as u32) != 5
    {
        return Ok(false);
    }
    let fa = join_host::structs::function(planner_node(&crate::pg::node_ptr(oe[2])))?;
    let fb = join_host::structs::function(planner_node(&crate::pg::node_ptr(oe[3])))?;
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
    for (i, (a, b)) in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(crate::pg::u64_const::<PgList>(fa[2]).cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(crate::pg::u64_const::<PgList>(fb[2]).cast()))
    }
    .take(n)
    .enumerate()
    {
        at[i] = crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&a))?.0;
        bt[i] = crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&b))?.0;
        dt[i] = date_ts_pair(at[i], bt[i]);
        ag[i] = join_key_types_agree(at[i], bt[i], C_COLLATION_OID)?;
    }
    if !jsonb_array_key_types_ok(&at[..n], &bt[..n], &dt[..n], &ag[..n]) {
        return Ok(false);
    }
    let ca = join_host::complex::text_coercion(oe[2])?;
    let cb = join_host::complex::text_coercion(oe[3])?;
    Ok(place_key(sh, ri_r, ca, cb, TEXT_EQUAL_OP, C_COLLATION_OID, false)?
        || place_key(sh, ri_r, cb, ca, TEXT_EQUAL_OP, C_COLLATION_OID, false)?)
}
fn place_other(
    root: PgRef<'_, sys::PlannerInfo>,
    sh: &mut CSiftAggJoinShape,
    ri_r: PgRef<'_, sys::RestrictInfo>,
) -> Result<bool, SiftError> {
    let ri = u64_p(ri_r.as_ptr());
    let (op, null_safe) = join_key_op(ri_r)?;
    if let Some(op) = op {
        let oe = join_host::structs::operator(planner_operator(&op.as_ptr().cast()))?;
        let opno = oe[0] as u32;
        let coll = (oe[1] >> 32) as u32;
        if (!null_safe && place_jsonb_array_key(sh, ri_r)?)
            || place_key(sh, ri_r, oe[2], oe[3], opno, coll, null_safe)?
            || place_key(sh, ri_r, oe[3], oe[2], opno, coll, null_safe)?
        {
            return Ok(true);
        }
    }
    let ir = shape_ir_basic(sh)?;
    let is_pd = ri_r.is_pushed_down();
    let is_true = ri_r
        .clause()
        .and_then(|cl| cl.cast::<sys::Const>())
        .is_some_and(|c| c.consttype() == OID_BOOL && !c.constisnull() && c.constvalue() != 0);
    let pd_raises = is_pd && crate::ile::safety::planned_expr_may_raise_after_impl(root, ri_r.clause(), None)?;
    let req_m = bms_relmask(ri_r.required_relids());
    let cl_m = bms_relmask(ri_r.clause_relids());
    let ou_m = bms_relmask(ri_r.outer_relids());
    let (act, dim) = classify_other_clause(&ir, is_pd, is_true, pd_raises, &req_m, &cl_m, &ou_m);
    match act {
        1 => Ok(true),
        2 => {
            let d = &mut sh.dim[dim as usize];
            d.on = p_u64(list_append(u64_p(d.on), ri)?);
            Ok(true)
        }
        3 => {
            sh.resid = p_u64(list_append(u64_p(sh.resid), ri)?);
            Ok(true)
        }
        _ => Ok(false),
    }
}
pub fn join_clauses(
    root_r: PgRef<'_, sys::Node>,
    base: PgSet<'_>,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    use crate::ile::exists_split::{
        exists_main_unique_impl, exists_test_dim_of_impl, exists_test_subplan_impl, run_test_dim,
    };
    let planner = root_r.cast::<sys::PlannerInfo>().ok_or_else(|| SiftError::invariant("expected planner root"))?;
    let mut seen = Vec::new();
    let mut periods = period::DimensionPeriods::default();
    let mut exists = Vec::new();
    let clauses = base.iter().filter_map(|id| planner.rel(id)).flat_map(|r| r.joininfo().of::<sys::RestrictInfo>());
    for restriction in sift_col_api::agg_join::common::join_for_clauses(clauses) {
        seen.push(restriction);
        if join_host::ext::exists_join_clause(planner, sh, restriction)?
            || (!sh.elem.is_null() && exists_test_subplan_impl(planner, sh, restriction)?.is_some())
        {
            exists.push(restriction);
            continue;
        }
        if !(restriction.is_clone()
            || shape_ir_basic(sh)?.within_one_dim(&bms_relmask(restriction.required_relids()))
            || periods.place(planner, sh, restriction)?
            || place_other(planner, sh, restriction)?)
        {
            return Ok(false);
        }
    }
    if !periods.finish(planner, sh, &seen)? {
        return Ok(false);
    }
    unsafe {
        for restriction in exists {
            if !(join_host::ext::exists_join(planner, sh, restriction)?
                || (!sh.elem.is_null() && !sh.semi && run_test_dim(planner, sh, restriction)?)
                || (restriction.clause().and_then(join_host::ext::exists_subplan).is_some()
                    && join_host::ext::exists_exists_split(planner, sh, restriction)?))
            {
                return Ok(false);
            }
        }
        let fbri = crate::pg::node_ptr(
            join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(sh.fact.cast()))?[2],
        );
        let without_semi = *sh;
        for restriction in PgListRef::<sys::Node>::from_raw(fbri.cast()).of::<sys::RestrictInfo>() {
            let ri = restriction.as_ptr().cast::<PgNode>();
            let mut trial = *sh;
            if sh.elem.is_null()
                && join_host::ext::exists_join(planner, &mut trial, restriction)?
                && exists_main_unique_impl(planner, &trial)?
            {
                *sh = trial;
                sh.sub_qual = ri.cast_const().cast();
            } else if !sh.elem.is_null() && !sh.semi && run_test_dim(planner, &mut trial, restriction)? {
                *sh = trial;
            }
        }
        if !sh.sub_qual.is_null() {
            let sq = sh.sub_qual.cast_mut();
            let sq_cl = crate::pg::node_ptr(
                join_host::structs::restriction(sift_pg_base::pg::borrow::PgRef::from_raw(sq.cast()), 0)?[0],
            );
            let sqc = crate::plan::host::pg::qual_cost(sq_cl, root, i64::from(1 == 0))?;
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(fbri.cast()) {
                let r0 = join_host::structs::restriction(sift_pg_base::pg::borrow::PgRef::from_raw(ri.cast()), 0)?;
                if ri != sq.cast()
                    && ((r0[1] >> 3) & 1) == 0
                    && crate::ile::safety::node_may_raise_impl(crate::pg::planner_node(&crate::pg::node_ptr(r0[0])))?
                {
                    let cc = crate::plan::host::pg::qual_cost(crate::pg::node_ptr(r0[0]), root, i64::from(1 == 0))?;
                    if !join_subqual_cost_ok(sqc.startup, sqc.per_tuple, cc.startup, cc.per_tuple) {
                        // The semi-join would run before a condition that may raise: the scan tests its rows in order instead.
                        *sh = without_semi;
                        break;
                    }
                }
            }
        }
        if !sh.test_dims.is_null() {
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(fbri.cast()) {
                let r0 = join_host::structs::restriction(sift_pg_base::pg::borrow::PgRef::from_raw(ri.cast()), 0)?;
                if ((r0[1] >> 3) & 1) == 0
                    && exists_test_dim_of_impl(
                        sift_pg_base::pg::borrow::PgListRef::from_raw(sh.test_dims.cast()),
                        sift_pg_base::pg::planner::live(ri)?,
                    )
                    .is_none()
                    && PgRef::from_raw(crate::pg::u64_const::<sys::Node>(r0[0]))
                        .and_then(join_host::ext::exists_subplan)
                        .is_none()
                    && crate::ile::safety::planned_expr_may_raise_after_impl(
                        crate::pg::required_node(&root.cast())?,
                        crate::pg::planner_node(&crate::pg::node_ptr(r0[0])),
                        None,
                    )?
                {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}
pub fn unique_on_keys(root: PgRef<'_, sys::Node>, d: &CSiftAggJoinDim) -> Result<bool, SiftError> {
    let root = root.as_ptr().cast();
    let nk = d.nkeys.max(0) as usize;
    let mut keys = [UniqueIndexKey::default(); SIFT_STAR_MAX_KEYS];
    let krel_bms = bms_singleton(d.key_relid)?;
    for k in 0..nk {
        let key = if !d.kexpr[k].is_null() { d.kexpr[k].cast_mut() } else { d.key[k].cast_mut() };
        if bms_is_subset(join_host::variables(root, key.cast(), 0)?[0], krel_bms)? {
            keys[k] = UniqueIndexKey {
                expr: unsafe { PgRef::from_raw(key.cast_const().cast()) },
                opno: d.kopno[k],
                collid: d.kcoll[k],
                null_safe: d.null_safe[k],
            };
        }
    }
    let brel = crate::plan::host::pg::base_rel(root, u64::from(d.key_relid) as i64)?;
    crate::ile::unique_key::rel_unique_on_impl(crate::pg::required_node(&brel)?, &keys[..nk])
}
