//! Direct Rust C-ABI exports replacing the `PB_V`/`PB_R`/`PB_D2`/`PB_EX`
//! macro trampolines from retired `src/host_pg/plan_bridge_pg.c`.

#[cfg(feature = "host-pg")]
pub(crate) mod part2;
#[cfg(feature = "host-pg")]
pub(crate) mod part3;

use core::ffi::{c_int, c_void};
use core::ptr;

use super::{SiftPbLeafArgs, sift_rs_pb_call};
use crate::r3_f2_pc_ffi::pg_rs_call;

#[inline]
unsafe fn pb_call(op: u32, a: &mut SiftPbLeafArgs) {
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and only raises after Rust locals drop.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_pb_call(op, a as *mut SiftPbLeafArgs, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_card_estimate(s: *mut c_void, q: *mut c_void, o: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = q;
    _args.p[2] = o;
    unsafe { pb_call(100, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_freg_create(cx: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = cx;
    unsafe { pb_call(101, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_query_ok(r: *mut c_void, o: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = o;
    unsafe { pb_call(102, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_fact_ok(r: *mut c_void, l: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    unsafe { pb_call(103, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_base_relids(r: *mut c_void, l: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    _args.p[1] = l;
    unsafe { pb_call(104, &mut _args) };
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
    unsafe { pb_call(105, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_exprs_of(r: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = r;
    unsafe { pb_call(106, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_parse(t: *mut c_void, e: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = t;
    _args.p[1] = e;
    unsafe { pb_call(107, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_specs(ix: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    unsafe { pb_call(108, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_legs(ix: *mut c_void, sc: c_int, l: *mut c_void) -> c_int {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ix;
    _args.p[1] = l;
    _args.i[0] = i64::from(sc);
    unsafe { pb_call(109, &mut _args) };
    _args.i[0] as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_begin() {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { pb_call(200, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_refusals_begin() {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { pb_call(201, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_planned(ps: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ps;
    unsafe { pb_call(202, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_explain_take() -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { pb_call(203, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(204, &mut _args) };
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
    unsafe { pb_call(205, &mut _args) };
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
    unsafe { pb_call(206, &mut _args) };
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(207, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_priced(ar: *mut c_void, sc: f64, nm: f64) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.d[0] = sc;
    _args.d[1] = nm;
    unsafe { pb_call(208, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_used(lv: c_int, ar: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.i[0] = i64::from(lv);
    unsafe { pb_call(209, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_refused_by(ar: *mut c_void, w: u32, dt: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = dt;
    _args.u[0] = u64::from(w);
    unsafe { pb_call(210, &mut _args) };
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(211, &mut _args) };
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
    unsafe { pb_call(213, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arms_save() -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { pb_call(214, &mut _args) };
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
    unsafe { pb_call(215, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_refuse_init() {
    let mut _args = SiftPbLeafArgs::default();
    unsafe { pb_call(218, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_note_preagg_used(oid: u32) {
    let mut _args = SiftPbLeafArgs::default();
    _args.u[0] = u64::from(oid);
    unsafe { pb_call(219, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_slice_cuts(e: *mut c_void, h: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    _args.p[1] = h;
    unsafe { pb_call(300, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cut_find(c: *mut c_void, a: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = c;
    _args.p[1] = a;
    unsafe { pb_call(301, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cut_desc(b: *mut c_void, a: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = b;
    _args.p[1] = a;
    unsafe { pb_call(302, &mut _args) };
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(303, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(304, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(305, &mut _args) };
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
    unsafe { pb_call(306, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_publish(s: *mut c_void, cx: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = s;
    _args.p[1] = cx;
    unsafe { pb_call(307, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_oldest(ctx: *mut c_void) -> u64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ctx;
    unsafe { pb_call(308, &mut _args) };
    _args.u[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_evict_oldest(ctx: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ctx;
    unsafe { pb_call(309, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_memo_register(reg: *mut c_void, k: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = reg;
    _args.p[1] = k;
    unsafe { pb_call(310, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_make_date_pli(b: *mut c_void, s: *mut c_void) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = b;
    _args.p[1] = s;
    unsafe { pb_call(311, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(312, &mut _args) };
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
    unsafe { pb_call(313, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_window_subquery_props(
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
    unsafe { pb_call(314, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_note_normal(l: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    unsafe { pb_call(400, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_normal_cost(l: *mut c_void, k: f64) -> f64 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = l;
    _args.d[0] = k;
    unsafe { pb_call(401, &mut _args) };
    _args.d[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_arm_plan_note(ar: *mut c_void, p: *mut c_void, sc: f64, jr: f64) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = ar;
    _args.p[1] = p;
    _args.d[0] = sc;
    _args.d[1] = jr;
    unsafe { pb_call(402, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_tid_qual(p: *mut c_void, ri: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = ri;
    unsafe { pb_call(403, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_float_factor_sum(a: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    unsafe { pb_call(404, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_agg_kind(a: *mut c_void, k: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    _args.p[1] = k;
    unsafe { pb_call(405, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_agg_kind_with_constant(a: *mut c_void, g: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    _args.p[1] = g;
    unsafe { pb_call(406, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_kind_takes(k: u32, t: u32) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.u[0] = u64::from(k);
    _args.u[1] = u64::from(t);
    unsafe { pb_call(407, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_kind_takes_col(a: *mut c_void, c: bool) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = a;
    _args.u[0] = u64::from(c);
    unsafe { pb_call(408, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_const_keys_as_written(p: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    unsafe { pb_call(409, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_const_grouping_ok(p: *mut c_void, g: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = g;
    unsafe { pb_call(410, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_const_key_groupings(p: *mut c_void, o: *mut c_void) -> bool {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = p;
    _args.p[1] = o;
    unsafe { pb_call(411, &mut _args) };
    _args.u[0] != 0
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(412, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pt_list_dispatch(a: u64, b: u64, c: u64, d: c_int, o: *mut c_void) {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = o;
    _args.u[0] = a;
    _args.u[1] = b;
    _args.u[2] = c;
    _args.i[0] = i64::from(d);
    unsafe { pb_call(413, &mut _args) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_flatten_join_vars(
    n: *mut c_void,
    rt: *mut c_void,
) -> *mut c_void {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = n;
    _args.p[1] = rt;
    unsafe { pb_call(414, &mut _args) };
    _args.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_const_array_len(e: *mut c_void) -> u32 {
    let mut _args = SiftPbLeafArgs::default();
    _args.p[0] = e;
    unsafe { pb_call(500, &mut _args) };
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
    unsafe { pb_call(501, &mut _args) };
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
    unsafe { pb_call(502, &mut _args) };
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
    unsafe { pb_call(503, &mut _args) };
    _args.d[0]
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(504, &mut _args) };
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
    unsafe { pb_call(600, &mut _args) };
    _args.d[0]
}

#[unsafe(no_mangle)]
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
    unsafe { pb_call(601, &mut _args) };
    _args.d[0]
}
