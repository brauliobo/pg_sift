//! Replaces `scope_compile_member_rollup`, `scope_shape_why`, `scope_index_usable`,
//! `scope_candidate`, and `sift_agg_marker_*` orchestration from `src/host_pg/plan_bridge_scope.c`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::flip6_planner::cte_scope_ffi::sift_rs_f6_scope_shape_reason;
use crate::planner_ir_ffi::cost_scope_ffi::sift_rs_scope_readiness_refusal;

use super::core_bridge::{scope_legs_rs, scope_specs_rs};
use super::refuse::{arm_candidate_refused_rs, arms_noted};
use super::{
    PBO_BMS, PBO_CAT_OID, PBO_CAT_STR, PBO_REL_OPEN_CLOSE, PBO_SCOPE_PG, PBO_SIFT_PLAN_CALL,
    PBQ_AGGPLAN_INFO, PBQ_CATALOG_OIDS, PBQ_GUC_FLAGS, PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO,
    PBQ_PLANNER_INFO, PBQ_PLANNER_REL, PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_QUERY_LISTS,
    PBQ_REL_INFO, PBQ_REL_LISTS, PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_SGC_INFO, PBQ_VAR_INFO,
    SiftPbLeafArgs, TAG_FUNCEXPR, TAG_NULLTEST, TAG_VAR, bms_is_empty, bms_is_member,
    bms_next_member, list_len, list_nth, list_nth_int, node_tag, pb_op, pb_q, pg_cat_oid,
    pg_cat_str, pg_copy_object, pg_expr_walk, pg_lappend, pg_pred, pg_pstrdup,
};

const RTE_RELATION: u64 = 0;
const RTE_SUBQUERY: u64 = 1;
const RELKIND_RELATION: u64 = b'r' as u64;
const RELKIND_VIEW: u64 = b'v' as u64;
const RELKIND_MATVIEW: u64 = b'm' as u64;
const RELKIND_FOREIGN_TABLE: u64 = b'f' as u64;
const JOIN_SEMI: u64 = 4;
const IS_NULL: u64 = 0;
const AGG_REFUSE_NONE: u32 = 0;
const AGG_REFUSE_PREDICATE: u32 = 15;
const AGG_REFUSE_DETACHED: u32 = 17;

pub(crate) fn scope_compile_member_rollup_rs(
    p: *mut c_void,
    tlist: *mut c_void,
) -> Result<bool, SiftError> {
    let info = super::pb_op1(PBO_SCOPE_PG, 6, p)?;
    if info.u[0] == 0 {
        return Ok(false);
    }
    let root = info.p[0];
    let member_col = info.i[0] as i32;
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let ql = super::pb_q1(PBQ_QUERY_LISTS, pi.p[0]);
    let gsets = ql.p[2];
    if list_len(gsets) != 2 {
        return Ok(false);
    }
    let proc_gc = pi.p[2];
    let mut member_ref = 0u32;
    let mut period_refs: Vec<i32> = Vec::new();
    for i in 0..list_len(proc_gc) {
        let sgc = list_nth(proc_gc, i);
        let si = super::pb_q1(PBQ_SGC_INFO, sgc);
        let ge = super::pb_op2(super::PBO_EXPR_EXTRACT, 15, sgc, tlist)?;
        let g = ge.p[0];
        let chk = super::pb_op2(PBO_SCOPE_PG, 23, p, g)?;
        if chk.u[0] != 0 && chk.i[0] as i32 == member_col {
            member_ref = si.u[0] as u32;
        } else if chk.i[1] != 0 {
            let r = si.u[0] as i32;
            if !period_refs.contains(&r) {
                period_refs.push(r);
            }
        } else {
            return Ok(false);
        }
    }
    if member_ref == 0 {
        return Ok(false);
    }
    period_refs.sort_unstable();
    let (mut has_member, mut has_total) = (false, false);
    for i in 0..2 {
        let set = list_nth(gsets, i);
        let mut refs: Vec<i32> = (0..list_len(set)).map(|j| list_nth_int(set, j)).collect();
        refs.sort_unstable();
        refs.dedup();
        if refs == period_refs {
            has_total = true;
        } else if let Some(pos) = refs.iter().position(|&r| r == member_ref as i32) {
            refs.remove(pos);
            if refs == period_refs {
                has_member = true;
            }
        }
    }
    if !has_member || !has_total {
        return Ok(false);
    }
    let set_m = super::pb_op1(PBO_SCOPE_PG, 24, p)?;
    Ok(true)
}

