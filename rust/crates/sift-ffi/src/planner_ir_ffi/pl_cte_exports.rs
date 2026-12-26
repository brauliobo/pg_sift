//! Direct Rust C-ABI exports replacing the `PL_CALL` trampolines from
//! `src/host_pg/agg_plan_pg_c.c` (zero C LOC).

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::planner_ir_ffi::pl_cte_dispatch::sift_rs_pl_cte_call;
use crate::r3_f2_pc_ffi::pg_rs_call;

#[inline]
fn p2u(p: *mut c_void) -> u64 {
    p as usize as u64
}

#[inline]
unsafe fn pl_call(op: u16, args: &[u64]) -> u64 {
    let mut out = [0u64; 8];
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and only raises after Rust locals drop.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_pl_cte_call(op, args.as_ptr(), args.len() as u32, out.as_mut_ptr(), eb)
        });
    }
    out[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_adaptive_branch(r: *mut c_void) -> u32 {
    unsafe { pl_call(1, &[p2u(r)]) as u32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derived_col(
    p: *mut c_void,
    e: *mut c_void,
    k: bool,
    c: *mut c_void,
) -> bool {
    unsafe { pl_call(10, &[p2u(p), p2u(e), u64::from(k), p2u(c)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_doc_nulls_as_presence(
    p: *mut c_void,
    e: *mut c_void,
) -> *mut c_void {
    unsafe { pl_call(11, &[p2u(p), p2u(e)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gen_raises(a: *mut c_void) -> bool {
    unsafe { pl_call(12, &[p2u(a)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pg_derived_col(
    p: *mut c_void,
    e: *mut c_void,
    k: bool,
    c: *mut c_void,
) -> bool {
    unsafe { pl_call(13, &[p2u(p), p2u(e), u64::from(k), p2u(c)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_piped_keeps_fact(p: *mut c_void) -> bool {
    unsafe { pl_call(14, &[p2u(p)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_column(
    p: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(15, &[p2u(p), p2u(e), u64::from(n), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_doc_column(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(16, &[p2u(p), p2u(e), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_expr_column(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(17, &[p2u(p), p2u(e), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_index(p: *mut c_void, r: *mut c_void) {
    let _ = unsafe { pl_call(18, &[p2u(p), p2u(r)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_json_test(
    p: *mut c_void,
    t: *mut c_void,
    v: bool,
) -> *mut c_void {
    unsafe { pl_call(19, &[p2u(p), p2u(t), u64::from(v), 1]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_json_vars(
    p: *mut c_void,
    e: *mut c_void,
    v: bool,
) -> *mut c_void {
    unsafe { pl_call(19, &[p2u(p), p2u(e), u64::from(v), 0]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_opfamily(p: *mut c_void, att: c_int) -> u32 {
    unsafe { pl_call(20, &[p2u(p), att as i64 as u64]) as u32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_read_column(
    p: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(21, &[p2u(p), p2u(e), u64::from(n), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_rows_notnull(p: *mut c_void) -> *mut c_void {
    unsafe { pl_call(22, &[p2u(p)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_table(p: *mut c_void, r: u32) -> bool {
    unsafe { pl_call(23, &[p2u(p), u64::from(r)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_unnest_keys(p: *mut c_void) -> bool {
    unsafe { pl_call(24, &[p2u(p)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_read_numeric_path(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(25, &[p2u(p), p2u(e), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_read_of(
    p: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(26, &[p2u(p), p2u(e), u64::from(n), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_resolve_column(
    c: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(27, &[p2u(c), p2u(e), u64::from(n), p2u(o)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_single_refused(p: *mut c_void) {
    let _ = unsafe { pl_call(28, &[p2u(p)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_drop_unused_laterals(q: *mut c_void) {
    let _ = unsafe { pl_call(30, &[p2u(q)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_inline_laterals(q: *mut c_void) -> bool {
    unsafe { pl_call(31, &[p2u(q)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_inline_mappings(q: *mut c_void) -> bool {
    unsafe { pl_call(32, &[p2u(q)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lateral_raising_ok(
    q: *mut c_void,
    rti: u32,
    r: *mut c_void,
) -> bool {
    unsafe { pl_call(33, &[p2u(q), u64::from(rti), p2u(r)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_place_dimension_unnests(q: *mut c_void) -> bool {
    unsafe { pl_call(34, &[p2u(q)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plain_grouping_sets(q: *mut c_void) {
    let _ = unsafe { pl_call(35, &[p2u(q)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_prune_grouping_sets(q: *mut c_void) -> bool {
    unsafe { pl_call(36, &[p2u(q)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_isolates_key(
    q: *mut c_void,
    r: u32,
    k: *mut c_void,
) -> bool {
    unsafe { pl_call(37, &[p2u(q), u64::from(r), p2u(k)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_collect_deferred_fences(
    r: *mut c_void,
    d: *mut c_void,
) -> *mut c_void {
    unsafe { pl_call(40, &[p2u(r), p2u(d)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_cols_read(
    q: *mut c_void,
    rti: u32,
    all: bool,
    u: *mut c_void,
    ao: *mut c_void,
) -> *mut c_void {
    unsafe {
        pl_call(
            41,
            &[p2u(q), u64::from(rti), u64::from(all), p2u(u), p2u(ao)],
        ) as usize as *mut c_void
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_dimension_candidate(c: *mut c_void, t: *mut c_void) -> u32 {
    unsafe { pl_call(42, &[p2u(c), p2u(t)]) as u32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_enter_proof_cx(w: *mut c_void) -> *mut c_void {
    unsafe { pl_call(44, &[p2u(w)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_fact_has_competing_index(s: *mut c_void, p: *mut c_void) -> bool {
    unsafe { pl_call(45, &[p2u(s), p2u(p)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_float_agg_ok(a: *mut c_void, q: *mut c_void, qa: bool) -> bool {
    unsafe { pl_call(46, &[p2u(a), p2u(q), u64::from(qa)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_fold_consts(n: *mut c_void, out: *mut c_void) -> bool {
    unsafe { pl_call(47, &[p2u(n), p2u(out)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_folded_cache() -> *mut c_void {
    unsafe { pl_call(48, &[0]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_folded_query_cached(
    fc: *mut c_void,
    q: *mut c_void,
) -> *mut c_void {
    unsafe { pl_call(49, &[p2u(fc), p2u(q)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_func_series_nonempty(r: *mut c_void) -> bool {
    unsafe { pl_call(50, &[p2u(r)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_hit_deferred_fences(s: *mut c_void, n: c_int) -> *mut c_void {
    unsafe { pl_call(51, &[p2u(s), n as i64 as u64]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_hoist_in_body_and_deps(
    t: *mut c_void,
    ow: *mut c_void,
    tg: *mut c_void,
    d: *mut c_void,
    h: *mut c_void,
) {
    unsafe {
        let hv = *h.cast::<c_int>() as i64 as u64;
        *h.cast::<c_int>() = pl_call(52, &[p2u(t), p2u(ow), p2u(tg), p2u(d), hv]) as c_int;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_inlined(c: *mut c_void) -> bool {
    unsafe { pl_call(53, &[p2u(c)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_join_needs_deferred_fence(r: *mut c_void) -> bool {
    unsafe { pl_call(54, &[p2u(r)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_mark_join_origins(q: *mut c_void) -> *mut c_void {
    unsafe { pl_call(57, &[p2u(q)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_move_readers(q: *mut c_void) {
    let _ = unsafe { pl_call(58, &[p2u(q)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_needs_materialization(
    b: *mut c_void,
    d: *mut c_void,
    sm: bool,
) -> bool {
    unsafe { pl_call(59, &[p2u(b), p2u(d), u64::from(sm)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_plan_has_repeated_lateral_work(
    s: *mut c_void,
    m: *mut c_void,
) -> bool {
    unsafe { pl_call(60, &[p2u(s), p2u(m)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_planner_replaces(n: *mut c_void, cx: *mut c_void) -> bool {
    unsafe { pl_call(61, &[p2u(n), p2u(cx)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_prepare_filters(q: *mut c_void, pr: bool) -> *mut c_void {
    unsafe { pl_call(62, &[p2u(q), u64::from(pr)]) as usize as *mut c_void }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_prepare_safe_queries(
    t: *mut c_void,
    ow: *mut c_void,
    b: *mut c_void,
    d: *mut c_void,
    rb: bool,
    sq: *mut c_void,
    es: *mut c_void,
    fw: *mut c_void,
) -> bool {
    unsafe {
        pl_call(
            63,
            &[
                p2u(t),
                p2u(ow),
                p2u(b),
                p2u(d),
                u64::from(rb),
                p2u(sq),
                p2u(es),
                p2u(fw),
            ],
        ) != 0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_probe_once_begin() -> bool {
    unsafe { pl_call(64, &[0]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_probe_once_end(ob: bool) {
    let _ = unsafe { pl_call(65, &[u64::from(ob)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_probe_once_open() -> bool {
    unsafe { pl_call(66, &[0]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_prune_materialized_outputs(q: *mut c_void) -> bool {
    unsafe { pl_call(67, &[p2u(q)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_quals_ec_safe(q: *mut c_void, fl: u8) -> bool {
    unsafe { pl_call(68, &[p2u(q), u64::from(fl)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_quiet_dimension(
    c: *mut c_void,
    t: *mut c_void,
    ow: *mut c_void,
    sq: *mut c_void,
    fc: *mut c_void,
) -> u32 {
    unsafe { pl_call(69, &[p2u(c), p2u(t), p2u(ow), p2u(sq), p2u(fc)]) as u32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_readers_raise_alike(
    t: *mut c_void,
    ow: *mut c_void,
    c: *mut c_void,
    fc: *mut c_void,
    pr: u32,
    mc: c_int,
    co: *mut c_void,
    sq: *mut c_void,
    fw: bool,
    sa: *mut c_void,
    fj: *mut c_void,
    mb: *mut c_void,
    fr: *mut c_void,
    dr: *mut c_void,
) -> bool {
    unsafe {
        pl_call(
            70,
            &[
                p2u(t),
                p2u(ow),
                p2u(c),
                p2u(fc),
                u64::from(pr),
                mc as i64 as u64,
                p2u(co),
                p2u(sq),
                u64::from(fw),
                p2u(sa),
                p2u(fj),
                p2u(mb),
                p2u(fr),
                p2u(dr),
            ],
        ) != 0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_resolve_rte_values_rows(
    q: *mut c_void,
    r: *mut c_void,
    oq: *mut c_void,
    d: c_int,
    ro: *mut c_void,
) -> bool {
    unsafe { pl_call(72, &[p2u(q), p2u(r), p2u(oq), d as i64 as u64, p2u(ro)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_restore_deferred_fences(f: *mut c_void) {
    let _ = unsafe { pl_call(73, &[p2u(f), 0]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_restore_join_origins(s: *mut c_void, o: *mut c_void) {
    let _ = unsafe { pl_call(74, &[p2u(s), p2u(o), 0]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_same_join_order(
    p: *mut c_void,
    r: *mut c_void,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(75, &[p2u(p), p2u(r), p2u(o), 0]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_scope_key(
    c: *mut c_void,
    ow: *mut c_void,
    t: *mut c_void,
    sq: *mut c_void,
    fc: *mut c_void,
) -> bool {
    unsafe { pl_call(76, &[p2u(c), p2u(ow), p2u(t), p2u(sq), p2u(fc)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_series_nonempty(q: *mut c_void, oq: *mut c_void) -> bool {
    unsafe { pl_call(77, &[p2u(q), p2u(oq)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_swapped_join_order(
    p: *mut c_void,
    r: *mut c_void,
    o: *mut c_void,
) -> bool {
    unsafe { pl_call(75, &[p2u(p), p2u(r), p2u(o), 1]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_tag_deferred_fences(f: *mut c_void, s: *mut c_void) {
    let _ = unsafe { pl_call(73, &[p2u(f), 1, p2u(s)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_tag_join_inputs(q: *mut c_void, o: *mut c_void) {
    let _ = unsafe { pl_call(74, &[p2u(q), p2u(o), 1]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_tuplestore_cost(s: *mut c_void, sn: *mut c_void) -> f64 {
    f64::from_bits(unsafe { pl_call(78, &[p2u(s), p2u(sn)]) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_union_all(n: *mut c_void) -> bool {
    unsafe { pl_call(79, &[p2u(n)]) != 0 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_wrap_deferred_fences(f: *mut c_void, w: *mut c_void) {
    let _ = unsafe { pl_call(73, &[p2u(f), 2, p2u(w)]) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cte_wrap_rte_offset_zero(r: *mut c_void) {
    let _ = unsafe { pl_call(89, &[p2u(r)]) };
}
