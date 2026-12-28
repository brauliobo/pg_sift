use super::native;
use super::safety::{node_may_raise_impl, planned_query_may_raise_impl};
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, RTE_RELATION};
use crate::abi::consts::{BMS_SINGLETON, JOIN_ANTI, PARAM_EXTERN};
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_ALT_SUBPLAN, TAG_OPEXPR, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_SUBPLAN, TAG_VAR,
    copy_object, expr_type, list_append, list_len, list_nth, node_tag, pg_globals, tree_mutate,
    u64_ptr,
};
use crate::ile::pg::{remap_var, reset_subquery};
use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::{FD_RANGETBLENTRY_INFROMCL, FD_RANGETBLENTRY_PERMINFOINDEX};
use crate::plan::host::pg::bms_free;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_planner::exists_rel_plan::{
    EXISTS_REL_ACT_ADD_ON, EXISTS_REL_ACT_EQUI_A, EXISTS_REL_ACT_EQUI_B, EXISTS_REL_ACT_PUSH_BASE,
    EXISTS_REL_ACT_REJECT, EXISTS_REL_ACT_SKIP_LATER_DIM, classify_exists_rel_clause,
    exists_rel_has_later_dim, exists_rel_match_or_resid, exists_rel_probe_ok,
    exists_rel_subquery_cost,
};
fn remap_single_var(
    n: *mut sift_abi::PgNode,
    from: u32,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    if n.is_null() {
        return Ok(None);
    }
    let mut ok = true;
    let out = tree_mutate(n, false, 0, |cur| {
        if !ok {
            return Ok(MutAction::Replace(ptr::null_mut()));
        }
        match node_tag(cur)? {
            TAG_VAR => {
                let v = copy_object(cur)?;
                let vv = pg_fields::var_info(v.cast());
                let vno = (vv & 0xffff) as u32;
                let vatt = ((vv >> 16) & 0xffff) as i16;
                let vlup = ((vv >> 32) & 0xffff) as u32;
                if vlup != 0 || vno != from || vatt <= 0 {
                    ok = false;
                    return Ok(MutAction::Replace(ptr::null_mut()));
                }
                remap_var(v, Some(1), None, None);
                return Ok(MutAction::Replace(v));
            }
            TAG_PARAM => {
                if (native_ast::param(cur.cast()) & 0xff) as u32 == PARAM_EXTERN {
                    return Ok(MutAction::Replace(copy_object(cur)?));
                }
                ok = false;
                return Ok(MutAction::Replace(ptr::null_mut()));
            }
            TAG_SUBPLAN | TAG_ALT_SUBPLAN | TAG_PLACEHOLDER_VAR => {
                ok = false;
                return Ok(MutAction::Replace(ptr::null_mut()));
            }
            _ => {}
        }
        Ok(MutAction::Recurse)
    })?;
    Ok((ok && !out.is_null()).then_some(out))
}
fn rel_key_side(
    root: *mut sift_abi::HostPlannerInfo,
    side: *mut sift_abi::PgNode,
    srels: *mut sift_abi::PgBitmapset,
    relid: u32,
) -> Result<Option<(*const sift_abi::PgNode, *const sift_abi::PgNode)>, SiftError> {
    if bitmap(srels).membership() != BMS_SINGLETON
        || leaf::singleton_member((srels).cast())? as u32 != relid
    {
        return Ok(None);
    }
    if node_tag(side)? == TAG_VAR {
        let vv = pg_fields::var_info(side.cast());
        if (vv & 0xffff) as u32 == relid
            && ((vv >> 32) & 0xffff) == 0
            && ((vv >> 16) & 0xffff) as i16 > 0
        {
            return Ok(Some((side.cast_const(), ptr::null())));
        }
    }
    if node_may_raise_impl(side)?
        || native_ast::volatile(side.cast())? != 0
        || !native::upper_bool(24, root, side, 0, 0, 0, 0, 0)?
    {
        return Ok(None);
    }
    let mv = native::var_ptr(
        u64::from(relid),
        0,
        native_ast::expr_type(side.cast())?,
        native_ast::typmod(side.cast())?,
        native_ast::collation(side.cast())?,
        0,
    )?;
    Ok(Some((mv.cast_const(), side.cast_const())))
}
fn clause_has_later_dim(
    sh: *const CSiftAggJoinShape,
    clause: *const sift_abi::PgNode,
    relid: u32,
    at: i32,
) -> Result<bool, SiftError> {
    let vars = native::vars_ptr(clause as *mut _)?;
    let n = list_len(vars)?;
    let mut roles = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        let v = list_nth(vars, i)?;
        let vno = (pg_fields::var_info(v.cast()) & 0xffff) as u32;
        let r = if vno == relid {
            at
        } else {
            leaf::join_role(sh.cast_mut().cast(), v)? as i64 as i32
        };
        roles.push(r);
    }
    Ok(exists_rel_has_later_dim(&roles, at))
}
struct AddRelEquiKeysArgs<'a0> {
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    at: i32,
    relid: u32,
    sub_relid: u32,
    on_clauses: *mut PgList,
    base_clauses: &'a0 mut *mut PgList,
    is_left: bool,
}
fn add_rel_equi_keys(
    AddRelEquiKeysArgs {
        root,
        sh,
        at,
        relid,
        sub_relid,
        on_clauses,
        base_clauses,
        is_left,
    }: AddRelEquiKeysArgs<'_>,
) -> Result<bool, SiftError> {
    let jd_ptr = unsafe { &raw mut (*sh).dim[at as usize] };
    for i in 0..list_len(on_clauses.cast())? {
        let c = list_nth(on_clauses.cast(), i)?;
        let cl = u64_ptr::<c_void>(native::restriction_raw(c as *mut _)?[0]);
        let is_op = node_tag(cl.cast_const().cast())? == TAG_OPEXPR;
        let may_raise = node_may_raise_impl(cl.cast())?;
        let is_vol = native_ast::volatile(cl.cast())? != 0;
        let c_rels = native::varnos_ptr(root as *mut _, cl as *mut _)?;
        let singleton = bitmap(c_rels.cast()).membership() == BMS_SINGLETON
            && leaf::singleton_member(c_rels)? as u32 == relid;
        bms_free(c_rels)?;
        let (nargs, opno, icoll, coll_det, op_ok, a, b) = if is_op {
            let args = pg_fields::op_args(cl.cast()).cast::<c_void>();
            let na = list_len(args.cast_const().cast())?;
            let on = pg_fields::operator(cl.cast()) as u32;
            let ic = pg_fields::op_collation(cl.cast()) as u32;
            let cd = native::guc_bool(2, u64::from(ic))?;
            let ok = na == 2
                && on < FIRST_NORMAL_OID
                && cd
                && native::operand_bool(
                    22,
                    u64::from(on),
                    u64::from(expr_type(list_nth(args.cast_const().cast(), 0)?)?),
                    0,
                    ptr::null_mut(),
                )?;
            let (a0, a1) = if ok {
                (
                    list_nth(args.cast_const().cast(), 0)?,
                    list_nth(args.cast_const().cast(), 1)?,
                )
            } else {
                (ptr::null_mut(), ptr::null_mut())
            };
            (na, on, ic, cd, ok, a0, a1)
        } else {
            (0, 0, 0, false, false, ptr::null_mut(), ptr::null_mut())
        };
        let mut kvar: *const sift_abi::PgNode = ptr::null();
        let mut kexpr: *const sift_abi::PgNode = ptr::null();
        let (mut a_ok, mut b_ok) = (false, false);
        if !singleton && op_ok {
            let a_rels = native::varnos_ptr(root as *mut _, a as *mut _)?;
            let b_rels = native::varnos_ptr(root as *mut _, b as *mut _)?;
            if let Some((kv, ke)) = rel_key_side(root, a, a_rels.cast(), relid)? {
                kvar = kv;
                kexpr = ke;
                a_ok = true;
            } else if let Some((kv, ke)) = rel_key_side(root, b, b_rels.cast(), relid)? {
                kvar = kv;
                kexpr = ke;
                b_ok = true;
            }
            bms_free(a_rels)?;
            bms_free(b_rels)?;
        }
        let has_later = !is_left
            && !singleton
            && !a_ok
            && !b_ok
            && clause_has_later_dim(sh, cl.cast_const().cast(), relid, at)?;
        let act = classify_exists_rel_clause(
            sift_planner::exists_rel_plan::ClassifyExistsRelClauseArgs {
                is_singleton_rel: singleton,
                may_raise,
                is_volatile: is_vol,
                is_op_expr: is_op,
                nargs,
                opno,
                opretset: false,
                coll_det,
                hashjoinable: op_ok,
                a_key_ok: a_ok,
                b_key_ok: b_ok,
                is_left,
                has_later_dim: has_later,
            },
        );
        match act {
            EXISTS_REL_ACT_PUSH_BASE => {
                let remapped = copy_object(cl.cast_const().cast())?;
                let vars = native::vars_ptr(remapped as *mut _)?;
                for j in 0..list_len(vars)? {
                    let v = list_nth(vars, j)?;
                    remap_var(v, Some(u64::from(sub_relid)), None, None);
                }
                let ri = native::change_ptr(root, 8, remapped, 0)?;
                *base_clauses = list_append(*base_clauses, ri)?;
            }
            EXISTS_REL_ACT_EQUI_A | EXISTS_REL_ACT_EQUI_B => {
                let is_a = act == EXISTS_REL_ACT_EQUI_A;
                let eff_op = if is_a {
                    opno
                } else {
                    native_ast::commutator(u32::from(opno))? as u32
                };
                let probe = if is_a { b } else { a };
                let role = leaf::expression_role(sh.cast(), probe)? as i64 as i32;
                let p_var = node_tag(probe)? == TAG_VAR;
                let p_ok = p_var || native::upper_bool(24, root, probe, 0, 0, 0, 0, 0)?;
                if exists_rel_probe_ok(eff_op, role, at, p_var, p_ok)
                    && native::upper_bool(
                        12,
                        jd_ptr.cast::<c_void>(),
                        probe,
                        kvar.cast_mut(),
                        kexpr.cast_mut(),
                        u64::from(eff_op),
                        u64::from(icoll),
                        0,
                    )?
                {
                    continue;
                }
                let mor = exists_rel_match_or_resid(
                    may_raise,
                    is_vol,
                    is_left,
                    !is_left && clause_has_later_dim(sh, cl.cast_const().cast(), relid, at)?,
                );
                if mor == EXISTS_REL_ACT_REJECT {
                    return Ok(false);
                }
                if mor == EXISTS_REL_ACT_ADD_ON {
                    unsafe { (*jd_ptr).on = list_append((*jd_ptr).on, c)? };
                }
            }
            EXISTS_REL_ACT_ADD_ON => {
                unsafe { (*jd_ptr).on = list_append((*jd_ptr).on, c)? };
            }
            EXISTS_REL_ACT_SKIP_LATER_DIM => {}
            _ => return Ok(false),
        }
    }
    Ok(unsafe { (*jd_ptr).nkeys } > 0)
}
#[derive(Debug)]
pub struct ExistsPlainRelDimImplArgs {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub sub_home: *mut sift_abi::PgNode,
    pub rel: *mut sift_abi::PgNode,
    pub relid: u32,
    pub on_clauses: *mut PgList,
    pub base_clauses: *mut PgList,
    pub resid_out: *mut *mut PgList,
    pub sh: *mut CSiftAggJoinShape,
    pub at: c_int,
    pub is_left: bool,
    pub ndims: c_int,
}
pub fn exists_plain_rel_dim_impl(
    ExistsPlainRelDimImplArgs {
        root,
        sub_home,
        rel,
        relid,
        on_clauses,
        mut base_clauses,
        resid_out,
        sh,
        at,
        is_left,
        ndims,
    }: ExistsPlainRelDimImplArgs,
) -> Result<bool, SiftError> {
    let r_id = native::rel_info_raw(rel as *mut _)?[0] as u32;
    let rte = native::rte_ptr(sub_home as *mut _, u64::from(r_id))?;
    let rw = fields::rte((rte).cast());
    if rw[0] != u64::from(RTE_RELATION)
        || (rw[2] & 4) != 0
        || (rw[2] & 8) != 0
        || (rw[2] & 16) != 0
        || native_ast::volatile(base_clauses.cast())? != 0
        || !add_rel_equi_keys(AddRelEquiKeysArgs {
            root,
            sh,
            at,
            relid,
            sub_relid: r_id,
            on_clauses,
            base_clauses: &mut base_clauses,
            is_left,
        })?
    {
        return Ok(false);
    }
    let mut qlist: *mut PgList = ptr::null_mut();
    for i in 0..list_len(base_clauses.cast())? {
        let cl = u64_ptr::<c_void>(native::restriction_raw(list_nth(base_clauses.cast(), i)?)?[0]);
        let Some(q) = remap_single_var(cl.cast(), r_id)? else {
            return Ok(false);
        };
        qlist = list_append(qlist, q)?;
    }
    let quals = if qlist.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(native_ast::explicit(qlist.cast())?)
    };
    let tbl = native::close_ptr(0, rw[1], ACCESS_SHARE_LOCK as u64)?;
    let tw = native::close_raw(4, tbl, 0)?;
    let natts = tw[1] as i32;
    let desc = tw[2] as usize as *mut sift_abi::PgNode;
    let mut tlist: *mut PgList = ptr::null_mut();
    for att in 1..=natts {
        let aw = native::close_raw(5, desc, att as u64)?;
        let ex = if aw[1] != 0 {
            native::operand_ptr(
                16,
                u64::from(INT4OID),
                -1i32 as i64 as u64,
                0,
                ptr::null_mut(),
            )?
        } else {
            let tm_c = native::atttype_raw(rw[1], att as u64)?;
            native::var_ptr(1, att as u64, tm_c[0], tm_c[1], tm_c[2], 0)?
        };
        let aname = if aw[1] != 0 {
            ptr::null_mut::<sift_abi::PgNode>()
        } else {
            (leaf::attribute_name(desc, att as u64)?).cast()
        };
        let te = native::state_ptr(ex, 8, att as u64, aname.cast(), 0)?;
        tlist = list_append(tlist, te)?;
    }
    leaf::close_table(tbl, NO_LOCK as u64)?;
    let qrte = copy_object(rte)?;
    fd_set(qrte, FD_RANGETBLENTRY_INFROMCL, 1);
    let perms = if rw[3] > 0 {
        fd_set(qrte, FD_RANGETBLENTRY_PERMINFOINDEX, 1);
        let sp = fields::planner((sub_home).cast())[1];
        let rps =
            u64_ptr::<c_void>(fields::query((sp as usize as *const sift_abi::PgNode).cast())[2]);
        list_append(
            ptr::null_mut(),
            copy_object(list_nth(rps.cast_const().cast(), (rw[3] as i32) - 1)?)?,
        )?
    } else {
        fd_set(qrte, FD_RANGETBLENTRY_PERMINFOINDEX, 0);
        ptr::null_mut()
    };
    let dq = native::upper_ptr(15, qrte, perms, quals, tlist, 0, 0, 0)?;
    let alias = leaf::alias_name(rte)?;
    let sub = native::join_path_ptr(9, root, dq, alias, 0, 0, 0, 0, 0)?;
    if sub.is_null() {
        leaf::report(
            0,
            2,
            c"plain relation lookup child has no plan"
                .as_ptr()
                .cast_mut()
                .cast(),
        )?;
        return Ok(false);
    }
    if planned_query_may_raise_impl(sub.cast())? {
        leaf::report(
            1,
            1,
            c"plain relation lookup subquery may raise"
                .as_ptr()
                .cast_mut()
                .cast(),
        )?;
        return Ok(false);
    }
    let fw = native::upper_raw(4, sub, 1, 0, 0, 0, 0, 0)?;
    let subpath = u64_ptr::<c_void>(fw[2]);
    if subpath.is_null() {
        leaf::report(
            0,
            2,
            c"plain relation lookup child has no path"
                .as_ptr()
                .cast_mut()
                .cast(),
        )?;
        return Ok(false);
    }
    let target = native::upper_ptr(5, 0, 0, 0, 0, 0, 0, 0)?;
    let rt_exprs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[1]);
    for i in 0..list_len(rt_exprs.cast_const().cast())? {
        let n = list_nth(rt_exprs.cast_const().cast(), i)?;
        if node_tag(n)? != TAG_VAR || ((pg_fields::var_info(n.cast()) >> 16) & 0xffff) as i16 <= 0 {
            return Ok(false);
        }
        let col = copy_object(n)?;
        remap_var(col, Some(u64::from(relid)), None, None);
        leaf::add_new_column(target, col)?;
    }
    let jd = unsafe { &mut (*sh).dim[at as usize] };
    for k in 0..(jd.nkeys.max(0) as usize) {
        if jd.kexpr[k].is_null() {
            leaf::add_new_column(target, copy_object(jd.key[k].cast())?)?;
        } else {
            let vars = native::vars_ptr(jd.kexpr[k].cast_mut().cast())?;
            for j in 0..list_len(vars)? {
                let v = list_nth(vars, j)?;
                let vv = pg_fields::var_info(v.cast());
                if (vv & 0xffff) as u32 == relid && ((vv >> 16) & 0xffff) as i16 > 0 {
                    leaf::add_new_column(target, copy_object(v)?)?;
                }
            }
        }
    }
    for i in 0..list_len(jd.on.cast())? {
        let cl = native::restriction_raw(list_nth(jd.on.cast(), i)?)?[0] as usize
            as *mut sift_abi::PgNode;
        let vars = native::vars_ptr(cl)?;
        for j in 0..list_len(vars)? {
            let v = list_nth(vars, j)?;
            let vv = pg_fields::var_info(v.cast());
            if (vv & 0xffff) as u32 == relid && ((vv >> 16) & 0xffff) as i16 > 0 {
                leaf::add_new_column(target, copy_object(v)?)?;
            }
        }
    }
    let jil = u64_ptr::<c_void>(
        native::make_raw(
            11,
            sub_home,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        )?[3],
    );
    let mut is_anti = false;
    for i in 0..list_len(jil.cast_const().cast())? {
        let sjw = leaf::node_parts(9, list_nth(jil.cast_const().cast(), i)?)?;
        if sjw[0] == JOIN_ANTI
            && bitmap(u64_ptr(sjw[2])).membership() == BMS_SINGLETON
            && leaf::singleton_member(sjw[2] as usize as *mut sift_abi::PgNode)? as u32 == r_id
        {
            is_anti = true;
            break;
        }
    }
    if is_anti {
        let mut anti_var: *mut sift_abi::PgNode = ptr::null_mut();
        let t2 = native::close_ptr(0, rw[1], ACCESS_SHARE_LOCK as u64)?;
        let t2w = native::close_raw(4, t2, 0)?;
        for att in 1..=(t2w[1] as i32) {
            let aw = native::close_raw(5, t2w[2], att as u64)?;
            if aw[1] == 0 && aw[2] != 0 {
                let tm_c = native::atttype_raw(rw[1], att as u64)?;
                anti_var =
                    native::var_ptr(u64::from(relid), att as u64, tm_c[0], tm_c[1], tm_c[2], 0)?;
                break;
            }
        }
        leaf::close_table(t2, NO_LOCK as u64)?;
        if anti_var.is_null()
            && jd.nkeys > 0
            && !jd.null_safe[0]
            && jd.kexpr[0].is_null()
            && !jd.key[0].is_null()
            && node_tag(jd.key[0].cast())? == TAG_VAR
        {
            anti_var = copy_object(jd.key[0].cast())?;
        }
        if anti_var.is_null() {
            return Ok(false);
        }
        leaf::add_new_column(target, copy_object(anti_var)?)?;
        let nt = native::make_ptr(8, 1, anti_var, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
        let ri = native::change_ptr(root, 8, nt, 0)?;
        unsafe { *resid_out = list_append(*resid_out, ri)? };
    }
    let dim = crate::ile::pg::make_subquery_dim_rel(root, rel, relid, target, sub)?;
    let spw = native::join_path_raw(2, subpath, 0, 0, 0, 0, 0, 0, 0)?;
    let g = pg_globals()?;
    let tot = exists_rel_subquery_cost(
        f64::from_bits(spw[4]),
        f64::from_bits(spw[5]),
        g.cpu_tuple_cost,
    );
    leaf::subquery_path(dim, subpath.cast_const().cast(), tot)?;
    let rrte = native::rte_ptr(root as *mut _, u64::from(relid))?;
    reset_subquery(rrte);
    jd.rel = dim.cast();
    jd.lateral = false;
    if !native::upper_bool(20, root, dim, ndims as u64, 0, 0, 0, 0)? {
        leaf::report(
            0,
            0,
            c"plain relation lookup dimension exceeds memory budget"
                .as_ptr()
                .cast_mut()
                .cast(),
        )?;
        return Ok(false);
    }
    Ok(true)
}