fn read_through_view(root: *mut c_void, relid: u32) -> bool {
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let qi = super::pb_q1(PBQ_QUERY_INFO, pi.p[0]);
    for i in 0..list_len(qi.p[0]) {
        let rti = super::pb_q1(PBQ_RTE_INFO, list_nth(qi.p[0], i));
        if rti.u[0] == RTE_SUBQUERY && rti.u[1] == RELKIND_VIEW && !rti.p[2].is_null() {
            let sqi = super::pb_q1(PBQ_QUERY_INFO, rti.p[2]);
            for j in 0..list_len(sqi.p[0]) {
                let irti = super::pb_q1(PBQ_RTE_INFO, list_nth(sqi.p[0], j));
                if irti.u[0] == RTE_RELATION && irti.u[3] as u32 == relid {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) fn scope_shape_why_rs(
    root: *mut c_void,
    rels: *mut c_void,
) -> Result<*const c_char, SiftError> {
    let cat = super::pb_q0(PBQ_CATALOG_OIDS);
    let (col_am, scope_am) = (cat.u[0] as u32, cat.u[1] as u32);

    // Collect (rel_oid, via_rel_oid, key_att) for all scope legs across rels
    let mut legs: Vec<(u32, u32, i16)> = Vec::new();
    let mut facts: Vec<i32> = Vec::new();
    let mut r = -1;
    loop {
        r = bms_next_member(rels, r);
        if r < 0 {
            break;
        }
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
        if pr.p[0].is_null() {
            continue;
        }
        let ri = super::pb_q1(PBQ_REL_INFO, pr.p[0]);
        for i in 0..list_len(ri.p[4]) {
            let ix = list_nth(ri.p[4], i);
            let ii = super::pb_q1(PBQ_INDEX_INFO, ix);
            let relam = ii.u[1] as u32;
            let pred_ok = (ii.u[3] & 2) != 0;
            if relam != col_am && (relam != scope_am || !pred_ok) {
                continue;
            }
            let mut io = SiftPbLeafArgs::default();
            io.u[0] = 25; // index_open + collect scope legs into scratch buffer + index_close
            io.u[1] = ii.u[0];
            pb_op(PBO_SCOPE_PG, &mut io)?;
            if io.u[0] != 0 && !facts.contains(&r) {
                facts.push(r);
            }
            let nl = io.i[0] as usize;
            let lbuf = io.p[0].cast::<u64>();
            for k in 0..nl {
                // SAFETY: `lbuf` holds `nl * 3` u64 triples (rel, via_rel, key).
                unsafe {
                    legs.push((
                        *lbuf.add(k * 3) as u32,
                        *lbuf.add(k * 3 + 1) as u32,
                        *lbuf.add(k * 3 + 2) as i16,
                    ));
                }
            }
        }
    }

    let leg_of = |rt_idx: i32| -> Option<(u32, u32, i16)> {
        let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, rt_idx as u64);
        let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
        if rti.u[0] != RTE_RELATION {
            return None;
        }
        let oid = rti.u[3] as u32;
        legs.iter()
            .copied()
            .find(|&(lr, vr, _)| oid == lr || oid == vr)
    };

    let mut scoped: Vec<i32> = Vec::new();
    let mut all_rels: Vec<i32> = Vec::new();
    r = -1;
    loop {
        r = bms_next_member(rels, r);
        if r < 0 {
            break;
        }
        all_rels.push(r);
        if leg_of(r).is_some() {
            scoped.push(r);
        }
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
        if !pr.p[0].is_null() {
            let rli = super::pb_q1(PBQ_REL_LISTS, pr.p[0]);
            for i in 0..list_len(rli.p[0]) {
                let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(rli.p[0], i));
                if pg_pred(4, rii.p[0], ptr::null(), 0)? {
                    return Ok(ptr::null());
                }
            }
        }
    }
    if scoped.is_empty() {
        return Ok(ptr::null());
    }

    let key_table_why = |leg: (u32, u32, i16),
                         s: i32,
                         k: i32|
     -> Result<*const c_char, SiftError> {
        let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, k as u64);
        let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
        if rti.u[0] != RTE_RELATION {
            return Ok(sift_rs_f6_scope_shape_reason(1));
        }
        if rti.u[1] == RELKIND_MATVIEW || rti.u[1] == RELKIND_FOREIGN_TABLE {
            return Ok(sift_rs_f6_scope_shape_reason(2));
        }
        let inh = (rti.u[2] & 1) != 0;
        if !rti.p[0].is_null()
            || (inh && rti.u[1] == RELKIND_RELATION && {
                let mut hs = SiftPbLeafArgs::default();
                hs.u[0] = 26; // has_subclass(relid)
                hs.u[1] = rti.u[3];
                pb_op(PBO_SCOPE_PG, &mut hs)?;
                hs.u[0] != 0
            })
        {
            return Ok(sift_rs_f6_scope_shape_reason(3));
        }
        if read_through_view(root, rti.u[3] as u32) {
            return Ok(sift_rs_f6_scope_shape_reason(4));
        }
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, k as i64);
        let rli = super::pb_q1(PBQ_REL_LISTS, pr.p[0]);
        for i in 0..list_len(rli.p[0]) {
            let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(rli.p[0], i));
            if pg_pred(5, rii.p[0], ptr::null(), 0)? {
                return Ok(sift_rs_f6_scope_shape_reason(5));
            }
            let mr = super::pb_op1(super::PBO_GSETS_PG, 9, rii.p[0])?;
            if mr.u[0] != 0 {
                return Ok(sift_rs_f6_scope_shape_reason(5));
            }
        }
        let mut ke = SiftPbLeafArgs::default();
        ke.u[0] = 27; // key_expression(root, leg.2, s, k) -> deparsed "(a = b)" or NULL
        ke.p[0] = root;
        ke.i[0] = leg.2 as i64;
        ke.i[1] = s as i64;
        ke.i[2] = k as i64;
        pb_op(PBO_SCOPE_PG, &mut ke)?;
        if !ke.p[0].is_null() {
            let expr = unsafe { super::cstr_opt(ke.p[0].cast()) }.unwrap_or("");
            return Ok(pg_pstrdup(&format!(
                "a condition reads the scope relation and another table (not the equality of its key to the key column of a table): {expr}"
            ))?);
        }
        Ok(ptr::null())
    };

    let keys_why = |leg: (u32, u32, i16),
                    s: i32,
                    others: &[i32],
                    semi: bool|
     -> Result<*const c_char, SiftError> {
        if others.len() > 1 {
            return Ok(sift_rs_f6_scope_shape_reason(if semi { 1 } else { 6 }));
        }
        if others.len() == 1 {
            return key_table_why(leg, s, others[0]);
        }
        Ok(ptr::null())
    };

    let sj_a = super::pb_op1(PBO_SCOPE_PG, 28, root)?;
    let jlist = sj_a.p[0];
    let all_base = sj_a.p[1];
    for i in 0..list_len(jlist) {
        let sji = super::pb_op1(PBO_SCOPE_PG, 29, list_nth(jlist, i))?;
        if sji.u[0] != JOIN_SEMI {
            continue;
        }
        let mut rhs = Vec::new();
        let mut b = -1;
        loop {
            b = bms_next_member(sji.p[0], b);
            if b < 0 {
                break;
            }
            if bms_is_member(b, all_base) {
                rhs.push(b);
            }
        }
        if rhs.len() < 2 || !rhs.iter().any(|x| scoped.contains(x)) {
            continue;
        }
        if rhs.iter().all(|x| scoped.contains(x)) {
            return Ok(sift_rs_f6_scope_shape_reason(0));
        }
        let rhs_scoped: Vec<i32> = rhs.iter().copied().filter(|x| scoped.contains(x)).collect();
        let rhs_other: Vec<i32> = rhs
            .iter()
            .copied()
            .filter(|x| !scoped.contains(x))
            .collect();
        if rhs_scoped.len() == 1
            && let Some(leg) = leg_of(rhs_scoped[0])
        {
            let w = keys_why(leg, rhs_scoped[0], &rhs_other, true)?;
            if !w.is_null() {
                return Ok(w);
            }
        }
        return Ok(sift_rs_f6_scope_shape_reason(7));
    }

    if scoped.len() > 1 {
        return Ok(sift_rs_f6_scope_shape_reason(8));
    }
    let s = scoped[0];
    let Some(leg) = leg_of(s) else {
        return Ok(ptr::null());
    };
    let others: Vec<i32> = all_rels
        .into_iter()
        .filter(|x| *x != s && !facts.contains(x))
        .collect();
    let w = keys_why(leg, s, &others, false)?;
    if !w.is_null() {
        return Ok(w);
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, s as u64);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    if rti.u[3] as u32 == leg.0 {
        let mut kj = SiftPbLeafArgs::default();
        kj.u[0] = 30; // key_joined(root, leg.2, s)
        kj.p[0] = root;
        kj.i[0] = leg.2 as i64;
        kj.i[1] = s as i64;
        pb_op(PBO_SCOPE_PG, &mut kj)?;
        if kj.u[0] != 0 {
            return Ok(sift_rs_f6_scope_shape_reason(9));
        }
    }
    Ok(ptr::null())
}

