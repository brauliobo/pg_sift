use super::backend::query;
use super::misc_plan::{is_agg_scan_rs, plan_arm_rs, plan_top_arm_used_rs, stmt_collect_derived_rs};
use super::refuse::{
    ArmPrice, REFUSE, arm_detail, arm_why, find_or_add_arm, flush_trial_refusals, forget_arms, reset_arms_state,
    set_explain_from_state, sync_explain_flag,
};
use super::{
    PB_TAG_AGG as TAG_AGG, PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN, PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN,
    PB_TAG_INDEX_SCAN as TAG_INDEX_SCAN, PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN, PlanOpt, StmtOpt,
    TAG_BITMAP_INDEX_SCAN, TAG_EXECUTESTMT, TAG_GROUP, backend, cstr_opt, node_tag, pg_copy_object, pg_lappend, tag_of,
};
use crate::pg::NodeOpt;
use crate::plan::consts::{
    AGG_REFUSE_COST, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_NONE, AGG_REFUSE_OTHER, AGG_REFUSE_SCOPE, AGG_REFUSE_WHERE,
    PG_COST_FUZZ,
};
use crate::plan::host::pg;
use crate::plan::ir::shape_refuse::{sift_agg_refusal_row, sift_rs_refuse_candidate_label};
use crate::plan::scope::route_plan::{scope_placed, scope_planned, scope_scan_planned, scope_unread};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostCallInfo, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use sift_plan_ir::plan_arm_from_name;
type PlanTest<'t> = &'t dyn Fn(PgRef<'_, sys::Plan>) -> Result<bool, SiftError>;
pub fn plan_has_rs(
    plan: PlanOpt<'_>,
    subplans: PgListRef<'_, sys::Node>,
    test: PlanTest<'_>,
) -> Result<bool, SiftError> {
    let Some(plan) = plan else {
        return Ok(false);
    };
    if test(plan)? {
        return Ok(true);
    }
    let below = |node: Option<PgRef<'_, sys::Node>>| plan_has_rs(node.and_then(PgRef::cast), subplans, test);
    if tag_of(Some(plan)) == TAG_SUBQUERY_SCAN {
        let sub = plan.node().cast::<sys::SubqueryScan>().and_then(|scan| scan.subplan());
        if plan_has_rs(sub, subplans, test)? {
            return Ok(true);
        }
    } else {
        let kids = backend::run::path_properties::extra_children(plan.as_ptr().cast())?;
        // SAFETY: the plans below a node are a list in the planner context.
        for kid in unsafe { PgListRef::from_raw(kids.cast()) } {
            if below(kid)? {
                return Ok(true);
            }
        }
    }
    for sub in plan.init_plan() {
        let id = sub.and_then(|s| s.cast::<sys::SubPlan>()).map_or(0, |s| s.plan_id());
        let index = id.checked_sub(1).and_then(|i| usize::try_from(i).ok());
        if let Some(index) = index
            && below(subplans.get(index))?
        {
            return Ok(true);
        }
    }
    Ok(plan_has_rs(plan.lefttree(), subplans, test)? || plan_has_rs(plan.righttree(), subplans, test)?)
}
fn why_arms_rs(stmt: StmtOpt<'_>) -> Result<bool, SiftError> {
    flush_trial_refusals()?;
    let arms_snap = REFUSE.with(|r| r.borrow().arms.clone());
    let mut top: Vec<ArmPrice> = Vec::new();
    for a in arms_snap {
        if let Some(slot) = top.iter_mut().find(|x| x.candidate_oid == a.candidate_oid && x.name == a.name) {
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
    if let Some(statement) = stmt {
        let (plan_tree, subplans) = (statement.plan_tree(), statement.subplans());
        for a in &mut top {
            if a.name == "scope" {
                let planned = if a.scan.is_infinite() { scope_planned } else { scope_scan_planned };
                a.used = planned(statement)?;
            } else if a.candidate_oid != 0 || a.name.starts_with("sift_") {
                if !derived_done {
                    let (oids, ams) = stmt_collect_derived_rs(stmt)?;
                    used_oids = oids;
                    used_ams = ams;
                    derived_done = true;
                }
                a.used = if a.candidate_oid != 0 {
                    used_oids.contains(&a.candidate_oid)
                } else {
                    let am = pg::index_am(a.name.as_ptr() as *mut PgNode, a.name.len() as u64)?;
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
                            Ok(tag_of(Some(node)) == TAG_CUSTOM_SCAN && plan_arm_rs(Some(node)) == arm_id)
                        })?
                    };
                }
            }
        }
    }
    let explaining = REFUSE.with(|r| r.borrow().explaining);
    for a in &top {
        let priced = !a.scan.is_infinite() && !(!a.used && a.why_rows > a.scan_rows);
        let w = if !a.used && a.candidate_oid != 0 { winners.iter().find(|x| x.name == a.name) } else { None };
        let detail = arm_detail(a, explaining);
        report_arm(
            &a.name,
            arm_why(a),
            detail.as_deref(),
            a.used,
            if priced { a.scan } else { 0.0 },
            if priced { a.normal } else { -1.0 },
            Some(a),
            w,
        )?;
    }
    Ok(!top.is_empty())
}
fn tables_have_source(stmt: PgRef<'_, sys::PlannedStmt>, amoid: u32) -> Result<bool, SiftError> {
    let cat = query::catalog_oids();
    let tbl_am = cat.table_am as u32;
    for rte in stmt.rtable().of::<sys::RangeTblEntry>() {
        if rte.rtekind() != sys::RTEKind::RTE_RELATION {
            continue;
        }
        let (rel, rel_am, idx_list) = backend::run::relation_indexes(rte.relid().into())?;
        let mut found = rel_am == tbl_am;
        let mut close_err = Ok(());
        for ix in crate::plan::host::client::list_oids((idx_list).cast()) {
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
        crate::plan::host::pg::table_close(rel, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        close_err?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}
fn reads_index(plan: PgRef<'_, sys::Plan>, amoid: u32) -> Result<bool, SiftError> {
    let tag = tag_of(Some(plan));
    if tag == TAG_CUSTOM_SCAN {
        return Ok(is_agg_scan_rs(Some(plan)));
    }
    let node = plan.node();
    let index = match tag {
        TAG_INDEX_SCAN => node.cast::<sys::IndexScan>().map(|s| s.indexid()),
        TAG_INDEX_ONLY_SCAN => node.cast::<sys::IndexOnlyScan>().map(|s| s.indexid()),
        TAG_BITMAP_INDEX_SCAN => node.cast::<sys::BitmapIndexScan>().map(|s| s.indexid()),
        _ => None,
    };
    match index {
        Some(index) => Ok(pg::relation_am(index.into())? as u32 == amoid),
        None => Ok(false),
    }
}
fn is_agg_scan(plan: PgRef<'_, sys::Plan>) -> bool {
    tag_of(Some(plan)) == TAG_CUSTOM_SCAN && is_agg_scan_rs(Some(plan))
}
fn why_index_arm(
    raw: NodeOpt<'_>,
    sql: Option<&CStr>,
    stmt: PgRef<'_, sys::PlannedStmt>,
    ptypes: NodeOpt<'_>,
    nparams: i32,
    params: Option<PgRef<'_, sys::ParamListInfoData>>,
) -> Result<(), SiftError> {
    let cat = query::catalog_oids();
    let amoid = cat.col_am as u32;
    let (plan_tree, subplans) = (stmt.plan_tree(), stmt.subplans());
    if amoid == 0 || stmt.command_type() != sys::CmdType::CMD_SELECT {
        return Ok(());
    }
    let has_aggs = plan_has_rs(plan_tree, subplans, &|n| {
        let t = tag_of(Some(n));
        Ok(t == TAG_AGG || t == TAG_GROUP || is_agg_scan(n))
    })?;
    let used = if has_aggs {
        plan_has_rs(plan_tree, subplans, &|n| Ok(is_agg_scan(n)))?
    } else {
        plan_has_rs(plan_tree, subplans, &|n| reads_index(n, amoid))?
    };
    let ps_cost = plan_tree.map_or(0.0, |p| p.total_cost());
    if used {
        return report_arm("index", AGG_REFUSE_NONE, None, true, ps_cost, -1.0, None, None);
    }
    if !tables_have_source(stmt, amoid)? {
        return report_arm("index", AGG_REFUSE_NO_SOURCE, None, false, 0.0, -1.0, None, None);
    }
    if has_aggs {
        return report_arm("single", AGG_REFUSE_OTHER, None, false, 0.0, -1.0, None, None);
    }
    let again = backend::run::replan(raw.as_ptr(), sql, ptypes, params.as_ptr().cast(), nparams)?;
    // SAFETY: the replan gives NULL or a statement in the planner context.
    if let Some(again) = unsafe { PgRef::from_raw(again.cast::<sys::PlannedStmt>()) }
        && plan_has_rs(again.plan_tree(), again.subplans(), &|n| reads_index(n, amoid))?
    {
        let cost = again.plan_tree().map_or(0.0, |p| p.total_cost());
        return report_arm("index", AGG_REFUSE_COST, None, false, cost, ps_cost, None, None);
    }
    report_arm("index", AGG_REFUSE_WHERE, None, false, 0.0, -1.0, None, None)
}
fn why_select(
    raw: NodeOpt<'_>,
    sql: Option<&CStr>,
    stmt: PgRef<'_, sys::PlannedStmt>,
    ptypes: NodeOpt<'_>,
    nparams: i32,
    params: Option<PgRef<'_, sys::ParamListInfoData>>,
) -> Result<(), SiftError> {
    backend::run::path_properties::check_permissions(stmt)?;
    if let Some(why) = scope_placed(stmt)? {
        let why_s = why.to_string_lossy().into_owned();
        REFUSE.with(|r| {
            let mut st = r.borrow_mut();
            let idx = find_or_add_arm(&mut st, "scope", 0);
            st.arms[idx].why = AGG_REFUSE_SCOPE;
            st.arms[idx].detail = Some(why_s);
            st.arms[idx].placed = true;
        });
    }
    let had_arms = why_arms_rs(Some(stmt))?;
    let why_store = REFUSE.with(|r| r.borrow().why_store);
    let count = backend::run::path_properties::tuple_count(why_store.cast())?;
    if !had_arms && count == 0 {
        why_index_arm(raw, sql, stmt, ptypes, nparams, params)?;
    }
    let has_scope_arm = REFUSE.with(|r| r.borrow().arms.iter().any(|a| a.name == "scope"));
    if !has_scope_arm {
        if let Some(unread) = scope_unread(stmt)? {
            report_arm("scope", AGG_REFUSE_SCOPE, Some(&unread), false, 0.0, -1.0, None, None)?;
        } else if scope_planned(stmt)? {
            report_arm("scope", AGG_REFUSE_NONE, None, true, 0.0, -1.0, None, None)?;
        }
    }
    Ok(())
}
pub fn explain_why_rs(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    let [raw, sql, stmt, store, desc, cur_cx] = backend::run::explain_input(fcinfo)?;
    let query = (!sql.is_null()).then(|| unsafe { CStr::from_ptr(sql.cast()) });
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
                backend::run::prepared_plan(stmt, sql.cast())?;
            let qstr = (!qstr.is_null()).then(|| unsafe { CStr::from_ptr(qstr.cast()) });
            // SAFETY: the prepared plan holds its statement, types and parameters until it is released.
            let (eraw, stmts, ptypes, params) = unsafe {
                (
                    PgRef::from_raw(eraw),
                    PgListRef::<sys::Node>::from_raw(stmt_list.cast()),
                    PgRef::from_raw(ptypes),
                    PgRef::from_raw(params.cast::<sys::ParamListInfoData>()),
                )
            };
            let mut inner_res = Ok(());
            for ps in stmts.of::<sys::PlannedStmt>().filter(|ps| ps.command_type() == sys::CmdType::CMD_SELECT) {
                inner_res = why_select(eraw, qstr, ps, ptypes, nparams, params);
                if inner_res.is_err() {
                    break;
                }
            }
            let _ = backend::run::release_plan(cplan, estate.cast());
            inner_res
        } else {
            let again_raw = pg_copy_object(raw.cast())?;
            let stmts = backend::run::plan_queries(raw.cast(), sql.cast())?;
            // SAFETY: the copy and the statements stay in the planner context.
            let (again_raw, stmts) =
                unsafe { (PgRef::from_raw(again_raw), PgListRef::<sys::Node>::from_raw(stmts.cast())) };
            for ps in stmts.of::<sys::PlannedStmt>().filter(|ps| ps.command_type() == sys::CmdType::CMD_SELECT) {
                why_select(again_raw, query, ps, None, 0, None)?;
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
pub fn refusal_slugs_rs(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    let (store, desc) = backend::run::path_properties::begin_explain(fcinfo)?;
    let mut i: c_int = 1;
    while let Some(row) = sift_agg_refusal_row(i) {
        backend::run::path_properties::explain_row(store.cast(), desc.cast(), row)?;
        i += 1;
    }
    Ok(())
}
pub fn explain_take_rs() -> Result<*mut PgNode, SiftError> {
    explain_planned_rs(None)?;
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
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let mut kept: *mut PgNode = ptr::null_mut();
    let res = (|| -> Result<*mut PgNode, SiftError> {
        for note in crate::plan::host::client::list_ptrs((notes).cast()) {
            let (slug_ptr, coid) = backend::run::path_properties::note_candidate(note)?;
            let slug_p = slug_ptr.cast::<c_char>();
            let is_cost = unsafe { cstr_opt(slug_p) } == Some("cost");
            if !(is_cost && coid != 0 && oids.contains(&coid)) {
                kept = pg_lappend(kept, note)?;
            }
        }
        Ok(kept)
    })();
    drop(_old_mcxt);
    res
}
pub fn explain_planned_rs(stmt: StmtOpt<'_>) -> Result<(), SiftError> {
    let active = REFUSE.with(|r| {
        let st = r.borrow();
        st.explaining || st.noticing
    });
    if !active {
        return Ok(());
    }
    let _ = why_arms_rs(stmt)?;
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
fn emit_arm(
    name: &str,
    why: u32,
    detail_in: Option<&str>,
    used: bool,
    scan: f64,
    normal: f64,
    arm: Option<&ArmPrice>,
    winner: Option<&ArmPrice>,
) -> Result<(), SiftError> {
    unsafe {
        let row = sift_agg_refusal_row(why as c_int);
        let slug_p = row.map_or(ptr::null(), |r| r.slug.as_ptr());
        let action_p = row.map_or(ptr::null(), |r| r.action.as_ptr());
        let (explaining, why_store, why_desc, explain_cx, notice) = REFUSE.with(|r| {
            let st = r.borrow();
            (st.explaining, st.why_store, st.why_desc, st.explain_cx, st.notice)
        });
        let slug = row.and_then(|r| r.slug.to_str().ok());
        let mut base_text = row.and_then(|r| r.text.to_str().ok()).unwrap_or("");
        let action = row.and_then(|r| r.action.to_str().ok());
        let mut owned_detail: Option<String> = detail_in.map(ToOwned::to_owned);
        if why == AGG_REFUSE_COST
            && let Some(a) = arm
            && why != a.why
        {
            let want_detail = explaining || !why_store.is_null();
            if let Some(w) = winner
                && a.candidate_oid != 0
            {
                let wname_p = pg::relation_name(w.candidate_oid as u64)?.cast::<core::ffi::c_char>();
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
                        Some(format!("scan_cost={:.2} vs base_cost={:.2}", a.scan, a.normal))
                    } else {
                        None
                    };
                }
            }
        }
        let reason = if row.is_none() {
            None
        } else if let Some(ref d) = owned_detail {
            Some(format!("{base_text} ({d})"))
        } else {
            Some(base_text.to_string())
        };
        if !why_store.is_null() {
            let natts = query::node_fields::why_desc_natts(PgRef::from_raw(why_desc)) as i32;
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
                name: name.as_ptr().cast(),
                slug: slug_p,
                reason: reason.as_ref().map_or(ptr::null(), |s| s.as_ptr().cast()),
                action: action_p,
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
            let cand_lbl = sift_rs_refuse_candidate_label(core::ffi::CStr::from_ptr(name_c.as_ptr().cast())).as_ptr();
            let new_list = backend::run::path_properties::RefusalNote {
                context: explain_cx,
                list: REFUSE.with(|r| r.borrow().explained).cast(),
                name: name.as_ptr().cast(),
                slug: slug_p,
                reason: rsn.as_ptr().cast(),
                candidate: cand_lbl,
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
                slug: slug_p,
                reason: rsn.as_ptr().cast(),
                name: name.as_ptr().cast(),
                action: action.map_or(c"".as_ptr(), |_| action_p),
                reason_len: rsn.len() as u64,
                name_len: name.len() as u64,
            }
            .execute()?;
        }
        Ok(())
    }
}
pub fn report_arm(
    name: &str,
    why: u32,
    detail: Option<&str>,
    used: bool,
    scan: f64,
    normal: f64,
    arm: Option<&ArmPrice>,
    winner: Option<&ArmPrice>,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let explain_refusals = (gf.flags & (1 << 8)) != 0;
    if !explain_refusals {
        return Ok(());
    }
    if !used && why != AGG_REFUSE_NONE {
        backend::run::path_properties::record_refusal(why)?;
    }
    emit_arm(name, why, detail, used, scan, normal, arm, winner)
}
