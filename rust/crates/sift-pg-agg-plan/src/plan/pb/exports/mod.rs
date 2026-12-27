//! Direct Rust C-ABI exports replacing the `PB_V`/`PB_R`/`PB_D2`/`PB_EX`
//! macro trampolines from retired `src/host_pg/plan_bridge_pg.c`.

#[cfg(feature = "host-pg")]
pub mod part2;
#[cfg(feature = "host-pg")]
pub mod part3;

use core::ffi::{c_int, c_void};
use core::ptr;

use super::SiftPbLeafArgs;
use sift_pg_base::pg::frame::pg_rs_call;

unsafe fn planner_entry(f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    // SAFETY: only the outer PostgreSQL entrypoint raises after Rust cleanup.
    unsafe { pg_rs_call(ptr::null_mut(), |err| crate::ffi_guard!(err, { f() })) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_card_estimate(s: *mut c_void, q: *mut c_void, o: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = q;
    _args.p[2] = o;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(100, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_freg_create(cx: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = cx;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(101, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_plan_query_ok(r: *mut c_void, o: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = o;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(102, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_plan_fact_ok(r: *mut c_void, l: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(103, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_base_relids(r: *mut c_void, l: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(104, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_shape(
    r: *mut c_void,
    i: *mut c_void,
    o: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = i;
    _args.p[2] = o;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(105, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_exprs_of(r: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(106, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_parse(t: *mut c_void, e: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = t;
    _args.p[1] = e;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(107, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_specs(ix: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(108, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_legs(ix: *mut c_void, sc: c_int, l: *mut c_void) -> c_int {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.p[1] = l;
    _args.i[0] = i64::from(sc);
    unsafe { planner_entry(|| crate::plan::pb::core_bridge::dispatch(109, &mut _args)) };
    _args.i[0] as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_begin() {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(200, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_refusals_begin() {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(201, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_planned(ps: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ps;
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(202, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_take() -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(203, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_refuse(
    ar: *mut c_void,
    w: u32,
    dt: *mut c_void,
    sc: f64,
    nm: f64,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = dt;
    _args.u[0] = u64::from(w);
    _args.d[0] = sc;
    _args.d[1] = nm;
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(204, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_candidate_priced(
    ar: *mut c_void,
    c: *mut c_void,
    sc: f64,
    nm: f64,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = c;
    _args.d[0] = sc;
    _args.d[1] = nm;
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(205, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_candidate_refused(
    ar: *mut c_void,
    c: *mut c_void,
    w: u32,
    dt: *mut c_void,
    os: bool,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = c;
    _args.p[2] = dt;
    _args.u[0] = u64::from(w);
    _args.u[1] = u64::from(os);
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(206, &mut _args)) };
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
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(207, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_arm_priced(ar: *mut c_void, sc: f64, nm: f64) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.d[0] = sc;
    _args.d[1] = nm;
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(208, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_used(lv: c_int, ar: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.i[0] = i64::from(lv);
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(209, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_arm_refused_by(ar: *mut c_void, w: u32, dt: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = dt;
    _args.u[0] = u64::from(w);
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(210, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_arm_refused_rows(
    ar: *mut c_void,
    w: u32,
    dt: *mut c_void,
    rw: f64,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = dt;
    _args.u[0] = u64::from(w);
    _args.d[0] = rw;
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(211, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_refused_cat(
    ar: *mut c_void,
    w: u32,
    ct: u32,
    dt: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = dt;
    _args.u[0] = u64::from(w);
    _args.u[1] = u64::from(ct);
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(213, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arms_save() -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(214, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arms_restore(
    sv: *mut c_void,
    ca: *mut c_void,
    pm: u32,
    sc: f64,
    nm: f64,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = sv;
    _args.p[1] = ca;
    _args.u[0] = u64::from(pm);
    _args.d[0] = sc;
    _args.d[1] = nm;
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(215, &mut _args)) };
}

pub unsafe fn sift_agg_refuse_init() {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(218, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_note_preagg_used(oid: u32) {
    let mut _args = SiftPbLeafArgs::default();
    _args.u[0] = u64::from(oid);
    unsafe { planner_entry(|| crate::plan::pb::refuse::dispatch(219, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_slice_cuts(e: *mut c_void, h: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    _args.p[1] = h;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(300, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_cut_find(c: *mut c_void, a: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = c;
    _args.p[1] = a;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(301, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cut_desc(b: *mut c_void, a: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = b;
    _args.p[1] = a;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(302, &mut _args)) };
}

pub unsafe extern "C" fn sift_hybrid_par_shape_ok(
    r: *mut c_void,
    l: *mut c_void,
    t: *mut c_void,
    fa: bool,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = t;
    _args.u[0] = u64::from(fa);
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(303, &mut _args)) };
    _args.u[0] != 0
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
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ks;
    _args.p[3] = qs;
    _args.p[4] = ql;
    _args.p[5] = cl;
    _args.u[0] = u64::from(dj) | (u64::from(rk) << 1);
    _args.i[0] = k;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(304, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_hybrid_par_add_partial(
    r: *mut c_void,
    l: *mut c_void,
    t: *mut c_void,
    s: *mut c_void,
    c: f64,
    w: f64,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = t;
    _args.p[3] = s;
    _args.d[0] = c;
    _args.d[1] = w;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(305, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_text_qual_of(
    cl: *mut c_void,
    ri: u32,
    q: *mut c_void,
    co: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = cl;
    _args.p[1] = q;
    _args.p[2] = co;
    _args.u[0] = u64::from(ri);
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(306, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_publish(s: *mut c_void, cx: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = cx;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(307, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: *mut c_void) -> u64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ctx;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(308, &mut _args)) };
    _args.u[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ctx;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(309, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_register(reg: *mut c_void, k: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = reg;
    _args.p[1] = k;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(310, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_make_date_pli(b: *mut c_void, s: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = b;
    _args.p[1] = s;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(311, &mut _args)) };
    _args.p[0]
}

pub unsafe extern "C" fn sift_agg_union_day_shifts(
    e: *mut c_void,
    n: c_int,
    s: *mut c_void,
    b: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    _args.p[1] = s;
    _args.p[2] = b;
    _args.i[0] = i64::from(n);
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(312, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_place_date_shift_key(
    p: *mut c_void,
    e: *mut c_void,
    g: *mut c_void,
    hv: *mut c_void,
    av: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = e;
    _args.p[2] = g;
    _args.p[3] = hv;
    _args.p[4] = av;
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(313, &mut _args)) };
    _args.u[0] != 0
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
    unsafe { planner_entry(|| crate::plan::pb::misc_plan::dispatch(314, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_note_normal(l: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(400, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_normal_cost(l: *mut c_void, k: f64) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    _args.d[0] = k;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(401, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_arm_plan_note(ar: *mut c_void, p: *mut c_void, sc: f64, jr: f64) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = p;
    _args.d[0] = sc;
    _args.d[1] = jr;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(402, &mut _args)) };
}

pub unsafe extern "C" fn sift_agg_tid_qual(p: *mut c_void, ri: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = ri;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(403, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_float_factor_sum(a: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(404, &mut _args)) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_agg_kind(a: *mut c_void, k: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    _args.p[1] = k;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(405, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_agg_kind_with_constant(a: *mut c_void, g: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    _args.p[1] = g;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(406, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.u[0] = u64::from(k);
    _args.u[1] = u64::from(t);
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(407, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_kind_takes_col(a: *mut c_void, c: bool) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    _args.u[0] = u64::from(c);
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(408, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_const_keys_as_written(p: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(409, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_const_grouping_ok(p: *mut c_void, g: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = g;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(410, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_const_key_groupings(p: *mut c_void, o: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = o;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(411, &mut _args)) };
    _args.u[0] != 0
}

pub unsafe extern "C" fn sift_agg_const_keys_output(
    r: *mut c_void,
    t: *mut c_void,
    s: *mut c_void,
    q: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = t;
    _args.p[2] = s;
    _args.p[3] = q;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(412, &mut _args)) };
    _args.p[0]
}

pub unsafe fn sift_pt_list_dispatch(a: u64, b: u64, c: u64, d: c_int, o: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = o;
    _args.u[0] = a;
    _args.u[1] = b;
    _args.u[2] = c;
    _args.i[0] = i64::from(d);
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(413, &mut _args)) };
}

pub unsafe extern "C" fn sift_shared_flatten_join_vars(
    n: *mut c_void,
    rt: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = n;
    _args.p[1] = rt;
    unsafe { planner_entry(|| crate::plan::pb::rules_cte::dispatch(414, &mut _args)) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_const_array_len(e: *mut c_void) -> u32 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    unsafe { planner_entry(|| crate::plan::pb::card_prune::dispatch(500, &mut _args)) };
    _args.u[0] as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_query(
    cl: *mut c_void,
    ri: u32,
    ix: *mut c_void,
    o: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = cl;
    _args.p[1] = ix;
    _args.p[2] = o;
    _args.u[0] = u64::from(ri);
    unsafe { planner_entry(|| crate::plan::pb::card_prune::dispatch(501, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_rel(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    v: *mut c_void,
) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ix;
    _args.p[3] = v;
    unsafe { planner_entry(|| crate::plan::pb::card_prune::dispatch(502, &mut _args)) };
    _args.u[0] != 0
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
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = ix;
    _args.p[3] = v;
    _args.p[4] = g;
    _args.d[0] = rw;
    unsafe { planner_entry(|| crate::plan::pb::card_prune::dispatch(503, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_rel_paths(
    r: *mut c_void,
    l: *mut c_void,
    ri: u32,
    t: *mut c_void,
) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = t;
    _args.u[0] = u64::from(ri);
    unsafe { planner_entry(|| crate::plan::pb::card_prune::dispatch(504, &mut _args)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_spill_cost(
    s: *mut c_void,
    g: f64,
    r: f64,
    nb: *mut f64,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = nb.cast();
    _args.d[0] = g;
    _args.d[1] = r;
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(600, &mut _args)) };
    _args.d[0]
}

pub unsafe extern "C" fn sift_agg_lookup_keys_guess(
    r: *mut c_void,
    l: *mut c_void,
    a: i16,
    lk: *mut c_void,
) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    _args.p[2] = lk;
    _args.i[0] = i64::from(a);
    unsafe { planner_entry(|| crate::plan::pb::cost_share::dispatch(601, &mut _args)) };
    _args.d[0]
}
