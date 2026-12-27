//! Rust implementation of `agg_exec_lat_memo.c` (`lateral_memo` + `exists_rel`
//! plain u64::from(RTE_RELATION) dimension builder), backed by `sift_agg_vexpr::lateral_memo_ops`
//! and `sift_planner::exists_rel_plan`.

use super::native;
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, RTE_RELATION};
use crate::ile::leaf;
use crate::ile::pg::remap_var;
use crate::ile::pg::reset_subquery;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::{FD_RANGETBLENTRY_INFROMCL, FD_RANGETBLENTRY_PERMINFOINDEX};
use crate::plan::host::pg::bms_free;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_planner::exists_rel_plan::{
    EXISTS_REL_ACT_ADD_ON, EXISTS_REL_ACT_EQUI_A, EXISTS_REL_ACT_EQUI_B, EXISTS_REL_ACT_PUSH_BASE,
    EXISTS_REL_ACT_REJECT, EXISTS_REL_ACT_SKIP_LATER_DIM, classify_exists_rel_clause,
    exists_rel_has_later_dim, exists_rel_match_or_resid, exists_rel_probe_ok,
    exists_rel_subquery_cost,
};

use crate::hooks::pg_op;
use crate::ile_pg_entry;
use crate::plan::abi::join::CSiftAggJoinShape;

use super::safety::{node_may_raise_impl, planned_query_may_raise_impl};
use crate::abi::consts::{BMS_SINGLETON, JOIN_ANTI, PARAM_EXTERN};
use crate::ile::pg::MutAction;
use crate::ile::pg::TAG_ALT_SUBPLAN;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_PARAM;
use crate::ile::pg::TAG_PLACEHOLDER_VAR;
use crate::ile::pg::TAG_SUBPLAN;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::copy_object;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_append;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::pg_globals;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::tree_mutate;
use crate::ile::pg::u64_ptr;

fn remap_single_var(n: *mut c_void, from: u32) -> Result<Option<*mut c_void>, SiftError> {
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
                let vv = pg_op(10, ptr_u64(v), 0, 0)?;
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
                if (pg_op(19, ptr_u64(cur), 0, 0)? & 0xff) as u32 == PARAM_EXTERN {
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
    side: *mut c_void,
    srels: *mut sift_abi::PgBitmapset,
    relid: u32,
) -> Result<Option<(*const c_void, *const c_void)>, SiftError> {
    if bitmap(srels).membership() != BMS_SINGLETON
        || leaf::singleton_member(ptr_u64(srels))? as u32 != relid
    {
        return Ok(None);
    }
    if node_tag(side)? == TAG_VAR {
        let vv = pg_op(10, ptr_u64(side), 0, 0)?;
        if (vv & 0xffff) as u32 == relid
            && ((vv >> 32) & 0xffff) == 0
            && ((vv >> 16) & 0xffff) as i16 > 0
        {
            return Ok(Some((side.cast_const(), ptr::null())));
        }
    }
    if node_may_raise_impl(side)?
        || pg_op(8, ptr_u64(side), 0, 0)? != 0
        || !native::upper_bool(24, ptr_u64(root), ptr_u64(side), 0, 0, 0, 0, 0)?
    {
        return Ok(None);
    }
    let mv = native::var_ptr(
        u64::from(relid),
        0,
        pg_op(6, ptr_u64(side), 0, 0)?,
        pg_op(6, ptr_u64(side), 0, 1)?,
        pg_op(6, ptr_u64(side), 0, 2)?,
        0,
    )?;
    Ok(Some((mv.cast_const(), side.cast_const())))
}

fn clause_has_later_dim(
    sh: *const CSiftAggJoinShape,
    clause: *const c_void,
    relid: u32,
    at: i32,
) -> Result<bool, SiftError> {
    let vars = native::vars_ptr(clause as *mut _)?;
    let n = list_len(vars)?;
    let mut roles = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        let v = list_nth(vars, i)?;
        let vno = (pg_op(10, ptr_u64(v), 0, 0)? & 0xffff) as u32;
        let r = if vno == relid {
            at
        } else {
            leaf::join_role(ptr_u64(sh), ptr_u64(v))? as i64 as i32
        };
        roles.push(r);
    }
    Ok(exists_rel_has_later_dim(&roles, at))
}

