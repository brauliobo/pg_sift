use sift_pg_base::guard;
use sift_pg_base::pg::frame::global as pg_global;
#[cfg(feature = "host-pg")]
pub mod card;
#[cfg(feature = "host-pg")]
pub mod join;
use crate::plan::pb::card_groups;
use crate::plan::pb::card_prune;
use crate::plan::pb::cost_share;
use crate::plan::pb::misc_plan;
use crate::plan::pb::refuse;
use crate::plan::pb::rules_cte;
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
pub unsafe extern "C" fn sift_card_estimate(s: *mut c_void, q: *mut c_void, o: *mut c_void) {
    planner_entry(|| crate::plan::pb::core::card_estimate_rs(s.cast(), q.cast(), o.cast()))
}
pub unsafe extern "C" fn sift_freg_create(cx: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::core::freg_create_rs(cx.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_plan_query_ok(r: *mut c_void, o: *mut c_void) -> bool {
    planner_entry(|| crate::plan::pb::core::plan_query_ok_rs(r.cast(), o.cast()))
}
pub unsafe fn sift_agg_plan_fact_ok(r: *mut c_void, l: *mut sift_abi::HostRelOptInfo) -> bool {
    planner_entry(|| crate::plan::pb::core::plan_fact_ok_rs(r.cast(), l))
}
pub unsafe extern "C" fn sift_agg_plan_base_relids(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
) -> *mut c_void {
    let r: *mut sift_abi::PgNode = r.cast();
    planner_entry(|| crate::plan::pb::core::plan_base_relids_rs(r.cast(), l)).cast()
}
pub unsafe extern "C" fn sift_agg_plan_shape(
    r: *mut c_void,
    i: *mut c_void,
    o: *mut c_void,
) -> bool {
    planner_entry(|| crate::plan::pb::core::plan_shape_rs(r.cast(), i.cast(), o.cast()))
}
pub unsafe extern "C" fn sift_agg_group_exprs_of(
    r: *mut sift_abi::HostPlannerInfo,
) -> *mut sift_abi::PgList {
    let r: *mut sift_abi::PgNode = r.cast();
    planner_entry(|| crate::plan::pb::core::group_exprs_of_rs(r.cast())).cast()
}
pub unsafe extern "C" fn sift_scope_parse(t: *mut c_void, e: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::core::scope_parse_rs(t.cast(), e.cast())).cast()
}
pub unsafe extern "C" fn sift_scope_specs(ix: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::core::scope_specs_rs(ix.cast())).cast()
}
pub unsafe extern "C" fn sift_scope_legs(ix: *mut c_void, sc: c_int, l: *mut c_void) -> c_int {
    (planner_entry(|| crate::plan::pb::core::scope_legs_rs(ix.cast(), sc, l.cast()).map(i64::from)))
        as c_int
}
pub unsafe extern "C" fn agg_explain_begin() {
    planner_entry(|| refuse::export_explain_begin())
}
pub unsafe extern "C" fn agg_refusals_begin() {
    planner_entry(|| refuse::export_refusals_begin())
}
pub unsafe extern "C" fn agg_explain_planned(ps: *mut c_void) {
    planner_entry(|| crate::plan::pb::refuse_why::explain_planned_rs(ps.cast_const().cast()))
}
pub unsafe extern "C" fn agg_explain_take() -> *mut c_void {
    planner_entry(|| refuse::export_explain_take()).cast()
}
pub unsafe extern "C" fn sift_agg_refuse(
    ar: *mut c_void,
    w: u32,
    dt: *mut c_void,
    sc: f64,
    nm: f64,
) {
    planner_entry(|| refuse::export_agg_refuse(ar.cast(), dt.cast(), w, sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_priced(
    ar: *mut c_void,
    c: *mut c_void,
    sc: f64,
    nm: f64,
) {
    planner_entry(|| refuse::export_arm_cand_priced(ar.cast(), c.cast(), sc, nm))
}
pub unsafe extern "C" fn sift_agg_arm_candidate_refused(
    ar: *mut c_void,
    c: *mut c_void,
    w: u32,
    dt: *mut c_void,
    os: bool,
) {
    planner_entry(|| refuse::export_arm_cand_refused(ar.cast(), c.cast(), dt.cast(), w, os))
}
pub unsafe extern "C" fn sift_agg_arm_priced_spill(
    ar: *mut c_void,
    rw: f64,
    sc: f64,
    nm: f64,
    sp: f64,
    dt: *mut c_void,
) {
    planner_entry(|| refuse::arm_priced_spill(ar.cast(), rw, sc, nm, sp, dt.cast()))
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
pub unsafe extern "C" fn sift_agg_arm_refused_rows(
    ar: *mut c_void,
    w: u32,
    dt: *mut c_void,
    rw: f64,
) {
    planner_entry(|| refuse::export_arm_refused_rows(ar.cast(), dt.cast(), w, rw))
}
pub unsafe extern "C" fn sift_agg_arm_refused_cat(
    ar: *mut c_void,
    w: u32,
    ct: u32,
    dt: *mut c_void,
) {
    planner_entry(|| refuse::export_arm_refused_cat(ar.cast(), dt.cast(), w, ct))
}
pub unsafe extern "C" fn sift_agg_arms_save() -> *mut c_void {
    planner_entry(|| Ok(refuse::arms_save_rs())).cast()
}
pub unsafe extern "C" fn sift_agg_arms_restore(
    sv: *mut c_void,
    ca: *mut c_void,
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
pub unsafe extern "C" fn sift_agg_cut_desc(b: *mut c_void, a: *mut c_void) {
    planner_entry(|| crate::plan::pb::misc::cut_desc_rs(b.cast(), a.cast_const().cast()))
}
pub unsafe extern "C" fn sift_hybrid_par_shape_ok(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut c_void,
    fa: bool,
) -> bool {
    (planner_entry(|| misc_plan::export_hybrid_par_shape_ok(r.cast(), l, t.cast(), fa))) != 0
}
pub unsafe extern "C" fn sift_hybrid_par_can_parallel(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    dj: bool,
    rk: bool,
    k: i64,
    ks: *mut c_void,
    qs: *mut c_void,
    ql: *mut c_void,
    cl: *mut c_void,
) -> bool {
    (planner_entry(|| {
        misc_plan::export_hybrid_par_can_par(misc_plan::ExportHybridParCanParArgs {
            r: r.cast(),
            l,
            ks: ks.cast(),
            qs: qs.cast(),
            ql: ql.cast(),
            cl: cl.cast(),
            dj,
            rk,
            k,
        })
    })) != 0
}
pub unsafe extern "C" fn sift_hybrid_par_add_partial(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut c_void,
    s: *mut c_void,
    c: f64,
    w: f64,
) {
    planner_entry(|| {
        crate::plan::pb::misc::hybrid_par_add_partial_rs(
            r.cast(),
            l,
            t.cast(),
            s.cast_const().cast(),
            c,
            w,
        )
    })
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
pub unsafe extern "C" fn sift_scope_memo_publish(s: *mut c_void, cx: *mut c_void) -> bool {
    (planner_entry(|| misc_plan::export_scope_memo_publish(s.cast(), cx.cast()))) != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: *mut c_void) -> u64 {
    planner_entry(|| misc_plan::export_scope_memo_oldest(ctx.cast()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: *mut c_void) -> bool {
    (planner_entry(|| misc_plan::export_scope_memo_evict(ctx.cast()))) != 0
}
pub unsafe extern "C" fn sift_scope_memo_register(reg: *mut c_void, k: *mut c_void) {
    planner_entry(|| {
        crate::plan::pb::misc::scope_memo_register_rs(reg.cast(), k.cast_const().cast())
    })
}
pub unsafe extern "C" fn sift_agg_make_date_pli(b: *mut c_void, s: *mut c_void) -> *mut c_void {
    planner_entry(|| misc_plan::make_date_pli_rs(b.cast(), s.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_union_day_shifts(
    e: *mut c_void,
    n: c_int,
    s: *mut c_void,
    b: *mut c_void,
) -> bool {
    (planner_entry(|| {
        misc_plan::union_day_shifts_rs(e.cast(), n, s.cast(), b.cast()).map(u64::from)
    })) != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_place_date_shift_key(
    p: *mut c_void,
    e: *mut c_void,
    g: *mut c_void,
    hv: *mut c_void,
    av: *mut c_void,
) -> bool {
    planner_entry(|| {
        misc_plan::place_date_shift_key_rs(p.cast(), e.cast(), g.cast(), hv.cast(), av.cast())
    })
}
pub unsafe extern "C" fn sift_agg_normal_cost(l: *mut sift_abi::HostRelOptInfo, k: f64) -> f64 {
    planner_entry(|| rules_cte::export_normal_cost(l, k))
}
pub unsafe extern "C" fn sift_agg_arm_plan_note(ar: *mut c_void, p: *mut c_void, sc: f64, jr: f64) {
    planner_entry(|| {
        crate::plan::pb::rules::arm_plan_note_rs(ar.cast(), p.cast_const().cast(), sc, jr)
    })
}
pub unsafe extern "C" fn sift_agg_tid_qual(p: *mut c_void, ri: *mut c_void) -> bool {
    (planner_entry(|| rules_cte::export_tid_qual(p.cast(), ri.cast()))) != 0
}
pub unsafe extern "C" fn sift_agg_float_factor_sum(a: *mut c_void) -> bool {
    (planner_entry(|| rules_cte::export_float_factor_sum(a.cast()))) != 0
}
pub unsafe extern "C" fn sift_agg_agg_kind(a: *mut c_void, k: *mut c_void) -> bool {
    (planner_entry(|| rules_cte::export_agg_kind(a.cast(), k.cast()))) != 0
}
pub unsafe extern "C" fn sift_agg_agg_kind_with_constant(a: *mut c_void, g: *mut c_void) -> bool {
    (planner_entry(|| rules_cte::export_agg_kind_const(a.cast(), g.cast()))) != 0
}
pub unsafe extern "C" fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    (planner_entry(|| rules_cte::export_agg_kind_takes(k, t))) != 0
}
pub unsafe extern "C" fn sift_agg_kind_takes_col(a: *mut c_void, c: bool) -> bool {
    (planner_entry(|| rules_cte::export_agg_kind_takes_col(a.cast(), c))) != 0
}
pub unsafe extern "C" fn sift_agg_const_keys_as_written(p: *mut c_void) -> bool {
    planner_entry(|| rules_cte::const_keys_as_written_rs(p.cast_const().cast()))
}
pub unsafe extern "C" fn sift_agg_const_key_groupings(p: *mut c_void, o: *mut c_void) -> bool {
    planner_entry(|| rules_cte::const_key_groupings_rs(p.cast(), o.cast()))
}
pub unsafe extern "C" fn sift_agg_const_keys_output(
    r: *mut c_void,
    t: *mut c_void,
    s: *mut c_void,
    q: *mut c_void,
) -> *mut c_void {
    planner_entry(|| {
        crate::plan::pb::rules_cte::const_keys_output_rs(r.cast(), t.cast(), s.cast(), q.cast())
    })
    .cast()
}
pub unsafe extern "C" fn sift_shared_flatten_join_vars(
    n: *mut c_void,
    rt: *mut c_void,
) -> *mut c_void {
    planner_entry(|| rules_cte::export_shared_flatten_vars(n.cast(), rt.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_const_array_len(e: *mut c_void) -> u32 {
    (planner_entry(|| card_prune::export_const_array_len(e.cast()))) as u32
}
pub unsafe extern "C" fn sift_agg_card_query(
    cl: *mut c_void,
    ri: u32,
    ix: *mut sift_abi::HostIndexOptInfo,
    o: *mut c_void,
) {
    planner_entry(|| card_prune::export_card_query(cl.cast(), ix, o.cast(), ri))
}
pub unsafe extern "C" fn sift_agg_card_rel(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    v: *mut c_void,
) -> bool {
    planner_entry(|| card_prune::card_rel_rs(r.cast(), l, ix, v.cast()))
}
pub unsafe extern "C" fn sift_agg_card_groups(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    v: *mut c_void,
    g: *mut c_void,
    rw: f64,
) -> f64 {
    planner_entry(|| card_groups::card_groups_rs(r.cast(), l, ix, v.cast(), g.cast(), rw))
}
pub unsafe fn sift_agg_rel_paths(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
    ri: u32,
    t: *mut sift_abi::handles::RangeTblEntry,
) {
    let r: *mut sift_abi::PgNode = r.cast();
    let t: *mut sift_abi::PgNode = t.cast();
    planner_entry(|| card_prune::rel_paths_rs(r.cast(), l, ri, t.cast()))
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
pub unsafe fn sift_agg_lookup_keys_guess(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    a: i16,
    lk: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    planner_entry(|| cost_share::export_lookup_keys_guess(r.cast(), l, lk, a))
}
