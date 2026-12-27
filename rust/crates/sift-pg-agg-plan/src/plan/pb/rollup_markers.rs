use super::backend;
use super::backend::query;
use super::{bms_is_member, bms_next_member, list_len, list_nth, list_nth_int, pg_pstrdup};
use crate::plan::consts::{
    JOIN_SEMI, RELKIND_FOREIGN_TABLE, RELKIND_VIEW, RTE_RELATION_WORD as RTE_RELATION,
    RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};
use crate::plan::consts::{
    RELKIND_MATVIEW_WORD as RELKIND_MATVIEW, RELKIND_RELATION_WORD as RELKIND_RELATION,
};
use crate::plan::cte::decisions::sift_rs_f6_scope_shape_reason;
use crate::plan::host::pg;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_host::SiftError;
pub fn scope_compile_member_rollup_rs(
    p: *mut c_void,
    tlist: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut info = backend::win_scope::SimpleScope {
        plan: p,
        ..Default::default()
    };
    info.execute()?;
    if info.valid == 0 {
        return Ok(false);
    }
    let root = info.plan;
    let member_col = info.count as i32;
    let pi = query::planner_info(root.cast());
    let ql = query::query_lists(pi.parse);
    let gsets = ql.grouping_sets;
    if list_len(gsets.cast()) != 2 {
        return Ok(false);
    }
    let proc_gc = pi.group_clause;
    let mut member_ref = 0u32;
    let mut period_stack = [0i32; 32];
    let mut period_len = 0usize;
    let mut period_heap: Vec<i32> = Vec::new();
    for i in 0..list_len(proc_gc.cast()) {
        let sgc = list_nth(proc_gc.cast(), i);
        let si = query::tail::sgc_info(sgc);
        let ge = pg::sort_expression(sgc, tlist.cast())?;
        let g = ge;
        let mut chk = backend::win_scope::scope_summary::MemberColumn {
            plan: p,
            expression: g,
            ..Default::default()
        };
        chk.execute()?;
        if chk.found != 0 && chk.column as i32 == member_col {
            member_ref = si.sort_ref as u32;
        } else if chk.index != 0 {
            let r = si.sort_ref as i32;
            if period_heap.is_empty() {
                if !period_stack[..period_len].contains(&r) {
                    if period_len < period_stack.len() {
                        period_stack[period_len] = r;
                        period_len += 1;
                    } else {
                        period_heap.extend_from_slice(&period_stack);
                        period_heap.push(r);
                    }
                }
            } else if !period_heap.contains(&r) {
                period_heap.push(r);
            }
        } else {
            return Ok(false);
        }
    }
    if member_ref == 0 {
        return Ok(false);
    }
    let period_refs: &[i32] = if period_heap.is_empty() {
        period_stack[..period_len].sort_unstable();
        &period_stack[..period_len]
    } else {
        period_heap.sort_unstable();
        &period_heap
    };
    let (mut has_member, mut has_total) = (false, false);
    let mut refs_stack = [0i32; 32];
    let mut refs_heap: Vec<i32> = Vec::new();
    for i in 0..2 {
        let set = list_nth(gsets.cast(), i);
        let slen = list_len(set) as usize;
        let refs_slice: &mut [i32] = if slen <= refs_stack.len() {
            for (j, slot) in refs_stack[..slen].iter_mut().enumerate() {
                *slot = list_nth_int(set.cast(), j as i32);
            }
            &mut refs_stack[..slen]
        } else {
            refs_heap.clear();
            refs_heap.reserve(slen);
            for j in 0..slen {
                refs_heap.push(list_nth_int(set.cast(), j as i32));
            }
            &mut refs_heap
        };
        refs_slice.sort_unstable();
        let mut ulen = 0usize;
        for k in 0..refs_slice.len() {
            if ulen == 0 || refs_slice[k] != refs_slice[ulen - 1] {
                refs_slice[ulen] = refs_slice[k];
                ulen += 1;
            }
        }
        let uniq = &mut refs_slice[..ulen];
        if uniq == period_refs {
            has_total = true;
        } else if let Some(pos) = uniq.iter().position(|&r| r == member_ref as i32) {
            uniq.copy_within(pos + 1..ulen, pos);
            if &uniq[..ulen - 1] == period_refs {
                has_member = true;
            }
        }
    }
    if !has_member || !has_total {
        return Ok(false);
    }
    backend::win_scope::scope_summary::MemberRollup { plan: p }.execute()?;
    Ok(true)
}
fn read_through_view(root: *mut sift_abi::HostPlannerInfo, relid: u32) -> bool {
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse);
    for i in 0..list_len(qi.rtable.cast()) {
        let rti = query::rte_info(list_nth(qi.rtable.cast(), i));
        if rti.kind == RTE_SUBQUERY && rti.relkind == RELKIND_VIEW && !rti.subquery.is_null() {
            let sqi = query::query_info(rti.subquery);
            for j in 0..list_len(sqi.rtable.cast()) {
                let irti = query::rte_info(list_nth(sqi.rtable.cast(), j));
                if irti.kind == RTE_RELATION && irti.relid as u32 == relid {
                    return true;
                }
            }
        }
    }
    false
}
pub fn scope_shape_why_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<*const c_char, SiftError> {
    unsafe {
        let cat = query::catalog_oids();
        let (col_am, scope_am) = (cat.col_am as u32, cat.scope_am as u32);
        let mut legs: Vec<(u32, u32, i16)> = Vec::new();
        let mut facts: Vec<i32> = Vec::new();
        let mut r = -1;
        loop {
            r = bms_next_member(rels, r);
            if r < 0 {
                break;
            }
            let pr = query::planner_rel(root, r as i64);
            if pr.is_null() {
                continue;
            }
            let ri = query::rel_info(pr.cast());
            for i in 0..list_len(ri.indexes) {
                let ix = list_nth(ri.indexes, i);
                let ii = query::index_info(ix);
                let relam = ii.am as u32;
                let pred_ok = (ii.flags & 2) != 0;
                if relam != col_am && (relam != scope_am || !pred_ok) {
                    continue;
                }
                let mut io = backend::win_scope::scope_summary::IndexLegs::default();
                io.oid = ii.oid;
                io.execute()?;
                if io.valid != 0 && !facts.contains(&r) {
                    facts.push(r);
                }
                let nl = io.count as usize;
                let lbuf = io.legs.cast::<u64>();
                for k in 0..nl {
                    legs.push((
                        *lbuf.add(k * 3) as u32,
                        *lbuf.add(k * 3 + 1) as u32,
                        *lbuf.add(k * 3 + 2) as i16,
                    ));
                }
            }
        }
        let leg_of = |rt_idx: i32| -> Option<(u32, u32, i16)> {
            let rta = query::planner_rt(root, rt_idx as u64);
            let rti = query::rte_info(rta);
            if rti.kind != RTE_RELATION {
                return None;
            }
            let oid = rti.relid as u32;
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
            let pr = query::planner_rel(root, r as i64);
            if !pr.is_null() {
                let rli = query::rel_lists(pr.cast());
                for i in 0..list_len(rli.restrictions.cast()) {
                    let rii = query::restrict_info(list_nth(rli.restrictions.cast(), i));
                    if pg::ast_volatile(rii.clause)? != 0 {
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
            let rta = query::planner_rt(root, k as u64);
            let rti = query::rte_info(rta);
            if rti.kind != RTE_RELATION {
                return Ok(sift_rs_f6_scope_shape_reason(1));
            }
            if rti.relkind == RELKIND_MATVIEW || rti.relkind == RELKIND_FOREIGN_TABLE {
                return Ok(sift_rs_f6_scope_shape_reason(2));
            }
            let inh = (rti.flags & 1) != 0;
            if !rti.sample.is_null()
                || (inh && rti.relkind == RELKIND_RELATION && {
                    let mut hs = backend::win_scope::scope_summary::HasSubclass::default();
                    hs.oid = rti.relid;
                    hs.execute()?;
                    hs.found != 0
                })
            {
                return Ok(sift_rs_f6_scope_shape_reason(3));
            }
            if read_through_view(root, rti.relid as u32) {
                return Ok(sift_rs_f6_scope_shape_reason(4));
            }
            let pr = query::planner_rel(root, k as i64);
            let rli = query::rel_lists(pr.cast());
            for i in 0..list_len(rli.restrictions.cast()) {
                let rii = query::restrict_info(list_nth(rli.restrictions.cast(), i));
                if pg::ast_subplans(rii.clause)? != 0 {
                    return Ok(sift_rs_f6_scope_shape_reason(5));
                }
                if crate::ile::safety_pred::node_may_raise_impl(rii.clause)? {
                    return Ok(sift_rs_f6_scope_shape_reason(5));
                }
            }
            let mut ke = backend::win_scope::scope_summary::JoinEquivalence::default();
            ke.root = root.cast();
            ke.first = leg.2 as i64;
            ke.second = s as i64;
            ke.count = k as i64;
            ke.execute()?;
            if !ke.root.is_null() {
                let expr = super::cstr_opt(ke.root.cast()).unwrap_or("");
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
        let mut sj_a = backend::win_scope::scope_summary::JoinList {
            root: root.cast(),
            ..Default::default()
        };
        sj_a.execute()?;
        let jlist = sj_a.root;
        let all_base = sj_a.aliases;
        for i in 0..list_len(jlist) {
            let mut sji = backend::win_scope::scope_summary::JoinKind {
                relation: list_nth(jlist, i).cast(),
                ..Default::default()
            };
            sji.execute()?;
            if sji.kind != JOIN_SEMI {
                continue;
            }
            let mut rhs = Vec::new();
            let mut b = -1;
            loop {
                b = bms_next_member(sji.relation, b);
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
        let rta = query::planner_rt(root, s as u64);
        let rti = query::rte_info(rta);
        if rti.relid as u32 == leg.0 {
            let mut kj = backend::win_scope::scope_summary::JoinKeys::default();
            kj.root = root.cast();
            kj.count = leg.2 as i64;
            kj.index = s as i64;
            kj.execute()?;
            if kj.flags != 0 {
                return Ok(sift_rs_f6_scope_shape_reason(9));
            }
        }
        Ok(ptr::null())
    }
}
pub fn marker_take_rs(p: *mut c_void, ri: *const c_void) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let cl = rii.clause;
    let mut hm = backend::win_scope::scope_summary::MarkerFlags {
        clause: cl,
        ..Default::default()
    };
    hm.execute()?;
    if hm.marker == 0 {
        return Ok(false);
    }
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let why: *const c_char = if !scope_en {
        c"disabled".as_ptr()
    } else {
        let mut tc = backend::win_scope::scope_summary::MarkerKeys::default();
        tc.plan = p;
        tc.filter = cl;
        tc.count = hm.inside;
        tc.execute()?;
        if tc.flags != 0 {
            return Ok(true);
        }
        let w: *const c_char = tc.plan.cast();
        if w.is_null() {
            return Ok(false);
        }
        w
    };
    backend::win_scope::scope_summary::MarkerNote {
        plan: p,
        reason: why.cast_mut().cast(),
    }
    .execute()?;
    Ok(false)
}
pub fn marker_pack_rs(m: *const c_void) -> Result<*mut c_void, SiftError> {
    if m.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut pa = backend::win_scope::scope_summary::MarkerOrder {
        marker: m.cast_mut(),
    };
    pa.execute()?;
    Ok(pa.marker)
}
pub fn marker_unpack_rs(l: *const sift_abi::PgList) -> Result<*mut c_void, SiftError> {
    if l.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut ua = backend::win_scope::scope_summary::NewMarker { list: l.cast_mut() };
    ua.execute()?;
    Ok(ua.list.cast())
}