fn add_rel_equi_keys(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
    at: i32,
    relid: u32,
    sub_relid: u32,
    on_clauses: *mut sift_abi::PgList,
    base_clauses: &mut *mut sift_abi::PgList,
    is_left: bool,
) -> Result<bool, SiftError> {
    // SAFETY: `sh` is valid and `at < 16`.
    let jd_ptr = unsafe { &raw mut (*sh).dim[at as usize] };
    for i in 0..list_len(on_clauses.cast())? {
        let c = list_nth(on_clauses.cast(), i)?;
        let cl = u64_ptr::<c_void>(native::restriction_raw(c as *mut _)?[0]);
        let is_op = node_tag(cl)? == TAG_OPEXPR;
        let may_raise = node_may_raise_impl(cl)?;
        let is_vol = pg_op(8, ptr_u64(cl), 0, 0)? != 0;
        let c_rels = native::varnos_ptr(root as *mut _, cl as *mut _)?;
        let singleton = bitmap(c_rels.cast()).membership() == BMS_SINGLETON
            && leaf::singleton_member(ptr_u64(c_rels))? as u32 == relid;
        bms_free(c_rels)?;
        let (nargs, opno, icoll, coll_det, op_ok, a, b) = if is_op {
            let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(cl), 0, 1)?);
            let na = list_len(args)?;
            let on = pg_op(12, ptr_u64(cl), 0, 0)? as u32;
            let ic = pg_op(12, ptr_u64(cl), 0, 2)? as u32;
            let cd = native::guc_bool(2, u64::from(ic))?;
            let ok = na == 2
                && on < FIRST_NORMAL_OID
                && cd
                && native::operand_bool(
                    22,
                    u64::from(on),
                    u64::from(expr_type(list_nth(args, 0)?)?),
                    0,
                    core::ptr::null_mut(),
                )?;
            let (a0, a1) = if ok {
                (list_nth(args, 0)?, list_nth(args, 1)?)
            } else {
                (ptr::null_mut(), ptr::null_mut())
            };
            (na, on, ic, cd, ok, a0, a1)
        } else {
            (0, 0, 0, false, false, ptr::null_mut(), ptr::null_mut())
        };
        let mut kvar: *const c_void = ptr::null();
        let mut kexpr: *const c_void = ptr::null();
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
        let has_later =
            !is_left && !singleton && !a_ok && !b_ok && clause_has_later_dim(sh, cl, relid, at)?;
        let act = classify_exists_rel_clause(
            singleton, may_raise, is_vol, is_op, nargs, opno, false, coll_det, op_ok, a_ok, b_ok,
            is_left, has_later,
        );
        match act {
            EXISTS_REL_ACT_PUSH_BASE => {
                let remapped = copy_object(cl)?;
                let vars = native::vars_ptr(remapped as *mut _)?;
                for j in 0..list_len(vars)? {
                    let v = list_nth(vars, j)?;
                    remap_var(v, Some(u64::from(sub_relid)), None, None);
                }
                let ri = native::change_ptr(ptr_u64(root), 8, ptr_u64(remapped), 0)?;
                *base_clauses = list_append(*base_clauses, ri)?;
            }
            EXISTS_REL_ACT_EQUI_A | EXISTS_REL_ACT_EQUI_B => {
                let is_a = act == EXISTS_REL_ACT_EQUI_A;
                let eff_op = if is_a {
                    opno
                } else {
                    pg_op(25, u64::from(opno), 0, 12)? as u32
                };
                let probe = if is_a { b } else { a };
                let role = leaf::expression_role(sh.cast(), probe)? as i64 as i32;
                let p_var = node_tag(probe)? == TAG_VAR;
                let p_ok =
                    p_var || native::upper_bool(24, ptr_u64(root), ptr_u64(probe), 0, 0, 0, 0, 0)?;
                if exists_rel_probe_ok(eff_op, role, at, p_var, p_ok)
                    && native::upper_bool(
                        12,
                        ptr_u64(jd_ptr),
                        ptr_u64(probe),
                        ptr_u64(kvar),
                        ptr_u64(kexpr),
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
                    !is_left && clause_has_later_dim(sh, cl, relid, at)?,
                );
                if mor == EXISTS_REL_ACT_REJECT {
                    return Ok(false);
                }
                if mor == EXISTS_REL_ACT_ADD_ON {
                    // SAFETY: `jd_ptr` is valid.
                    unsafe { (*jd_ptr).on = list_append((*jd_ptr).on, c)? };
                }
            }
            EXISTS_REL_ACT_ADD_ON => {
                // SAFETY: `jd_ptr` is valid.
                unsafe { (*jd_ptr).on = list_append((*jd_ptr).on, c)? };
            }
            EXISTS_REL_ACT_SKIP_LATER_DIM => {}
            _ => return Ok(false),
        }
    }
    // SAFETY: `jd_ptr` is valid.
    Ok(unsafe { (*jd_ptr).nkeys } > 0)
}

