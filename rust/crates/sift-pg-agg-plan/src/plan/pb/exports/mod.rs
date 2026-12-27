//! Direct Rust C-ABI exports replacing the `PB_V`/`PB_R`/`PB_D2`/`PB_EX`
//! macro trampolines from retired `src/host_pg/plan_bridge_pg.c`.

#[cfg(feature = "host-pg")]
pub mod part2;
#[cfg(feature = "host-pg")]
pub mod part3;

use core::ffi::{c_int, c_void};
use core::ptr;

use super::SiftPbLeafArgs;
use sift_pg_base::pg::frame::pg_rs_call_out;

unsafe fn planner_entry<T: Default>(f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
    // SAFETY: only the outer PostgreSQL entrypoint raises after Rust cleanup.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), T::default(), |out, err| {
            crate::ffi_guard!(err, {
                *out = f()?;
                Ok(())
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_card_estimate(s: *mut c_void, q: *mut c_void, o: *mut c_void) {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::core_bridge::card_estimate_rs(s.cast(), q.cast(), o.cast())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_freg_create(cx: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::freg_create_rs(cx)) }
}

pub unsafe extern "C" fn sift_agg_plan_query_ok(r: *mut c_void, o: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::plan_query_ok_rs(r.cast(), o.cast())) }
}

pub unsafe extern "C" fn sift_agg_plan_fact_ok(r: *mut c_void, l: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::plan_fact_ok_rs(r.cast(), l)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_base_relids(r: *mut c_void, l: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::plan_base_relids_rs(r.cast(), l)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_shape(
    r: *mut c_void,
    i: *mut c_void,
    o: *mut c_void,
) -> bool {
    unsafe {
        planner_entry(|| crate::plan::pb::core_bridge::plan_shape_rs(r.cast(), i.cast(), o.cast()))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_exprs_of(r: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::group_exprs_of_rs(r.cast())) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_parse(t: *mut c_void, e: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::scope_parse_rs(t.cast(), e.cast())) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_specs(ix: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::scope_specs_rs(ix.cast())) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_legs(ix: *mut c_void, sc: c_int, l: *mut c_void) -> c_int {
    (unsafe {
        planner_entry(|| {
            crate::plan::pb::core_bridge::scope_legs_rs(ix.cast(), sc, l).map(i64::from)
        })
    }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_begin() {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_explain_begin()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_refusals_begin() {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_refusals_begin()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_planned(ps: *mut c_void) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_explain_planned(ps)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_take() -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_explain_take()) }
}

pub unsafe extern "C" fn sift_agg_refuse(
    ar: *mut c_void,
    w: u32,
    dt: *mut c_void,
    sc: f64,
    nm: f64,
) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_agg_refuse(ar, dt, w, sc, nm)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_candidate_priced(
    ar: *mut c_void,
    c: *mut c_void,
    sc: f64,
    nm: f64,
) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arm_cand_priced(ar, c, sc, nm)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_candidate_refused(
    ar: *mut c_void,
    c: *mut c_void,
    w: u32,
    dt: *mut c_void,
    os: bool,
) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arm_cand_refused(ar, c, dt, w, os)) }
}

pub unsafe extern "C" fn sift_agg_arm_priced_spill(
    ar: *mut c_void,
    rw: f64,
    sc: f64,
    nm: f64,
    sp: f64,
    dt: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = dt;
    _args.d[0] = rw;
    _args.d[1] = sc;
    _args.d[2] = nm;
    _args.d[3] = sp;
    unsafe { planner_entry(|| crate::plan::pb::refuse::arm_priced_spill(&mut _args, true)) };
}

pub unsafe extern "C" fn sift_agg_arm_priced(ar: *mut c_void, sc: f64, nm: f64) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.d[0] = sc;
    _args.d[1] = nm;
    unsafe { planner_entry(|| crate::plan::pb::refuse::arm_priced_spill(&mut _args, false)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_used(lv: c_int, ar: *mut c_void) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arm_used(ar, lv)) }
}

pub unsafe extern "C" fn sift_agg_arm_refused_by(ar: *mut c_void, w: u32, dt: *mut c_void) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arm_refused_by(ar, dt, w)) }
}

