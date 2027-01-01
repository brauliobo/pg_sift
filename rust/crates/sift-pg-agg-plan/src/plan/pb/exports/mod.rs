use super::backend::abi::{MemoRing, ScopeMemoHeader};
use crate::pg::opt_abi;
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::cost::model::{SiftCardEst, SiftCardQuery, SiftCardStatsView};
use core::ffi::c_char;
use sift_abi::{HostMemCtx, HostRel, handles::SiftScopeSpecs};
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgNode};
use sift_f2_agg::preagg_abi_types::CSiftRefusalCandidate;
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod card;
#[cfg(feature = "host-pg")]
pub mod join;
use crate::plan::pb::cstr_opt;
use crate::plan::pb::{card_groups, card_prune, misc, refuse, rules};
use core::ffi::{c_int, c_void};
use core::ptr;
pub(crate) fn planner_entry<T: Default>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    unsafe {
        pg_global::call_out(T::default(), |out, err| {
            let _f = || {
                *out = f()?;
                Ok(())
            };
            guard::run_ffi(err, _f)
        })
    }
}
pub unsafe extern "C" fn sift_card_estimate(
    sp: *const SiftCardStatsView,
    qp: Option<&SiftCardQuery>,
    o: *mut SiftCardEst,
) {
    planner_entry(|| unsafe {
        if let (Some(sv), Some(qv)) = (crate::plan::pb::core::CardStatsView::from_raw(sp), qp) {
            let preds = guard::opt_slice(qv.preds, (qv.npreds as usize).min(sift_cost::card_stats::CARD_MAX_PREDS));
            let payload = guard::opt_slice(qv.payload_cols, qv.npayload.max(0) as usize);
            crate::plan::pb::core::card_ensure_query_cols(sv, preds, payload, qv.lead_col)?;
        }
        if let (Some(s), Some(q), Some(out)) = (sp.as_ref(), qp, o.as_mut()) {
            crate::plan::cost::model::sift_rs_card_estimate(s, q, out);
        }
        Ok(())
    })
}
pub unsafe extern "C" fn sift_freg_create(cx: *mut HostMemCtx) -> *mut crate::plan::ir::shape_refuse::SiftRsFilterReg {
    planner_entry(|| crate::plan::pb::core::freg_create_rs(unsafe { sift_pg_base::pg::context(cx) }).map(ptr::from_mut))
        .cast()
}
pub unsafe extern "C" fn sift_agg_plan_base_relids(r: *mut HostPlannerInfo, l: *mut HostRelOptInfo) -> *mut c_void {
    // SAFETY: the caller passes its planner state and one of its relations.
    let (r, l) = unsafe { (PgRef::from_raw(r), PgRef::from_raw(l)) };
    planner_entry(|| Ok(crate::plan::pb::core::plan_base_relids_rs(r, l)?.as_ptr())).cast()
}
pub unsafe fn sift_agg_plan_shape(r: PlanRootOpt<'_>, i: PlanRelOpt<'_>, o: PlanRelOpt<'_>) -> bool {
    planner_entry(|| crate::plan::pb::core::plan_shape_rs(r, i, o))
}
pub unsafe extern "C" fn sift_scope_parse(t: *const c_char, e: *mut *const c_char) -> *mut SiftScopeSpecs {
    planner_entry(|| {
        if t.is_null() {
            return Ok(ptr::null_mut());
        }
        match crate::plan::pb::core::scope_parse_rs(unsafe { sift_pg_base::pg::context(ptr::null_mut()) }, unsafe {
            core::ffi::CStr::from_ptr(t)
        })? {
            Ok(specs) => Ok(specs.as_ptr()),
            Err(msg) => {
                let msg = sift_pg_base::pg::gateway::pstrdup_checked(
                    msg.to_str().map_err(|_| SiftError::invariant("invalid scope error text"))?,
                )?;
                unsafe { guard::write_opt(e, msg) };
                Ok(ptr::null_mut())
            }
        }
    })
    .cast()
}
pub extern "C" fn sift_scope_specs(ix: &HostRel) -> *mut SiftScopeSpecs {
    planner_entry(|| crate::plan::pb::core::scope_specs_rs(ix)).as_ptr()
}
pub extern "C" fn sift_scope_legs(
    ix: &HostRel,
    sc: c_int,
    legs: &mut core::mem::MaybeUninit<[crate::plan::abi::scope::CSiftScopeLeg; 2]>,
) -> c_int {
    planner_entry(|| crate::plan::pb::core::scope_legs_rs(ix, sc, legs.write(Default::default())))
}
pub extern "C" fn agg_explain_begin() {
    planner_entry(|| refuse::export_explain_begin())
}
pub extern "C" fn agg_refusals_begin() {
    planner_entry(|| refuse::export_refusals_begin())
}
pub extern "C" fn agg_explain_planned(ps: super::StmtOpt<'_>) {
    planner_entry(|| super::refuse_why::explain_planned_rs(ps))
}
pub extern "C" fn agg_explain_take() -> *mut sys::List {
    planner_entry(|| crate::plan::pb::refuse_why::explain_take_rs(|notes| notes.as_ptr().cast()))
}
pub fn sift_agg_refuse(arm: &str, why: u32, detail: Option<&str>, scan: f64, normal: f64) {
    planner_entry(|| refuse::agg_refuse_rs(arm, why, detail, scan, normal))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_priced(
    ar: *const c_char,
    c: Option<&CSiftRefusalCandidate>,
    sc: f64,
    nm: f64,
) {
    // SAFETY: the caller passes a C string or NULL, and its candidate or NULL.
    let arm = unsafe { cstr_opt(ar) };
    planner_entry(|| refuse::export_arm_cand_priced(arm.unwrap_or(""), c, sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_refused(
    ar: *const c_char,
    c: Option<&CSiftRefusalCandidate>,
    w: u32,
    dt: *const c_char,
    os: bool,
) {
    // SAFETY: the caller passes C strings or NULL, and its candidate or NULL.
    let (arm, detail) = unsafe { (cstr_opt(ar), cstr_opt(dt)) };
    planner_entry(|| refuse::export_arm_cand_refused(arm.unwrap_or(""), c, detail, w, os))
}
pub unsafe extern "C" fn sift_agg_arm_used(lv: c_int, ar: *mut core::ffi::c_char) {
    // SAFETY: the caller passes a C string or NULL.
    let arm = unsafe { cstr_opt(ar) };
    planner_entry(|| refuse::export_arm_used(arm.unwrap_or(""), lv))
}
pub extern "C" fn sift_agg_arms_save() -> *mut c_void {
    core::ptr::without_provenance_mut(planner_entry(|| Ok(refuse::arms_save_rs())))
}
pub unsafe extern "C" fn sift_agg_arms_restore(sv: *mut c_void, ca: *const c_char, pm: u32, sc: f64, nm: f64) {
    // SAFETY: the caller passes a C string or NULL.
    let cost_arm = unsafe { cstr_opt(ca.cast()) };
    planner_entry(|| refuse::arms_restore_rs(sv.addr(), cost_arm, pm, sc, nm))
}
pub fn sift_agg_refuse_init() {
    planner_entry(|| crate::plan::pb::refuse::export_refuse_init())
}
pub extern "C" fn sift_agg_note_preagg_used(oid: u32) {
    planner_entry(|| refuse::export_note_preagg_used(oid))
}
pub extern "C" fn sift_agg_cut_desc(b: Option<PgRef<'_, sys::StringInfoData>>, a: Option<PgRef<'_, sys::Aggref>>) {
    planner_entry(|| super::misc::cut_desc_rs(b, opt_abi(a)))
}
pub(crate) use super::misc::hybrid_par_shape_ok_rs as sift_hybrid_par_shape_ok;
pub unsafe extern "C" fn sift_text_qual_of(
    cl: super::Expr<'_>,
    ri: u32,
    q: *mut sift_abi::handles::SiftTextQual,
    co: *mut c_void,
) -> bool {
    planner_entry(|| unsafe {
        let (holds, column) = misc::text_qual_of_rs(cl, ri, PgRef::from_raw(q.cast()))?;
        if let Some(column) = column {
            *co.cast::<*const PgNode>() = column.as_ptr().cast();
        }
        Ok(holds)
    })
}
pub unsafe extern "C" fn sift_scope_memo_publish(s: PgRef<'_, ScopeMemoHeader>, cx: *mut HostMemCtx) -> bool {
    planner_entry(|| {
        // SAFETY: the caller gives a memo slot and the context it filled for it.
        let (slot, context) = unsafe {
            (opt_abi(Some(s)), <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast()))
        };
        crate::plan::pb::backend::run::memos::memo_publish(slot, context)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: &mut MemoRing) -> u64 {
    planner_entry(|| {
        let ring = unsafe { super::backend::query::node_fields::memo_ring(ctx) };
        Ok(misc::oldest_memo_slot(ring)?.map_or(u64::MAX, |slot| slot.used))
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: &mut MemoRing) -> bool {
    planner_entry(|| {
        let ring = unsafe { super::backend::query::node_fields::memo_ring(ctx) };
        let Some(slot) = misc::oldest_memo_slot(ring)? else { return Ok(false) };
        super::backend::run::path_properties::clear_memo(slot)?;
        Ok(true)
    })
}
pub extern "C" fn sift_scope_memo_register(reg: &mut bool, k: Option<PgRef<'_, sift_abi::handles::SiftCacheKind>>) {
    planner_entry(|| misc::scope_memo_register_rs(reg, opt_abi(k)))
}
pub extern "C" fn sift_agg_normal_cost(l: PlanRelOpt<'_>, k: f64) -> f64 {
    planner_entry(|| Ok(rules::normal_cost_rs(l, k)))
}
pub extern "C" fn sift_agg_agg_kind(
    a: Option<PgRef<'_, sys::Aggref>>,
    k: Option<&mut core::mem::MaybeUninit<u32>>,
) -> bool {
    planner_entry(|| {
        let Some(k) = k else { return Ok(false) };
        let mut kind = 0;
        let ok = rules::agg_kind_rs(a, &mut kind)?;
        if ok {
            k.write(kind);
        }
        Ok(ok)
    })
}
pub fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    planner_entry(|| rules::agg_kind_takes_rs(k, t))
}
pub fn sift_agg_kind_takes_col(a: NodeOpt<'_>, c: bool) -> Result<bool, SiftError> {
    rules::agg_kind_takes_col_rs(a, c)
}
pub extern "C" fn sift_agg_const_array_len(e: super::Expr<'_>) -> u32 {
    planner_entry(|| super::card::const_array_len_rs(e))
}
pub extern "C" fn sift_agg_card_query(
    cl: PgListRef<'_, sys::Node>,
    ri: u32,
    ix: crate::pg::PlanIndexOpt<'_>,
    o: &mut core::mem::MaybeUninit<super::card::AggCardQuery>,
) {
    planner_entry(|| card_prune::export_card_query(cl, ix, o, ri))
}
pub unsafe extern "C" fn sift_agg_card_rel(
    r: PlanRootOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: crate::pg::PlanIndexOpt<'_>,
    v: *const SiftCardStatsView,
) -> bool {
    let stats = unsafe { super::core::CardStatsView::from_raw(v) };
    planner_entry(|| card_prune::card_rel_rs(r, l, ix, stats))
}
pub unsafe extern "C" fn sift_agg_card_groups(
    r: PlanRootOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: crate::pg::PlanIndexOpt<'_>,
    v: *const SiftCardStatsView,
    g: PgListRef<'_, sys::Node>,
    rw: f64,
) -> f64 {
    let stats = unsafe { super::core::CardStatsView::from_raw(v) };
    planner_entry(|| card_groups::card_groups_rs(r, l, ix, stats, g, rw))
}
pub fn sift_agg_rel_paths(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    rte: PgRef<'_, sift_pg_sys::pg::RangeTblEntry>,
) {
    let mut paths = crate::plan::host::pg::RelationPaths::new(rel);
    planner_entry(|| card_prune::rel_paths_rs(root, &mut paths, rte))
}
pub unsafe extern "C" fn sift_agg_group_spill_cost(
    s: *mut sift_abi::handles::SiftAggSpec,
    g: f64,
    r: f64,
    nb: *mut f64,
) -> f64 {
    planner_entry(|| unsafe {
        let (cost, need) = super::cost::group_spill_cost_rs(&*s.cast(), g, r)?;
        sift_pg_base::guard::write_opt(nb, need);
        Ok(cost)
    })
}
pub fn sift_agg_plan_query_ok(r: PlanRootOpt<'_>, o: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::core::plan_query_ok_rs(r, o)
}
pub unsafe fn sift_agg_arm_priced_spill(
    ar: NodeOpt<'_>,
    rw: f64,
    sc: f64,
    nm: f64,
    sp: f64,
    dt: NodeOpt<'_>,
) -> Result<(), SiftError> {
    // SAFETY: both are C strings or NULL.
    let (arm, detail) = unsafe { (cstr_opt(ar.as_ptr().cast()), cstr_opt(dt.as_ptr().cast())) };
    refuse::arm_priced_spill(arm.unwrap_or(""), rw, sc, nm, sp, detail)
}
pub unsafe fn sift_agg_arm_refused_rows(ar: NodeOpt<'_>, w: u32, dt: NodeOpt<'_>, rw: f64) -> Result<(), SiftError> {
    // SAFETY: both are C strings or NULL.
    let (arm, detail) = unsafe { (cstr_opt(ar.as_ptr().cast()), cstr_opt(dt.as_ptr().cast())) };
    refuse::arm_refused_rs(arm.unwrap_or(""), w, detail, false, rw)
}
pub unsafe fn sift_hybrid_par_can_parallel(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    dj: bool,
    rk: bool,
    k: i64,
    ks: NodeOpt<'_>,
    qs: NodeOpt<'_>,
    ql: NodeOpt<'_>,
    cl: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    misc::hybrid_par_can_parallel_rs(
        crate::plan::pb::planner_root(r),
        l,
        dj,
        rk,
        k,
        ks,
        super::node_list(qs),
        super::node_list(ql),
        super::node_list(cl),
    )
}
pub unsafe fn sift_agg_arm_plan_note(ar: NodeOpt<'_>, p: NodeOpt<'_>, sc: f64, jr: f64) -> Result<(), SiftError> {
    // SAFETY: the caller passes the name of the arm or nothing.
    let arm = ar.map(|ar| unsafe { core::ffi::CStr::from_ptr(ar.as_ptr().cast()) });
    crate::plan::pb::rules::arm_plan_note_rs(arm, p, sc, jr)
}
pub use rules::tid_qual_rs as sift_agg_tid_qual;
pub unsafe fn sift_agg_float_factor_sum(a: NodeOpt<'_>) -> Result<bool, SiftError> {
    rules::float_factor_sum_rs(a)
}
pub use crate::plan::pb::rules::agg_kind_with_const_rs as sift_agg_agg_kind_with_constant;
pub use crate::plan::pb::rules_cte::const_key_groupings_rs as sift_agg_const_key_groupings;
pub use crate::plan::pb::rules_cte::const_keys_as_written_rs as sift_agg_const_keys_as_written;
pub unsafe fn sift_agg_lookup_keys_guess(r: NodeOpt<'_>, l: PlanRelOpt<'_>, a: i16, lk: PlanRelOpt<'_>) -> f64 {
    let root = crate::plan::pb::planner_root(r);
    planner_entry(|| crate::plan::pb::cost::lookup_keys_guess_rs(root, l, a, lk))
}