pub fn exists_plain_rel_dim_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sub_home: *mut c_void,
    rel: *mut c_void,
    relid: u32,
    on_clauses: *mut sift_abi::PgList,
    mut base_clauses: *mut sift_abi::PgList,
    resid_out: *mut *mut sift_abi::PgList,
    sh: *mut CSiftAggJoinShape,
    at: c_int,
    is_left: bool,
    ndims: c_int,
) -> Result<bool, SiftError> {
    let r_id = native::rel_info_raw(rel as *mut _)?[0] as u32;
    let rte = native::rte_ptr(sub_home as *mut _, u64::from(r_id))?;
    let rw = fields::rte(ptr_u64(rte));
    if rw[0] != u64::from(RTE_RELATION)
        || (rw[2] & 4) != 0
        || (rw[2] & 8) != 0
        || (rw[2] & 16) != 0
        || pg_op(8, ptr_u64(base_clauses), 0, 0)? != 0
        || !add_rel_equi_keys(
            root,
            sh,
            at,
            relid,
            r_id,
            on_clauses,
            &mut base_clauses,
            is_left,
        )?
    {
        return Ok(false);
    }
    let mut qlist: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(base_clauses.cast())? {
        let cl = u64_ptr::<c_void>(
            native::restriction_raw((ptr_u64(list_nth(base_clauses.cast(), i)?)) as *mut _)?[0],
        );
        let Some(q) = remap_single_var(cl, r_id)? else {
            return Ok(false);
        };
        qlist = list_append(qlist, q)?;
    }
    let quals = if qlist.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(qlist), 0, 1)?)
    };
    let tbl = native::close_ptr(0, rw[1], ACCESS_SHARE_LOCK as u64)?;
    let tw = native::close_raw(4, ptr_u64(tbl), 0)?;
    let natts = tw[1] as i32;
    let desc = tw[2];
    let mut tlist: *mut sift_abi::PgList = ptr::null_mut();
    for att in 1..=natts {
        let aw = native::close_raw(5, desc, att as u64)?;
        let ex = if aw[1] != 0 {
            native::operand_ptr(
                16,
                u64::from(INT4OID),
                -1i32 as i64 as u64,
                0,
                core::ptr::null_mut(),
            )?
        } else {
            let tm_c = native::atttype_raw(rw[1], att as u64)?;
            native::var_ptr(1, att as u64, tm_c[0], tm_c[1], tm_c[2], 0)?
        };
        let aname = if aw[1] != 0 {
            0
        } else {
            leaf::attribute_name(desc, att as u64)?
        };
        let te = native::state_ptr(ptr_u64(ex), 8, att as u64, aname, 0)?;
        tlist = list_append(tlist, te)?;
    }
    leaf::close_table(tbl, NO_LOCK as u64)?;
    let qrte = copy_object(rte)?;
    fd_set(qrte, FD_RANGETBLENTRY_INFROMCL, 1);
    let perms = if rw[3] > 0 {
        fd_set(qrte, FD_RANGETBLENTRY_PERMINFOINDEX, 1);
        let sp = fields::planner(ptr_u64(sub_home))[1];
        let rps = u64_ptr::<c_void>(fields::query(sp)[2]);
        list_append(
            ptr::null_mut(),
            copy_object(list_nth(rps, (rw[3] as i32) - 1)?)?,
        )?
    } else {
        fd_set(qrte, FD_RANGETBLENTRY_PERMINFOINDEX, 0);
        ptr::null_mut()
    };
    let dq = native::upper_ptr(
        15,
        ptr_u64(qrte),
        ptr_u64(perms),
        ptr_u64(quals),
        ptr_u64(tlist),
        0,
        0,
        0,
    )?;
    let alias = leaf::alias_name(rte)?;
    let sub = native::join_path_ptr(9, ptr_u64(root), ptr_u64(dq), alias, 0, 0, 0, 0, 0)?;
    if sub.is_null() {
        leaf::report(
            0,
            2,
            c"plain relation lookup child has no plan".as_ptr() as usize as u64,
        )?;
        return Ok(false);
    }
    if planned_query_may_raise_impl(sub.cast())? {
        leaf::report(
            1,
            1,
            c"plain relation lookup subquery may raise".as_ptr() as usize as u64,
        )?;
        return Ok(false);
    }
    let fw = native::upper_raw(4, ptr_u64(sub), 1, 0, 0, 0, 0, 0)?;
    let subpath = u64_ptr::<c_void>(fw[2]);
    if subpath.is_null() {
        leaf::report(
            0,
            2,
            c"plain relation lookup child has no path".as_ptr() as usize as u64,
        )?;
        return Ok(false);
    }
    let target = native::upper_ptr(5, 0, 0, 0, 0, 0, 0, 0)?;
    let rt_exprs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[1]);
    for i in 0..list_len(rt_exprs)? {
        let n = list_nth(rt_exprs, i)?;
        if node_tag(n)? != TAG_VAR || ((pg_op(10, ptr_u64(n), 0, 0)? >> 16) & 0xffff) as i16 <= 0 {
            return Ok(false);
        }
        let col = copy_object(n)?;
        remap_var(col, Some(u64::from(relid)), None, None);
        leaf::add_new_column(target, col)?;
    }
    // SAFETY: `sh` is valid and `at < 16`.
    let jd = unsafe { &mut (*sh).dim[at as usize] };
    for k in 0..(jd.nkeys.max(0) as usize) {
        if jd.kexpr[k].is_null() {
            leaf::add_new_column(target, copy_object(jd.key[k])?)?;
        } else {
            let vars = native::vars_ptr((ptr_u64(jd.kexpr[k])) as *mut _)?;
            for j in 0..list_len(vars)? {
                let v = list_nth(vars, j)?;
                let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                if (vv & 0xffff) as u32 == relid && ((vv >> 16) & 0xffff) as i16 > 0 {
                    leaf::add_new_column(target, copy_object(v)?)?;
                }
            }
        }
    }
    for i in 0..list_len(jd.on.cast())? {
        let cl = native::restriction_raw((ptr_u64(list_nth(jd.on.cast(), i)?)) as *mut _)?[0];
        let vars = native::vars_ptr(cl as *mut _)?;
        for j in 0..list_len(vars)? {
            let v = list_nth(vars, j)?;
            let vv = pg_op(10, ptr_u64(v), 0, 0)?;
            if (vv & 0xffff) as u32 == relid && ((vv >> 16) & 0xffff) as i16 > 0 {
                leaf::add_new_column(target, copy_object(v)?)?;
            }
        }
    }
    let jil = u64_ptr::<c_void>(native::make_raw(11, ptr_u64(sub_home), 0, 0, 0, 0, 0, 0, 0)?[3]);
    let mut is_anti = false;
    for i in 0..list_len(jil)? {
        let sjw = native::make_raw(9, ptr_u64(list_nth(jil, i)?), 0, 0, 0, 0, 0, 0, 0)?;
        if sjw[0] == JOIN_ANTI
            && bitmap(u64_ptr(sjw[2])).membership() == BMS_SINGLETON
            && leaf::singleton_member(sjw[2])? as u32 == r_id
        {
            is_anti = true;
            break;
        }
    }
    if is_anti {
        let mut anti_var: *mut c_void = ptr::null_mut();
        let t2 = native::close_ptr(0, rw[1], ACCESS_SHARE_LOCK as u64)?;
        let t2w = native::close_raw(4, ptr_u64(t2), 0)?;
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
            && node_tag(jd.key[0])? == TAG_VAR
        {
            anti_var = copy_object(jd.key[0])?;
        }
        if anti_var.is_null() {
            return Ok(false);
        }
        leaf::add_new_column(target, copy_object(anti_var)?)?;
        let nt = native::make_ptr(8, 1, ptr_u64(anti_var), 0, 0, 0, 0, 0, 0)?;
        let ri = native::change_ptr(ptr_u64(root), 8, ptr_u64(nt), 0)?;
        // SAFETY: `resid_out` is writable.
        unsafe { *resid_out = list_append(*resid_out, ri)? };
    }
    let dim = crate::ile::pg::make_subquery_dim_rel(root, rel, relid, target, sub)?;
    let spw = native::join_path_raw(2, ptr_u64(subpath), 0, 0, 0, 0, 0, 0, 0)?;
    let g = pg_globals()?;
    let tot = exists_rel_subquery_cost(
        f64::from_bits(spw[4]),
        f64::from_bits(spw[5]),
        g.cpu_tuple_cost,
    );
    leaf::subquery_path(dim, subpath, tot)?;
    let rrte = native::rte_ptr(root as *mut _, u64::from(relid))?;
    reset_subquery(rrte);
    jd.rel = dim;
    jd.lateral = false;
    if !native::upper_bool(20, ptr_u64(root), ptr_u64(dim), ndims as u64, 0, 0, 0, 0)? {
        leaf::report(
            0,
            0,
            c"plain relation lookup dimension exceeds memory budget".as_ptr() as usize as u64,
        )?;
        return Ok(false);
    }
    Ok(true)
}

pub unsafe fn sift_agg_exists_plain_rel_dim(
    root: *mut sift_abi::HostPlannerInfo,
    sub_home: *mut c_void,
    rel: *mut c_void,
    relid: u32,
    on_clauses: *mut sift_abi::PgList,
    base_clauses: *mut sift_abi::PgList,
    resid_out: *mut *mut sift_abi::PgList,
    sh: *mut CSiftAggJoinShape,
    at: c_int,
    is_left: bool,
    ndims: c_int,
) -> bool {
    ile_pg_entry!(false, {
        exists_plain_rel_dim_impl(
            root,
            sub_home,
            rel,
            relid,
            on_clauses,
            base_clauses,
            resid_out,
            sh,
            at,
            is_left,
            ndims,
        )
    })
}
