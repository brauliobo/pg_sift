//! Replaces `src/host_pg/plan_bridge_refuse.c` and the refusal emitter section
//! of `src/host_pg/plan_bridge.c`.
//!
//! All arm pricing, trial save/restore, refusal reporting, EXPLAIN (SIFT) note
//! reconciliation, and `sift.explain_why` / `sift.refusal_slugs` orchestration
//! live in Rust; PG catalog, tuplestore, planner, and GUC calls go through
//! `SIFT_HOST_TRY` leaf ops.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_plan_ir::{
    arm_cost_within_fuzz, arm_restore_classify, arm_restore_should_replace, plan_arm_from_name,
    refusal_cat_name,
};

use crate::agg_plan_ffi::shape_refuse::{sift_agg_refusal_row, sift_rs_refuse_candidate_label};
use crate::planner_ir_ffi::cost_scope_ffi::sift_rs_refusal_arm_why;

use super::misc_plan::{
    is_agg_scan_rs, plan_arm_rs, plan_top_arm_used_rs, stmt_collect_derived_rs,
};
use super::{
    PB_CALL_AGG_REFUSE, PB_CALL_ARM_CAND_PRICED, PB_CALL_ARM_CAND_REFUSED, PB_CALL_ARM_PRICED,
    PB_CALL_ARM_PRICED_SPILL, PB_CALL_ARM_REFUSED_BY, PB_CALL_ARM_REFUSED_BY_SHAPE,
    PB_CALL_ARM_REFUSED_CAT, PB_CALL_ARM_REFUSED_ROWS, PB_CALL_ARM_USED, PB_CALL_ARMS_RESTORE,
    PB_CALL_ARMS_SAVE, PB_CALL_EXPLAIN_BEGIN, PB_CALL_EXPLAIN_PLANNED, PB_CALL_EXPLAIN_TAKE,
    PB_CALL_EXPLAIN_WHY, PB_CALL_NOTE_PREAGG_USED, PB_CALL_REFUSAL_SLUGS, PB_CALL_REFUSALS_BEGIN,
    PB_CALL_REFUSE_INIT, PBO_CAT_OID, PBO_CAT_STR, PBO_EREPORT, PBO_LIST, PBO_MEM, PBO_PLAN_RUN,
    PBO_REFUSE_INIT_PG, PBO_REFUSE_PG, PBO_REL_OPEN_CLOSE, PBO_SIFT_PLAN_CALL, PBQ_CATALOG_OIDS,
    PBQ_GUC_FLAGS, PBQ_PLAN_EXTRA, PBQ_PLAN_INFO, PBQ_PSTMT_INFO, PBQ_REFUSE_CAND_INFO,
    PBQ_RTE_INFO, PBQ_SET_GLOBAL_BOOL, PBQ_WHY_DESC_NATTS, SiftPbLeafArgs, TAG_AGG,
    TAG_BITMAP_INDEX_SCAN, TAG_CUSTOM_SCAN, TAG_EXECUTESTMT, TAG_GROUP, TAG_INDEX_ONLY_SCAN,
    TAG_INDEX_SCAN, TAG_SUBQUERY_SCAN, cstr_opt, list_len, list_nth, list_nth_oid, node_tag, pb_op,
    pb_q, pg_cat_oid, pg_cat_str, pg_copy_object, pg_lappend, pg_mcxt_switch,
};

const AGG_REFUSE_NONE: u32 = 0;
const AGG_REFUSE_OTHER: u32 = 1;
const AGG_REFUSE_NO_SOURCE: u32 = 2;
const AGG_REFUSE_WHERE: u32 = 3;
const AGG_REFUSE_SCOPE: u32 = 9;
const AGG_REFUSE_COST: u32 = 11;
const AGG_REFUSE_GROUP_MEMORY: u32 = 25;
const PG_COST_FUZZ: f64 = 1.01;
const CMD_SELECT: u64 = 1;
const RTE_RELATION: u64 = 0;

