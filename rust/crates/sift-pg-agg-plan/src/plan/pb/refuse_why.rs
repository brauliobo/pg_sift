use super::PB_TAG_AGG as TAG_AGG;
use super::PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN;
use super::PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN;
use super::PB_TAG_INDEX_SCAN as TAG_INDEX_SCAN;
use super::PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN;
use super::backend;
use super::backend::query;
use super::misc_plan::{
    is_agg_scan_rs, plan_arm_rs, plan_top_arm_used_rs, stmt_collect_derived_rs,
};
use super::refuse::{
    ArmPrice, REFUSE, arm_detail, arm_why, find_or_add_arm, flush_trial_refusals, forget_arms,
    reset_arms_state, set_explain_from_state, sync_explain_flag,
};
use super::{
    TAG_BITMAP_INDEX_SCAN, TAG_EXECUTESTMT, TAG_GROUP, cstr_opt, list_len, list_nth, list_nth_oid,
    node_tag, pg_copy_object, pg_lappend, pg_mcxt_switch,
};
use crate::plan::consts::RTE_RELATION_WORD as RTE_RELATION;
use crate::plan::consts::{
    AGG_REFUSE_COST, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_NONE, AGG_REFUSE_OTHER, AGG_REFUSE_SCOPE,
    AGG_REFUSE_WHERE, CMD_SELECT, PG_COST_FUZZ,
};
use crate::plan::host::pg;
use crate::plan::ir::shape_refuse::{sift_agg_refusal_row, sift_rs_refuse_candidate_label};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_plan_ir::plan_arm_from_name;
pub fn plan_has_rs(
    p: *const sift_abi::PgNode,
    subplans: *const sift_abi::PgList,
    test: &dyn Fn(*const sift_abi::PgNode) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    if test(p)? {
        return Ok(true);
    }
    let tag = node_tag(p.cast());
    let pi = query::tail::plan_info(p.cast_mut().cast());
    let lefttree = pi.left;
    let righttree = pi.right;
    let init_plan = pi.init_plan;
    if tag == TAG_SUBQUERY_SCAN {
        let pe = query::tail::plan_extra(p.cast_mut().cast());
        if plan_has_rs(pe.children, subplans, test)? {
            return Ok(true);
        }
    } else {
        let kids = backend::run::path_properties::extra_children(p.cast_mut().cast())?;
        for i in 0..list_len(kids.cast()) {
            if plan_has_rs(list_nth(kids.cast(), i), subplans, test)? {
                return Ok(true);
            }
        }
    }
    for i in 0..list_len(init_plan.cast()) {
        let sp = list_nth(init_plan.cast(), i);
        let plan_id = query::node_fields::subplan_id(sp) as i32;
        if plan_id > 0 && plan_has_rs(list_nth(subplans.cast(), plan_id - 1), subplans, test)? {
            return Ok(true);
        }
    }
    if plan_has_rs(lefttree, subplans, test)? {
        return Ok(true);
    }
    plan_has_rs(righttree, subplans, test)
}
fn why_arms_rs(ps: *const sift_abi::handles::PlanState) -> Result<bool, SiftError> {
    flush_trial_refusals()?;
    let arms_snap = REFUSE.with(|r| r.borrow().arms.clone());
    let mut top: Vec<ArmPrice> = Vec::new();
    for a in arms_snap {
        if let Some(slot) = top
            .iter_mut()
            .find(|x| x.candidate_oid == a.candidate_oid && x.name == a.name)
        {
            if a.level < slot.level {
                *slot = a;
            }
        } else {
            top.push(a);
        }
    }
    let mut used_oids: Vec<u32> = Vec::new();
    let mut used_ams: Vec<u32> = Vec::new();
    let mut derived_done = false;
    let mut winners: Vec<ArmPrice> = Vec::new();
    if !ps.is_null() {
        let psi = query::tail::pstmt_info(ps.cast_mut().cast());
        let plan_tree = psi.plan;
        let subplans = psi.subplans;
        for a in &mut top {
            if a.name == "scope" {
                let planned = backend::run::path_properties::scope_planned(
                    ps.cast_mut().cast(),
                    a.scan.is_infinite(),
                )?;
                a.used = planned;
            } else if a.candidate_oid != 0 || a.name.starts_with("sift_") {
                if !derived_done {
                    let (oids, ams) = stmt_collect_derived_rs(ps.cast())?;
                    used_oids = oids;
                    used_ams = ams;
                    derived_done = true;
                }
                a.used = if a.candidate_oid != 0 {
                    used_oids.contains(&a.candidate_oid)
                } else {
                    let am = pg::index_am(a.name.as_ptr().cast_mut().cast(), a.name.len() as u64)?;
                    used_ams.contains(&(am as u32))
                };
                if a.used && a.candidate_oid != 0 && !winners.iter().any(|w| w.name == a.name) {
                    winners.push(a.clone());
                }
            } else {
                let arm_id = plan_arm_from_name(&a.name);
                if arm_id != 0 {
                    a.used = if a.level == 1 {
                        plan_top_arm_used_rs(plan_tree, arm_id)
                    } else {
                        plan_has_rs(plan_tree, subplans, &|node| {
                            Ok(node_tag(node.cast()) == TAG_CUSTOM_SCAN
                                && plan_arm_rs(node) == arm_id)
                        })?
                    };
                }
            }
        }
    }
    let explaining = REFUSE.with(|r| r.borrow().explaining);
    for a in &top {
        let priced = !a.scan.is_infinite() && !(!a.used && a.why_rows > a.scan_rows);
        let w = if !a.used && a.candidate_oid != 0 {
            winners.iter().find(|x| x.name == a.name)
        } else {
            None
        };
        let detail = arm_detail(a, explaining);
        report_arm(ReportArmArgs {
            name: &a.name,
            why: arm_why(a),
            detail: detail.as_deref(),
            used: a.used,
            scan: if priced { a.scan } else { 0.0 },
            normal: if priced { a.normal } else { -1.0 },
            arm: Some(a),
            winner: w,
        })?;
    }
    Ok(!top.is_empty())
}
fn tables_have_source(
    ps: *const sift_abi::handles::PlannedStmt,
    amoid: u32,
) -> Result<bool, SiftError> {
    let cat = query::catalog_oids();
    let tbl_am = cat.table_am as u32;
    let psi = query::tail::pstmt_info(ps.cast_mut().cast());
    let rtable = psi.rtable;
    for i in 0..list_len(rtable.cast()) {
        let rte = list_nth(rtable.cast(), i);
        let rti = query::rte_info(rte.cast());
        if rti.kind != RTE_RELATION {
            continue;
        }
        let relid = rti.relid;
        let (rel, rel_am, idx_list) = backend::run::tail::relation_indexes(relid)?;
        let mut found = rel_am == tbl_am;
        let mut close_err = Ok(());
        for j in 0..list_len(idx_list.cast()) {
            let ix = list_nth_oid(idx_list.cast(), j);
            match pg::relation_am(ix as u64) {
                Ok(am) => {
                    if am as u32 == amoid {
                        found = true;
                    }
                }
                Err(e) => {
                    close_err = Err(e);
                    break;
                }
            }
        }
        crate::plan::host::pg::table_close(rel, 1)?;
        close_err?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}
fn reads_index(p: *const sift_abi::PgNode, amoid: u32) -> Result<bool, SiftError> {
    let tag = node_tag(p.cast());
    if tag == TAG_CUSTOM_SCAN {
        return Ok(is_agg_scan_rs(p.cast()));
    }
    if tag == TAG_INDEX_SCAN || tag == TAG_INDEX_ONLY_SCAN || tag == TAG_BITMAP_INDEX_SCAN {
        let pe = query::tail::plan_extra(p.cast_mut().cast());
        let ix = pe.index_or_join;
        let am = pg::relation_am(ix)? as u32;
        return Ok(am == amoid);
    }
    Ok(false)
}
fn why_index_arm(
    raw: *mut u8,
    sql: *const c_char,
    ps: *const sift_abi::handles::PlannedStmt,
    ptypes: *const sift_abi::PgNode,
    nparams: i32,
    params: *mut sift_abi::handles::ParamListInfoData,
) -> Result<(), SiftError> {
    let cat = query::catalog_oids();
    let amoid = cat.col_am as u32;
    let psi = query::tail::pstmt_info(ps.cast_mut().cast());
    let plan_tree = psi.plan;
    let subplans = psi.subplans;
    let cmd_type = psi.command;
    if amoid == 0 || cmd_type != CMD_SELECT {
        return Ok(());
    }
    let has_aggs = plan_has_rs(plan_tree, subplans, &|n| {
        let t = node_tag(n.cast());
        Ok(t == TAG_AGG || t == TAG_GROUP || (t == TAG_CUSTOM_SCAN && is_agg_scan_rs(n)))
    })?;
    let used = if has_aggs {
        plan_has_rs(plan_tree, subplans, &|n| {
            Ok(node_tag(n.cast()) == TAG_CUSTOM_SCAN && is_agg_scan_rs(n))
        })?
    } else {
        plan_has_rs(plan_tree, subplans, &|n| reads_index(n.cast(), amoid))?
    };
    let pti = query::tail::plan_info(plan_tree.cast());
    let ps_cost = pti.total;
    if used {
        return report_arm(ReportArmArgs {
            name: "index",
            why: AGG_REFUSE_NONE,
            detail: None,
            used: true,
            scan: ps_cost,
            normal: -1.0,
            arm: None,
            winner: None,
        });
    }
    if !tables_have_source(ps, amoid)? {
        return report_arm(ReportArmArgs {
            name: "index",
            why: AGG_REFUSE_NO_SOURCE,
            detail: None,
            used: false,
            scan: 0.0,
            normal: -1.0,
            arm: None,
            winner: None,
        });
    }
    if has_aggs {
        return report_arm(ReportArmArgs {
            name: "single",
            why: AGG_REFUSE_OTHER,
            detail: None,
            used: false,
            scan: 0.0,
            normal: -1.0,
            arm: None,
            winner: None,
        });
    }
    let again = backend::run::tail::replan(
        raw.cast(),
        sql.cast_mut().cast(),
        ptypes.cast_mut(),
        params.cast(),
        nparams,
    )?;
    if !again.is_null() {
        let apsi = query::tail::pstmt_info(again.cast());
        if plan_has_rs(apsi.plan, apsi.subplans, &|n| reads_index(n.cast(), amoid))? {
            let apti = query::tail::plan_info(apsi.plan.cast());
            return report_arm(ReportArmArgs {
                name: "index",
                why: AGG_REFUSE_COST,
                detail: None,
                used: false,
                scan: apti.total,
                normal: ps_cost,
                arm: None,
                winner: None,
            });
        }
    }
    report_arm(ReportArmArgs {
        name: "index",
        why: AGG_REFUSE_WHERE,
        detail: None,
        used: false,
        scan: 0.0,
        normal: -1.0,
        arm: None,
        winner: None,
    })
}
fn why_select(
    raw: *mut u8,
    sql: *const c_char,
    ps: *const sift_abi::handles::PlannedStmt,
    ptypes: *const sift_abi::PgNode,
    nparams: i32,
    params: *mut sift_abi::handles::ParamListInfoData,
) -> Result<(), SiftError> {
    let placed = backend::run::path_properties::scope_placed(ps.cast_mut().cast())?;
    let placed_why = placed.cast::<c_char>();
    if !placed_why.is_null() {
        let why_s = unsafe { cstr_opt(placed_why) }.unwrap_or("").to_string();
        REFUSE.with(|r| {
            let mut st = r.borrow_mut();
            let idx = find_or_add_arm(&mut st, "scope", 0);
            st.arms[idx].why = AGG_REFUSE_SCOPE;
            st.arms[idx].detail = Some(why_s);
            st.arms[idx].placed = true;
        });
    }
    let had_arms = why_arms_rs(ps.cast())?;
    let why_store = REFUSE.with(|r| r.borrow().why_store);
    let count = backend::run::path_properties::tuple_count(why_store.cast())?;
    if !had_arms && count == 0 {
        why_index_arm(raw, sql, ps, ptypes, nparams, params)?;
    }
    let has_scope_arm = REFUSE.with(|r| r.borrow().arms.iter().any(|a| a.name == "scope"));
    if !has_scope_arm {
        let (unread_ptr, planned) =
            backend::run::path_properties::scope_unread(ps.cast_mut().cast())?;
        let unread_p = unread_ptr.cast::<c_char>();
        if !unread_p.is_null() {
            let unread = unsafe { cstr_opt(unread_p) };
            report_arm(ReportArmArgs {
                name: "scope",
                why: AGG_REFUSE_SCOPE,
                detail: unread,
                used: false,
                scan: 0.0,
                normal: -1.0,
                arm: None,
                winner: None,
            })?;
        } else if planned {
            report_arm(ReportArmArgs {
                name: "scope",
                why: AGG_REFUSE_NONE,
                detail: None,
                used: true,
                scan: 0.0,
                normal: -1.0,
                arm: None,
                winner: None,
            })?;
        }
    }
    Ok(())
}
pub fn explain_why_rs(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let [raw, sql, stmt, store, desc, cur_cx] = backend::run::tail::explain_input(fcinfo)?;
    let sql = sql.cast::<c_char>();
    let saved_explain = {
        let gf = query::guc_flags();
        (gf.flags & (1 << 8)) != 0
    };
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.why_store = store;
        st.why_desc = desc;
        st.arms_cx = cur_cx.cast();
        st.arms.clear();
    });
    sync_explain_flag(true);
    let run_res = (|| -> Result<(), SiftError> {
        if node_tag(stmt.cast()) == TAG_EXECUTESTMT {
            let ([eraw, qstr, stmt_list, ptypes, params, cplan, estate], nparams) =
                backend::run::tail::prepared_plan(stmt, sql.cast())?;
            let qstr = qstr.cast::<c_char>();
            let mut inner_res = Ok(());
            for i in 0..list_len(stmt_list.cast()) {
                let ps = list_nth(stmt_list.cast(), i);
                let psi = query::tail::pstmt_info(ps.cast());
                if psi.command == CMD_SELECT {
                    if let Err(e) =
                        why_select(eraw.cast(), qstr, ps.cast(), ptypes, nparams, params.cast())
                    {
                        inner_res = Err(e);
                        break;
                    }
                }
            }
            let _ = backend::run::tail::release_plan(cplan, estate.cast());
            inner_res
        } else {
            let again_raw = pg_copy_object(raw.cast())?;
            let stmts = backend::run::tail::plan_queries(raw.cast(), sql.cast())?;
            for i in 0..list_len(stmts.cast()) {
                let ps = list_nth(stmts.cast(), i);
                let psi = query::tail::pstmt_info(ps.cast());
                if psi.command == CMD_SELECT {
                    why_select(
                        again_raw.cast(),
                        sql,
                        ps.cast(),
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                    )?;
                }
            }
            Ok(())
        }
    })();
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.why_store = ptr::null_mut();
    });
    forget_arms();
    sync_explain_flag(saved_explain);
    run_res
}
pub fn refusal_slugs_rs(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let (store, desc) = backend::run::path_properties::begin_explain(fcinfo)?;
    let mut i: c_int = 1;
    loop {
        let mut slug = ptr::null();
        let mut text = ptr::null();
        let mut action = ptr::null();
        let mut limit = false;
        if !unsafe {
            sift_agg_refusal_row(
                i,
                &raw mut slug,
                &raw mut text,
                &raw mut action,
                &raw mut limit,
            )
        } {
            break;
        }
        backend::run::path_properties::explain_row(
            store.cast(),
            desc.cast(),
            slug.cast_mut().cast(),
            text.cast_mut().cast(),
            action.cast_mut().cast(),
            limit,
        )?;
        i += 1;
    }
    Ok(())
}
pub fn explain_take_rs() -> Result<*mut sift_abi::PgNode, SiftError> {
    explain_planned_rs(ptr::null())?;
    let (notes, cx, oids) = REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let n = st.explained;
        let c = st.explain_cx;
        let o = core::mem::take(&mut st.executed_preagg_oids);
        st.explained = ptr::null_mut();
        st.explain_cx = ptr::null_mut();
        st.executed_preagg_cx = ptr::null_mut();
        (n, c, o)
    });
    if oids.is_empty() || notes.is_null() || cx.is_null() {
        return Ok(notes);
    }
    let old = pg_mcxt_switch(cx)?;
    let mut kept: *mut sift_abi::PgNode = ptr::null_mut();
    let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
        for i in 0..list_len(notes.cast()) {
            let note = list_nth(notes.cast(), i);
            let (slug_ptr, coid) = backend::run::path_properties::note_candidate(note)?;
            let slug_p = slug_ptr.cast::<c_char>();
            let is_cost = unsafe { cstr_opt(slug_p) } == Some("cost");
            if !(is_cost && coid != 0 && oids.contains(&coid)) {
                kept = pg_lappend(kept, note)?;
            }
        }
        Ok(kept)
    })();
    let _ = pg_mcxt_switch(old);
    res
}
pub fn explain_planned_rs(ps: *const sift_abi::handles::PlanState) -> Result<(), SiftError> {
    let active = REFUSE.with(|r| {
        let st = r.borrow();
        st.explaining || st.noticing
    });
    if !active {
        return Ok(());
    }
    let _ = why_arms_rs(ps)?;
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        reset_arms_state(&mut st);
        st.arms_cx = ptr::null_mut();
        st.explaining = false;
        st.noticing = false;
        set_explain_from_state(&st);
    });
    Ok(())
}
struct EmitArmArgs<'a0, 'a1, 'a2, 'a3> {
    name: &'a0 str,
    why: u32,
    detail_in: Option<&'a1 str>,
    used: bool,
    scan: f64,
    normal: f64,
    arm: Option<&'a2 ArmPrice>,
    winner: Option<&'a3 ArmPrice>,
}
fn emit_arm(
    EmitArmArgs {
        name,
        why,
        detail_in,
        used,
        scan,
        normal,
        arm,
        winner,
    }: EmitArmArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut slug_p = ptr::null();
        let mut base_p = ptr::null();
        let mut action_p = ptr::null();
        let mut is_lim = false;
        let has_why = sift_agg_refusal_row(
            why as c_int,
            &raw mut slug_p,
            &raw mut base_p,
            &raw mut action_p,
            &raw mut is_lim,
        );
        let (explaining, why_store, why_desc, explain_cx, notice) = REFUSE.with(|r| {
            let st = r.borrow();
            (
                st.explaining,
                st.why_store,
                st.why_desc,
                st.explain_cx,
                st.notice,
            )
        });
        let slug = cstr_opt(slug_p);
        let mut base_text = cstr_opt(base_p).unwrap_or("");
        let action = cstr_opt(action_p);
        let mut owned_detail: Option<String> = detail_in.map(ToOwned::to_owned);
        if why == AGG_REFUSE_COST
            && let Some(a) = arm
            && why != a.why
        {
            let want_detail = explaining || !why_store.is_null();
            if let Some(w) = winner
                && a.candidate_oid != 0
            {
                let wname_p =
                    pg::relation_name(w.candidate_oid as u64)?.cast::<core::ffi::c_char>();
                let wname = cstr_opt(wname_p).unwrap_or("summary");
                base_text = "another summary candidate was selected";
                owned_detail = if want_detail {
                    Some(format!(
                        "winner={wname}, scan_cost={:.2} vs winner_cost={:.2}, normal_cost={:.2}",
                        a.scan, w.scan, a.normal
                    ))
                } else {
                    None
                };
            } else if a.normal >= 0.0 && a.scan * PG_COST_FUZZ < a.normal {
                base_text = "another plan was chosen";
                if a.candidate_oid != 0 {
                    owned_detail = if want_detail {
                        Some(format!(
                            "scan_cost={:.2} vs base_cost={:.2}",
                            a.scan, a.normal
                        ))
                    } else {
                        None
                    };
                }
            }
        }
        let reason = if !has_why {
            None
        } else if let Some(ref d) = owned_detail {
            Some(format!("{base_text} ({d})"))
        } else {
            Some(base_text.to_string())
        };
        if !why_store.is_null() {
            let natts = query::node_fields::why_desc_natts(why_desc) as i32;
            let (cost_col, index_col) = match natts {
                6 => (4, -1),
                7 => (5, -1),
                _ => (5, 7),
            };
            let cname = if index_col >= 0
                && let Some(a) = arm
                && a.candidate_oid != 0
            {
                pg::relation_name(a.candidate_oid as u64)?.cast::<core::ffi::c_char>()
            } else {
                ptr::null_mut()
            };
            backend::run::path_properties::WhyRow {
                store: why_store,
                desc: why_desc.cast(),
                name: name.as_ptr().cast_mut().cast(),
                slug: slug_p.cast_mut().cast(),
                reason: reason
                    .as_ref()
                    .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()),
                action: action_p.cast_mut().cast(),
                candidate: cname.cast(),
                used: u64::from(used),
                name_len: name.len() as u64,
                reason_len: reason.as_ref().map_or(0, |s| s.len() as u64),
                cost_col,
                index_col,
                scan,
                normal,
            }
            .execute()?;
        } else if !used
            && slug.is_some()
            && let Some(ref rsn) = reason
            && explaining
        {
            let mut name_c = Vec::with_capacity(name.len() + 1);
            name_c.extend_from_slice(name.as_bytes());
            name_c.push(0);
            let cand_lbl = sift_rs_refuse_candidate_label(name_c.as_ptr().cast());
            let new_list = backend::run::path_properties::RefusalNote {
                context: explain_cx,
                list: REFUSE.with(|r| r.borrow().explained).cast(),
                name: name.as_ptr().cast_mut().cast(),
                slug: slug_p.cast_mut().cast(),
                reason: rsn.as_ptr().cast_mut().cast(),
                candidate: cand_lbl.cast_mut().cast(),
                name_len: name.len() as u64,
                reason_len: rsn.len() as u64,
                oid: arm.map_or(0, |a| a.candidate_oid as u64),
                am: arm.map_or(0, |a| a.candidate_am as u64),
                ordinal: arm.map_or(-1, |a| a.cube_ordinal as i64),
                scan,
                normal,
                coverage: arm.map_or(-1.0, |a| a.coverage),
                linked_ratio: arm.map_or(-1.0, |a| a.linked_ratio),
            }
            .execute()?;
            REFUSE.with(|r| r.borrow_mut().explained = new_list);
        } else if !used
            && slug.is_some()
            && let Some(ref rsn) = reason
            && notice
        {
            backend::run::path_properties::RefusalNotice {
                slug: slug_p.cast_mut().cast(),
                reason: rsn.as_ptr().cast_mut().cast(),
                name: name.as_ptr().cast_mut().cast(),
                action: action.map_or(c"".as_ptr(), |_| action_p).cast_mut().cast(),
                reason_len: rsn.len() as u64,
                name_len: name.len() as u64,
            }
            .execute()?;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct ReportArmArgs<'a0, 'a1, 'a2, 'a3> {
    pub name: &'a0 str,
    pub why: u32,
    pub detail: Option<&'a1 str>,
    pub used: bool,
    pub scan: f64,
    pub normal: f64,
    pub arm: Option<&'a2 ArmPrice>,
    pub winner: Option<&'a3 ArmPrice>,
}
pub fn report_arm(
    ReportArmArgs {
        name,
        why,
        detail,
        used,
        scan,
        normal,
        arm,
        winner,
    }: ReportArmArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let explain_refusals = (gf.flags & (1 << 8)) != 0;
    if !explain_refusals {
        return Ok(());
    }
    if !used && why != AGG_REFUSE_NONE {
        backend::run::path_properties::record_refusal(why)?;
    }
    emit_arm(EmitArmArgs {
        name,
        why,
        detail_in: detail,
        used,
        scan,
        normal,
        arm,
        winner,
    })
}