pub unsafe extern "C" fn sift_agg_arm_refused_rows(
    ar: *mut c_void,
    w: u32,
    dt: *mut c_void,
    rw: f64,
) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arm_refused_rows(ar, dt, w, rw)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_refused_cat(
    ar: *mut c_void,
    w: u32,
    ct: u32,
    dt: *mut c_void,
) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arm_refused_cat(ar, dt, w, ct)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arms_save() -> *mut c_void {
    unsafe { planner_entry(|| Ok(crate::plan::pb::refuse::arms_save_rs())) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arms_restore(
    sv: *mut c_void,
    ca: *mut c_void,
    pm: u32,
    sc: f64,
    nm: f64,
) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_arms_restore(sv, ca, pm, sc, nm)) }
}

pub unsafe fn sift_agg_refuse_init() {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_refuse_init()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_note_preagg_used(oid: u32) {
    unsafe { planner_entry(|| crate::plan::pb::refuse::export_note_preagg_used(oid)) }
}

pub unsafe extern "C" fn sift_agg_slice_cuts(e: *mut c_void, h: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_slice_cuts(e, h)) }
}

pub unsafe extern "C" fn sift_agg_cut_find(c: *mut c_void, a: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_cut_find(c, a)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cut_desc(b: *mut c_void, a: *mut c_void) {
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_cut_desc(b, a)) }
}

pub unsafe extern "C" fn sift_hybrid_par_shape_ok(
    r: *mut c_void,
    l: *mut c_void,
    t: *mut c_void,
    fa: bool,
) -> bool {
    (unsafe {
        planner_entry(|| crate::plan::pb::misc_plan::export_hybrid_par_shape_ok(r, l, t, fa))
    }) != 0
}

pub unsafe extern "C" fn sift_hybrid_par_can_parallel(
    r: *mut c_void,
    l: *mut c_void,
    dj: bool,
    rk: bool,
    k: i64,
    ks: *mut c_void,
    qs: *mut c_void,
    ql: *mut c_void,
    cl: *mut c_void,
) -> bool {
    (unsafe {
        planner_entry(|| {
            crate::plan::pb::misc_plan::export_hybrid_par_can_par(r, l, ks, qs, ql, cl, dj, rk, k)
        })
    }) != 0
}

pub unsafe extern "C" fn sift_hybrid_par_add_partial(
    r: *mut c_void,
    l: *mut c_void,
    t: *mut c_void,
    s: *mut c_void,
    c: f64,
    w: f64,
) {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::misc_plan::export_hybrid_par_add_partial(r, l, t, s, c, w)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_text_qual_of(
    cl: *mut c_void,
    ri: u32,
    q: *mut c_void,
    co: *mut c_void,
) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_text_qual_of(cl, q, co, ri)) })
        != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_publish(s: *mut c_void, cx: *mut c_void) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_scope_memo_publish(s, cx)) }) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: *mut c_void) -> u64 {
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_scope_memo_oldest(ctx)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: *mut c_void) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_scope_memo_evict(ctx)) }) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_register(reg: *mut c_void, k: *mut c_void) {
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::export_scope_memo_register(reg, k)) }
}

pub unsafe extern "C" fn sift_agg_make_date_pli(b: *mut c_void, s: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::make_date_pli_rs(b, s)) }
}

pub unsafe extern "C" fn sift_agg_union_day_shifts(
    e: *mut c_void,
    n: c_int,
    s: *mut c_void,
    b: *mut c_void,
) -> bool {
    (unsafe {
        planner_entry(|| {
            crate::plan::pb::misc_plan::union_day_shifts_rs(e.cast(), n, s.cast(), b.cast())
                .map(u64::from)
        })
    }) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_place_date_shift_key(
    p: *mut c_void,
    e: *mut c_void,
    g: *mut c_void,
    hv: *mut c_void,
    av: *mut c_void,
) -> bool {
    unsafe {
        planner_entry(|| crate::plan::pb::misc_plan::place_date_shift_key_rs(p, e, g, hv, av))
    }
}

pub unsafe fn sift_cte_window_subquery_props(
    q: *mut c_void,
    f: *mut c_void,
    st: *mut c_void,
    wh: bool,
    rf: *mut c_void,
    nr: c_int,
    fc: *mut c_void,
    pj: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = q;
    _args.p[1] = f;
    _args.p[2] = st;
    _args.p[3] = rf;
    _args.p[4] = fc;
    _args.p[5] = pj;
    _args.u[0] = u64::from(wh);
    _args.i[0] = i64::from(nr);
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::cte_window_subq_props(&mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_note_normal(l: *mut c_void) {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_note_normal(l)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_normal_cost(l: *mut c_void, k: f64) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_normal_cost(l, k)) }
}

pub unsafe extern "C" fn sift_agg_arm_plan_note(ar: *mut c_void, p: *mut c_void, sc: f64, jr: f64) {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_arm_plan_note(ar, p, sc, jr)) }
}

