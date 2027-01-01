use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo, PgNode};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
#[cfg(feature = "host-pg")]
pub mod card;
#[cfg(feature = "host-pg")]
pub mod join;
use crate::plan::pb::cstr_opt;
use crate::plan::pb::{card_groups, card_prune, misc, misc_plan, refuse, rules, rules_cte};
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
pub unsafe extern "C" fn sift_card_estimate(s: *mut PgNode, q: *mut PgNode, o: *mut PgNode) {
    planner_entry(|| unsafe {
        let (sp, qp): (
            *const crate::plan::cost::model::SiftCardStatsView,
            *const crate::plan::cost::model::SiftCardQuery,
        ) = (s.cast(), q.cast());
        if let (Some(sv), Some(qv)) = (crate::plan::pb::core::CardStatsView::from_raw(sp), qp.as_ref()) {
            let preds = guard::opt_slice(qv.preds, (qv.npreds as usize).min(sift_cost::card_stats::CARD_MAX_PREDS));
            let payload = guard::opt_slice(qv.payload_cols, qv.npayload.max(0) as usize);
            crate::plan::pb::core::card_ensure_query_cols(sv, preds, payload, qv.lead_col)?;
        }
        crate::plan::cost::model::sift_rs_card_estimate(sp, qp, o.cast());
        Ok(())
    })
}
pub unsafe extern "C" fn sift_freg_create(cx: *mut PgNode) -> *mut PgNode {
    planner_entry(|| {
        crate::plan::pb::core::freg_create_rs(unsafe {
            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast())
        })
    })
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
pub unsafe fn sift_agg_group_exprs_of(r: *mut HostPlannerInfo) -> *mut sift_abi::PgList {
    // SAFETY: the caller passes its planner state.
    let r = unsafe { PgRef::from_raw(r) };
    planner_entry(|| Ok(crate::plan::pb::core::group_exprs_of_rs(r)?.as_ptr())).cast()
}
pub unsafe extern "C" fn sift_scope_parse(t: *mut PgNode, e: *mut PgNode) -> *mut PgNode {
    planner_entry(|| {
        if t.is_null() {
            return Ok(ptr::null_mut());
        }
        match crate::plan::pb::core::scope_parse_rs(unsafe { core::ffi::CStr::from_ptr(t.cast()) })? {
            Ok(specs) => Ok(specs),
            Err(msg) => {
                unsafe { guard::write_opt(e.cast::<*const core::ffi::c_char>(), msg) };
                Ok(ptr::null_mut())
            }
        }
    })
    .cast()
}
pub unsafe extern "C" fn sift_scope_specs(ix: *mut PgNode) -> *mut PgNode {
    planner_entry(|| crate::plan::pb::core::scope_specs_rs(unsafe { &*ix.cast::<sift_abi::HostRel>() })).cast()
}
pub unsafe extern "C" fn sift_scope_legs(ix: *mut PgNode, sc: c_int, l: *mut PgNode) -> c_int {
    (planner_entry(|| {
        crate::plan::pb::core::scope_legs_rs(unsafe { &*ix.cast::<sift_abi::HostRel>() }, sc, l.cast()).map(i64::from)
    })) as c_int
}
pub unsafe extern "C" fn agg_explain_begin() {
    planner_entry(|| refuse::export_explain_begin())
}
pub unsafe extern "C" fn agg_refusals_begin() {
    planner_entry(|| refuse::export_refusals_begin())
}
pub unsafe extern "C" fn agg_explain_planned(ps: *mut PgNode) {
    // SAFETY: the C caller passes a PlannedStmt or NULL.
    planner_entry(|| crate::plan::pb::refuse_why::explain_planned_rs(unsafe { PgRef::from_raw(ps.cast()) }))
}
pub unsafe extern "C" fn agg_explain_take() -> *mut PgNode {
    planner_entry(|| crate::plan::pb::refuse_why::explain_take_rs()).cast()
}
pub unsafe fn sift_agg_refuse(ar: *mut c_void, w: u32, dt: *mut c_void, sc: f64, nm: f64) {
    // SAFETY: the caller passes C strings or NULL.
    let (arm, detail) = unsafe { (cstr_opt(ar.cast()), cstr_opt(dt.cast())) };
    planner_entry(|| refuse::agg_refuse_rs(arm.unwrap_or(""), w, detail, sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_priced(ar: *mut PgNode, c: *mut PgNode, sc: f64, nm: f64) {
    // SAFETY: the caller passes a C string or NULL, and its candidate or NULL.
    let (arm, c) = unsafe { (cstr_opt(ar.cast()), PgRef::from_raw(c.cast())) };
    planner_entry(|| refuse::export_arm_cand_priced(arm.unwrap_or(""), c, sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_refused(
    ar: *mut PgNode,
    c: *mut PgNode,
    w: u32,
    dt: *mut PgNode,
    os: bool,
) {
    // SAFETY: the caller passes C strings or NULL, and its candidate or NULL.
    let (arm, c, detail) = unsafe { (cstr_opt(ar.cast()), PgRef::from_raw(c.cast()), cstr_opt(dt.cast())) };
    planner_entry(|| refuse::export_arm_cand_refused(arm.unwrap_or(""), c, detail, w, os))
}
pub unsafe fn sift_agg_arm_priced(ar: *mut c_void, sc: f64, nm: f64) {
    // SAFETY: the caller passes a C string or NULL.
    let arm = unsafe { cstr_opt(ar.cast()) };
    planner_entry(|| refuse::arm_priced_spill(arm.unwrap_or(""), 0.0, sc, nm, 0.0, None))
}
pub unsafe extern "C" fn sift_agg_arm_used(lv: c_int, ar: *mut core::ffi::c_char) {
    // SAFETY: the caller passes a C string or NULL.
    let arm = unsafe { cstr_opt(ar) };
    planner_entry(|| refuse::export_arm_used(arm.unwrap_or(""), lv))
}
pub unsafe fn sift_agg_arm_refused_by(ar: *mut c_void, w: u32, dt: *mut c_void) {
    planner_entry(|| refuse::export_arm_refused_by(ar.cast(), dt.cast(), w))
}
pub unsafe extern "C" fn sift_agg_arms_save() -> *mut PgNode {
    core::ptr::without_provenance_mut(planner_entry(|| Ok(refuse::arms_save_rs())))
}
pub unsafe extern "C" fn sift_agg_arms_restore(sv: *mut PgNode, ca: *mut PgNode, pm: u32, sc: f64, nm: f64) {
    // SAFETY: the caller passes a C string or NULL.
    let cost_arm = unsafe { cstr_opt(ca.cast()) };
    planner_entry(|| refuse::arms_restore_rs(sv.addr(), cost_arm, pm, sc, nm))
}
pub fn sift_agg_refuse_init() {
    planner_entry(|| crate::plan::pb::refuse::export_refuse_init())
}
pub unsafe extern "C" fn sift_agg_note_preagg_used(oid: u32) {
    planner_entry(|| refuse::export_note_preagg_used(oid))
}
pub unsafe extern "C" fn sift_agg_cut_desc(b: *mut PgNode, a: *mut PgNode) {
    planner_entry(|| crate::plan::pb::misc::cut_desc_rs(b.cast(), unsafe { PgRef::from_raw(a.cast_const().cast()) }))
}
pub fn sift_hybrid_par_shape_ok(
    r: *mut PgNode,
    l: PlanRelOpt<'_>,
    t: NodeOpt<'_>,
    fa: bool,
) -> Result<bool, SiftError> {
    misc::hybrid_par_shape_ok_rs(r.cast(), l, t, fa)
}
pub unsafe extern "C" fn sift_text_qual_of(
    cl: *mut PgNode,
    ri: u32,
    q: *mut sift_abi::handles::SiftTextQual,
    co: *mut c_void,
) -> bool {
    let cl: *mut PgNode = cl.cast();
    let q: *mut PgNode = q.cast();
    (planner_entry(|| misc_plan::export_text_qual_of(cl, q, co.cast(), ri))) != 0
}
pub unsafe extern "C" fn sift_scope_memo_publish(s: *mut PgNode, cx: *mut PgNode) -> bool {
    planner_entry(|| {
        misc::scope_memo_publish_rs(s.cast(), unsafe {
            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast())
        })
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: *mut PgNode) -> u64 {
    planner_entry(|| misc::scope_memo_oldest_rs(unsafe { PgRef::from_raw(ctx.cast()) }))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: *mut PgNode) -> bool {
    planner_entry(|| misc::scope_memo_evict_oldest_rs(unsafe { PgRef::from_raw(ctx.cast()) }))
}
pub unsafe extern "C" fn sift_scope_memo_register(reg: *mut PgNode, k: *mut PgNode) {
    planner_entry(|| {
        crate::plan::pb::misc::scope_memo_register_rs(unsafe { &mut *reg.cast() }, unsafe {
            PgRef::from_raw(k.cast_const().cast())
        })
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_place_date_shift_key(
    p: *mut PgNode,
    e: *mut PgNode,
    g: *mut PgNode,
    hv: *mut PgNode,
    av: *mut PgNode,
) -> bool {
    planner_entry(|| {
        // SAFETY: the C caller passes the plan, the expression and the list of grouping expressions, or NULL.
        let (plan, expr, exprs) =
            unsafe { (PgRef::from_raw(p.cast()), PgRef::from_raw(e.cast()), PgRef::from_raw(g.cast())) };
        misc_plan::place_date_shift_key_rs(plan, expr, exprs, hv.cast(), av.cast())
    })
}
pub unsafe extern "C" fn sift_agg_normal_cost(l: *mut HostRelOptInfo, k: f64) -> f64 {
    planner_entry(|| rules_cte::export_normal_cost(l, k))
}
pub unsafe extern "C" fn sift_agg_agg_kind(a: *mut c_void, k: *mut c_void) -> bool {
    planner_entry(|| {
        // SAFETY: the C caller passes an Aggref and the place for its kind.
        let (agg, kind) = unsafe { (PgRef::from_raw(a.cast()), k.cast::<u32>().as_mut()) };
        kind.map_or(Ok(false), |kind| rules::agg_kind_rs(agg, kind))
    })
}
pub unsafe fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    planner_entry(|| rules::agg_kind_takes_rs(k, t))
}
pub fn sift_agg_kind_takes_col(a: NodeOpt<'_>, c: bool) -> Result<bool, SiftError> {
    rules::agg_kind_takes_col_rs(a, c)
}
pub fn sift_shared_flatten_join_vars(n: NodeOpt<'_>, rt: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    rules_cte::export_shared_flatten_vars(n, rt).map(|p| p.cast())
}
pub unsafe extern "C" fn sift_agg_const_array_len(e: *mut PgNode) -> u32 {
    // SAFETY: the C caller passes an expression or NULL.
    planner_entry(|| crate::plan::pb::card::const_array_len_rs(unsafe { PgRef::from_raw(e.cast()) }))
}
pub unsafe extern "C" fn sift_agg_card_query(cl: *mut PgNode, ri: u32, ix: *mut HostIndexOptInfo, o: *mut PgNode) {
    planner_entry(|| unsafe {
        card_prune::export_card_query(
            sift_pg_base::pg::borrow::PgListRef::from_raw(cl.cast()),
            PgRef::from_raw(ix),
            PgRef::from_raw(o.cast()),
            ri,
        )
    })
}
pub unsafe extern "C" fn sift_agg_card_rel(
    r: *mut PgNode,
    l: *mut HostRelOptInfo,
    ix: *mut HostIndexOptInfo,
    v: *mut PgNode,
) -> bool {
    planner_entry(|| {
        card_prune::card_rel_rs(
            unsafe { PgRef::from_raw(r.cast()) },
            unsafe { PgRef::from_raw(l) },
            unsafe { PgRef::from_raw(ix) },
            unsafe { crate::plan::pb::core::CardStatsView::from_raw(v.cast()) },
        )
    })
}
pub unsafe extern "C" fn sift_agg_card_groups(
    r: *mut PgNode,
    l: *mut HostRelOptInfo,
    ix: *mut HostIndexOptInfo,
    v: *mut PgNode,
    g: *mut PgNode,
    rw: f64,
) -> f64 {
    planner_entry(|| {
        let (view, glist) = unsafe {
            (
                crate::plan::pb::core::CardStatsView::from_raw(v.cast()),
                sift_pg_base::pg::borrow::PgListRef::from_raw(g.cast()),
            )
        };
        unsafe {
            card_groups::card_groups_rs(
                PgRef::from_raw(r.cast()),
                PgRef::from_raw(l),
                PgRef::from_raw(ix),
                view,
                glist,
                rw,
            )
        }
    })
}
pub unsafe fn sift_agg_rel_paths(
    r: *mut HostPlannerInfo,
    l: *mut HostRelOptInfo,
    ri: u32,
    t: *mut sift_pg_sys::pg::RangeTblEntry,
) {
    let r: *mut PgNode = r.cast();
    let t: *mut PgNode = t.cast();
    planner_entry(|| unsafe {
        card_prune::rel_paths_rs(PgRef::from_raw(r.cast()), PgRef::from_raw(l), ri, PgRef::from_raw(t.cast()))
    })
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
pub unsafe fn sift_agg_plan_query_ok(r: PlanRootOpt<'_>, o: PlanRelOpt<'_>) -> Result<bool, SiftError> {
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
        qs.as_ptr().cast(),
        ql.as_ptr().cast(),
        cl.as_ptr().cast(),
    )
}
pub unsafe fn sift_hybrid_par_add_partial(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    t: NodeOpt<'_>,
    s: NodeOpt<'_>,
    c: f64,
    w: f64,
) -> Result<(), SiftError> {
    crate::plan::pb::misc::hybrid_par_add_partial_rs(crate::plan::pb::planner_root(r), l, t, s, c, w)
}
pub unsafe fn sift_agg_make_date_pli(b: NodeOpt<'_>, s: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(misc_plan::make_date_pli_rs(b, s)?.cast())
}
pub unsafe fn sift_agg_arm_plan_note(ar: NodeOpt<'_>, p: NodeOpt<'_>, sc: f64, jr: f64) -> Result<(), SiftError> {
    // SAFETY: the caller passes the name of the arm or nothing.
    let arm = ar.map(|ar| unsafe { core::ffi::CStr::from_ptr(ar.as_ptr().cast()) });
    crate::plan::pb::rules::arm_plan_note_rs(arm, p, sc, jr)
}
pub unsafe fn sift_agg_tid_qual(p: NodeOpt<'_>, ri: NodeOpt<'_>) -> Result<bool, SiftError> {
    rules::tid_qual_rs(p, ri)
}
pub unsafe fn sift_agg_float_factor_sum(a: NodeOpt<'_>) -> Result<bool, SiftError> {
    rules::float_factor_sum_rs(a)
}
pub unsafe fn sift_agg_agg_kind_with_constant(a: NodeOpt<'_>, g: NodeOpt<'_>) -> Result<bool, SiftError> {
    rules::agg_kind_with_const_rs(a, g)
}
pub unsafe fn sift_agg_const_keys_as_written(p: NodeOpt<'_>) -> Result<bool, SiftError> {
    rules_cte::const_keys_as_written_rs(p)
}
pub unsafe fn sift_agg_const_key_groupings(p: NodeOpt<'_>, o: NodeOpt<'_>) -> Result<bool, SiftError> {
    // SAFETY: `o` is the slot of the list that the caller builds.
    let (slot, mut list) = unsafe {
        let slot = &mut *o.as_ptr().cast::<*mut PgNode>();
        let list = PgListRef::from_raw(slot.cast());
        (slot, list)
    };
    let found = rules_cte::const_key_groupings_rs(p, &mut list)?;
    *slot = list.as_ptr().cast();
    Ok(found)
}
pub unsafe fn sift_agg_const_keys_output(
    r: NodeOpt<'_>,
    t: NodeOpt<'_>,
    s: NodeOpt<'_>,
    q: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    // SAFETY: the caller passes the planner state, both target lists and the slot of the qualification.
    let (root, tlist, scan_tlist, slot, qual) = unsafe {
        let slot = &mut *q.as_ptr().cast::<*mut PgNode>();
        let qual = PgRef::from_raw(slot.cast());
        let tlist = PgListRef::from_raw(t.as_ptr().cast());
        (PgRef::from_raw(r.as_ptr().cast()), tlist, PgListRef::from_raw(s.as_ptr().cast()), slot, qual)
    };
    let (out, qual) = crate::plan::pb::rules_cte::const_keys_output_rs(root, tlist, scan_tlist, qual)?;
    *slot = qual.as_ptr().cast();
    Ok(out.as_ptr().cast())
}
pub unsafe fn sift_agg_lookup_keys_guess(r: NodeOpt<'_>, l: PlanRelOpt<'_>, a: i16, lk: PlanRelOpt<'_>) -> f64 {
    let root = crate::plan::pb::planner_root(r);
    planner_entry(|| crate::plan::pb::cost::lookup_keys_guess_rs(root, l, a, lk))
}