#[derive(Clone, Debug)]
pub(crate) struct ArmPrice {
    pub(crate) name: String,
    pub(crate) scan: f64,
    pub(crate) normal: f64,
    pub(crate) used: bool,
    pub(crate) why: u32,
    pub(crate) detail: Option<String>,
    spill: f64,
    spill_detail: Option<String>,
    of_shape: bool,
    pub(crate) placed: bool,
    cost_note: Option<String>,
    pub(crate) why_rows: f64,
    pub(crate) scan_rows: f64,
    pub(crate) level: i32,
    pub(crate) candidate_oid: u32,
    pub(crate) candidate_am: u32,
    pub(crate) cube_ordinal: i32,
    pub(crate) coverage: f64,
    pub(crate) linked_ratio: f64,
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
    pub(crate) arms: Vec<ArmPrice>,
    deferred: Vec<TrialRefusal>,
}

pub(crate) struct RefuseState {
    pub(crate) notice: bool,
    count: bool,
    pub(crate) explaining: bool,
    pub(crate) explained: *mut c_void,
    pub(crate) explain_cx: *mut c_void,
    pub(crate) why_store: *mut c_void,
    pub(crate) why_desc: *mut c_void,
    pub(crate) noticing: bool,
    pub(crate) arms_cx: *mut c_void,
    watched_cx: *mut c_void,
    pub(crate) arms: Vec<ArmPrice>,
    trial_refusals: Vec<TrialRefusal>,
    trial_depth: i32,
    cur_query_level: i32,
    saved_stack: Vec<Option<SavedArms>>,
    pub(crate) executed_preagg_oids: Vec<u32>,
    pub(crate) executed_preagg_cx: *mut c_void,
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

thread_local! {
    pub(crate) static REFUSE: RefCell<RefuseState> = RefCell::new(RefuseState::default());
}

pub(crate) fn sync_explain_flag(val: bool) {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0; // sift_explain_refusals
    a.u[1] = u64::from(val);
    pb_q(PBQ_SET_GLOBAL_BOOL, &mut a);
}

pub(crate) fn set_explain_from_state(st: &RefuseState) {
    sync_explain_flag(st.notice || st.count || st.explaining);
}

pub(crate) fn reset_arms_state(st: &mut RefuseState) {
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

pub(crate) fn arms_noted() -> bool {
    REFUSE.with(|r| is_noting_arms(&r.borrow()))
}

pub(crate) fn on_assign_notice(newval: bool) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.notice = newval;
        set_explain_from_state(&st);
    });
}

pub(crate) fn on_assign_count(newval: bool) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.count = newval;
        set_explain_from_state(&st);
    });
}

pub(crate) fn on_forget_cx(arg: *mut c_void) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        if arg == st.explain_cx {
            st.explain_cx = ptr::null_mut();
            st.explained = ptr::null_mut();
            st.executed_preagg_oids.clear();
            st.executed_preagg_cx = ptr::null_mut();
            st.explaining = false;
        }
        if arg == st.arms_cx {
            st.arms_cx = ptr::null_mut();
            reset_arms_state(&mut st);
            st.noticing = false;
        }
        if arg == st.watched_cx {
            st.watched_cx = ptr::null_mut();
        }
        set_explain_from_state(&st);
    });
}

pub(crate) fn forget_arms() {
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

// ---- Non-throwing direct C-ABI exports ----

/// Direct C-ABI replacement for `sift_agg_arms_noted`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_arms_noted() -> bool {
    arms_noted()
}

/// Direct C-ABI replacement for `sift_agg_refuse_enter_level`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_refuse_enter_level(level: c_int) -> c_int {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let prev = st.cur_query_level;
        st.cur_query_level = if level > 0 { level } else { 1 };
        prev
    })
}

/// Direct C-ABI replacement for `sift_agg_refuse_leave_level`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_refuse_leave_level(prev: c_int) {
    REFUSE.with(|r| {
        r.borrow_mut().cur_query_level = if prev > 0 { prev } else { 1 };
    });
}