pub unsafe extern "C" fn sift_agg_tid_qual(p: *mut c_void, ri: *mut c_void) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_tid_qual(p, ri)) }) != 0
}

pub unsafe extern "C" fn sift_agg_float_factor_sum(a: *mut c_void) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_float_factor_sum(a)) }) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_agg_kind(a: *mut c_void, k: *mut c_void) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_agg_kind(a, k)) }) != 0
}

pub unsafe extern "C" fn sift_agg_agg_kind_with_constant(a: *mut c_void, g: *mut c_void) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_agg_kind_const(a, g)) }) != 0
}

pub unsafe extern "C" fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_agg_kind_takes(k, t)) }) != 0
}

pub unsafe extern "C" fn sift_agg_kind_takes_col(a: *mut c_void, c: bool) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_agg_kind_takes_col(a, c)) }) != 0
}

pub unsafe extern "C" fn sift_agg_const_keys_as_written(p: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::const_keys_as_written_rs(p)) }
}

pub unsafe extern "C" fn sift_agg_const_grouping_ok(p: *mut c_void, g: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::const_grouping_ok_rs(p, g)) }
}

pub unsafe extern "C" fn sift_agg_const_key_groupings(p: *mut c_void, o: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::const_key_groupings_rs(p, o.cast())) }
}

pub unsafe extern "C" fn sift_agg_const_keys_output(
    r: *mut c_void,
    t: *mut c_void,
    s: *mut c_void,
    q: *mut c_void,
) -> *mut c_void {
    unsafe {
        planner_entry(|| crate::plan::pb::rules_cte::const_keys_output_rs(r.cast(), t, s, q.cast()))
    }
}

pub unsafe fn sift_pt_list_dispatch(a: u64, b: u64, c: u64, d: c_int, o: *mut c_void) {
    unsafe {
        planner_entry(|| crate::plan::pb::rules_cte::pt_list_dispatch_rs(a, b, c, d, o.cast()))
    }
}

pub unsafe extern "C" fn sift_shared_flatten_join_vars(
    n: *mut c_void,
    rt: *mut c_void,
) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::export_shared_flatten_vars(n, rt)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_const_array_len(e: *mut c_void) -> u32 {
    (unsafe { planner_entry(|| crate::plan::pb::card_prune::export_const_array_len(e)) }) as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_query(
    cl: *mut c_void,
    ri: u32,
    ix: *mut c_void,
    o: *mut c_void,
) {
    unsafe { planner_entry(|| crate::plan::pb::card_prune::export_card_query(cl, ix, o, ri)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_rel(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    v: *mut c_void,
) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::card_prune::card_rel_rs(r.cast(), l, ix, v.cast())) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_groups(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    v: *mut c_void,
    g: *mut c_void,
    rw: f64,
) -> f64 {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::card_groups::card_groups_rs(r.cast(), l, ix, v.cast(), g, rw)
        })
    }
}

pub unsafe extern "C" fn sift_agg_rel_paths(
    r: *mut c_void,
    l: *mut c_void,
    ri: u32,
    t: *mut c_void,
) {
    unsafe { planner_entry(|| crate::plan::pb::card_prune::rel_paths_rs(r.cast(), l, ri, t)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_spill_cost(
    s: *mut c_void,
    g: f64,
    r: f64,
    nb: *mut f64,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_share::export_group_spill_cost(s, nb, g, r)) }
}

pub unsafe extern "C" fn sift_agg_lookup_keys_guess(
    r: *mut c_void,
    l: *mut c_void,
    a: i16,
    lk: *mut c_void,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_share::export_lookup_keys_guess(r, l, lk, a)) }
}
