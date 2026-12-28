#[cfg(feature = "host-pg")]
pub mod lookup;
use crate::hooks::{
    date_ts_pair, join_dim_rel_ok, join_dim_rel_readable, join_ec_equates, join_for_clauses_rs,
    join_key_op, join_key_types_agree, join_make_periods_rs, join_place_bound, join_place_period,
    join_std_ec_ops,
};
use crate::plan::abi::join::{
    CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape, SIFT_STAR_MAX_KEYS,
};
use crate::plan::consts::{F_JSONB_EQ, OID_BOOL};
pub use crate::plan::consts::{SAGG_J_SEMI_EQUI, SIFT_AGG_REFUSE_JSON_ORDER};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    C_COLLATION_OID, CSiftAggKey, F_JSONB_BUILD_ARRAY_ANY, FIRST_NORMAL_OID, TEXT_EQUAL_OP,
    bms_intersect, bms_is_member, bms_is_subset, bms_mask_u64x4, bms_members, bms_num_members,
    bms_singleton, list_append, list_concat_unique_ptr, list_len, list_nth, list_nth_oid, p_u64,
    pg_equal, pg_expr_type, pg_expr_type_mod_coll, pg_node_tag, pg_plain_var, pg_pull_var_clause,
    pg_pull_varnos, pg_var_info,
};
use core::ffi::c_void;
use core::ptr;
use sift_cost::join_plan::{
    EcMemberIr, JoinDimIr, JoinShapeIr, ROLE_ELEM, ROLE_FACT, ROLE_NONE, RelMask,
    classify_other_clause, eval_equivalence_class, join_can_place_key, join_subqual_cost_ok,
    jsonb_array_key_types_ok,
};
use sift_cost::star::cost::STAR_MAX_DIMS;
use sift_host::SiftError;
fn bms_relmask(bms: *mut sift_abi::PgNode) -> Result<RelMask, SiftError> {
    Ok(RelMask {
        w: bms_mask_u64x4(bms)?,
    })
}
pub fn shape_ir_basic(sh: &CSiftAggJoinShape) -> Result<JoinShapeIr, SiftError> {
    let mut test_elem_relids = [0u32; 16];
    let mut n_test_elems = 0u32;
    let ntd = list_len(sh.test_dims)?;
    for i in 0..ntd {
        let td_ptr = list_nth(sh.test_dims, i)?.cast::<c_void>();
        let td = unsafe { &*td_ptr.cast::<CSiftAggExistsTestDim>() };
        if !td.elem_rel.is_null() && (n_test_elems as usize) < 16 {
            test_elem_relids[n_test_elems as usize] =
                (join_host::structs::relation(td.elem_rel.cast())?[0] >> 32) as u32;
            n_test_elems += 1;
        }
    }
    let mut dims = [JoinDimIr::default(); STAR_MAX_DIMS];
    let nd = (sh.nd.max(0) as usize).min(STAR_MAX_DIMS);
    for i in 0..nd {
        let d = &sh.dim[i];
        dims[i] = JoinDimIr {
            rels: bms_relmask((d.rels).cast())?,
            under: bms_relmask(d.under.cast())?,
            ojrelid: d.ojrelid,
            mode: d.mode as u8,
            nkeys: d.nkeys as u8,
            flags: 0,
        };
    }
    Ok(JoinShapeIr {
        fact_relid: (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32,
        elem_relid: if sh.elem.is_null() {
            0
        } else {
            (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32
        },
        test_elem_relids,
        n_test_elems,
        nd: sh.nd as u32,
        nmain: sh.nmain as u32,
        flags: 0,
        dims,
    })
}
pub fn join_role(
    sh_ptr: *mut sift_abi::PgNode,
    v: *mut sift_abi::PgNode,
) -> Result<i32, SiftError> {
    unsafe {
        let sh = &*sh_ptr.cast::<CSiftAggJoinShape>();
        let varno = pg_var_info(v)?.0;
        let fact_id = (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32;
        if varno == fact_id {
            return Ok(ROLE_FACT);
        }
        if !sh.elem.is_null()
            && varno == (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32
        {
            return Ok(ROLE_ELEM);
        }
        let ntd = list_len(sh.test_dims)?;
        for i in 0..ntd {
            let td_ptr = list_nth(sh.test_dims, i)?.cast::<c_void>();
            let td = &*td_ptr.cast::<CSiftAggExistsTestDim>();
            if !td.elem_rel.is_null()
                && varno == (join_host::structs::relation(td.elem_rel.cast())?[0] >> 32) as u32
            {
                return Ok(ROLE_ELEM);
            }
        }
        for i in 0..sh.nd.max(0) as usize {
            if bms_is_member(sh.dim[i].rels, varno)? {
                return Ok(i as i32);
            }
        }
        Ok(ROLE_NONE)
    }
}
pub fn expr_role_impl(
    sh: &CSiftAggJoinShape,
    e: *mut sift_abi::PgNode,
    single: bool,
) -> Result<i32, SiftError> {
    let agg_win = !single && (join_host::agg(e)? != 0 || join_host::window(e)? != 0);
    if agg_win {
        return Ok(ROLE_NONE);
    }
    let ir = shape_ir_basic(sh)?;
    let (mut vm, mut bad_lvl) = (RelMask::default(), false);
    let vars = pg_pull_var_clause(e)? as usize as *mut sift_abi::PgNode;
    let nv = list_len(vars.cast())?;
    for i in 0..nv {
        let (varno, _, _, lvl, _, _, _) = pg_var_info(list_nth(vars.cast(), i)?.cast())?;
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
fn same_probe(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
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
            let dk = pg_var_info(d.key[k].cast_mut().cast())?;
            dk.0 == kvarno && dk.1 == kvaratt
        };
        if d.null_safe[k] == null_safe
            && same_probe(d.probe[k].cast_mut().cast(), probe)?
            && pg_equal(d.kexpr[k].cast_mut().cast(), kexpr)?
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
    e: *mut sift_abi::PgNode,
) -> Result<(i32, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let d = expr_role_impl(sh, e, false)?;
    let pv = pg_plain_var(e)?;
    if !pv.is_null() {
        return Ok((
            join_role(ptr::from_ref(sh).cast_mut().cast(), pv)?,
            pv,
            ptr::null_mut::<sift_abi::PgNode>().cast(),
        ));
    }
    if d < 0
        || join_host::ext::pgexpr_plan_ok(ptr::null_mut(), e)? == 0
        || expr_role_impl(sh, e, true)? != d
    {
        return Ok((
            ROLE_NONE,
            ptr::null_mut::<sift_abi::PgNode>().cast(),
            ptr::null_mut::<sift_abi::PgNode>().cast(),
        ));
    }
    let first_rel = bms_members((sh.dim[d as usize].rels).cast())?
        .first()
        .copied()
        .unwrap_or(0);
    let (ty, tmod, coll) = pg_expr_type_mod_coll(e)?;
    let v = join_host::complex::make_var(
        u64::from(first_rel),
        0,
        u64::from(ty),
        tmod as u32 as u64,
        u64::from(coll),
    )?[0] as usize as *mut sift_abi::PgNode;
    Ok((d, v, e))
}
pub fn dim_rels_ok(
    root: *mut sift_abi::PgNode,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let nd = sh.nd.max(0) as usize;
    for i in 0..nd {
        let rels = sh.dim[i].rels.cast::<c_void>();
        let mems = bms_members(rels.cast())?;
        let rel = if mems.len() == 1 {
            join_host::structs::planner_relation(root, u64::from(mems[0]))?[0]
        } else {
            join_host::join_rel(root, rels.cast())?
        };
        if !rel.is_null() && join_host::structs::relation_subquery(rel)?[1] != 0 {
            let r0 = join_host::structs::relation(rel)?[0];
            if (r0 & 0xff) != 0
                || join_host::ext::lateral_join_dim(
                    root,
                    rel,
                    r0 >> 32,
                    ptr::from_mut(sh).cast(),
                    i as u64,
                )? == 0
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
            let inh_parent =
                inh && rk == b'r' && join_host::complex::transaction_info(rte0.1)?.0 != 0;
            if !inh_parent { dr_id } else { 0 }
        } else {
            0
        };
        sh.dim[i].key_relid = key_relid;
    }
    Ok(true)
}
fn class_equality(
    ec: *mut sift_abi::PgNode,
    probe: *mut sift_abi::PgNode,
    key: *mut sift_abi::PgNode,
    kexpr: *mut sift_abi::PgNode,
) -> Result<u32, SiftError> {
    let ktype = if !kexpr.is_null() {
        pg_expr_type(kexpr)?
    } else {
        pg_var_info(key)?.2
    };
    let ptype = pg_expr_type(probe)?;
    let opfs = join_host::structs::equivalence(ec)?[2] as usize as *mut sift_abi::PgList;
    let n = list_len(opfs)?;
    for i in 0..n {
        let opf = list_nth_oid(opfs, i)?;
        if opf < FIRST_NORMAL_OID {
            let eq =
                join_host::family_member(u64::from(opf), u64::from(ptype), u64::from(ktype), 3)?
                    as u32;
            if eq != 0 && eq < FIRST_NORMAL_OID {
                return Ok(eq);
            }
        }
    }
    Ok(0)
}
pub fn equivalence_keys(
    root: *mut sift_abi::PgNode,
    base: *mut sift_abi::PgNode,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let ir = shape_ir_basic(sh)?;
    let ecs = join_host::structs::planner_relids(root)?[3] as usize as *mut sift_abi::PgNode;
    let nec = list_len(ecs.cast())?;
    for i in 0..nec {
        let ec = u64_p(list_nth(ecs.cast(), i)?);
        let eci = join_host::structs::equivalence(ec as usize as *mut sift_abi::PgNode)?;
        if (eci[0] & 7) != 0 || !join_ec_equates(ec)? {
            continue;
        }
        let ec_coll = (eci[0] >> 32) as u32;
        let (mut mems, mut mexprs, mut mkeys) = (Vec::new(), Vec::new(), Vec::new());
        let mut mkexprs = Vec::new();
        let mut best: Option<(usize, i32)> = None;
        let nmem = list_len(eci[1] as usize as *mut sift_abi::PgList)?;
        for j in 0..nmem {
            let em = list_nth(eci[1] as usize as *mut sift_abi::PgList, j)?.cast::<c_void>();
            let emi = join_host::structs::member(em.cast())?;
            if emi[1] != 0 {
                continue;
            }
            if mems.len() >= 64 {
                return Ok(false);
            }
            let e = emi[0] as usize as *mut sift_abi::PgNode;
            let pv = pg_plain_var(e)?;
            let vr =
                bms_intersect(pg_pull_varnos(root, e)?, base)? as usize as *mut sift_abi::PgNode;
            let mx = if !pv.is_null() { pv } else { e };
            let role = if bms_num_members(vr.cast())? == 0 {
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
                is_plain_var: !pv.is_null(),
                probe_pgexpr_ok: !pv.is_null()
                    || join_host::ext::pgexpr_plan_ok(ptr::null_mut(), mx)? != 0,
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
            sh.resid =
                list_concat_unique_ptr(sh.resid.cast(), eci[3] as usize as *mut sift_abi::PgNode)?;
        } else if act == 3 {
            for k in 0..nk {
                let d = kdims[k] as usize;
                let mi = kmems[k] as usize;
                let eq = class_equality(
                    ec as usize as *mut sift_abi::PgNode,
                    mexprs[pi as usize],
                    mkeys[mi],
                    mkexprs[mi],
                )?;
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
    ri: *mut sift_abi::PgNode,
    arg: u64,
    other: u64,
    opno: u32,
    inputcollid: u32,
    null_safe: bool,
) -> Result<bool, SiftError> {
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(ri, 0)?;
    let r1 = join_host::structs::restriction_relids(ri, 0)?;
    let req = bms_relmask(r0[3] as usize as *mut sift_abi::PgNode)?;
    let cl = bms_relmask(r0[2] as usize as *mut sift_abi::PgNode)?;
    let ou = bms_relmask(r1[0] as usize as *mut sift_abi::PgNode)?;
    let stripped = join_host::ext::result_type(0, 0, arg as usize as *mut sift_abi::PgNode)?[2]
        as usize as *mut sift_abi::PgNode;
    let col = pg_plain_var(stripped)?;
    let probe = if !col.is_null() { col } else { stripped };
    let other_s = join_host::ext::result_type(0, 0, other as usize as *mut sift_abi::PgNode)?[2]
        as usize as *mut sift_abi::PgNode;
    let (d, key, kexpr) = dim_key_of(sh, other_s)?;
    let prole = expr_role_impl(sh, probe, false)?;
    let p_ok = !col.is_null() || join_host::ext::pgexpr_plan_ok(ptr::null_mut(), probe)? != 0;
    if !join_can_place_key(sift_cost::join_plan::JoinCanPlaceKeyArgs {
        shape: &ir,
        is_pushed_down: ((r0[1] >> 2) & 1) != 0,
        req: &req,
        clause: &cl,
        outer: &ou,
        probe_role: prole,
        probe_ok: p_ok,
        dim_d: d,
    }) {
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
fn place_jsonb_array_key(
    sh: &mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let op = join_host::structs::restriction(ri, 0)?[0] as usize as *mut sift_abi::PgNode;
    if pg_node_tag(op)? != 4 {
        return Ok(false);
    }
    let oe = join_host::structs::operator(op)?;
    if join_host::structs::operator_info(oe[0], ptr::null_mut())?[0] as u32 != F_JSONB_EQ
        || pg_node_tag(oe[2] as usize as *mut sift_abi::PgNode)? != 5
        || pg_node_tag(oe[3] as usize as *mut sift_abi::PgNode)? != 5
    {
        return Ok(false);
    }
    let fa = join_host::structs::function(oe[2] as usize as *mut sift_abi::PgNode)?;
    let fb = join_host::structs::function(oe[3] as usize as *mut sift_abi::PgNode)?;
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
        at[i] = pg_expr_type(list_nth(fa[2] as usize as *mut sift_abi::PgList, i)?.cast())?;
        bt[i] = pg_expr_type(list_nth(fb[2] as usize as *mut sift_abi::PgList, i)?.cast())?;
        dt[i] = date_ts_pair(at[i], bt[i]);
        ag[i] = join_key_types_agree(at[i], bt[i], C_COLLATION_OID)?;
    }
    if !jsonb_array_key_types_ok(&at[..n], &bt[..n], &dt[..n], &ag[..n]) {
        return Ok(false);
    }
    let ca = join_host::complex::text_coercion(oe[2])?;
    let cb = join_host::complex::text_coercion(oe[3])?;
    Ok(
        place_key(sh, ri, ca, cb, TEXT_EQUAL_OP, C_COLLATION_OID, false)?
            || place_key(sh, ri, cb, ca, TEXT_EQUAL_OP, C_COLLATION_OID, false)?,
    )
}
fn place_other(root: u64, sh_ptr: u64, ri: u64) -> Result<bool, SiftError> {
    let sh = unsafe { &mut *p_u64::<CSiftAggJoinShape>(sh_ptr) };
    let (op, null_safe) = join_key_op(ri)?;
    if op != 0 {
        let oe = join_host::structs::operator(op as usize as *mut sift_abi::PgNode)?;
        let opno = oe[0] as u32;
        let coll = (oe[1] >> 32) as u32;
        if (!null_safe && place_jsonb_array_key(sh, ri as usize as *mut sift_abi::PgNode)?)
            || place_key(
                sh,
                ri as usize as *mut sift_abi::PgNode,
                oe[2],
                oe[3],
                opno,
                coll,
                null_safe,
            )?
            || place_key(
                sh,
                ri as usize as *mut sift_abi::PgNode,
                oe[3],
                oe[2],
                opno,
                coll,
                null_safe,
            )?
        {
            return Ok(true);
        }
    }
    let ir = shape_ir_basic(sh)?;
    let r0 = join_host::structs::restriction(ri as usize as *mut sift_abi::PgNode, 0)?;
    let r1 = join_host::structs::restriction_relids(ri as usize as *mut sift_abi::PgNode, 0)?;
    let is_pd = ((r0[1] >> 2) & 1) != 0;
    let is_true = pg_node_tag(r0[0] as usize as *mut sift_abi::PgNode)? == 2 && {
        let ci = join_host::structs::constant(r0[0] as usize as *mut sift_abi::PgNode)?;
        (ci[0] >> 32) == 0 && (ci[0] as u32) == OID_BOOL && ci[2] != 0
    };
    let pd_raises = is_pd
        && join_host::ext::planned_qual_may_raise(root as usize as *mut sift_abi::PgNode, r0[0])?
            != 0;
    let (act, dim) = classify_other_clause(
        &ir,
        is_pd,
        is_true,
        pd_raises,
        &bms_relmask(r0[3] as usize as *mut sift_abi::PgNode)?,
        &bms_relmask(r0[2] as usize as *mut sift_abi::PgNode)?,
        &bms_relmask(r1[0] as usize as *mut sift_abi::PgNode)?,
    );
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
struct JoinClauseCtx {
    root: *mut sift_abi::PgNode,
    sh: *mut sift_abi::PgNode,
    seen: u64,
    exists: u64,
}
fn place_join_clause_cb(ri: u64, arg: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        let ctx = &mut *arg.cast::<JoinClauseCtx>();
        let sh = &*ctx.sh.cast::<CSiftAggJoinShape>();
        let ir = shape_ir_basic(sh)?;
        let r0 = join_host::structs::restriction(ri as usize as *mut sift_abi::PgNode, 0)?;
        ctx.seen = list_append(ctx.seen, ri)?;
        if join_host::ext::exists_join_clause(
            ctx.root,
            ctx.sh,
            ri as usize as *mut sift_abi::PgNode,
        )? != 0
            || (!sh.elem.is_null()
                && !join_host::ext::exists_test_subplan(
                    ctx.root,
                    ctx.sh,
                    ri as usize as *mut sift_abi::PgNode,
                )?
                .is_null())
        {
            ctx.exists = list_append(ctx.exists, ri)?;
            return Ok(true);
        }
        Ok(((r0[1] >> 4) & 1) != 0
            || ir.within_one_dim(&bms_relmask(r0[3] as usize as *mut sift_abi::PgNode)?)
            || join_place_period(u64_p(ctx.sh), ri)?
            || join_place_bound(u64_p(ctx.root), u64_p(ctx.sh), ri)?
            || place_other(u64_p(ctx.root), u64_p(ctx.sh), ri)?)
    }
}
pub fn join_clauses(
    root: *mut sift_abi::PgNode,
    base: u64,
    sh: &mut CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    let sh_ptr = ptr::from_mut(sh).cast::<c_void>();
    let mut ctx = JoinClauseCtx {
        root,
        sh: sh_ptr.cast(),
        seen: 0,
        exists: 0,
    };
    if !join_for_clauses_rs(
        u64_p(root),
        base,
        place_join_clause_cb,
        (&raw mut ctx).cast::<c_void>().cast(),
    )? || !join_make_periods_rs(u64_p(root), u64_p(sh_ptr), place_other, ctx.seen)?
    {
        return Ok(false);
    }
    let nex = list_len(ctx.exists as usize as *mut sift_abi::PgList)?;
    for i in 0..nex {
        let ri = list_nth(ctx.exists as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
        let cl = join_host::structs::restriction(ri.cast(), 0)?[0];
        if !(join_host::ext::exists_join(root, sh_ptr.cast(), ri.cast())? != 0
            || (!sh.elem.is_null()
                && !sh.semi
                && join_host::ext::exists_test_dim(root, sh_ptr.cast(), ri.cast())? != 0)
            || (!join_host::ext::exists_subplan(cl)?.is_null()
                && join_host::ext::exists_exists_split(root, sh_ptr.cast(), ri.cast())? != 0))
        {
            return Ok(false);
        }
    }
    let fbri = join_host::structs::relation(sh.fact.cast())?[2] as usize as *mut sift_abi::PgNode;
    let nfb = list_len(fbri.cast())?;
    for i in 0..nfb {
        let ri = list_nth(fbri.cast(), i)?.cast::<c_void>();
        let mut trial = *sh;
        if sh.elem.is_null()
            && join_host::ext::exists_join(root, (&raw mut trial).cast(), ri.cast())? != 0
            && join_host::ext::exists_main_unique(root, (&raw const trial).cast_mut().cast())? != 0
        {
            *sh = trial;
            sh.sub_qual = ri.cast_const().cast();
        } else if !sh.elem.is_null()
            && !sh.semi
            && join_host::ext::exists_test_dim(root, (&raw mut trial).cast(), ri.cast())? != 0
        {
            *sh = trial;
        }
    }
    if !sh.sub_qual.is_null() {
        let sq = sh.sub_qual.cast_mut();
        let sq_cl =
            join_host::structs::restriction(sq.cast(), 0)?[0] as usize as *mut sift_abi::PgNode;
        let sqc = join_host::complex::tail::qual_cost(root, sq_cl, 1)?;
        for i in 0..nfb {
            let ri = list_nth(fbri.cast(), i)?.cast::<c_void>();
            let r0 = join_host::structs::restriction(ri.cast(), 0)?;
            if ri != sq.cast()
                && ((r0[1] >> 3) & 1) == 0
                && join_host::ext::node_may_raise(r0[0] as usize as *mut sift_abi::PgNode)? != 0
            {
                let cc = join_host::complex::tail::qual_cost(
                    root,
                    r0[0] as usize as *mut sift_abi::PgNode,
                    1,
                )?;
                if !join_subqual_cost_ok(
                    f64::from_bits(sqc.0),
                    f64::from_bits(sqc.1),
                    f64::from_bits(cc.0),
                    f64::from_bits(cc.1),
                ) {
                    return Ok(false);
                }
            }
        }
    }
    if !sh.test_dims.is_null() {
        for i in 0..nfb {
            let ri = list_nth(fbri.cast(), i)?.cast::<c_void>();
            let r0 = join_host::structs::restriction(ri.cast(), 0)?;
            if ((r0[1] >> 3) & 1) == 0
                && join_host::ext::exists_test_dim_of(sh.test_dims.cast(), ri.cast())?.is_null()
                && join_host::ext::exists_subplan(r0[0])?.is_null()
                && join_host::ext::planned_qual_may_raise(root, r0[0])? != 0
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
pub fn unique_on_keys(
    root: *mut sift_abi::PgNode,
    d_ptr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let d = unsafe { &*d_ptr.cast::<CSiftAggJoinDim>() };
    let nk = d.nkeys.max(0) as usize;
    let mut keys = [CSiftAggKey::default(); SIFT_STAR_MAX_KEYS];
    let krel_bms = bms_singleton(d.key_relid)?;
    for k in 0..nk {
        let key = if !d.kexpr[k].is_null() {
            d.kexpr[k].cast_mut()
        } else {
            d.key[k].cast_mut()
        };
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
    Ok(join_host::ext::rel_unique_on(brel, nk as u64, keys.as_ptr().cast_mut().cast())? != 0)
}
