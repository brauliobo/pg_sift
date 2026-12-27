//! Rust implementation of `agg_exec_lat_memo.c` (`lateral_memo` + `exists_rel`
//! plain u64::from(RTE_RELATION) dimension builder), backed by `sift_agg_vexpr::lateral_memo_ops`
//! and `sift_planner::exists_rel_plan`.

use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, RTE_RELATION};
use crate::ile::pg_leaf::{remap_var, reset_subquery};
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::{FD_RANGETBLENTRY_INFROMCL, FD_RANGETBLENTRY_PERMINFOINDEX};
use crate::plan::host::pg_leaf::bms_free;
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

use super::pg_leaf::{
    MutAction, TAG_OPEXPR, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_VAR, copy_object, expr_type, ile_op,
    ile_op_bool, ile_op_ptr, ile_op_raw, list_append, list_len, list_nth, node_tag, pg_globals,
    ptr_u64, tree_mutate, u64_ptr,
};
use super::pg_leaf::{TAG_ALT_SUBPLAN, TAG_SUBPLAN};
use super::safety::{node_may_raise_impl, planned_query_may_raise_impl};
use crate::abi::consts::{BMS_SINGLETON, JOIN_ANTI, PARAM_EXTERN};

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
    srels: *mut c_void,
    relid: u32,
) -> Result<Option<(*const c_void, *const c_void)>, SiftError> {
    if bitmap(srels).membership() != BMS_SINGLETON
        || ile_op(40, &[ptr_u64(srels), 4])? as u32 != relid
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
        || !ile_op_bool(227, &[24, ptr_u64(root), ptr_u64(side)])?
    {
        return Ok(None);
    }
    let mv = ile_op_ptr(
        11,
        &[
            u64::from(relid),
            0,
            pg_op(6, ptr_u64(side), 0, 0)?,
            pg_op(6, ptr_u64(side), 0, 1)?,
            pg_op(6, ptr_u64(side), 0, 2)?,
            0,
        ],
    )?;
    Ok(Some((mv.cast_const(), side.cast_const())))
}

