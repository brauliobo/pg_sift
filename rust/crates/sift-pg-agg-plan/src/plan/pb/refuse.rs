use super::backend;
use super::backend::query;
use super::cstr_opt;
use super::refuse_why::{explain_take_rs, report_arm};
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::ops::{Deref, DerefMut};
use core::ptr;
use sift_host::SiftError;
pub use sift_plan_ir::refusal_tracker::{ArmPrice, ArmTracker, arm_detail, arm_why};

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
    pub tracker: ArmTracker,
    pub executed_preagg_oids: Vec<u32>,
    pub executed_preagg_cx: *mut sift_abi::HostMemCtx,
}

impl Deref for RefuseState {
    type Target = ArmTracker;
    fn deref(&self) -> &Self::Target {
        &self.tracker
    }
}

impl DerefMut for RefuseState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tracker
    }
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
            tracker: ArmTracker::default(),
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
    st.tracker.reset();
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
    REFUSE.with(|r| r.borrow_mut().tracker.enter_level(level))
}

pub fn sift_agg_refuse_leave_level(prev: c_int) {
    REFUSE.with(|r| r.borrow_mut().tracker.leave_level(prev));
}

fn watched_cx() -> Result<*mut sift_abi::PgNode, SiftError> {
    let cur = REFUSE.with(|r| r.borrow().watched_cx);
    let cx = backend::run::path_properties::scope_context(cur.cast())?;
    REFUSE.with(|r| r.borrow_mut().watched_cx = cx.cast());
    Ok(cx)
}

pub fn find_or_add_arm(st: &mut RefuseState, name: &str, candidate_oid: u32) -> usize {
    st.tracker.find_or_add_arm(name, candidate_oid)
}

pub fn flush_trial_refusals() -> Result<(), SiftError> {
    let pending = REFUSE.with(|r| r.borrow_mut().tracker.drain_trial_refusals());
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

pub fn arm_cost_note_rs(arm: &str, scan: f64, note: &str) -> Result<(), SiftError> {
    if !arms_noted() {
        return Ok(());
    }
    backend::run::path_properties::touch_transaction()?;
    REFUSE.with(|r| r.borrow_mut().tracker.record_cost_note(arm, scan, note));
    Ok(())
}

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
        r.borrow_mut()
            .tracker
            .record_refused(arm, why, detail, of_shape, rows)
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

pub fn arm_candidate_refused_rs(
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
        r.borrow_mut().tracker.record_candidate_refused(
            arm,
            cand_oid,
            amoid,
            cube_ordinal,
            coverage,
            linked_ratio,
            why,
            detail,
            of_shape,
        )
    });
    Ok(())
}

pub fn arms_save_rs() -> *mut sift_abi::PgNode {
    (REFUSE.with(|r| {
        let mut st = r.borrow_mut();
        if !is_noting_arms(&st) {
            return ptr::null_mut();
        }
        st.tracker.save_snapshot() as *mut u8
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
        r.borrow_mut().tracker.restore_snapshot(
            saved as usize,
            cost_arm,
            propagate_mask,
            scan_cost,
            normal_cost,
        )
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
        if st.tracker.trial_depth > 0 && is_noting_arms(&st) && !st.arms_cx.is_null() {
            st.tracker
                .push_trial_refusal(arm, why, detail, scan, normal);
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
        r.borrow_mut()
            .tracker
            .record_priced_spill(arm, rows, scan, normal, spill, detail)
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
        r.borrow_mut()
            .tracker
            .record_cand_priced(arm, oid, amoid, cube_ord, cov, lr, sc, nm)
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
        arm_candidate_refused_rs(arm, oid, amoid, cube_ord, cov, lr, w, detail, os)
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
        st.tracker.arms[idx].used = true;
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
        REFUSE.with(|r| {
            r.borrow_mut()
                .tracker
                .record_refused_cat(arm, w, detail, ct)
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

fn is_noting_arms(st: &RefuseState) -> bool {
    !st.why_store.is_null() || st.explaining || st.noticing
}

pub fn arms_noted() -> bool {
    REFUSE.with(|r| is_noting_arms(&r.borrow()))
}

pub(super) fn export_explain_take() -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(explain_take_rs()?)
}
