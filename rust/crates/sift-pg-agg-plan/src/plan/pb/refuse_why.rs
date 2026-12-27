//! Split from `pb/refuse.rs`: `plan_has`, `why_arms`, `sift.explain_why`,
//! `sift.refusal_slugs`, and EXPLAIN (SIFT) note reconciliation.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{pb_op_run, pb_op1, pb_op2};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_plan_ir::plan_arm_from_name;

use crate::plan::ir::shape_refuse::{sift_agg_refusal_row, sift_rs_refuse_candidate_label};

use super::misc_plan::{
    is_agg_scan_rs, plan_arm_rs, plan_top_arm_used_rs, stmt_collect_derived_rs,
};
use super::refuse::{
    ArmPrice, REFUSE, arm_detail, arm_why, find_or_add_arm, flush_trial_refusals, forget_arms,
    reset_arms_state, set_explain_from_state, sync_explain_flag,
};
use super::{
    PB_TAG_AGG as TAG_AGG, PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN,
    PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN, PB_TAG_INDEX_SCAN as TAG_INDEX_SCAN,
    PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN, SiftPbLeafArgs, TAG_BITMAP_INDEX_SCAN,
    TAG_EXECUTESTMT, TAG_GROUP, cstr_opt, list_len, list_nth, list_nth_oid, node_tag, pg_cat_oid,
    pg_cat_str, pg_copy_object, pg_lappend, pg_mcxt_switch,
};

use crate::plan::consts::{
    AGG_REFUSE_COST, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_NONE, AGG_REFUSE_OTHER, AGG_REFUSE_SCOPE,
    AGG_REFUSE_WHERE, CMD_SELECT, PG_COST_FUZZ, RTE_RELATION_WORD as RTE_RELATION,
};

pub fn plan_has_rs(
    p: *const c_void,
    subplans: *const c_void,
    test: &dyn Fn(*const c_void) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    if test(p)? {
        return Ok(true);
    }
    let tag = node_tag(p);
    let pi = query::tail::plan_info(p.cast_mut());
    let lefttree = pi.left;
    let righttree = pi.right;
    let init_plan = pi.init_plan;

    if tag == TAG_SUBQUERY_SCAN {
        let pe = query::tail::plan_extra(p.cast_mut());
        if plan_has_rs(pe.children, subplans, test)? {
            return Ok(true);
        }
    } else {
        let ec = pb_op1(
            backend::core_ops::path_properties::refuse_pg,
            6,
            p.cast_mut(),
        )?;
        let kids = ec.p[0];
        for i in 0..list_len(kids) {
            if plan_has_rs(list_nth(kids, i), subplans, test)? {
                return Ok(true);
            }
        }
    }
    for i in 0..list_len(init_plan) {
        let sp = list_nth(init_plan, i);
        let plan_id = query::node_fields::subplan_id(sp) as i32;
        if plan_id > 0 && plan_has_rs(list_nth(subplans, plan_id - 1), subplans, test)? {
            return Ok(true);
        }
    }
    if plan_has_rs(lefttree, subplans, test)? {
        return Ok(true);
    }
    plan_has_rs(righttree, subplans, test)
}

