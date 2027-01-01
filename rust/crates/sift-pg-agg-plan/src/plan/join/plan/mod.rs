use sift_pg_base::pg::ast::list_iter_oid;
#[cfg(feature = "host-pg")]
pub mod lookup;
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_KEYS};
pub use crate::plan::consts::SAGG_J_SEMI_EQUI;
use crate::plan::consts::{F_JSONB_EQ, OID_BOOL};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    C_COLLATION_OID, CSiftAggKey, F_JSONB_BUILD_ARRAY_ANY, FIRST_NORMAL_OID, TEXT_EQUAL_OP, bms_intersect,
    bms_is_member, bms_is_subset, bms_members, bms_num_members, bms_singleton, list_append, list_concat_unique_ptr,
    p_u64, pg_equal, pg_expr_type, pg_expr_type_mod_coll, pg_node_tag, pg_plain_var, pg_pull_var_clause,
    pg_pull_varnos, pg_var_info,
};
use crate::plan::join::search::exports::{
    date_ts_pair, join_dim_rel_ok, join_dim_rel_readable, join_ec_equates, join_for_clauses, join_key_op,
    join_key_types_agree, join_make_periods_rs, join_place_bound, join_place_period, join_std_ec_ops,
};
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use sift_cost::join_plan::{
    EcMemberIr, JoinDimIr, JoinShapeIr, ROLE_ELEM, ROLE_FACT, ROLE_NONE, RelMask, classify_other_clause,
    eval_equivalence_class, join_can_place_key, join_subqual_cost_ok, jsonb_array_key_types_ok,
};
use sift_cost::star::cost::STAR_MAX_DIMS;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgSet};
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
                    (join_host::structs::relation(td.elem_rel.cast())?[0] >> 32) as u32;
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
        fact_relid: (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32,
        elem_relid: if sh.elem.is_null() { 0 } else { (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32 },
        test_elem_relids,
        n_test_elems,
        nd: sh.nd as u32,
        nmain: sh.nmain as u32,
        flags: 0,
        dims,
    })
}
pub fn join_role(sh: &CSiftAggJoinShape, v: *const sift_abi::PgNode) -> Result<i32, SiftError> {
    let varno = pg_var_info(v)?.0;
    let fact_id = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
    if varno == fact_id {
        return Ok(ROLE_FACT);
    }
    if !sh.elem.is_null() && varno == (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32 {
        return Ok(ROLE_ELEM);
    }
    unsafe {
        for td_ptr in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsTestDim>(sh.test_dims.cast()) {
            let elem_rel = (*td_ptr).elem_rel;
            if !elem_rel.is_null() && varno == (join_host::structs::relation(elem_rel.cast())?[0] >> 32) as u32 {
                return Ok(ROLE_ELEM);
            }
        }
    }
    for i in 0..sh.nd.max(0) as usize {
        if bms_is_member(sh.dim[i].rels, varno)? {
            return Ok(i as i32);
        }
    }
    Ok(ROLE_NONE)
}
pub fn expr_role_impl(sh: &CSiftAggJoinShape, e: *mut sift_abi::PgNode, single: bool) -> Result<i32, SiftError> {
    let agg_win = !single && (join_host::agg(e)? != 0 || join_host::window(e)? != 0);
    if agg_win {
        return Ok(ROLE_NONE);
    }
    let ir = shape_ir_basic(sh)?;
    let (mut vm, mut bad_lvl) = (RelMask::default(), false);
    let vars = crate::pg::node_ptr(pg_pull_var_clause(e)?);
    for v in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(vars.cast()) } {
        let (varno, _, _, lvl, _, _, _) = pg_var_info(v)?;
        if lvl != 0 || varno >= 256 {
            bad_lvl = true;
        } else {
            vm.w[(varno >> 6) as usize] |= 1u64 << (varno & 63);
        }
    }
    Ok(if single { ir.single_role(&vm, bad_lvl) } else { ir.expr_role(&vm, bad_lvl, agg_win) })
}
fn same_probe(a_r: PgRef<'_, sys::Node>, b_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let (a, b): (*mut sift_abi::PgNode, *mut sift_abi::PgNode) = (a_r.as_ptr().cast(), b_r.as_ptr().cast());
    if pg_node_tag(a)? == 1 && pg_node_tag(b)? == 1 {
        let va = pg_var_info(a)?;
        let vb = pg_var_info(b)?;
        return Ok(va.0 == vb.0 && va.1 == vb.1);
    }
    pg_equal(a, b)
}
pub fn add_key_expr_mode(
    d: &mut CSiftAggJoinDim,
    probe: *mut sift_abi::PgNode,
    key: *mut sift_abi::PgNode,
    kexpr: *mut sift_abi::PgNode,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let nk = d.nkeys.max(0) as usize;
    let (kvarno, kvaratt, kvtype, _, _, _, _) = pg_var_info(key)?;
    for k in 0..nk {
        let key_eq = if !kexpr.is_null() {
            true
        } else {
            let dk = pg_var_info(d.key[k].cast())?;
            dk.0 == kvarno && dk.1 == kvaratt
        };
        let sp = match unsafe { (PgRef::from_raw(d.probe[k].cast()), PgRef::from_raw(probe.cast())) } {
            (Some(a), Some(b)) => same_probe(a, b)?,
            _ => false,
        };
        if d.null_safe[k] == null_safe && sp && pg_equal(d.kexpr[k].cast(), kexpr)? && key_eq {
            return Ok(true);
        }
    }
    if nk >= SIFT_STAR_MAX_KEYS
        || opno >= FIRST_NORMAL_OID
        || !join_key_types_agree(pg_expr_type(probe)?, kvtype, inputcollid)?
    {
        return Ok(false);
    }
    d.probe[nk] = probe.cast_const().cast();
    d.kexpr[nk] = kexpr.cast_const().cast();
    d.kcoll[nk] = inputcollid;
    d.kopno[nk] = opno;
    d.null_safe[nk] = null_safe;
    d.key[nk] = key.cast_const().cast();
    d.nkeys += 1;
    Ok(true)
}
fn dim_key_of(
    sh: &CSiftAggJoinShape,
    e_r: PgRef<'_, sys::Node>,
) -> Result<(i32, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let e: *mut sift_abi::PgNode = e_r.as_ptr().cast();
    let d = expr_role_impl(sh, e, false)?;
    let pv = pg_plain_var(e)?;
    if !pv.is_null() {
        return Ok((join_role(sh, pv)?, pv, ptr::null_mut()));
    }
    if d < 0 || !crate::plan::expr::compile::pgexpr_plan_ok(ptr::null_mut(), e)? || expr_role_impl(sh, e, true)? != d {
        return Ok((ROLE_NONE, ptr::null_mut(), ptr::null_mut()));
    }
    let first_rel = bms_members((sh.dim[d as usize].rels).cast())?.first().copied().unwrap_or(0);
    let (ty, tmod, coll) = pg_expr_type_mod_coll(e)?;
    let v = crate::pg::node_ptr(
        join_host::complex::make_var(u64::from(first_rel), 0, u64::from(ty), tmod as u32 as u64, u64::from(coll))?[0],
    );
    Ok((d, v, e))
}
pub fn dim_rels_ok(root_r: PgRef<'_, sys::Node>, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        let rels = sh.dim[i].rels.cast::<c_void>();
        let mems = bms_members(rels.cast())?;
        let rel = if mems.len() == 1 {
            join_host::structs::planner_relation(root, u64::from(mems[0]))?[0]
        } else {
            join_host::join_rel(root, rels.cast())?
        };
        if !rel.is_null() && !join_host::structs::relation_subquery_ptrs(rel)[1].is_null() {
            let r0 = join_host::structs::relation(rel)?[0];
            let nd = sh.nd;
            if (r0 & 0xff) != 0
                || !crate::ile::lat_plan::lateral_join_dim_impl(
                    root.cast(),
                    root,
                    None,
                    rel,
                    (r0 >> 32) as u32,
                    sh,
                    i as i32,
                    false,
                    ptr::null(),
                    0,
                    nd,
                )?
                || !join_dim_rel_ok(u64_p(root), u64_p(sh.dim[i].rel), sh.nd)?
            {
                return Ok(false);
            }
        } else if rel.is_null() || !join_dim_rel_readable(u64_p(root), u64_p(rel))? {
            return Ok(false);
        } else {
            sh.dim[i].rel = rel.cast();
        }
        let dr0 = join_host::structs::relation(sh.dim[i].rel.cast())?[0];
        let dr_id = (dr0 >> 32) as u32;
        let is_plain_rel = ((dr0 >> 8) & 0xff) == 0 && dr_id != 0;
        let key_relid = if is_plain_rel {
            let rte0 = join_host::complex::tail::planner_rte_info(root, u64::from(dr_id))?;
            let inh = ((rte0.0 >> 8) & 1) != 0;
            let rk = ((rte0.0 >> 16) & 0xff) as u8;
            let inh_parent = inh && rk == b'r' && join_host::complex::transaction_info(rte0.1)?.0 != 0;
            if !inh_parent { dr_id } else { 0 }
        } else {
            0
        };
        sh.dim[i].key_relid = key_relid;
    }
    Ok(true)
}
fn class_equality(
    ec: PgRef<'_, sys::Node>,
    probe: PgRef<'_, sys::Node>,
    key: PgRef<'_, sys::Node>,
    kexpr: Option<PgRef<'_, sys::Node>>,
) -> Result<u32, SiftError> {
    let ktype = match kexpr {
        Some(ke) => pg_expr_type(ke.as_ptr().cast())?,
        None => pg_var_info(key.as_ptr().cast())?.2,
    };
    let ptype = pg_expr_type(probe.as_ptr().cast())?;
    let opfs = crate::pg::u64_ptr::<sift_abi::PgList>(join_host::structs::equivalence(ec.as_ptr().cast())?[2]);
    for i_item in unsafe { list_iter_oid(opfs.cast()) } {
        let opf = i_item;
        if opf < FIRST_NORMAL_OID {
            let eq = join_host::family_member(u64::from(opf), u64::from(ptype), u64::from(ktype), 3)? as u32;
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
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let ir = shape_ir_basic(sh)?;
    let ecs = join_host::structs::planner_relids_ptrs(root)[3];
    unsafe {
        for ec_ptr in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ecs.cast()) {
            let ec = u64_p(ec_ptr);
            let eci = join_host::structs::equivalence(ec_ptr)?;
            if (eci[0] & 7) != 0 || !join_ec_equates(ec)? {
                continue;
            }
            let ec_coll = (eci[0] >> 32) as u32;
            let (mut mems, mut mexprs, mut mkeys) = (Vec::new(), Vec::new(), Vec::new());
            let mut mkexprs = Vec::new();
            let mut best: Option<(usize, i32)> = None;
            for em in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
                crate::pg::u64_const::<sift_abi::PgList>(eci[1]).cast(),
            ) {
                let emi = join_host::structs::member(em)?;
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
                let pv = pg_plain_var(e)?;
                let vr = crate::pg::node_ptr(bms_intersect(pg_pull_varnos(root, e)?, base.as_ptr().cast())?);
                let mx = if !pv.is_null() { pv } else { e };
                let role = if bms_num_members(vr.cast())? == 0 { ROLE_NONE } else { expr_role_impl(sh, e, false)? };
                let (dkr, mkey, mkex) = dim_key_of(sh, e_r)?;
                let sr = expr_role_impl(sh, e, true)?;
                let idx = mems.len();
                if role != ROLE_NONE && best.is_none_or(|(_, br)| role < br) {
                    best = Some((idx, role));
                }
                mexprs.push(mx);
                mkeys.push(mkey);
                mkexprs.push(mkex);
                mems.push(EcMemberIr {
                    var_in_base: bms_relmask(PgSet::from_raw(vr.cast())),
                    role,
                    dim_key_role: dkr,
                    single_role: sr,
                    is_plain_var: !pv.is_null(),
                    probe_pgexpr_ok: !pv.is_null() || crate::plan::expr::compile::pgexpr_plan_ok(ptr::null_mut(), mx)?,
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
                sh.resid = list_concat_unique_ptr(sh.resid.cast(), crate::pg::node_ptr(eci[3]))?;
            } else if act == 3 {
                for k in 0..nk {
                    let d = kdims[k] as usize;
                    let mi = kmems[k] as usize;
                    let eq = match (
                        PgRef::from_raw(ec_ptr.cast()),
                        PgRef::from_raw(mexprs[pi as usize].cast()),
                        PgRef::from_raw(mkeys[mi].cast()),
                    ) {
                        (Some(ecr), Some(pr), Some(kr)) => {
                            class_equality(ecr, pr, kr, PgRef::from_raw(mkexprs[mi].cast()))?
                        }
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
    ri_r: PgRef<'_, sys::Node>,
    arg: u64,
    other: u64,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let ri: *mut sift_abi::PgNode = ri_r.as_ptr().cast();
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(ri, 0)?;
    let r1 = join_host::structs::restriction_relids(ri, 0)?;
    let stripped = crate::pg::node_ptr(crate::plan::tail::rows_out::below_join_strip_mut(crate::pg::node_ptr(arg))?);
    let col = pg_plain_var(stripped)?;
    let probe = if !col.is_null() { col } else { stripped };
    let other_s = crate::pg::node_ptr(crate::plan::tail::rows_out::below_join_strip_mut(crate::pg::node_ptr(other))?);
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
    let prole = expr_role_impl(sh, probe, false)?;
    let p_ok = !col.is_null() || crate::plan::expr::compile::pgexpr_plan_ok(ptr::null_mut(), probe)?;
    if !join_can_place_key(&ir, ((r0[1] >> 2) & 1) != 0, &req, &cl, &ou, prole, p_ok, d) {
        return Ok(false);
    }
    add_key_expr_mode(&mut sh.dim[d as usize], probe, key, kexpr, opno, inputcollid, null_safe)
}
fn place_jsonb_array_key(sh: &mut CSiftAggJoinShape, ri_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let ri: *mut sift_abi::PgNode = ri_r.as_ptr().cast();
    let op = crate::pg::node_ptr(join_host::structs::restriction(ri, 0)?[0]);
    if pg_node_tag(op)? != 4 {
        return Ok(false);
    }
    let oe = join_host::structs::operator(op)?;
    if join_host::structs::operator_info(oe[0], ptr::null_mut())?[0] as u32 != F_JSONB_EQ
        || pg_node_tag(crate::pg::node_ptr(oe[2]))? != 5
        || pg_node_tag(crate::pg::node_ptr(oe[3]))? != 5
    {
        return Ok(false);
    }
    let fa = join_host::structs::function(crate::pg::node_ptr(oe[2]))?;
    let fb = join_host::structs::function(crate::pg::node_ptr(oe[3]))?;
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
        sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(crate::pg::u64_const::<sift_abi::PgList>(fa[2]).cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
                crate::pg::u64_const::<sift_abi::PgList>(fb[2]).cast(),
            ))
    }
    .take(n)
    .enumerate()
    {
        at[i] = pg_expr_type(a)?;
        bt[i] = pg_expr_type(b)?;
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
fn place_other(root: u64, sh_ptr: u64, ri: u64) -> Result<bool, SiftError> {
    let (sh, ri_r) =
        unsafe { (&mut *p_u64::<CSiftAggJoinShape>(sh_ptr), PgRef::from_raw(crate::pg::node_ptr(ri).cast())) };
    let (op, null_safe) = join_key_op(ri)?;
    if op != 0 {
        let oe = join_host::structs::operator(crate::pg::node_ptr(op))?;
        let opno = oe[0] as u32;
        let coll = (oe[1] >> 32) as u32;
        if let Some(ri_r) = ri_r {
            if (!null_safe && place_jsonb_array_key(sh, ri_r)?)
                || place_key(sh, ri_r, oe[2], oe[3], opno, coll, null_safe)?
                || place_key(sh, ri_r, oe[3], oe[2], opno, coll, null_safe)?
            {
                return Ok(true);
            }
        }
    }
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(crate::pg::node_ptr(ri), 0)?;
    let r1 = join_host::structs::restriction_relids(crate::pg::node_ptr(ri), 0)?;
    let is_pd = ((r0[1] >> 2) & 1) != 0;
    let is_true = pg_node_tag(crate::pg::node_ptr(r0[0]))? == 2 && {
        let ci = join_host::structs::constant(crate::pg::node_ptr(r0[0]))?;
        (ci[0] >> 32) == 0 && (ci[0] as u32) == OID_BOOL && ci[2] != 0
    };
    let pd_raises = is_pd
        && crate::ile::safety::planned_expr_may_raise_after_impl(
            crate::pg::node_ptr(root).cast(),
            crate::pg::node_ptr(r0[0]),
            core::ptr::null_mut(),
        )?;
    let (req_m, cl_m, ou_m) = unsafe {
        (
            bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r0[3]).cast())),
            bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r0[2]).cast())),
            bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r1[0]).cast())),
        )
    };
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
pub fn join_clauses(root_r: PgRef<'_, sys::Node>, base: u64, sh: &mut CSiftAggJoinShape) -> Result<bool, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    use crate::ile::exists_split::{
        SAGG_TEST_ROW_FILTER, exists_main_unique_impl, exists_test_dim_of_impl, exists_test_subplan_impl, run_test_dim,
    };
    let planner = root_r.cast::<sys::PlannerInfo>().ok_or_else(|| SiftError::invariant("expected planner root"))?;
    let sh_ptr = ptr::from_mut(sh).cast::<sift_abi::PgNode>();
    let (seen, exists) = (Cell::new(0u64), Cell::new(0u64));
    let place = |clause: u64| -> Result<bool, SiftError> {
        let ri = crate::pg::node_ptr(clause);
        // SAFETY: `sh_ptr` addresses `sh`, which outlives the walk and is not borrowed during it.
        let (sh, req_m) = unsafe {
            let r0 = join_host::structs::restriction(ri, 0)?;
            (
                &*sh_ptr.cast::<CSiftAggJoinShape>(),
                (r0, bms_relmask(PgSet::from_raw(crate::pg::node_ptr(r0[3]).cast()))),
            )
        };
        let (r0, req_m) = req_m;
        let ir = shape_ir_basic(sh)?;
        seen.set(list_append(seen.get(), clause)?);
        let restriction =
            unsafe { PgRef::from_raw(ri.cast()) }.ok_or_else(|| SiftError::invariant("missing join clause"))?;
        if join_host::ext::exists_join_clause(planner, sh, restriction)?
            || (!sh.elem.is_null() && !exists_test_subplan_impl(root.cast(), sh, ri)?.is_null())
        {
            exists.set(list_append(exists.get(), clause)?);
            return Ok(true);
        }
        Ok(((r0[1] >> 4) & 1) != 0
            || ir.within_one_dim(&req_m)
            || join_place_period(u64_p(sh_ptr), clause)?
            || join_place_bound(u64_p(root), u64_p(sh_ptr), clause)?
            || place_other(u64_p(root), u64_p(sh_ptr), clause)?)
    };
    if !join_for_clauses(u64_p(root), base, &place)?
        || !join_make_periods_rs(u64_p(root), u64_p(sh_ptr), place_other, seen.get())?
    {
        return Ok(false);
    }
    unsafe {
        for restriction in sift_pg_base::pg::borrow::PgListRef::<sys::Node>::from_raw(
            crate::pg::u64_const::<sift_abi::PgList>(exists.get()).cast(),
        )
        .of::<sys::RestrictInfo>()
        {
            let ri = restriction.as_ptr().cast();
            let cl = join_host::structs::restriction(ri, 0)?[0];
            if !(join_host::ext::exists_join(planner, sh, restriction)?
                || (!sh.elem.is_null()
                    && !sh.semi
                    && run_test_dim(root.cast(), sh, ri, ptr::null(), SAGG_TEST_ROW_FILTER)?)
                || (!join_host::ext::exists_subplan(cl)?.is_null()
                    && join_host::ext::exists_exists_split(planner, sh, restriction)?))
            {
                return Ok(false);
            }
        }
        let fbri = crate::pg::node_ptr(join_host::structs::relation(sh.fact.cast())?[2]);
        let without_semi = *sh;
        for restriction in
            sift_pg_base::pg::borrow::PgListRef::<sys::Node>::from_raw(fbri.cast()).of::<sys::RestrictInfo>()
        {
            let ri = restriction.as_ptr().cast::<sift_abi::PgNode>();
            let mut trial = *sh;
            if sh.elem.is_null()
                && join_host::ext::exists_join(planner, &mut trial, restriction)?
                && exists_main_unique_impl(root.cast(), &trial)?
            {
                *sh = trial;
                sh.sub_qual = ri.cast_const().cast();
            } else if !sh.elem.is_null()
                && !sh.semi
                && run_test_dim(root.cast(), &mut trial, ri, ptr::null(), SAGG_TEST_ROW_FILTER)?
            {
                *sh = trial;
            }
        }
        if !sh.sub_qual.is_null() {
            let sq = sh.sub_qual.cast_mut();
            let sq_cl = crate::pg::node_ptr(join_host::structs::restriction(sq.cast(), 0)?[0]);
            let sqc = join_host::complex::tail::qual_cost(root, sq_cl, 1)?;
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(fbri.cast()) {
                let r0 = join_host::structs::restriction(ri, 0)?;
                if ri != sq.cast()
                    && ((r0[1] >> 3) & 1) == 0
                    && crate::ile::safety::node_may_raise_impl(crate::pg::node_ptr(r0[0]))?
                {
                    let cc = join_host::complex::tail::qual_cost(root, crate::pg::node_ptr(r0[0]), 1)?;
                    if !join_subqual_cost_ok(
                        f64::from_bits(sqc.0),
                        f64::from_bits(sqc.1),
                        f64::from_bits(cc.0),
                        f64::from_bits(cc.1),
                    ) {
                        // The semi-join would run before a condition that may raise: the scan tests its rows in order instead.
                        *sh = without_semi;
                        break;
                    }
                }
            }
        }
        if !sh.test_dims.is_null() {
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(fbri.cast()) {
                let r0 = join_host::structs::restriction(ri, 0)?;
                if ((r0[1] >> 3) & 1) == 0
                    && exists_test_dim_of_impl(sh.test_dims.cast(), ri)?.is_null()
                    && join_host::ext::exists_subplan(r0[0])?.is_null()
                    && crate::ile::safety::planned_expr_may_raise_after_impl(
                        root.cast(),
                        crate::pg::node_ptr(r0[0]),
                        core::ptr::null_mut(),
                    )?
                {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}
pub fn unique_on_keys(root: *mut sift_abi::PgNode, d: &CSiftAggJoinDim) -> Result<bool, SiftError> {
    let nk = d.nkeys.max(0) as usize;
    let mut keys = [CSiftAggKey::default(); SIFT_STAR_MAX_KEYS];
    let krel_bms = bms_singleton(d.key_relid)?;
    for k in 0..nk {
        let key = if !d.kexpr[k].is_null() { d.kexpr[k].cast_mut() } else { d.key[k].cast_mut() };
        if bms_is_subset(pg_pull_varnos(root, key.cast())?, krel_bms)? {
            keys[k] = CSiftAggKey {
                expr: key.cast_const().cast(),
                opno: d.kopno[k],
                collid: d.kcoll[k],
                null_safe: d.null_safe[k],
            };
        }
    }
    let brel = join_host::base_rel(root, u64::from(d.key_relid))?;
    crate::ile::unique_key::rel_unique_on_impl(unsafe { sift_pg_base::pg::planner::live(brel)? }, &keys[..nk])
}
