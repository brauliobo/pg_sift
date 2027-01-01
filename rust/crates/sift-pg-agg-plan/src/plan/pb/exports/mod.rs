use sift_pg_base::guard;
use sift_pg_base::pg::frame::global as pg_global;
#[cfg(feature = "host-pg")]
pub mod card;
#[cfg(feature = "host-pg")]
pub mod join;
use crate::plan::pb::{card_groups, card_prune, cost_share, misc, misc_plan, refuse, rules, rules_cte};
use core::ffi::{c_int, c_void};
use core::ptr;
pub(crate) fn planner_entry<T: Default>(f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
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
    s: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) {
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
pub unsafe extern "C" fn sift_freg_create(cx: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::pb::core::freg_create_rs(unsafe { <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast()) })).cast()
}
pub unsafe extern "C" fn sift_agg_plan_base_relids(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
) -> *mut c_void {
    let r: *mut sift_abi::PgNode = r.cast();
    planner_entry(|| crate::plan::pb::core::plan_base_relids_rs(r.cast(), l)).cast()
}
pub unsafe fn sift_agg_plan_shape(
    r: *mut sift_abi::PgNode,
    i: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| crate::plan::pb::core::plan_shape_rs(r.cast(), i.cast(), o.cast()))
}
pub unsafe fn sift_agg_group_exprs_of(r: *mut sift_abi::HostPlannerInfo) -> *mut sift_abi::PgList {
    let r: *mut sift_abi::PgNode = r.cast();
    planner_entry(|| crate::plan::pb::core::group_exprs_of_rs(r.cast())).cast()
}
pub unsafe extern "C" fn sift_scope_parse(t: *mut sift_abi::PgNode, e: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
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
pub unsafe extern "C" fn sift_scope_specs(ix: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::pb::core::scope_specs_rs(unsafe { &*ix.cast::<sift_abi::HostRel>() })).cast()
}
pub unsafe extern "C" fn sift_scope_legs(ix: *mut sift_abi::PgNode, sc: c_int, l: *mut sift_abi::PgNode) -> c_int {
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
pub unsafe extern "C" fn agg_explain_planned(ps: *mut sift_abi::PgNode) {
    planner_entry(|| crate::plan::pb::refuse_why::explain_planned_rs(ps.cast_const().cast()))
}
pub unsafe extern "C" fn agg_explain_take() -> *mut sift_abi::PgNode {
    planner_entry(|| refuse::export_explain_take()).cast()
}
pub unsafe extern "C" fn sift_agg_refuse(ar: *mut c_void, w: u32, dt: *mut c_void, sc: f64, nm: f64) {
    planner_entry(|| refuse::export_agg_refuse(ar.cast(), dt.cast(), w, sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_priced(
    ar: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    sc: f64,
    nm: f64,
) {
    planner_entry(|| refuse::export_arm_cand_priced(ar.cast(), c.cast(), sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_refused(
    ar: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    w: u32,
    dt: *mut sift_abi::PgNode,
    os: bool,
) {
    planner_entry(|| refuse::export_arm_cand_refused(ar.cast(), c.cast(), dt.cast(), w, os))
}
pub unsafe extern "C" fn sift_agg_arm_priced(ar: *mut c_void, sc: f64, nm: f64) {
    planner_entry(|| refuse::arm_priced_spill(ar.cast(), 0.0, sc, nm, 0.0, ptr::null_mut()))
}
pub unsafe extern "C" fn sift_agg_arm_used(lv: c_int, ar: *mut core::ffi::c_char) {
    let ar: *mut sift_abi::PgNode = ar.cast();
    planner_entry(|| refuse::export_arm_used(ar, lv))
}
pub unsafe extern "C" fn sift_agg_arm_refused_by(ar: *mut c_void, w: u32, dt: *mut c_void) {
    planner_entry(|| refuse::export_arm_refused_by(ar.cast(), dt.cast(), w))
}
pub unsafe extern "C" fn sift_agg_arms_save() -> *mut sift_abi::PgNode {
    planner_entry(|| Ok(refuse::arms_save_rs())).cast()
}
pub unsafe extern "C" fn sift_agg_arms_restore(
    sv: *mut sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    pm: u32,
    sc: f64,
    nm: f64,
) {
    planner_entry(|| refuse::export_arms_restore(sv.cast(), ca.cast(), pm, sc, nm))
}
pub fn sift_agg_refuse_init() {
    planner_entry(|| crate::plan::pb::refuse::export_refuse_init())
}
pub unsafe extern "C" fn sift_agg_note_preagg_used(oid: u32) {
    planner_entry(|| refuse::export_note_preagg_used(oid))
}
pub unsafe extern "C" fn sift_agg_cut_desc(b: *mut sift_abi::PgNode, a: *mut sift_abi::PgNode) {
    planner_entry(|| crate::plan::pb::misc::cut_desc_rs(b.cast(), a.cast_const().cast()))
}
pub fn sift_hybrid_par_shape_ok(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut sift_abi::PgNode,
    fa: bool,
) -> Result<bool, sift_host::SiftError> {
    misc::hybrid_par_shape_ok_rs(r.cast(), l, t, fa)
}
pub unsafe extern "C" fn sift_text_qual_of(
    cl: *mut sift_abi::PgNode,
    ri: u32,
    q: *mut sift_abi::handles::SiftTextQual,
    co: *mut c_void,
) -> bool {
    let cl: *mut sift_abi::PgNode = cl.cast();
    let q: *mut sift_abi::PgNode = q.cast();
    (planner_entry(|| misc_plan::export_text_qual_of(cl, q, co.cast(), ri))) != 0
}
pub unsafe extern "C" fn sift_scope_memo_publish(s: *mut sift_abi::PgNode, cx: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| misc::scope_memo_publish_rs(s.cast(), unsafe { <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast()) }))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: *mut sift_abi::PgNode) -> u64 {
    planner_entry(|| misc::scope_memo_oldest_rs(ctx.cast()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| misc::scope_memo_evict_oldest_rs(ctx.cast()))
}
pub unsafe extern "C" fn sift_scope_memo_register(reg: *mut sift_abi::PgNode, k: *mut sift_abi::PgNode) {
    planner_entry(|| crate::plan::pb::misc::scope_memo_register_rs(unsafe { &mut *reg.cast() }, k.cast_const().cast()))
}
pub fn sift_agg_union_day_shifts(
    e: *mut sift_abi::PgNode,
    n: c_int,
    s: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    misc_plan::union_day_shifts_rs(e.cast(), n, s.cast(), b.cast())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_place_date_shift_key(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
    hv: *mut sift_abi::PgNode,
    av: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| misc_plan::place_date_shift_key_rs(p.cast(), e.cast(), g.cast(), hv.cast(), av.cast()))
}
pub unsafe extern "C" fn sift_agg_normal_cost(l: *mut sift_abi::HostRelOptInfo, k: f64) -> f64 {
    planner_entry(|| rules_cte::export_normal_cost(l, k))
}
pub unsafe extern "C" fn sift_agg_agg_kind(a: *mut c_void, k: *mut c_void) -> bool {
    (planner_entry(|| rules_cte::export_agg_kind(a.cast(), k.cast()))) != 0
}
pub unsafe extern "C" fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    (planner_entry(|| rules_cte::export_agg_kind_takes(k, t))) != 0
}
pub fn sift_agg_kind_takes_col(a: *mut sift_abi::PgNode, c: bool) -> Result<bool, sift_host::SiftError> {
    rules::agg_kind_takes_col_rs(a, c)
}
pub fn sift_shared_flatten_join_vars(
    n: *mut sift_abi::PgNode,
    rt: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    rules_cte::export_shared_flatten_vars(n.cast(), rt.cast()).map(|p| p.cast())
}
pub unsafe extern "C" fn sift_agg_const_array_len(e: *mut sift_abi::PgNode) -> u32 {
    (planner_entry(|| card_prune::export_const_array_len(e.cast()))) as u32
}
pub unsafe extern "C" fn sift_agg_card_query(
    cl: *mut sift_abi::PgNode,
    ri: u32,
    ix: *mut sift_abi::HostIndexOptInfo,
    o: *mut sift_abi::PgNode,
) {
    planner_entry(|| card_prune::export_card_query(cl.cast(), ix, o.cast(), ri))
}
pub unsafe extern "C" fn sift_agg_card_rel(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    v: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        card_prune::card_rel_rs(r.cast(), l, ix, unsafe { crate::plan::pb::core::CardStatsView::from_raw(v.cast()) })
    })
}
pub unsafe extern "C" fn sift_agg_card_groups(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    v: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
    rw: f64,
) -> f64 {
    planner_entry(|| {
        let (view, glist) = unsafe {
            (
                crate::plan::pb::core::CardStatsView::from_raw(v.cast()),
                sift_pg_base::pg::borrow::PgListRef::from_raw(g.cast()),
            )
        };
        card_groups::card_groups_rs(r.cast(), l, ix, view, glist, rw)
    })
}
pub unsafe fn sift_agg_rel_paths(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
    ri: u32,
    t: *mut sift_pg_sys::pg::RangeTblEntry,
) {
    let r: *mut sift_abi::PgNode = r.cast();
    let t: *mut sift_abi::PgNode = t.cast();
    planner_entry(|| unsafe { card_prune::rel_paths_rs(r.cast(), l, ri, t.cast()) })
}
pub unsafe extern "C" fn sift_agg_group_spill_cost(
    s: *mut sift_abi::handles::SiftAggSpec,
    g: f64,
    r: f64,
    nb: *mut f64,
) -> f64 {
    let s: *mut sift_abi::PgNode = s.cast();
    planner_entry(|| cost_share::export_group_spill_cost(s, nb, g, r))
}
pub unsafe fn sift_agg_plan_query_ok(
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::core::plan_query_ok_rs(r.cast(), o.cast())
}
pub unsafe fn sift_agg_arm_priced_spill(
    ar: *mut sift_abi::PgNode,
    rw: f64,
    sc: f64,
    nm: f64,
    sp: f64,
    dt: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    refuse::arm_priced_spill(ar.cast(), rw, sc, nm, sp, dt.cast())
}
pub unsafe fn sift_agg_arm_refused_rows(
    ar: *mut sift_abi::PgNode,
    w: u32,
    dt: *mut sift_abi::PgNode,
    rw: f64,
) -> Result<(), sift_host::SiftError> {
    refuse::export_arm_refused_rows(ar.cast(), dt.cast(), w, rw)
}
pub unsafe fn sift_hybrid_par_can_parallel(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    dj: bool,
    rk: bool,
    k: i64,
    ks: *mut sift_abi::PgNode,
    qs: *mut sift_abi::PgNode,
    ql: *mut sift_abi::PgNode,
    cl: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    misc::hybrid_par_can_parallel_rs(r.cast(), l, dj, rk, k, ks, qs.cast(), ql.cast(), cl.cast())
}
pub unsafe fn sift_hybrid_par_add_partial(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    c: f64,
    w: f64,
) -> Result<(), sift_host::SiftError> {
    crate::plan::pb::misc::hybrid_par_add_partial_rs(r.cast(), l, t.cast(), s.cast_const().cast(), c, w)
}
pub unsafe fn sift_agg_make_date_pli(
    b: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    Ok(misc_plan::make_date_pli_rs(b.cast(), s.cast())?.cast())
}
pub unsafe fn sift_agg_arm_plan_note(
    ar: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    sc: f64,
    jr: f64,
) -> Result<(), sift_host::SiftError> {
    crate::plan::pb::rules::arm_plan_note_rs(ar.cast(), p.cast_const().cast(), sc, jr)
}
pub unsafe fn sift_agg_tid_qual(
    p: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    rules::tid_qual_rs(p.cast(), ri.cast())
}
pub unsafe fn sift_agg_float_factor_sum(a: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    rules::float_factor_sum_rs(a.cast())
}
pub unsafe fn sift_agg_agg_kind_with_constant(
    a: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    rules::agg_kind_with_const_rs(a.cast(), g.cast())
}
pub unsafe fn sift_agg_const_keys_as_written(p: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    rules_cte::const_keys_as_written_rs(p.cast_const().cast())
}
pub unsafe fn sift_agg_const_key_groupings(
    p: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    rules_cte::const_key_groupings_rs(p.cast(), unsafe { &mut *o.cast() })
}
pub unsafe fn sift_agg_const_keys_output(
    r: *mut sift_abi::PgNode,
    t: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let tlist = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(t.cast()) };
    Ok(crate::plan::pb::rules_cte::const_keys_output_rs(r.cast(), tlist, s.cast(), unsafe { &mut *q.cast() })?.cast())
}
pub unsafe fn sift_agg_lookup_keys_guess(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    a: i16,
    lk: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    planner_entry(|| cost_share::export_lookup_keys_guess(r.cast(), l, lk, a))
}