fn why_arms_rs(ps: *const c_void) -> Result<bool, SiftError> {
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
        let psi = query::tail::pstmt_info(ps.cast_mut());
        let plan_tree = psi.plan;
        let subplans = psi.subplans;

        for a in &mut top {
            if a.name == "scope" {
                let ca = pb_op1(
                    backend::core_ops::path_properties::refuse_pg,
                    if a.scan.is_infinite() { 7 } else { 8 },
                    ps.cast_mut(),
                )?;
                a.used = ca.u[0] != 0;
            } else if a.candidate_oid != 0 || a.name.starts_with("sift_") {
                if !derived_done {
                    let (oids, ams) = stmt_collect_derived_rs(ps)?;
                    used_oids = oids;
                    used_ams = ams;
                    derived_done = true;
                }
                a.used = if a.candidate_oid != 0 {
                    used_oids.contains(&a.candidate_oid)
                } else {
                    let mut ga = SiftPbLeafArgs::default();
                    ga.u[0] = 17; // get_index_am_oid(name, true)
                    ga.p[0] = a.name.as_ptr().cast_mut().cast();
                    ga.u[1] = a.name.len() as u64;
                    backend::core_ops::tail::cat_oid(&mut ga)?;
                    used_ams.contains(&(ga.u[0] as u32))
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
                            Ok(node_tag(node) == TAG_CUSTOM_SCAN && plan_arm_rs(node) == arm_id)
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

fn tables_have_source(ps: *const c_void, amoid: u32) -> Result<bool, SiftError> {
    let cat = query::catalog_oids();
    let tbl_am = cat.table_am as u32;

    let psi = query::tail::pstmt_info(ps.cast_mut());
    let rtable = psi.rtable;
    for i in 0..list_len(rtable) {
        let rte = list_nth(rtable, i);
        let rti = query::rte_info(rte);
        if rti.kind != RTE_RELATION {
            continue;
        }
        let relid = rti.relid;
        let mut oa = SiftPbLeafArgs::default();
        oa.u[0] = 0; // table_open(relid, AccessShareLock)
        oa.u[1] = relid;
        backend::core_ops::tail::rel_open_close(&mut oa)?;
        let rel = oa.p[0];
        let rel_am = oa.u[0] as u32;
        let idx_list = oa.p[1];
        let mut found = rel_am == tbl_am;
        let mut close_err = Ok(());
        for j in 0..list_len(idx_list) {
            let ix = list_nth_oid(idx_list, j);
            match pg_cat_oid(7, ix as u64, 0, 0, 0) {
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
        let _ca = pb_op1(backend::core_ops::tail::rel_open_close, 1, rel)?;
        close_err?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reads_index(p: *const c_void, amoid: u32) -> Result<bool, SiftError> {
    let tag = node_tag(p);
    if tag == TAG_CUSTOM_SCAN {
        return Ok(is_agg_scan_rs(p));
    }
    if tag == TAG_INDEX_SCAN || tag == TAG_INDEX_ONLY_SCAN || tag == TAG_BITMAP_INDEX_SCAN {
        let pe = query::tail::plan_extra(p.cast_mut());
        let ix = pe.index_or_join;
        let am = pg_cat_oid(7, ix, 0, 0, 0)? as u32;
        return Ok(am == amoid);
    }
    Ok(false)
}

fn why_index_arm(
    raw: *mut c_void,
    sql: *const c_char,
    ps: *const c_void,
    ptypes: *const c_void,
    nparams: i32,
    params: *mut c_void,
) -> Result<(), SiftError> {
    let cat = query::catalog_oids();
    let amoid = cat.col_am as u32;
    let psi = query::tail::pstmt_info(ps.cast_mut());
    let plan_tree = psi.plan;
    let subplans = psi.subplans;
    let cmd_type = psi.command;
    if amoid == 0 || cmd_type != CMD_SELECT {
        return Ok(());
    }
    let has_aggs = plan_has_rs(plan_tree, subplans, &|n| {
        let t = node_tag(n);
        Ok(t == TAG_AGG || t == TAG_GROUP || (t == TAG_CUSTOM_SCAN && is_agg_scan_rs(n)))
    })?;
    let used = if has_aggs {
        plan_has_rs(plan_tree, subplans, &|n| {
            Ok(node_tag(n) == TAG_CUSTOM_SCAN && is_agg_scan_rs(n))
        })?
    } else {
        plan_has_rs(plan_tree, subplans, &|n| reads_index(n, amoid))?
    };
    let pti = query::tail::plan_info(plan_tree);
    let ps_cost = pti.total;
    if used {
        return report_arm(
            "index",
            AGG_REFUSE_NONE,
            None,
            true,
            ps_cost,
            -1.0,
            None,
            None,
        );
    }
    if !tables_have_source(ps, amoid)? {
        return report_arm(
            "index",
            AGG_REFUSE_NO_SOURCE,
            None,
            false,
            0.0,
            -1.0,
            None,
            None,
        );
    }
    if has_aggs {
        return report_arm(
            "single",
            AGG_REFUSE_OTHER,
            None,
            false,
            0.0,
            -1.0,
            None,
            None,
        );
    }
    // Re-plan with enable_seqscan = off inside GUC nest level
    let mut pa = SiftPbLeafArgs::default();
    pa.u[0] = 0; // replan with enable_seqscan=off
    pa.p[0] = raw;
    pa.p[1] = sql.cast_mut().cast();
    pa.p[2] = ptypes.cast_mut();
    pa.p[3] = params;
    pa.i[0] = nparams as i64;
    backend::core_ops::tail::plan_run(&mut pa)?;
    let again = pa.p[0];
    if !again.is_null() {
        let apsi = query::tail::pstmt_info(again);
        if plan_has_rs(apsi.plan, apsi.subplans, &|n| reads_index(n, amoid))? {
            let apti = query::tail::plan_info(apsi.plan);
            return report_arm(
                "index",
                AGG_REFUSE_COST,
                None,
                false,
                apti.total,
                ps_cost,
                None,
                None,
            );
        }
    }
    report_arm(
        "index",
        AGG_REFUSE_WHERE,
        None,
        false,
        0.0,
        -1.0,
        None,
        None,
    )
}

fn why_select(
    raw: *mut c_void,
    sql: *const c_char,
    ps: *const c_void,
    ptypes: *const c_void,
    nparams: i32,
    params: *mut c_void,
) -> Result<(), SiftError> {
    let pa = pb_op1(
        backend::core_ops::path_properties::refuse_pg,
        9,
        ps.cast_mut(),
    )?;
    let placed_why = pa.p[0].cast::<c_char>();
    if !placed_why.is_null() {
        // SAFETY: `sift_agg_scope_placed` returns a NUL-terminated string.
        let why_s = unsafe { cstr_opt(placed_why) }.unwrap_or("").to_string();
        REFUSE.with(|r| {
            let mut st = r.borrow_mut();
            let idx = find_or_add_arm(&mut st, "scope", 0);
            st.arms[idx].why = AGG_REFUSE_SCOPE;
            st.arms[idx].detail = Some(why_s);
            st.arms[idx].placed = true;
        });
    }
    let had_arms = why_arms_rs(ps)?;
    let why_store = REFUSE.with(|r| r.borrow().why_store);
    let tc = pb_op1(backend::core_ops::path_properties::refuse_pg, 10, why_store)?;
    if !had_arms && tc.u[0] == 0 {
        why_index_arm(raw, sql, ps, ptypes, nparams, params)?;
    }
    let has_scope_arm = REFUSE.with(|r| r.borrow().arms.iter().any(|a| a.name == "scope"));
    if !has_scope_arm {
        let sa = pb_op1(
            backend::core_ops::path_properties::refuse_pg,
            11,
            ps.cast_mut(),
        )?;
        let unread_p = sa.p[0].cast::<c_char>();
        if !unread_p.is_null() {
            // SAFETY: NUL-terminated string from `sift_agg_scope_unread`.
            let unread = unsafe { cstr_opt(unread_p) };
            report_arm(
                "scope",
                AGG_REFUSE_SCOPE,
                unread,
                false,
                0.0,
                -1.0,
                None,
                None,
            )?;
        } else if sa.u[0] != 0 {
            report_arm("scope", AGG_REFUSE_NONE, None, true, 0.0, -1.0, None, None)?;
        }
    }
    Ok(())
}

pub fn explain_why_rs(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let pa = pb_op1(backend::core_ops::tail::plan_run, 1, fcinfo.cast())?;
    let raw = pa.p[0];
    let sql = pa.p[1].cast::<c_char>();
    let stmt = pa.p[2];
    let store = pa.p[3];
    let desc = pa.p[4];
    let cur_cx = pa.p[5];

    let saved_explain = {
        let gf = query::guc_flags();
        (gf.flags & (1 << 8)) != 0
    };
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.why_store = store;
        st.why_desc = desc;
        st.arms_cx = cur_cx;
        st.arms.clear();
    });
    sync_explain_flag(true);

    let run_res = (|| -> Result<(), SiftError> {
        if node_tag(stmt) == TAG_EXECUTESTMT {
            let ex = pb_op2(backend::core_ops::tail::plan_run, 2, stmt, sql.cast())?;
            let eraw = ex.p[0];
            let qstr = ex.p[1].cast::<c_char>();
            let stmt_list = ex.p[2];
            let ptypes = ex.p[3];
            let params = ex.p[4];
            let cplan = ex.p[5];
            let estate = ex.p[6];
            let nparams = ex.i[0] as i32;
            let mut inner_res = Ok(());
            for i in 0..list_len(stmt_list) {
                let ps = list_nth(stmt_list, i);
                let psi = query::tail::pstmt_info(ps);
                if psi.command == CMD_SELECT {
                    if let Err(e) = why_select(eraw, qstr, ps, ptypes, nparams, params) {
                        inner_res = Err(e);
                        break;
                    }
                }
            }
            let mut rel = SiftPbLeafArgs::default();
            rel.u[0] = 3; // ReleaseCachedPlan + FreeExecutorState
            rel.p[0] = cplan;
            rel.p[1] = estate;
            let _ = backend::core_ops::tail::plan_run(&mut rel);
            inner_res
        } else {
            let again_raw = pg_copy_object(raw)?;
            let pl = pb_op2(backend::core_ops::tail::plan_run, 4, raw, sql.cast())?;
            let stmts = pl.p[0];
            for i in 0..list_len(stmts) {
                let ps = list_nth(stmts, i);
                let psi = query::tail::pstmt_info(ps);
                if psi.command == CMD_SELECT {
                    why_select(again_raw, sql, ps, ptr::null(), 0, ptr::null_mut())?;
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
    let init = pb_op1(
        backend::core_ops::path_properties::refuse_pg,
        12,
        fcinfo.cast(),
    )?;
    let store = init.p[0];
    let desc = init.p[1];
    let mut i: c_int = 1;
    loop {
        let mut slug: *const c_char = ptr::null();
        let mut text: *const c_char = ptr::null();
        let mut action: *const c_char = ptr::null();
        let mut limit = false;
        // SAFETY: local pointers are valid.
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
        let _ = pb_op_run(
            backend::core_ops::path_properties::refuse_pg,
            SiftPbLeafArgs::default()
                .with_u(&[13, u64::from(limit)])
                .ptrs((
                    store,
                    desc,
                    slug.cast_mut(),
                    text.cast_mut(),
                    action.cast_mut(),
                )),
        )?;
        i += 1;
    }
    Ok(())
}

pub fn explain_take_rs() -> Result<*mut c_void, SiftError> {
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
    let mut kept: *mut c_void = ptr::null_mut();
    let res = (|| -> Result<*mut c_void, SiftError> {
        for i in 0..list_len(notes) {
            let note = list_nth(notes, i);
            let ni = pb_op1(backend::core_ops::path_properties::refuse_pg, 14, note)?;
            let slug_p = ni.p[0].cast::<c_char>();
            let coid = ni.u[0] as u32;
            // SAFETY: `slug_p` is null or NUL-terminated.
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

pub fn explain_planned_rs(ps: *const c_void) -> Result<(), SiftError> {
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
    let mut slug_p: *const c_char = ptr::null();
    let mut base_p: *const c_char = ptr::null();
    let mut action_p: *const c_char = ptr::null();
    let mut is_lim = false;
    // SAFETY: local out pointers are valid.
    let has_why = unsafe {
        sift_agg_refusal_row(
            why as c_int,
            &raw mut slug_p,
            &raw mut base_p,
            &raw mut action_p,
            &raw mut is_lim,
        )
    };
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

    // SAFETY: static strings returned by `sift_agg_refusal_row`.
    let slug = unsafe { cstr_opt(slug_p) };
    // SAFETY: static strings returned by `sift_agg_refusal_row`.
    let mut base_text = unsafe { cstr_opt(base_p) }.unwrap_or("");
    // SAFETY: static strings returned by `sift_agg_refusal_row`.
    let action = unsafe { cstr_opt(action_p) };

    let mut owned_detail: Option<String> = detail_in.map(ToOwned::to_owned);
    if why == AGG_REFUSE_COST
        && let Some(a) = arm
        && why != a.why
    {
        let want_detail = explaining || !why_store.is_null();
        if let Some(w) = winner
            && a.candidate_oid != 0
        {
            let wname_p = pg_cat_str(2, w.candidate_oid as u64, 0, ptr::null())?;
            // SAFETY: `get_rel_name` returns NULL or NUL-terminated string.
            let wname = unsafe { cstr_opt(wname_p) }.unwrap_or("summary");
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
            pg_cat_str(2, a.candidate_oid as u64, 0, ptr::null())?
        } else {
            ptr::null_mut()
        };
        let mut pa = SiftPbLeafArgs::default();
        pa.u[0] = 1; // put why_store row
        pa.p[0] = why_store;
        pa.p[1] = why_desc;
        pa.p[2] = name.as_ptr().cast_mut().cast();
        pa.p[3] = slug_p.cast_mut().cast();
        pa.p[4] = reason
            .as_ref()
            .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
        pa.p[5] = action_p.cast_mut().cast();
        pa.p[6] = cname.cast();
        pa.u[1] = u64::from(used);
        pa.u[2] = name.len() as u64;
        pa.u[3] = reason.as_ref().map_or(0, |s| s.len() as u64);
        pa.i[0] = cost_col;
        pa.i[1] = index_col;
        pa.d[0] = scan;
        pa.d[1] = normal;
        backend::core_ops::path_properties::refuse_pg(&mut pa)?;
    } else if !used
        && slug.is_some()
        && let Some(ref rsn) = reason
        && explaining
    {
        let mut name_c = Vec::with_capacity(name.len() + 1);
        name_c.extend_from_slice(name.as_bytes());
        name_c.push(0);
        // SAFETY: `name_c` is NUL-terminated.
        let cand_lbl = unsafe { sift_rs_refuse_candidate_label(name_c.as_ptr().cast()) };
        let mut ea = SiftPbLeafArgs::default();
        ea.u[0] = 2; // append SiftRefusalNote in explain_cx
        ea.p[0] = explain_cx;
        ea.p[1] = REFUSE.with(|r| r.borrow().explained);
        ea.p[2] = name.as_ptr().cast_mut().cast();
        ea.p[3] = slug_p.cast_mut().cast();
        ea.p[4] = rsn.as_ptr().cast_mut().cast();
        ea.p[5] = cand_lbl.cast_mut().cast();
        ea.u[1] = name.len() as u64;
        ea.u[2] = rsn.len() as u64;
        ea.u[3] = arm.map_or(0, |a| a.candidate_oid as u64);
        ea.u[4] = arm.map_or(0, |a| a.candidate_am as u64);
        ea.i[0] = arm.map_or(-1, |a| a.cube_ordinal as i64);
        ea.d[0] = scan;
        ea.d[1] = normal;
        ea.d[2] = arm.map_or(-1.0, |a| a.coverage);
        ea.d[3] = arm.map_or(-1.0, |a| a.linked_ratio);
        backend::core_ops::path_properties::refuse_pg(&mut ea)?;
        let new_list = ea.p[0];
        REFUSE.with(|r| r.borrow_mut().explained = new_list);
    } else if !used
        && slug.is_some()
        && let Some(ref rsn) = reason
        && notice
    {
        let mut na = SiftPbLeafArgs::default();
        na.u[0] = 3; // ereport(NOTICE, ...)
        na.p[0] = slug_p.cast_mut().cast();
        na.p[1] = rsn.as_ptr().cast_mut().cast();
        na.p[2] = name.as_ptr().cast_mut().cast();
        na.p[3] = action.map_or(c"".as_ptr(), |_| action_p).cast_mut().cast();
        na.u[1] = rsn.len() as u64;
        na.u[2] = name.len() as u64;
        backend::core_ops::path_properties::refuse_pg(&mut na)?;
    }
    Ok(())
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
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 4; // sift_stats_refusal(why, -1)
        sa.i[0] = why as i64;
        backend::core_ops::path_properties::refuse_pg(&mut sa)?;
    }
    emit_arm(name, why, detail, used, scan, normal, arm, winner)
}