/// Direct C-ABI replacement for `sift_agg_refusal_cat_name`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_refusal_cat_name(cat: u32) -> *const c_char {
    match refusal_cat_name(cat) {
        "eval-order" => c"eval-order".as_ptr(),
        "budget" => c"budget".as_ptr(),
        "child-unavailable" => c"child-unavailable".as_ptr(),
        _ => c"shape".as_ptr(),
    }
}

/// Direct C-ABI replacement for `sift_agg_preagg_used_reset`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_preagg_used_reset(cx: *mut c_void) {
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.executed_preagg_oids.clear();
        st.executed_preagg_cx = cx;
    });
}

// ---- Watched MemoryContext registration ----

fn watched_cx() -> Result<*mut c_void, SiftError> {
    let cur = REFUSE.with(|r| r.borrow().watched_cx);
    let a = super::pb_op1(PBO_REFUSE_PG, 0, cur)?;
    let cx = a.p[0];
    REFUSE.with(|r| r.borrow_mut().watched_cx = cx);
    Ok(cx)
}

pub(crate) fn arm_why(a: &ArmPrice) -> u32 {
    sift_rs_refusal_arm_why(
        a.used,
        a.scan,
        a.normal,
        a.spill,
        a.placed,
        a.why_rows,
        a.scan_rows,
        a.why,
    )
}

pub(crate) fn find_or_add_arm(st: &mut RefuseState, name: &str, candidate_oid: u32) -> usize {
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

pub(crate) fn flush_trial_refusals() -> Result<(), SiftError> {
    let pending = REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        st.trial_depth = 0;
        core::mem::take(&mut st.trial_refusals)
    });
    for tr in pending {
        report_arm(
            &tr.arm,
            tr.why,
            tr.detail.as_deref(),
            false,
            tr.scan,
            tr.normal,
            None,
            None,
        )?;
    }
    Ok(())
}

pub(crate) fn arm_cost_note_rs(arm: &str, scan: f64, note: &str) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    let mut xa = SiftPbLeafArgs::default();
    xa.u[0] = 5; // sift_xact_touch
    pb_op(PBO_REFUSE_PG, &mut xa)?;
    REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        let idx = find_or_add_arm(&mut st, arm, 0);
        if scan <= st.arms[idx].scan {
            st.arms[idx].cost_note = Some(note.to_string());
        }
    });
    Ok(())
}

