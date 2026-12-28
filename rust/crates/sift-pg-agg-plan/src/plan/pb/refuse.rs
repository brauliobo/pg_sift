use super::backend;
use super::backend::query;
use super::cstr_opt;
use crate::plan::consts::{AGG_REFUSE_COST, AGG_REFUSE_NONE};
use crate::plan::cost::scope::{SiftRsRefusalArmWhyArgs, sift_rs_refusal_arm_why};
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::AGG_REFUSE_GROUP_MEMORY;
use sift_plan_ir::{
    ArmRestoreClassifyArgs, ArmRestoreShouldReplaceArgs, arm_cost_within_fuzz,
    arm_restore_classify, arm_restore_should_replace, refusal_cat_name,
};
#[derive(Clone, Debug)]
pub struct ArmPrice {
    pub name: String,
    pub scan: f64,
    pub normal: f64,
    pub used: bool,
    pub why: u32,
    pub detail: Option<String>,
    spill: f64,
    spill_detail: Option<String>,
    of_shape: bool,
    pub placed: bool,
    cost_note: Option<String>,
    pub why_rows: f64,
    pub scan_rows: f64,
    pub level: i32,
    pub candidate_oid: u32,
    pub candidate_am: u32,
    pub cube_ordinal: i32,
    pub coverage: f64,
    pub linked_ratio: f64,
}
#[derive(Clone, Debug)]
struct TrialRefusal {
    arm: String,
    detail: Option<String>,
    why: u32,
    scan: f64,
    normal: f64,
}
#[derive(Clone, Debug)]
struct SavedArms {
    pub arms: Vec<ArmPrice>,
    deferred: Vec<TrialRefusal>,
}
#[derive(Debug)]
pub struct RefuseState {
    pub notice: bool,
    count: bool,
    pub explaining: bool,
    pub explained: *mut sift_abi::PgNode,
    pub explain_cx: *mut sift_abi::HostMemCtx,
    pub why_store: *mut sift_abi::PgNode,
    pub why_desc: *mut sift_abi::PgNode,
    pub noticing: bool,
    pub arms_cx: *mut sift_abi::HostMemCtx,
    watched_cx: *mut sift_abi::HostMemCtx,
    pub arms: Vec<ArmPrice>,
    trial_refusals: Vec<TrialRefusal>,
    trial_depth: i32,
    cur_query_level: i32,
    saved_stack: Vec<Option<SavedArms>>,
    pub executed_preagg_oids: Vec<u32>,
    pub executed_preagg_cx: *mut sift_abi::HostMemCtx,
}
impl Default for RefuseState {
    fn default() -> Self {
        Self {
            notice: false,
            count: false,
            explaining: false,
            explained: ptr::null_mut(),
            explain_cx: ptr::null_mut(),
            why_store: ptr::null_mut(),
            why_desc: ptr::null_mut(),
            noticing: false,
            arms_cx: ptr::null_mut(),
            watched_cx: ptr::null_mut(),
            arms: Vec::new(),
            trial_refusals: Vec::new(),
            trial_depth: 0,
            cur_query_level: 1,
            saved_stack: Vec::new(),
            executed_preagg_oids: Vec::new(),
            executed_preagg_cx: ptr::null_mut(),
        }
    }
}
sift_pg_base::pg_backend_local! {
    pub static REFUSE: RefCell<RefuseState> = RefCell::new(RefuseState::default());
}
pub use query::explain_refusals as sync_explain_flag;
pub fn set_explain_from_state(st: &RefuseState) {
    sync_explain_flag(st.notice || st.count || st.explaining);
}
pub fn reset_arms_state(st: &mut RefuseState) {
    st.arms.clear();
    st.trial_refusals.clear();
    st.trial_depth = 0;
    st.cur_query_level = 1;
    st.saved_stack.clear();
}
#[inline]
fn is_noting_arms(st: &RefuseState) -> bool {
    !st.why_store.is_null() || st.explaining || st.noticing
}
pub fn arms_noted() -> bool {
    REFUSE.with(|r| is_noting_arms(&r.borrow()))
}
pub fn on_assign_notice(newval: bool) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.notice = newval;
        set_explain_from_state(&st);
    });
}
pub fn on_assign_count(newval: bool) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.count = newval;
        set_explain_from_state(&st);
    });
}
pub fn on_forget_cx(arg: *mut sift_abi::PgNode) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        if arg == st.explain_cx.cast() {
            st.explain_cx = ptr::null_mut();
            st.explained = ptr::null_mut();
            st.executed_preagg_oids.clear();
            st.executed_preagg_cx = ptr::null_mut();
            st.explaining = false;
        }
        if arg == st.arms_cx.cast() {
            st.arms_cx = ptr::null_mut();
            reset_arms_state(&mut st);
            st.noticing = false;
        }
        if arg == st.watched_cx.cast() {
            st.watched_cx = ptr::null_mut();
        }
        set_explain_from_state(&st);
    });
}
pub fn forget_arms() {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.explained = ptr::null_mut();
        st.executed_preagg_oids.clear();
        st.executed_preagg_cx = ptr::null_mut();
        st.explaining = false;
        st.noticing = false;
        reset_arms_state(&mut st);
        st.explain_cx = ptr::null_mut();
        st.arms_cx = ptr::null_mut();
        set_explain_from_state(&st);
    });
}
pub extern "C" fn sift_agg_arms_noted() -> bool {
    arms_noted()
}
pub fn sift_agg_refuse_enter_level(level: c_int) -> c_int {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let prev = st.cur_query_level;
        st.cur_query_level = if level > 0 { level } else { 1 };
        prev
    })
}
pub fn sift_agg_refuse_leave_level(prev: c_int) {
    REFUSE.with(|r| {
        r.borrow_mut().cur_query_level = if prev > 0 { prev } else { 1 };
    });
}
fn watched_cx() -> Result<*mut sift_abi::PgNode, SiftError> {
    let cur = REFUSE.with(|r| r.borrow().watched_cx);
    let cx = backend::run::path_properties::scope_context(cur.cast())?;
    REFUSE.with(|r| r.borrow_mut().watched_cx = cx.cast());
    Ok(cx)
}
pub fn arm_why(a: &ArmPrice) -> u32 {
    sift_rs_refusal_arm_why(SiftRsRefusalArmWhyArgs {
        used: a.used,
        scan: a.scan,
        normal: a.normal,
        spill: a.spill,
        placed: a.placed,
        why_rows: a.why_rows,
        scan_rows: a.scan_rows,
        raw_why: a.why,
    })
}
pub fn find_or_add_arm(st: &mut RefuseState, name: &str, candidate_oid: u32) -> usize {
    if let Some(idx) = st.arms.iter().position(|x| {
        x.level == st.cur_query_level && x.candidate_oid == candidate_oid && x.name == name
    }) {
        return idx;
    }
    st.arms.push(ArmPrice {
        name: name.to_string(),
        scan: f64::INFINITY,
        normal: -1.0,
        used: false,
        why: AGG_REFUSE_NONE,
        detail: None,
        spill: 0.0,
        spill_detail: None,
        of_shape: false,
        placed: false,
        cost_note: None,
        why_rows: 0.0,
        scan_rows: 0.0,
        level: st.cur_query_level,
        candidate_oid,
        candidate_am: 0,
        cube_ordinal: -1,
        coverage: -1.0,
        linked_ratio: -1.0,
    });
    st.arms.len() - 1
}
pub fn flush_trial_refusals() -> Result<(), SiftError> {
    let pending = REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.trial_depth = 0;
        core::mem::take(&mut st.trial_refusals)
    });
    for tr in pending {
        report_arm(ReportArmArgs {
            name: &tr.arm,
            why: tr.why,
            detail: tr.detail.as_deref(),
            used: false,
            scan: tr.scan,
            normal: tr.normal,
            arm: None,
            winner: None,
        })?;
    }
    Ok(())
}
pub fn arm_cost_note_rs(arm: &str, scan: f64, note: &str) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    backend::run::path_properties::touch_transaction()?;
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, 0);
        if scan <= st.arms[idx].scan {
            st.arms[idx].cost_note = Some(note.to_string());
        }
    });
    Ok(())
}
pub fn arm_detail(a: &ArmPrice, explaining: bool) -> Option<String> {
    let why = arm_why(a);
    if why == AGG_REFUSE_COST && why != a.why && explaining && a.normal >= 0.0 {
        let fuzz_s = if arm_cost_within_fuzz(a.scan, a.normal) {
            ", equal within PostgreSQL's fuzz factor of 1%"
        } else {
            ""
        };
        let note_sep = if a.cost_note.is_some() { ", " } else { "" };
        let note_s = a.cost_note.as_deref().unwrap_or("");
        return Some(format!(
            "sift_cost={:.2} vs pg_cost={:.2}{fuzz_s}{note_sep}{note_s}",
            a.scan, a.normal
        ));
    }
    if why == AGG_REFUSE_GROUP_MEMORY {
        a.spill_detail.clone()
    } else if why == a.why {
        a.detail.clone()
    } else {
        None
    }
}
use super::refuse_why::{ReportArmArgs, explain_take_rs, report_arm};
fn read_cand(cand_ptr: *const sift_abi::PgNode) -> (u32, u32, i32, f64, f64) {
    if cand_ptr.is_null() {
        return (0, 0, -1, -1.0, -1.0);
    }
    let a = query::node_fields::refuse_cand_info(cand_ptr.cast_mut());
    (
        a.index_oid as u32,
        a.am_oid as u32,
        a.ordinal as i32,
        a.coverage,
        a.linked_ratio,
    )
}
fn apply_cand(a: &mut ArmPrice, amoid: u32, cube_ordinal: i32, coverage: f64, linked_ratio: f64) {
    if amoid != 0 {
        a.candidate_am = amoid;
    }
    if cube_ordinal >= 0 {
        a.cube_ordinal = cube_ordinal;
    }
    if coverage >= 0.0 {
        a.coverage = coverage;
    }
    if linked_ratio >= 0.0 {
        a.linked_ratio = linked_ratio;
    }
}
pub fn arm_refused_cstr_rs(arm: &str, why: u32, detail: *const c_char, of_shape: bool) {
    let det = unsafe { cstr_opt(detail) };
    let _ = arm_refused_rs(arm, why, det, of_shape, 0.0);
}
pub fn arm_refused_rs(
    arm: &str,
    why: u32,
    detail: Option<&str>,
    of_shape: bool,
    rows: f64,
) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    backend::run::path_properties::touch_transaction()?;
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, 0);
        let a = &mut st.arms[idx];
        if a.why != AGG_REFUSE_NONE && (of_shape || !a.of_shape) && rows <= a.why_rows {
            return;
        }
        a.why = why;
        a.detail = detail.map(ToOwned::to_owned);
        a.of_shape = of_shape;
        a.why_rows = rows;
    });
    Ok(())
}
fn touch_arms() -> Result<bool, SiftError> {
    if !arms_noted() {
        return Ok(false);
    }
    backend::run::path_properties::touch_transaction()?;
    Ok(true)
}
#[derive(Debug)]
pub struct ArmCandidateRefusedRsArgs<'a0, 'a1> {
    pub arm: &'a0 str,
    pub cand_oid: u32,
    pub amoid: u32,
    pub cube_ordinal: i32,
    pub coverage: f64,
    pub linked_ratio: f64,
    pub why: u32,
    pub detail: Option<&'a1 str>,
    pub of_shape: bool,
}
pub fn arm_candidate_refused_rs(
    ArmCandidateRefusedRsArgs {
        arm,
        cand_oid,
        amoid,
        cube_ordinal,
        coverage,
        linked_ratio,
        why,
        detail,
        of_shape,
    }: ArmCandidateRefusedRsArgs<'_, '_>,
) -> Result<(), SiftError> {
    if !touch_arms()? {
        return Ok(());
    }
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, cand_oid);
        let a = &mut st.arms[idx];
        apply_cand(a, amoid, cube_ordinal, coverage, linked_ratio);
        if a.why != AGG_REFUSE_NONE && (of_shape || !a.of_shape) {
            return;
        }
        a.why = why;
        a.detail = detail.map(ToOwned::to_owned);
        a.of_shape = of_shape;
    });
    Ok(())
}
pub fn arms_save_rs() -> *mut sift_abi::PgNode {
    (REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        if !is_noting_arms(&st) {
            return ptr::null_mut();
        }
        let saved = SavedArms {
            arms: st.arms.clone(),
            deferred: st.trial_refusals.clone(),
        };
        st.arms.clear();
        st.trial_refusals.clear();
        st.trial_depth += 1;
        st.saved_stack.push(Some(saved));
        st.saved_stack.len() as *mut u8
    }))
    .cast()
}
pub fn arms_restore_rs(
    saved: *mut sift_abi::PgNode,
    cost_arm: Option<&str>,
    propagate_mask: u32,
    scan_cost: f64,
    normal_cost: f64,
) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    backend::run::path_properties::touch_transaction()?;
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let trial = core::mem::take(&mut st.arms);
        let token = saved as usize;
        if token > 0 && token <= st.saved_stack.len() {
            if let Some(prev) = st.saved_stack[token - 1].take() {
                st.arms = prev.arms;
                st.trial_refusals = prev.deferred;
            } else {
                st.arms.clear();
                st.trial_refusals.clear();
            }
            if st.trial_depth > 0 {
                st.trial_depth -= 1;
            }
        } else {
            st.arms.clear();
            st.trial_refusals.clear();
        }
        for t in trial {
            let (cost, shape) = arm_restore_classify(ArmRestoreClassifyArgs {
                is_scope: t.name == "scope",
                is_single: t.name == "single",
                trial_scan_inf: t.scan.is_infinite(),
                trial_why: arm_why(&t),
                trial_of_shape: t.of_shape,
                has_cost_arm: cost_arm.is_some(),
                propagate_mask,
                refuse_cost_code: AGG_REFUSE_COST,
                refuse_none_code: AGG_REFUSE_NONE,
            });
            if !cost && !shape {
                continue;
            }
            let pos = st
                .arms
                .iter()
                .position(|x| x.level == t.level && x.name == t.name);
            if pos.is_none() && cost {
                let prev = st.cur_query_level;
                st.cur_query_level = if t.level > 0 { t.level } else { 1 };
                let idx = find_or_add_arm(&mut st, &t.name, 0);
                st.cur_query_level = prev;
                st.arms[idx] = t;
            } else if let Some(idx) = pos {
                let sa = &st.arms[idx];
                if arm_restore_should_replace(ArmRestoreShouldReplaceArgs {
                    saved_used: sa.used,
                    saved_why: arm_why(sa),
                    saved_of_shape: sa.of_shape,
                    saved_scan_inf: sa.scan.is_infinite(),
                    cost,
                    shape,
                    propagate_mask,
                    refuse_cost_code: AGG_REFUSE_COST,
                }) {
                    st.arms[idx] = t;
                }
            }
        }
        if let Some(ca) = cost_arm {
            let idx = find_or_add_arm(&mut st, ca, 0);
            let old = st.arms[idx].clone();
            st.arms[idx] = ArmPrice {
                name: ca.to_string(),
                scan: scan_cost,
                normal: normal_cost,
                used: false,
                why: AGG_REFUSE_COST,
                detail: None,
                spill: 0.0,
                spill_detail: None,
                of_shape: false,
                placed: false,
                cost_note: None,
                why_rows: old.scan_rows,
                scan_rows: old.scan_rows,
                level: old.level,
                candidate_oid: old.candidate_oid,
                candidate_am: old.candidate_am,
                cube_ordinal: old.cube_ordinal,
                coverage: old.coverage,
                linked_ratio: old.linked_ratio,
            };
        }
    });
    Ok(())
}
pub fn agg_refuse_rs(
    arm: &str,
    why: u32,
    detail: Option<&str>,
    scan: f64,
    normal: f64,
) -> Result<(), SiftError> {
    let defer = REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        if st.trial_depth > 0 && is_noting_arms(&st) && !st.arms_cx.is_null() {
            st.trial_refusals.push(TrialRefusal {
                arm: arm.to_string(),
                detail: detail.map(ToOwned::to_owned),
                why,
                scan,
                normal,
            });
            true
        } else {
            false
        }
    });
    if defer {
        return Ok(());
    }
    report_arm(ReportArmArgs {
        name: arm,
        why,
        detail,
        used: false,
        scan,
        normal,
        arm: None,
        winner: None,
    })
}
pub(super) fn arm_priced_spill(
    name: *mut core::ffi::c_char,
    rows: f64,
    scan: f64,
    normal: f64,
    spill: f64,
    detail: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    backend::run::path_properties::touch_transaction()?;
    let arm = unsafe { cstr_opt(name.cast()) }.unwrap_or("");
    let detail = unsafe { cstr_opt(detail.cast()) };
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, 0);
        let ap = &mut st.arms[idx];
        ap.scan_rows = ap.scan_rows.max(rows);
        if scan < ap.scan {
            ap.scan = scan;
            ap.spill = spill;
            ap.spill_detail = detail.map(ToOwned::to_owned);
        }
        if normal >= 0.0 {
            ap.normal = if ap.normal < 0.0 {
                normal
            } else {
                ap.normal.min(normal)
            };
        }
    });
    Ok(())
}
pub(super) fn export_explain_begin() -> Result<(), SiftError> {
    let cx = watched_cx()?;
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.explaining = true;
        st.explained = ptr::null_mut();
        reset_arms_state(&mut st);
        st.explain_cx = cx.cast();
        st.arms_cx = cx.cast();
        st.executed_preagg_oids.clear();
        st.executed_preagg_cx = cx.cast();
        set_explain_from_state(&st);
    });
    Ok(())
}
pub(super) fn export_refusals_begin() -> Result<(), SiftError> {
    let skip = REFUSE.with(|r| {
        let st = r.borrow();
        st.explaining || !st.why_store.is_null() || !(st.notice || st.count)
    });
    if !skip {
        let cx = watched_cx()?;
        REFUSE.with(|r| {
            let mut st = r.borrow_mut();
            st.noticing = true;
            reset_arms_state(&mut st);
            st.arms_cx = cx.cast();
        });
    }
    Ok(())
}
pub(super) fn export_explain_take() -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(explain_take_rs()?)
}
pub(super) fn export_agg_refuse(
    ar: *mut sift_abi::PgNode,
    dt: *mut sift_abi::PgNode,
    w: u32,
    sc: f64,
    nm: f64,
) -> Result<(), SiftError> {
    unsafe {
        let arm = cstr_opt(ar.cast()).unwrap_or("");
        let detail = cstr_opt(dt.cast());
        agg_refuse_rs(arm, w, detail, sc, nm)
    }
}
pub(super) fn export_arm_cand_priced(
    ar: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    sc: f64,
    nm: f64,
) -> Result<(), SiftError> {
    if !touch_arms()? {
        return Ok(());
    }
    let arm = unsafe { cstr_opt(ar.cast()) }.unwrap_or("");
    let (oid, amoid, cube_ord, cov, lr) = read_cand(c);
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, oid);
        let ap = &mut st.arms[idx];
        apply_cand(ap, amoid, cube_ord, cov, lr);
        if sc < ap.scan {
            ap.scan = sc;
        }
        if nm >= 0.0 {
            ap.normal = if ap.normal < 0.0 {
                nm
            } else {
                ap.normal.min(nm)
            };
        }
    });
    Ok(())
}
pub(super) fn export_arm_cand_refused(
    ar: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    dt: *mut sift_abi::PgNode,
    w: u32,
    os: bool,
) -> Result<(), SiftError> {
    unsafe {
        let arm = cstr_opt(ar.cast()).unwrap_or("");
        let (oid, amoid, cube_ord, cov, lr) = read_cand(c);
        let detail = cstr_opt(dt.cast());
        arm_candidate_refused_rs(ArmCandidateRefusedRsArgs {
            arm,
            cand_oid: oid,
            amoid,
            cube_ordinal: cube_ord,
            coverage: cov,
            linked_ratio: lr,
            why: w,
            detail,
            of_shape: os,
        })
    }
}
pub(super) fn export_arm_used(ar: *mut sift_abi::PgNode, lv: c_int) -> Result<(), SiftError> {
    if !touch_arms()? {
        return Ok(());
    }
    let arm = unsafe { cstr_opt(ar.cast()) }.unwrap_or("");
    let prev = sift_agg_refuse_enter_level(lv);
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, 0);
        st.arms[idx].used = true;
    });
    sift_agg_refuse_leave_level(prev);
    Ok(())
}
pub(super) fn export_arm_refused_by(
    ar: *mut sift_abi::PgNode,
    dt: *mut sift_abi::PgNode,
    w: u32,
) -> Result<(), SiftError> {
    unsafe {
        let arm = cstr_opt(ar.cast()).unwrap_or("");
        let detail = cstr_opt(dt.cast());
        arm_refused_rs(arm, w, detail, false, 0.0)
    }
}
pub(super) fn export_arm_refused_rows(
    ar: *mut sift_abi::PgNode,
    dt: *mut sift_abi::PgNode,
    w: u32,
    rw: f64,
) -> Result<(), SiftError> {
    unsafe {
        let arm = cstr_opt(ar.cast()).unwrap_or("");
        let detail = cstr_opt(dt.cast());
        arm_refused_rs(arm, w, detail, false, rw)
    }
}
pub(super) fn export_arm_refused_cat(
    ar: *mut sift_abi::PgNode,
    dt: *mut sift_abi::PgNode,
    w: u32,
    ct: u32,
) -> Result<(), SiftError> {
    unsafe {
        if !touch_arms()? {
            return Ok(());
        }
        let arm = cstr_opt(ar.cast()).unwrap_or("");
        let detail = cstr_opt(dt.cast());
        let cat_name = refusal_cat_name(ct);
        let combined = match detail {
            Some(d) => format!("{cat_name}: {d}"),
            None => cat_name.to_string(),
        };
        REFUSE.with(|r| {
            let mut st = r.borrow_mut();
            let idx = find_or_add_arm(&mut st, arm, 0);
            let ap = &mut st.arms[idx];
            if ap.why != AGG_REFUSE_NONE && ap.detail.is_some() {
                return;
            }
            ap.why = w;
            ap.detail = Some(combined);
            ap.of_shape = false;
            ap.why_rows = f64::INFINITY;
        });
        Ok(())
    }
}
pub(super) fn export_arms_restore(
    sv: *mut sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    pm: u32,
    sc: f64,
    nm: f64,
) -> Result<(), SiftError> {
    let cost_arm = unsafe { cstr_opt(ca.cast()) };
    arms_restore_rs(sv, cost_arm, pm, sc, nm)
}
pub(super) use backend::run::path_properties::refuse_init_pg as export_refuse_init;
pub(super) fn export_note_preagg_used(oid: u32) -> Result<(), SiftError> {
    let oid = oid;
    if oid != 0 {
        REFUSE.with(|r| {
            let mut st = r.borrow_mut();
            if !st.executed_preagg_cx.is_null() && !st.executed_preagg_oids.contains(&oid) {
                st.executed_preagg_oids.push(oid);
            }
        });
    }
    Ok(())
}