pub(crate) fn marker_take_rs(p: *mut c_void, ri: *const c_void) -> Result<bool, SiftError> {
    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri.cast_mut());
    let cl = rii.p[0];
    let hm = super::pb_op1(PBO_SCOPE_PG, 16, cl)?;
    if hm.u[0] == 0 {
        return Ok(false);
    }
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let scope_en = (gf.u[0] & (1 << 3)) != 0;
    let mut why: *const c_char = ptr::null();
    if !scope_en {
        why = c"disabled".as_ptr();
    } else {
        let mut tc = SiftPbLeafArgs::default();
        tc.u[0] = 18; // marker_take_check(p, cl, is_marker) -> u[0]=taken, p[0]=why
        tc.p[0] = p;
        tc.p[1] = cl;
        tc.u[1] = hm.u[1];
        pb_op(PBO_SCOPE_PG, &mut tc)?;
        if tc.u[0] != 0 {
            return Ok(true);
        }
        why = tc.p[0].cast();
        if why.is_null() {
            return Ok(false);
        }
    }
    let ms = super::pb_op2(PBO_SCOPE_PG, 17, p, why.cast_mut().cast())?;
    Ok(false)
}

pub(crate) fn marker_pack_rs(m: *const c_void) -> Result<*mut c_void, SiftError> {
    if m.is_null() {
        return Ok(ptr::null_mut());
    }
    let pa = super::pb_op1(PBO_SCOPE_PG, 19, m.cast_mut())?;
    Ok(pa.p[0])
}

pub(crate) fn marker_unpack_rs(l: *const c_void) -> Result<*mut c_void, SiftError> {
    if l.is_null() {
        return Ok(ptr::null_mut());
    }
    let ua = super::pb_op1(PBO_SCOPE_PG, 20, l.cast_mut())?;
    Ok(ua.p[0])
}