pub(crate) fn arm_detail(a: &ArmPrice, explaining: bool) -> Option<String> {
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

use super::refuse_why::{
    explain_planned_rs, explain_take_rs, explain_why_rs, refusal_slugs_rs, report_arm,
};

fn read_cand(cand_ptr: *const c_void) -> (u32, u32, i32, f64, f64) {
    if cand_ptr.is_null() {
        return (0, 0, -1, -1.0, -1.0);
    }
    let a = super::pb_q1(PBQ_REFUSE_CAND_INFO, cand_ptr.cast_mut());
    (a.u[0] as u32, a.u[1] as u32, a.i[0] as i32, a.d[0], a.d[1])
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

pub(crate) fn arm_refused_cstr_rs(arm: &str, why: u32, detail: *const c_char, of_shape: bool) {
    // SAFETY: caller provides null or valid NUL-terminated C string.
    let det = unsafe { cstr_opt(detail) };
    let _ = arm_refused_rs(arm, why, det, of_shape, 0.0);
}

pub(crate) fn arm_refused_rs(
    arm: &str,
    why: u32,
    detail: Option<&str>,
    of_shape: bool,
    rows: f64,
) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    let mut xa = SiftPbLeafArgs::default();
    xa.u[0] = 5;
    pb_op(PBO_REFUSE_PG, &mut xa)?;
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
    let _ = super::pb_op1(PBO_REFUSE_PG, 5, ptr::null_mut())?;
    Ok(true)
}

pub(crate) fn arm_candidate_refused_rs(
    arm: &str,
    cand_oid: u32,
    amoid: u32,
    cube_ordinal: i32,
    coverage: f64,
    linked_ratio: f64,
    why: u32,
    detail: Option<&str>,
    of_shape: bool,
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

pub(crate) fn arms_save_rs() -> *mut c_void {
    REFUSE.with(|r| {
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
        // 1-based non-null opaque token
        st.saved_stack.len() as *mut c_void
    })
}

pub(crate) fn arms_restore_rs(
    saved: *mut c_void,
    cost_arm: Option<&str>,
    propagate_mask: u32,
    scan_cost: f64,
    normal_cost: f64,
) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    let mut xa = SiftPbLeafArgs::default();
    xa.u[0] = 5;
    pb_op(PBO_REFUSE_PG, &mut xa)?;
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
            let (cost, shape) = arm_restore_classify(
                t.name == "scope",
                t.name == "single",
                t.scan.is_infinite(),
                arm_why(&t),
                t.of_shape,
                cost_arm.is_some(),
                propagate_mask,
                AGG_REFUSE_COST,
                AGG_REFUSE_NONE,
            );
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
                if arm_restore_should_replace(
                    sa.used,
                    arm_why(sa),
                    sa.of_shape,
                    sa.scan.is_infinite(),
                    cost,
                    shape,
                    propagate_mask,
                    AGG_REFUSE_COST,
                ) {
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

pub(crate) fn agg_refuse_rs(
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
    report_arm(arm, why, detail, false, scan, normal, None, None)
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_EXPLAIN_BEGIN => {
            let cx = watched_cx()?;
            REFUSE.with(|r| {
                let mut st = r.borrow_mut();
                st.explaining = true;
                st.explained = ptr::null_mut();
                reset_arms_state(&mut st);
                st.explain_cx = cx;
                st.arms_cx = cx;
                st.executed_preagg_oids.clear();
                st.executed_preagg_cx = cx;
                set_explain_from_state(&st);
            });
            Ok(())
        }
        PB_CALL_REFUSALS_BEGIN => {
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
                    st.arms_cx = cx;
                });
            }
            Ok(())
        }
        PB_CALL_EXPLAIN_PLANNED => explain_planned_rs(a.p[0]),
        PB_CALL_EXPLAIN_TAKE => {
            a.p[0] = explain_take_rs()?;
            Ok(())
        }
        PB_CALL_AGG_REFUSE => {
            // SAFETY: C caller passes valid C strings.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            // SAFETY: C caller passes null or valid C string.
            let detail = unsafe { cstr_opt(a.p[1].cast()) };
            agg_refuse_rs(arm, a.u[0] as u32, detail, a.d[0], a.d[1])
        }
        PB_CALL_ARM_CAND_PRICED => {
            if !touch_arms()? {
                return Ok(());
            }
            // SAFETY: C caller passes valid arm string.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let (oid, amoid, cube_ord, cov, lr) = read_cand(a.p[1]);
            REFUSE.with(|r| {
                let mut st = r.borrow_mut();
                let idx = find_or_add_arm(&mut st, arm, oid);
                let ap = &mut st.arms[idx];
                apply_cand(ap, amoid, cube_ord, cov, lr);
                if a.d[0] < ap.scan {
                    ap.scan = a.d[0];
                }
                if a.d[1] >= 0.0 {
                    ap.normal = if ap.normal < 0.0 {
                        a.d[1]
                    } else {
                        ap.normal.min(a.d[1])
                    };
                }
            });
            Ok(())
        }
        PB_CALL_ARM_CAND_REFUSED => {
            // SAFETY: C caller passes valid arm string.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let (oid, amoid, cube_ord, cov, lr) = read_cand(a.p[1]);
            // SAFETY: C caller passes null or valid detail string.
            let detail = unsafe { cstr_opt(a.p[2].cast()) };
            arm_candidate_refused_rs(
                arm,
                oid,
                amoid,
                cube_ord,
                cov,
                lr,
                a.u[0] as u32,
                detail,
                a.u[1] != 0,
            )
        }
        PB_CALL_ARM_PRICED_SPILL | PB_CALL_ARM_PRICED => {
            if !arms_noted() {
                return Ok(());
            }
            let mut xa = SiftPbLeafArgs::default();
            xa.u[0] = 5;
            pb_op(PBO_REFUSE_PG, &mut xa)?;
            // SAFETY: C caller passes valid arm string.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let is_spill = op == PB_CALL_ARM_PRICED_SPILL;
            let (rows, scan, normal, spill, detail) = if is_spill {
                // SAFETY: C caller passes null or valid detail string.
                (a.d[0], a.d[1], a.d[2], a.d[3], unsafe {
                    cstr_opt(a.p[1].cast())
                })
            } else {
                (0.0, a.d[0], a.d[1], 0.0, None)
            };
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
        PB_CALL_ARM_USED => {
            if !touch_arms()? {
                return Ok(());
            }
            // SAFETY: C caller passes valid arm string.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let prev = sift_agg_refuse_enter_level(a.i[0] as c_int);
            REFUSE.with(|r| {
                let mut st = r.borrow_mut();
                let idx = find_or_add_arm(&mut st, arm, 0);
                st.arms[idx].used = true;
            });
            sift_agg_refuse_leave_level(prev);
            Ok(())
        }
        PB_CALL_ARM_REFUSED_BY => {
            // SAFETY: C caller passes valid strings.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let detail = unsafe { cstr_opt(a.p[1].cast()) };
            arm_refused_rs(arm, a.u[0] as u32, detail, false, 0.0)
        }
        PB_CALL_ARM_REFUSED_ROWS => {
            // SAFETY: C caller passes valid strings.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let detail = unsafe { cstr_opt(a.p[1].cast()) };
            arm_refused_rs(arm, a.u[0] as u32, detail, false, a.d[0])
        }
        PB_CALL_ARM_REFUSED_BY_SHAPE => {
            // SAFETY: C caller passes valid strings.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let detail = unsafe { cstr_opt(a.p[1].cast()) };
            arm_refused_rs(arm, a.u[0] as u32, detail, true, 0.0)
        }
        PB_CALL_ARM_REFUSED_CAT => {
            if !touch_arms()? {
                return Ok(());
            }
            // SAFETY: C caller passes valid strings.
            let arm = unsafe { cstr_opt(a.p[0].cast()) }.unwrap_or("");
            let detail = unsafe { cstr_opt(a.p[1].cast()) };
            let cat_name = refusal_cat_name(a.u[1] as u32);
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
                ap.why = a.u[0] as u32;
                ap.detail = Some(combined);
                ap.of_shape = false;
                ap.why_rows = f64::INFINITY;
            });
            Ok(())
        }
        PB_CALL_ARMS_SAVE => {
            a.p[0] = arms_save_rs();
            Ok(())
        }
        PB_CALL_ARMS_RESTORE => {
            // SAFETY: C caller passes null or valid cost_arm string.
            let cost_arm = unsafe { cstr_opt(a.p[1].cast()) };
            arms_restore_rs(a.p[0], cost_arm, a.u[0] as u32, a.d[0], a.d[1])
        }
        PB_CALL_EXPLAIN_WHY => explain_why_rs(a.p[0]),
        PB_CALL_REFUSAL_SLUGS => refusal_slugs_rs(a.p[0]),
        PB_CALL_REFUSE_INIT => {
            let mut ia = SiftPbLeafArgs::default();
            pb_op(PBO_REFUSE_INIT_PG, &mut ia)
        }
        PB_CALL_NOTE_PREAGG_USED => {
            let oid = a.u[0] as u32;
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
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown refuse op {op}"),
        }),
    }
}
