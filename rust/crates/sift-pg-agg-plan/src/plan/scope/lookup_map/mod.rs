//! Rust host implementations replacing `src/host_pg/agg_plan_scope_lookup.c`
//! and `src/host_pg/agg_plan_scope_map_each.c`.
#![allow(dead_code)]

#[cfg(feature = "host-pg")]
pub mod map_each;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_scope_plan::join_graph::{
    RelLeftJoin, RtiSpan, SpecialJoinDesc, classify_rel_left_join, map_each_fact_joininfo_ok,
    rel_sjs_isolated,
};
use sift_scope_plan::lookup::classify_new_lookup_key;
use sift_scope_plan::lookup::op_matches_key_types;
use sift_scope_plan::map_each::const_to_double_exact;
use sift_scope_plan::map_each::map_leaf_cast_ok;

use crate::plan::abi::scope::{
    CScopeLookupKey, CScopeLookupRel, CScopePlan, CSiftScopeSemi, SCOPE_LOOKUP_MAX_KEYS_C,
};
use crate::plan::scope::dim_compose::dimension_groups::{
    expr_hashable_det, null_expr, strip_nullingrels,
};
use crate::plan::scope::dim_compose::{pack_special_joins, scope_ec_equality};
use crate::plan::scope::keys_cube::map_arg_chain;
use crate::plan::scope::lookup_graph::sift_rs_scope_lookup_register_out;
use crate::plan::scope::map_summary::{SiftRsMapMeasCand, sift_agg_scope_map_rel_fn};
use crate::plan::scope::matching::pairs::plain_table;
use crate::plan::scope::periods::cover::outer_join;
use crate::plan::scope::periods::{eval_const_node, period_rel_rows};
use crate::plan::scope::pg_leaf::{
    bms_add, bms_copy, bms_count, bms_del, bms_free, bms_intersect, bms_is_empty, bms_is_member,
    bms_is_subset, bms_next, bms_overlap, bms_singleton, bms_singleton_member, cat, collect_rtis,
    copy_obj, cstr_to_pg, exec, expr_eq, expr_type_mod_coll, extract_plain_var_op2, guc_snapshot,
    lappend, list_len, list_make1, list_member_oid, list_nth, make_text_const_cstr, p2u, pg,
    pg_alloc_typed, rel_at, rte_fetch, scope_pg_call, strip_relabel, tag, u2p,
};
use crate::plan::scope::plan_path::index_col;

use crate::plan::consts::OID_BOOL;
use crate::plan::consts::OID_INT2;
use crate::plan::consts::OID_INT4;
use crate::plan::consts::OID_INT8;
use crate::plan::consts::OID_TEXT;
const OID_FLOAT4: u32 = 700;
use crate::plan::consts::OID_FLOAT8;
const OID_TEXTARRAY: u32 = 1009;
use crate::plan::consts::OID_VARCHAR;
const OID_CSTRING: u32 = 2275;
use crate::plan::consts::BOOL_BTREE_FAM_OID_WORD as BOOL_BTREE_FAM_OID;
use crate::plan::consts::DEFAULT_COLLATION_OID_WORD as DEFAULT_COLLATION_OID;
use crate::plan::consts::F_FLOAT4_JSONB;
use crate::plan::consts::F_FLOAT8_JSONB;
use crate::plan::consts::F_INT2_JSONB;
use crate::plan::consts::F_INT4_JSONB;
use crate::plan::consts::F_INT8_JSONB;
use crate::plan::consts::F_JSONB_EACH_OID as F_JSONB_EACH;
use crate::plan::consts::F_JSONB_EACH_TEXT_OID as F_JSONB_EACH_TEXT;
use crate::plan::consts::F_JSONB_EXTRACT_PATH_TEXT;
use crate::plan::consts::F_JSONB_TO_RECORDSET_OID as F_JSONB_TO_RECORDSET;
use crate::plan::consts::F_NUMERIC_JSONB;
use crate::plan::consts::INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID;
use crate::plan::consts::TEXT_BTREE_FAM_OID_WORD as TEXT_BTREE_FAM_OID;

#[inline]
fn is_int_or_bool(t: u32) -> bool {
    t == OID_BOOL || t == OID_INT2 || t == OID_INT4 || t == OID_INT8
}

#[inline]
fn is_text_oid(t: u32) -> bool {
    t == OID_TEXT || t == OID_VARCHAR
}