fn clause_has_later_dim(
    sh: *const CSiftAggJoinShape,
    clause: *const c_void,
    relid: u32,
    at: i32,
) -> Result<bool, SiftError> {
    let vars = ile_op_ptr(25, &[ptr_u64(clause)])?;
    let n = list_len(vars)?;
    let mut roles = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        let v = list_nth(vars, i)?;
        let vno = (pg_op(10, ptr_u64(v), 0, 0)? & 0xffff) as u32;
        let r = if vno == relid {
            at
        } else {
            ile_op(227, &[8, ptr_u64(sh), ptr_u64(v)])? as i64 as i32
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
    on_clauses: *mut c_void,
    base_clauses: &mut *mut c_void,
    is_left: bool,
) -> Result<bool, SiftError> {
    // SAFETY: `sh` is valid and `at < 16`.
    let jd_ptr = unsafe { &raw mut (*sh).dim[at as usize] };
    for i in 0..list_len(on_clauses)? {
        let c = list_nth(on_clauses, i)?;
        let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(c)])?[0]);
        let is_op = node_tag(cl)? == TAG_OPEXPR;
        let may_raise = node_may_raise_impl(cl)?;
        let is_vol = pg_op(8, ptr_u64(cl), 0, 0)? != 0;
        let c_rels = ile_op_ptr(26, &[ptr_u64(root), ptr_u64(cl)])?;
        let singleton = bitmap(c_rels).membership() == BMS_SINGLETON
            && ile_op(40, &[ptr_u64(c_rels), 4])? as u32 == relid;
        bms_free(c_rels)?;
        let (nargs, opno, icoll, coll_det, op_ok, a, b) = if is_op {
            let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(cl), 0, 1)?);
            let na = list_len(args)?;
            let on = pg_op(12, ptr_u64(cl), 0, 0)? as u32;
            let ic = pg_op(12, ptr_u64(cl), 0, 2)? as u32;
            let cd = ile_op_bool(109, &[2, u64::from(ic)])?;
            let ok = na == 2
                && on < FIRST_NORMAL_OID
                && cd
                && ile_op_bool(
                    44,
                    &[22, u64::from(on), u64::from(expr_type(list_nth(args, 0)?)?)],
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
            let a_rels = ile_op_ptr(26, &[ptr_u64(root), ptr_u64(a)])?;
            let b_rels = ile_op_ptr(26, &[ptr_u64(root), ptr_u64(b)])?;
            if let Some((kv, ke)) = rel_key_side(root, a, a_rels, relid)? {
                kvar = kv;
                kexpr = ke;
                a_ok = true;
            } else if let Some((kv, ke)) = rel_key_side(root, b, b_rels, relid)? {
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
                let vars = ile_op_ptr(25, &[ptr_u64(remapped)])?;
                for j in 0..list_len(vars)? {
                    let v = list_nth(vars, j)?;
                    remap_var(v, Some(u64::from(sub_relid)), None, None);
                }
                let ri = ile_op_ptr(40, &[ptr_u64(root), 8, ptr_u64(remapped)])?;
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
                let role = ile_op(227, &[9, ptr_u64(sh), ptr_u64(probe)])? as i64 as i32;
                let p_var = node_tag(probe)? == TAG_VAR;
                let p_ok = p_var || ile_op_bool(227, &[24, ptr_u64(root), ptr_u64(probe)])?;
                if exists_rel_probe_ok(eff_op, role, at, p_var, p_ok)
                    && ile_op_bool(
                        227,
                        &[
                            12,
                            ptr_u64(jd_ptr),
                            ptr_u64(probe),
                            ptr_u64(kvar),
                            ptr_u64(kexpr),
                            u64::from(eff_op),
                            u64::from(icoll),
                            0,
                        ],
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
    on_clauses: *mut c_void,
    mut base_clauses: *mut c_void,
    resid_out: *mut *mut c_void,
    sh: *mut CSiftAggJoinShape,
    at: c_int,
    is_left: bool,
    ndims: c_int,
) -> Result<bool, SiftError> {
    let r_id = ile_op_raw(204, &[ptr_u64(rel)])?[0] as u32;
    let rte = ile_op_ptr(207, &[ptr_u64(sub_home), u64::from(r_id)])?;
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
    let mut qlist: *mut c_void = ptr::null_mut();
    for i in 0..list_len(base_clauses)? {
        let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(base_clauses, i)?)])?[0]);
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
    let tbl = ile_op_ptr(411, &[0, rw[1], (ACCESS_SHARE_LOCK as u64)])?;
    let tw = ile_op_raw(411, &[4, ptr_u64(tbl)])?;
    let natts = tw[1] as i32;
    let desc = tw[2];
    let mut tlist: *mut c_void = ptr::null_mut();
    for att in 1..=natts {
        let aw = ile_op_raw(411, &[5, desc, att as u64])?;
        let ex = if aw[1] != 0 {
            ile_op_ptr(44, &[16, u64::from(INT4OID), -1i32 as i64 as u64, 0])?
        } else {
            let tm_c = ile_op_raw(105, &[rw[1], att as u64])?;
            ile_op_ptr(11, &[1, att as u64, tm_c[0], tm_c[1], tm_c[2], 0])?
        };
        let aname = if aw[1] != 0 {
            0
        } else {
            ile_op(47, &[desc, att as u64])?
        };
        let te = ile_op_ptr(41, &[ptr_u64(ex), 8, att as u64, aname, 0])?;
        tlist = list_append(tlist, te)?;
    }
    ile_op(411, &[1, ptr_u64(tbl), (NO_LOCK as u64)])?;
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
    let dq = ile_op_ptr(
        227,
        &[
            15,
            ptr_u64(qrte),
            ptr_u64(perms),
            ptr_u64(quals),
            ptr_u64(tlist),
        ],
    )?;
    let alias = ile_op(39, &[ptr_u64(rte), 6])?;
    let sub = ile_op_ptr(225, &[9, ptr_u64(root), ptr_u64(dq), alias])?;
    if sub.is_null() {
        ile_op(
            227,
            &[
                6,
                0,
                2,
                c"plain relation lookup child has no plan".as_ptr() as usize as u64,
            ],
        )?;
        return Ok(false);
    }
    if planned_query_may_raise_impl(sub.cast())? {
        ile_op(
            227,
            &[
                6,
                1,
                1,
                c"plain relation lookup subquery may raise".as_ptr() as usize as u64,
            ],
        )?;
        return Ok(false);
    }
    let fw = ile_op_raw(227, &[4, ptr_u64(sub), 1])?;
    let subpath = u64_ptr::<c_void>(fw[2]);
    if subpath.is_null() {
        ile_op(
            227,
            &[
                6,
                0,
                2,
                c"plain relation lookup child has no path".as_ptr() as usize as u64,
            ],
        )?;
        return Ok(false);
    }
    let target = ile_op_ptr(227, &[5, 0])?;
    let rt_exprs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(rel)])?[1]);
    for i in 0..list_len(rt_exprs)? {
        let n = list_nth(rt_exprs, i)?;
        if node_tag(n)? != TAG_VAR || ((pg_op(10, ptr_u64(n), 0, 0)? >> 16) & 0xffff) as i16 <= 0 {
            return Ok(false);
        }
        let col = copy_object(n)?;
        remap_var(col, Some(u64::from(relid)), None, None);
        ile_op(227, &[5, 2, ptr_u64(target), ptr_u64(col)])?;
    }
    // SAFETY: `sh` is valid and `at < 16`.
    let jd = unsafe { &mut (*sh).dim[at as usize] };
    for k in 0..(jd.nkeys.max(0) as usize) {
        if jd.kexpr[k].is_null() {
            ile_op(
                227,
                &[5, 2, ptr_u64(target), ptr_u64(copy_object(jd.key[k])?)],
            )?;
        } else {
            let vars = ile_op_ptr(25, &[ptr_u64(jd.kexpr[k])])?;
            for j in 0..list_len(vars)? {
                let v = list_nth(vars, j)?;
                let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                if (vv & 0xffff) as u32 == relid && ((vv >> 16) & 0xffff) as i16 > 0 {
                    ile_op(227, &[5, 2, ptr_u64(target), ptr_u64(copy_object(v)?)])?;
                }
            }
        }
    }
    for i in 0..list_len(jd.on)? {
        let cl = ile_op_raw(19, &[ptr_u64(list_nth(jd.on, i)?)])?[0];
        let vars = ile_op_ptr(25, &[cl])?;
        for j in 0..list_len(vars)? {
            let v = list_nth(vars, j)?;
            let vv = pg_op(10, ptr_u64(v), 0, 0)?;
            if (vv & 0xffff) as u32 == relid && ((vv >> 16) & 0xffff) as i16 > 0 {
                ile_op(227, &[5, 2, ptr_u64(target), ptr_u64(copy_object(v)?)])?;
            }
        }
    }
    let jil = u64_ptr::<c_void>(ile_op_raw(45, &[11, ptr_u64(sub_home)])?[3]);
    let mut is_anti = false;
    for i in 0..list_len(jil)? {
        let sjw = ile_op_raw(45, &[9, ptr_u64(list_nth(jil, i)?)])?;
        if sjw[0] == JOIN_ANTI
            && bitmap(u64_ptr(sjw[2])).membership() == BMS_SINGLETON
            && ile_op(40, &[sjw[2], 4])? as u32 == r_id
        {
            is_anti = true;
            break;
        }
    }
    if is_anti {
        let mut anti_var: *mut c_void = ptr::null_mut();
        let t2 = ile_op_ptr(411, &[0, rw[1], (ACCESS_SHARE_LOCK as u64)])?;
        let t2w = ile_op_raw(411, &[4, ptr_u64(t2)])?;
        for att in 1..=(t2w[1] as i32) {
            let aw = ile_op_raw(411, &[5, t2w[2], att as u64])?;
            if aw[1] == 0 && aw[2] != 0 {
                let tm_c = ile_op_raw(105, &[rw[1], att as u64])?;
                anti_var = ile_op_ptr(
                    11,
                    &[u64::from(relid), att as u64, tm_c[0], tm_c[1], tm_c[2], 0],
                )?;
                break;
            }
        }
        ile_op(411, &[1, ptr_u64(t2), (NO_LOCK as u64)])?;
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
        ile_op(
            227,
            &[5, 2, ptr_u64(target), ptr_u64(copy_object(anti_var)?)],
        )?;
        let nt = ile_op_ptr(45, &[8, 1, ptr_u64(anti_var)])?;
        let ri = ile_op_ptr(40, &[ptr_u64(root), 8, ptr_u64(nt)])?;
        // SAFETY: `resid_out` is writable.
        unsafe { *resid_out = list_append(*resid_out, ri)? };
    }
    let dim = super::pg_leaf::make_subquery_dim_rel(root, rel, relid, target, sub)?;
    let spw = ile_op_raw(225, &[2, ptr_u64(subpath)])?;
    let g = pg_globals()?;
    let tot = exists_rel_subquery_cost(
        f64::from_bits(spw[4]),
        f64::from_bits(spw[5]),
        g.cpu_tuple_cost,
    );
    ile_op(45, &[8, 7, ptr_u64(dim), ptr_u64(subpath), tot.to_bits()])?;
    let rrte = ile_op_ptr(207, &[ptr_u64(root), u64::from(relid)])?;
    reset_subquery(rrte);
    jd.rel = dim;
    jd.lateral = false;
    if !ile_op_bool(227, &[20, ptr_u64(root), ptr_u64(dim), ndims as u64])? {
        ile_op(
            227,
            &[
                6,
                0,
                0,
                c"plain relation lookup dimension exceeds memory budget".as_ptr() as usize as u64,
            ],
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
    on_clauses: *mut c_void,
    base_clauses: *mut c_void,
    resid_out: *mut *mut c_void,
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