/* ---- Lookup engine (`agg_plan_scope_lookup.c`) ---- */

fn map_val_var_bad(n: u64, map_relid: u32) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag(n)? == 1 {
        let v0 = pg(4, n, 0, 0)?;
        return Ok(v0[0] as u32 == map_relid && v0[2] == 0 && v0[1] as i16 != 1);
    }
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if map_val_var_bad(list_nth(kids, i)?, map_relid)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn lookup_unique_covered(lrel: u64, lr: &CScopeLookupRel) -> Result<bool, SiftError> {
    let ixs = pg(10, lrel, 0, 4)?[2];
    for i in 0..list_len(ixs)? {
        let ix = list_nth(ixs, i)?;
        let info = pg(12, ix, 0, 0)?;
        let fl = info[2];
        let nkey = ((fl >> 8) & 0xFFFF) as u16 as i32;
        if (fl & 1) == 0
            || (fl & 2) == 0
            || (fl & 4) != 0
            || info[3] != 0
            || nkey < 1
            || nkey > lr.nkeys
        {
            continue;
        }
        let mut all_covered = true;
        for c in 0..nkey {
            let kc = pg(12, ix, c as u64, 1)?;
            let att = kc[0] as i16;
            if att <= 0 {
                all_covered = false;
                break;
            }
            let opf = kc[1];
            let ix_coll = kc[2] as u32;
            let mut found = false;
            for j in 0..lr.nkeys as usize {
                let k = &lr.keys[j];
                let op_ok = if lr.left {
                    pg(6, u64::from(k.opno), opf, 23)?[0] == 3
                } else {
                    !k.ec.is_null() && list_member_oid(pg(11, p2u(k.ec), 0, 1)?[0], opf as u32)?
                };
                let coll_ok = ix_coll == 0 || ix_coll == k.coll;
                if k.pk_att == att && op_ok && coll_ok {
                    found = true;
                    break;
                }
            }
            if !found {
                all_covered = false;
                break;
            }
        }
        if all_covered {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn add_lookup_key(
    lr: &mut CScopeLookupRel,
    dv: u64,
    rv: u64,
    map_rel: u64,
    opno: u32,
    ec: *const c_void,
    coll: u32,
    is_text: bool,
) -> Result<bool, SiftError> {
    let mut ex = [0i16; SCOPE_LOOKUP_MAX_KEYS_C];
    for i in 0..lr.nkeys as usize {
        ex[i] = lr.keys[i].pk_att;
    }
    let dv0 = pg(4, dv, 0, 0)?;
    let dv1 = pg(4, dv, 0, 1)?;
    let rv0 = pg(4, rv, 0, 0)?;
    let rhs_is_map = map_rel != 0 && rv0[0] == pg(10, map_rel, 0, 0)?[0];
    let Some(kind) = classify_new_lookup_key(
        &ex[..lr.nkeys as usize],
        dv0[1] as i16,
        rv0[1] as i16,
        rhs_is_map,
        is_text,
    ) else {
        return Ok(false);
    };
    let idx = lr.nkeys as usize;
    lr.keys[idx] = CScopeLookupKey {
        kind,
        dim: -1,
        r#type: dv1[0] as u32,
        coll,
        pk_att: dv0[1] as i16,
        fk_att: if kind == 2 { 0 } else { rv0[1] as i16 },
        opno,
        ec,
    };
    lr.nkeys += 1;
    Ok(true)
}

fn extract_left_key(
    p: &CScopePlan,
    lrel: u64,
    map_rel: u64,
    ojrelid: u32,
    ri: u64,
    lr: &mut CScopeLookupRel,
) -> Result<bool, SiftError> {
    let rinfo = pg(7, ri, 0, 12)?;
    if tag(rinfo[0])? != 3
        || bms_is_member(ojrelid as i32, rinfo[2])?
        || pg(6, rinfo[0], 0, 7)?[0] != 0
    {
        return Ok(false);
    }
    let Some((op, a0, a1, a0_v0, a1_v0)) = extract_plain_var_op2(rinfo[0])? else {
        return Ok(false);
    };
    let l_id = pg(10, lrel, 0, 0)?[0];
    let f_id = pg(10, p2u(p.fact), 0, 0)?[0];
    let m_id = if map_rel != 0 {
        pg(10, map_rel, 0, 0)?[0]
    } else {
        0
    };
    let (dv, rv, dv0, rv0) = if a1_v0[0] == l_id {
        (a1, a0, a1_v0, a0_v0)
    } else {
        (a0, a1, a0_v0, a1_v0)
    };
    if dv0[2] != 0
        || rv0[2] != 0
        || !bms_is_empty(dv0[3])?
        || !bms_is_empty(rv0[3])?
        || dv0[0] != l_id
        || (rv0[0] != f_id && (map_rel == 0 || rv0[0] != m_id))
    {
        return Ok(false);
    }
    let opno = op[1] as u32;
    let incoll = (op[3] >> 32) as u32;
    let Some(is_text) = op_matches_key_types(
        pg(6, u64::from(opno), 0, 36)?[0] != 0,
        pg(6, u64::from(incoll), 0, 13)?[0] != 0,
        pg(4, dv, 0, 1)?[0] as u32,
        pg(4, rv, 0, 1)?[0] as u32,
        pg(6, u64::from(opno), INTEGER_BTREE_FAM_OID, 23)?[0] == 3,
        pg(6, u64::from(opno), BOOL_BTREE_FAM_OID, 23)?[0] == 3,
        pg(6, u64::from(opno), TEXT_BTREE_FAM_OID, 23)?[0] == 3,
    ) else {
        return Ok(false);
    };
    add_lookup_key(lr, dv, rv, map_rel, opno, ptr::null(), incoll, is_text)
}

fn extract_ec_key(
    p: &CScopePlan,
    lrel: u64,
    map_rel: u64,
    ec: u64,
    lr: &mut CScopeLookupRel,
) -> Result<bool, SiftError> {
    let e0 = pg(11, ec, 0, 0)?;
    if (e0[0] & (1 | 4)) != 0 || pg(6, e0[3], 0, 13)?[0] == 0 {
        return Ok(false);
    }
    let l_id = pg(10, lrel, 0, 0)?[0];
    let f_id = pg(10, p2u(p.fact), 0, 0)?[0];
    let p_id = pg(10, p2u(p.pairs), 0, 0)?[0];
    let m_id = if map_rel != 0 {
        pg(10, map_rel, 0, 0)?[0]
    } else {
        0
    };
    let mems = pg(11, ec, 0, 1)?[1];
    let (mut dv, mut rv) = (0u64, 0u64);
    for i in 0..list_len(mems)? {
        let em = pg(11, list_nth(mems, i)?, 0, 3)?;
        if (em[1] & 3) != 0 {
            continue;
        }
        let (vt, v) = strip_relabel(em[0])?;
        if vt != 1 {
            return Ok(false);
        }
        let v0 = pg(4, v, 0, 0)?;
        if v0[2] != 0 {
            return Ok(false);
        }
        if v0[0] == l_id && dv == 0 {
            dv = v;
        } else if (v0[0] == f_id || (map_rel != 0 && v0[0] == m_id)) && rv == 0 {
            rv = v;
        } else if v0[0] == p_id || (p.folded != 0 && v0[0] == u64::from(p.folded)) {
            continue;
        } else {
            return Ok(false);
        }
    }
    if dv == 0 || rv == 0 {
        return Ok(false);
    }
    let d_ty = pg(4, dv, 0, 1)?[0] as u32;
    let r_ty = pg(4, rv, 0, 1)?[0] as u32;
    let is_text = if is_int_or_bool(d_ty) && is_int_or_bool(r_ty) {
        if !scope_ec_equality(ec, d_ty)? {
            return Ok(false);
        }
        false
    } else if is_text_oid(d_ty) && is_text_oid(r_ty) {
        if !scope_ec_equality(ec, OID_TEXT)? {
            return Ok(false);
        }
        true
    } else {
        return Ok(false);
    };
    add_lookup_key(lr, dv, rv, map_rel, 0, u2p(ec), e0[3] as u32, is_text)
}

fn rel_joininfo_subset(root: u64, rel: u64, allowed: u64) -> Result<bool, SiftError> {
    let all_base = pg(10, root, 0, 6)?[1];
    let ji = pg(10, rel, 0, 3)?[2];
    for i in 0..list_len(ji)? {
        let req0 = pg(7, list_nth(ji, i)?, 0, 12)?[2];
        let req = bms_intersect(req0, all_base)?;
        let ok = bms_is_subset(req, allowed)?;
        bms_free(req)?;
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn add_lookup_rel(
    p: &mut CScopePlan,
    lrel: u64,
    map_rel: u64,
    lookup_relids: &mut u64,
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<bool, SiftError> {
    if lrel == 0 {
        return Ok(false);
    }
    let root = p2u(p.root);
    let l0 = pg(10, lrel, 0, 0)?;
    let l3 = pg(10, lrel, 0, 3)?;
    let l_id = l0[0] as u32;
    if (l3[0] & 1) == 0
        || l0[2] != 0
        || l3[3] == 0
        || !plain_table(rte_fetch(root, l_id)?)?
        || pg(6, root, lrel, 37)?[0] == 0
        || pg(6, root, u64::from(l_id), 54)?[0] != 0
    {
        return Ok(false);
    }
    for i in 0..list_len(l0[1])? {
        let ri = pg(7, list_nth(l0[1], i)?, 0, 12)?;
        if ri[1] != 0 || pg(6, ri[0], 0, 44)?[0] == 0 || pg(6, root, ri[0], 40)?[0] != 0 {
            return Ok(false);
        }
    }
    let f_id = pg(10, p2u(p.fact), 0, 0)?[0] as u32;
    let (is_left, ojrelid) = match classify_rel_left_join(pool, l_id, f_id, true, sjs) {
        RelLeftJoin::Inner => (false, 0),
        RelLeftJoin::Left(oj) => (true, oj),
        RelLeftJoin::Invalid => return Ok(false),
    };
    let mut lr = CScopeLookupRel {
        rel: u2p(lrel),
        left: is_left,
        nkeys: 0,
        keys: [CScopeLookupKey {
            kind: 0,
            dim: 0,
            r#type: 0,
            coll: 0,
            pk_att: 0,
            fk_att: 0,
            opno: 0,
            ec: ptr::null(),
        }; SCOPE_LOOKUP_MAX_KEYS_C],
    };
    let ecs = pg(10, root, 0, 1)?[0];
    if is_left {
        let all_base = pg(10, root, 0, 6)?[1];
        let m_id = if map_rel != 0 {
            pg(10, map_rel, 0, 0)?[0] as i32
        } else {
            0
        };
        for i in 0..list_len(ecs)? {
            let ec = list_nth(ecs, i)?;
            let e0 = pg(11, ec, 0, 0)?;
            let mut ec_base = bms_del(bms_intersect(e0[2], all_base)?, l_id as i32)?;
            if map_rel != 0 {
                ec_base = bms_del(ec_base, m_id)?;
            }
            let other = !bms_is_empty(ec_base)?;
            bms_free(ec_base)?;
            if bms_is_member(l_id as i32, e0[2])? && (other || list_len(pg(11, ec, 0, 1)?[1])? > 1)
            {
                return Ok(false);
            }
        }
        if l3[2] == 0 {
            return Ok(false);
        }
        for i in 0..list_len(l3[2])? {
            if !extract_left_key(p, lrel, map_rel, ojrelid, list_nth(l3[2], i)?, &mut lr)? {
                return Ok(false);
            }
        }
    } else {
        if l3[2] != 0 {
            return Ok(false);
        }
        for i in 0..list_len(ecs)? {
            let ec = list_nth(ecs, i)?;
            let e_relids = pg(11, ec, 0, 0)?[2];
            if bms_is_member(l_id as i32, e_relids)?
                && bms_count(e_relids)? > 1
                && !extract_ec_key(p, lrel, map_rel, ec, &mut lr)?
            {
                return Ok(false);
            }
        }
    }
    if lr.nkeys == 0 || !lookup_unique_covered(lrel, &lr)? {
        return Ok(false);
    }
    // SAFETY: `p.lookup_rels` has capacity for all lookup rels.
    unsafe {
        *p.lookup_rels.add(p.nlookup_rels as usize) = lr;
        p.nlookup_rels += 1;
    }
    *lookup_relids = bms_add(*lookup_relids, l_id as i32)?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn lookup_map_isolated(
    root: u64,
    map_rel: u64,
    fact_relid: u32,
    all_rels: u64,
    lookup_relids: u64,
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<bool, SiftError> {
    let mid = pg(10, map_rel, 0, 0)?[0] as u32;
    let allowed = bms_add(bms_copy(lookup_relids)?, fact_relid as i32)?;
    let finish = |ok: bool| -> Result<bool, SiftError> {
        bms_free(allowed)?;
        Ok(ok)
    };
    if pg(6, root, u64::from(mid), 54)?[0] != 0 || !rel_sjs_isolated(pool, mid, sjs) {
        return finish(false);
    }
    let all_base = pg(10, root, 0, 6)?[1];
    let ecs = pg(10, root, 0, 1)?[0];
    for i in 0..list_len(ecs)? {
        let ec = list_nth(ecs, i)?;
        let e0 = pg(11, ec, 0, 0)?;
        if !bms_is_member(mid as i32, e0[2])? {
            continue;
        }
        if (e0[0] & (1 | 4)) != 0 {
            return finish(false);
        }
        let others = bms_del(bms_intersect(e0[2], all_base)?, mid as i32)?;
        let sub = bms_is_subset(others, lookup_relids)?;
        bms_free(others)?;
        if !sub {
            return finish(false);
        }
        let mems = pg(11, ec, 0, 1)?[1];
        for j in 0..list_len(mems)? {
            let em = pg(11, list_nth(mems, j)?, 0, 3)?;
            if (em[1] & 3) == 0 && map_val_var_bad(em[0], mid)? {
                return finish(false);
            }
        }
    }
    let m_ji = pg(10, map_rel, 0, 3)?[2];
    for i in 0..list_len(m_ji)? {
        let ri = pg(7, list_nth(m_ji, i)?, 0, 12)?;
        let req = bms_del(bms_intersect(ri[2], all_base)?, mid as i32)?;
        let ok = bms_is_subset(req, allowed)? && !map_val_var_bad(ri[0], mid)?;
        bms_free(req)?;
        if !ok {
            return finish(false);
        }
    }
    let mut r = bms_next(all_rels, -1)?;
    while r >= 0 {
        let other = rel_at(root, r)?;
        if other != 0 && other != map_rel {
            let obr = pg(10, other, 0, 0)?[1];
            for i in 0..list_len(obr)? {
                let cl = pg(7, list_nth(obr, i)?, 0, 12)?[0];
                if mentions_rel(cl, mid)? {
                    return finish(false);
                }
            }
            if !bms_is_member(r, lookup_relids)? {
                let oji = pg(10, other, 0, 3)?[2];
                for i in 0..list_len(oji)? {
                    let ri = pg(7, list_nth(oji, i)?, 0, 12)?;
                    if mentions_rel(ri[0], mid)?
                        && (!bms_overlap(ri[2], lookup_relids)? || map_val_var_bad(ri[0], mid)?)
                    {
                        return finish(false);
                    }
                }
            }
        }
        r = bms_next(all_rels, r)?;
    }
    finish(true)
}

fn period_rel_ok_lookup(
    root: u64,
    period_rel: u64,
    fact_relid: u32,
    pool: &[u32],
    sjs: &[SpecialJoinDesc],
) -> Result<bool, SiftError> {
    let p0 = pg(10, period_rel, 0, 0)?;
    let p_ji = pg(10, period_rel, 0, 3)?[2];
    let pid = p0[0] as u32;
    if p0[1] != 0
        || p0[3] != 0
        || p0[2] != 0
        || p_ji == 0
        || pg(6, root, u64::from(pid), 54)?[0] != 0
        || !rel_sjs_isolated(pool, pid, sjs)
    {
        return Ok(false);
    }
    let two = bms_add(bms_singleton(pid as i32)?, fact_relid as i32)?;
    let ok = rel_joininfo_subset(root, period_rel, two)?;
    bms_free(two)?;
    Ok(ok)
}

#[derive(Debug)]
pub struct LookupSjCtx {
    pub pool: Vec<u32>,
    pub sjs: Vec<SpecialJoinDesc>,
}

pub fn lookup_setup(
    root: *mut sift_abi::HostPlannerInfo,
    semi: *const CSiftScopeSemi,
    map_rel_out: &mut *mut c_void,
    period_rel_out: &mut *mut c_void,
    rtis_out: &mut Vec<i32>,
    sj_out: &mut Option<LookupSjCtx>,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (rels, folded) = (p2u((*semi).rels), (*semi).folded);
        if bms_count(rels)? < 3 {
            return Ok(false);
        }
        let (mut map_rel, mut period_rel): (*mut c_void, *mut c_void) =
            (ptr::null_mut(), ptr::null_mut());
        rtis_out.clear();
        let mut r = bms_next(rels, -1)?;
        while r >= 0 {
            let rel = u2p::<c_void>(rel_at(p2u(root), r)?);
            if sift_agg_scope_map_rel_fn(
                root,
                rel,
                ptr::null(),
                true,
                ptr::null_mut(),
                ptr::null_mut(),
            ) {
                if !map_rel.is_null() {
                    return Ok(false);
                }
                map_rel = rel;
            } else if !rel.is_null() && period_rel_rows(root, rel)? != 0 {
                if !period_rel.is_null() {
                    return Ok(false);
                }
                period_rel = rel;
            } else {
                rtis_out.push(r);
            }
            r = bms_next(rels, r)?;
        }
        let jlen = pg(10, p2u(root), 0, 2)?[0] as i32;
        if rtis_out.len() < 3 || jlen >= rtis_out.len() as i32 + i32::from(folded != 0) {
            return Ok(false);
        }
        let (pool, sjs) = pack_special_joins(pg(10, p2u(root), 0, 1)?[1])?;
        *map_rel_out = map_rel;
        *period_rel_out = period_rel;
        *sj_out = Some(LookupSjCtx { pool, sjs });
        Ok(true)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn lookup_try_pair_rels(
    p: *mut CScopePlan,
    semi: *const CSiftScopeSemi,
    map_rel: *mut c_void,
    period_rel: *mut c_void,
    rtis: &[i32],
    fi: usize,
    pi: usize,
    sj: &LookupSjCtx,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid writable `CScopePlan`.
    let pl = unsafe { &mut *p };
    let root = p2u(pl.root);
    let f_id = pg(10, p2u(pl.fact), 0, 0)?[0] as u32;
    let p_id = pg(10, p2u(pl.pairs), 0, 0)?[0] as u32;
    let mut lookup_relids = 0u64;
    let mut ok = period_rel.is_null()
        || period_rel_ok_lookup(root, p2u(period_rel), f_id, &sj.pool, &sj.sjs)?;
    for (li, &rti) in rtis.iter().enumerate() {
        if !ok {
            break;
        }
        if li != fi && li != pi {
            let lrel = rel_at(root, rti)?;
            ok = add_lookup_rel(
                pl,
                lrel,
                p2u(map_rel),
                &mut lookup_relids,
                &sj.pool,
                &sj.sjs,
            )?;
        }
    }
    let mut allowed = bms_add(bms_add(bms_copy(lookup_relids)?, f_id as i32)?, p_id as i32)?;
    if !map_rel.is_null() {
        allowed = bms_add(allowed, pg(10, p2u(map_rel), 0, 0)?[0] as i32)?;
    }
    if !period_rel.is_null() {
        allowed = bms_add(allowed, pg(10, p2u(period_rel), 0, 0)?[0] as i32)?;
    }
    let all_rels = unsafe { p2u((*semi).rels) };
    let res = ok
        && pl.nlookup_rels > 0
        && (map_rel.is_null()
            || lookup_map_isolated(
                root,
                p2u(map_rel),
                f_id,
                all_rels,
                lookup_relids,
                &sj.pool,
                &sj.sjs,
            )?)
        && rel_joininfo_subset(root, p2u(pl.fact), allowed)?;
    bms_free(allowed)?;
    bms_free(lookup_relids)?;
    Ok(res)
}

fn lookup_map_key_idx(lr: &CScopeLookupRel) -> i32 {
    for j in 0..lr.nkeys as usize {
        if lr.keys[j].kind == 2 {
            return j as i32;
        }
    }
    -1
}

pub fn lookup_append_nulls(
    p: *mut CScopePlan,
    k: i32,
    e: *mut c_void,
    has_map_key: bool,
) -> Result<(), SiftError> {
    // SAFETY: `p` and `lookup_rels[k]` are valid.
    let pl = unsafe { &mut *p };
    let lrel = unsafe { (*pl.lookup_rels.add(k as usize)).rel };
    let l_id = pg(10, p2u(lrel), 0, 0)?[0] as u32;
    let ne = null_expr(p2u(pl.root), l_id, p2u(e))?;
    if has_map_key {
        let m_id = pg(10, p2u(pl.map_rel), 0, 0)?[0];
        for s in 0..pl.spec.nmap_active.max(0) as usize {
            let slot = pl.spec.map_slots[s] as usize;
            let kd = cat(4, p2u(pl.layout.meas_key[slot].as_ptr()), 1, 0, &[])?[0];
            let kc = cat(
                1,
                u64::from(OID_TEXT),
                1,
                0,
                &[DEFAULT_COLLATION_OID, u64::MAX, kd, 0, 0, u64::MAX],
            )?[0];
            let sub = cat(2, copy_obj(ne)?, 2, 0, &[m_id, 1, kc, 0, 0, 0, 0, 9])?[0];
            pl.lookup_null_exprs = u2p(lappend(p2u(pl.lookup_null_exprs), sub)?);
        }
    } else {
        pl.lookup_null_exprs = u2p(lappend(p2u(pl.lookup_null_exprs), ne)?);
    }
    Ok(())
}

fn find_lookup_for_expr(p: &CScopePlan, n: u64) -> Result<(i32, bool), SiftError> {
    let t = tag(n)?;
    if p.nlookup_rels == 0 || n == 0 || t == 28 || t == 29 || t == 49 {
        return Ok((-1, false));
    }
    let mut vnos = pg(6, p2u(p.root), n, 55)?[0];
    let mut has_map = false;
    if !p.map_rel.is_null() && p.spec.map_each {
        let m_id = pg(10, p2u(p.map_rel), 0, 0)?[0] as u32;
        if bms_is_member(m_id as i32, vnos)? && bms_count(vnos)? == 2 {
            if map_val_var_bad(n, m_id)? {
                bms_free(vnos)?;
                return Ok((-1, false));
            }
            vnos = bms_del(vnos, m_id as i32)?;
            has_map = true;
        }
    }
    if bms_count(vnos)? != 1 {
        bms_free(vnos)?;
        return Ok((-1, false));
    }
    let rid = bms_singleton_member(vnos)? as u32;
    bms_free(vnos)?;
    for (k, lr) in unsafe { sift_pg_base::guard::opt_slice(p.lookup_rels, p.nlookup_rels as usize) }
        .iter()
        .enumerate()
    {
        if pg(10, p2u(lr.rel), 0, 0)?[0] as u32 == rid {
            if has_map && lookup_map_key_idx(lr) < 0 {
                return Ok((-1, false));
            }
            return Ok((k as i32, has_map));
        }
    }
    Ok((-1, false))
}

pub fn lookup_find_and_reg_group(
    p: *mut CScopePlan,
    g: *mut c_void,
    slot_out: &mut i32,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid writable `CScopePlan`.
    let (k, has_map_key) = find_lookup_for_expr(unsafe { &*p }, p2u(g))?;
    if k < 0 || pg(6, p2u(g), 0, 16)?[0] == 0 || !expr_hashable_det(p2u(g))? {
        return Ok(false);
    }
    let slot = unsafe { sift_rs_scope_lookup_register_out(p, k, g, true, has_map_key) };
    if slot >= 0 {
        *slot_out = slot;
        return Ok(true);
    }
    Ok(false)
}

fn add_lookup_out_walk(p: *mut CScopePlan, n: u64, ok: &mut bool) -> Result<(), SiftError> {
    if n == 0 || !*ok || tag(n)? == 21 {
        return Ok(());
    }
    // SAFETY: `p` is valid writable `CScopePlan`.
    let pl = unsafe { &*p };
    for i in 0..pl.spec.nlookup_groups {
        let ex = unsafe { (*pl.spec.lookup_groups.add(i as usize)).expr };
        if expr_eq(p2u(ex), n)? {
            return Ok(());
        }
    }
    let (k, has_map_key) = find_lookup_for_expr(pl, n)?;
    if k >= 0 {
        if pg(6, n, 0, 16)?[0] == 0
            || unsafe { sift_rs_scope_lookup_register_out(p, k, u2p(n), false, has_map_key) } < 0
        {
            *ok = false;
        }
        return Ok(());
    }
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        add_lookup_out_walk(p, list_nth(kids, i)?, ok)?;
    }
    Ok(())
}

pub fn lookup_walk_outs(
    p: *mut CScopePlan,
    out: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    let mut ok = true;
    let out_exprs = pg(12, pg(10, p2u(out), 0, 5)?[0], 1, 9)?[0];
    add_lookup_out_walk(p, out_exprs, &mut ok)?;
    if !extra.is_null() {
        let hv = pg(12, p2u(extra), 2, 9)?[0];
        if hv != 0 {
            add_lookup_out_walk(p, hv, &mut ok)?;
        }
    }
    Ok(ok)
}

pub fn lookup_fk_col(p: *const CScopePlan, fk_att: i16) -> Result<i32, SiftError> {
    let f_id = pg(10, p2u(unsafe { (*p).fact }), 0, 0)?[0];
    let fv = cat(1, f_id, 0, 0, &[0, 0, 0, 0, fk_att as u64])?[0];
    index_col(p, u2p(fv))
}

pub fn lookup_rel_cost_rows(p: *const CScopePlan, k: i32) -> Result<(f64, f64), SiftError> {
    // SAFETY: `p` and `lookup_rels[k]` are valid.
    let (root, fact, lrel) = unsafe {
        let pl = &*p;
        (
            p2u(pl.root),
            p2u(pl.fact),
            p2u((*pl.lookup_rels.add(k as usize)).rel),
        )
    };
    let ch = pg(10, lrel, 0, 3)?[3];
    let dim_cost = f64::from_bits(cat(5, root, 14, 3, &[ch, fact])?[0]);
    let rows = f64::from_bits(pg(10, lrel, 0, 4)?[0]);
    Ok((dim_cost, rows))
}

pub fn lookup_est_groups(
    p: *const CScopePlan,
    k: i32,
    expr: *mut c_void,
) -> Result<f64, SiftError> {
    // SAFETY: `p` and `lookup_rels[k]` are valid.
    let (root, lrel) = unsafe {
        let pl = &*p;
        (p2u(pl.root), p2u((*pl.lookup_rels.add(k as usize)).rel))
    };
    let rows = pg(10, lrel, 0, 4)?[0];
    Ok(f64::from_bits(
        cat(5, root, 15, 3, &[list_make1(p2u(expr))?, rows])?[0],
    ))
}

fn make_lookup_key_var(l_id: u64, key: &CScopeLookupKey) -> Result<u64, SiftError> {
    Ok(cat(
        1,
        l_id,
        0,
        0,
        &[
            u64::from(key.r#type),
            u64::MAX,
            u64::from(key.coll),
            0,
            key.pk_att as u64,
        ],
    )?[0])
}

pub fn lookup_build_path(p: *mut CScopePlan, k: i32) -> Result<*mut c_void, SiftError> {
    // SAFETY: `p`, `lookup_rels[k]`, and `spec.lookups[k]` are valid.
    let pl = unsafe { &*p };
    let lr = unsafe { &*pl.lookup_rels.add(k as usize) };
    let lrel = p2u(lr.rel);
    let l_id = pg(10, lrel, 0, 0)?[0];
    let pt = cat(1, 0, 0, 1, &[])?[0];
    for j in 0..lr.nkeys as usize {
        let v = make_lookup_key_var(l_id, &lr.keys[j])?;
        let _ = cat(1, pt, 20, 1, &[v])?;
    }
    let mk_idx = lookup_map_key_idx(lr);
    let out_exprs = unsafe { p2u((*pl.spec.lookups.add(k as usize)).out_exprs) };
    let m_id = if !pl.map_rel.is_null() {
        pg(10, p2u(pl.map_rel), 0, 0)?[0] as u32
    } else {
        0
    };
    for i in 0..list_len(out_exprs)? {
        let mut pe = strip_nullingrels(list_nth(out_exprs, i)?)?;
        if !pl.map_rel.is_null() && mk_idx >= 0 && mentions_rel(pe, m_id)? {
            let mk = &lr.keys[mk_idx as usize];
            let dv = make_lookup_key_var(l_id, mk)?;
            // If type/coll differs from TEXTOID/DEFAULT_COLLATION_OID, wrap in RelabelType
            let repl = if mk.r#type != OID_TEXT || mk.coll != DEFAULT_COLLATION_OID as u32 {
                cat(
                    1,
                    dv,
                    7,
                    0,
                    &[u64::from(OID_TEXT), u64::MAX, DEFAULT_COLLATION_OID],
                )?[0]
            } else {
                dv
            };
            pe = cat(2, pe, 2, 0, &[u64::from(m_id), 1, repl, 0, 0, 0, 0, 9])?[0];
        }
        let _ = cat(1, pt, 20, 1, &[pe])?;
    }
    let _ = cat(1, p2u(pl.root), 21, 1, &[pt])?;
    let ch = pg(10, lrel, 0, 3)?[3];
    Ok(u2p(cat(1, p2u(pl.root), 4, 1, &[lrel, ch, pt])?[0]))
}

pub use crate::plan::scope::lookup_map::map_each::*;
