use super::{CoreAArgs, SiftErrBuf, SiftStatus};
use core::ffi::c_void;
#[path = "ca_catalog.rs"]
mod ca_catalog;
use ca_catalog::*;
#[path = "ca_plans.rs"]
mod ca_plans;
use ca_plans::*;
#[path = "ca_execution.rs"]
mod ca_execution;
use ca_execution::*;
#[inline]
pub(super) unsafe fn call(op: u32, a: &mut CoreAArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if op == 31 && a.w[0] == 5 {
            return sift_ca_weighted(a.u.as_ptr(), a.b.as_ptr(), a.i[0], a.p[0], a.w[1], err);
        }
        let [p0, p1, p2, p3, p4, p5, p6, p7, ..] = &mut a.p;
        let [u0, u1, u2, u3, u4, u5, ..] = &mut a.u;
        let [i0, ..] = &mut a.i;
        let [s0, s1, s2, s3, ..] = &mut a.s;
        let [w0, w1, w2, w3, w4, w5, ..] = &mut a.w;
        let [b0, b1, b2, b3, b4, b5, ..] = &mut a.b;
        let [f0, f1, f2, f3, ..] = &mut a.f;

        match (op, *w0, if op == 35 && *w0 == 5 { *s1 } else { *s0 }) {
            (2, _, _) => sift_ca_numeric(*p0, *s0, u0, *w0, *w1, *w2, *w3, err),
            (3, 1, _) => sift_ca_raw_size(u0, err),
            (3, 3, _) => sift_ca_image_hash(*b0, *s0, u0, *w1, err),
            (3, _, _) => sift_ca_image_eq(*b0, *s0, u0, *u1, err),
            (4, _, _) => sift_ca_text(p0, *u0, w0, err),
            (5, _, _) => sift_ca_serialize(*b0, p0, *s0, u0, w0, err),
            (7, _, _) => sift_ca_type(b0, b1, b2, *p0, *p1, s0, u0, w0, w1, w2, w3, err),
            (9, 0, _) => sift_ca_sort_support(*p0, p1, *w1, *w2, err),
            (9, 2, _) => sift_ca_tell(i0, *p0, s0),
            (9, 1, _) => sift_ca_compare(*p0, s0, *u0, *u1, err),
            (9, 3, _) => sift_ca_read(*b0, *p0, *p1, u0, err),
            (9, _, _) => sift_ca_seek(*i0, *p0, err),
            (11, 0, _) => sift_ca_indexes(*p0, p1, err),
            (11, 6, _) => sift_ca_desc_equal(b0, *p0, *p1, err),
            (11, 7, _) => sift_ca_generation(u0),
            (11, 8, _) => sift_ca_catalogs(s0, s1, s2, s3, w0, w1, w2, w3, w4),
            (11, 1, _) => sift_ca_covers(b0, *p0, *w1, err),
            (11, 2, _) => sift_ca_relation(b0, p0, p1, p2, p3, w0, w1, w2, w3, err),
            (11, _, _) => sift_ca_locator(b0, p0, *p1, *p2, *w0, *w1, w2, err),
            (13, _, _) => sift_ca_procedure(
                b0, b1, b2, b3, *b4, p0, p1, *p2, *p3, s0, w0, w1, w2, *w3, *w4, *b2, err,
            ),
            (15, _, _) => sift_ca_index(
                b0, b1, b2, b3, *p0, s0, s1, s2, w0, w1, w2, *b4, *s2, *w1, err,
            ),
            (16, _, _) => sift_ca_attribute(b0, *s0, *w1, err),
            (17, _, _) => sift_ca_column(
                b0, b1, b2, p0, p1, p2, *s0, w0, w1, w2, w3, w4, *w2, *w3, *w4, *w5, err,
            ),
            (20, _, _) => sift_ca_explain(b0, b1, b2, b3, p0, p1, p2),
            (18, 0, _) => sift_ca_budgets(
                b0, b1, b2, b3, b4, f0, f1, f2, f3, s0, s1, u0, u1, u2, u3, u4, u5,
            ),
            (18, 1, _) => sift_ca_pacer(b0, *b1, i0, err),
            (18, 2, _) => sift_ca_stats(*p0),
            (18, _, _) => sift_ca_phase(*s0, err),
            (21, 0, _) => sift_ca_deparse(*b0, *p0, *p1, p2, err),
            (21, 1, _) => sift_ca_context(*b0, *p0, *p1, p2, *w1, err),
            (21, 2, _) => sift_ca_rewrite(*b0, *b1, *b2, *b3, *p0, *p1, *p2, p3, *w1, *w2, err),
            (21, 3, _) => sift_ca_cut(*p0, *p1, p2, err),
            (21, 5, _) => sift_ca_step(*b0, i0, p0, p1, p2, err),
            (21, 6, _) => sift_ca_walk(p0, p1, p2, u0, *w1, err),
            (21, 7, _) => sift_ca_alias(p0, p1, p2, *s0, w0, w1),
            (21, _, _) => sift_ca_reads(*p0, u0, u1, u2, u3, err),
            (22, 0, _) => sift_ca_param(b0, b1, *p0, *p1, u0, err),
            (22, 3, _) => sift_ca_array(b0, p0, p1, p2, p3, s0, *w1, err),
            (22, 5, _) => sift_ca_restriction(b0, b1, b2, p0, p1, p2, u0, *b0),
            (22, 1, _) => sift_ca_integer(i0, *u0, *w1, err),
            (22, 2, _) => sift_ca_add_var(*p0, *p1, s0, s1, err),
            (22, 4, _) => sift_ca_ranges(b0, *p0, *p1, *p2, *p3, *p4, *w1, err),
            (22, _, _) => sift_ca_session(b0, b1, b2, b3, b4, b5, *p0, *s0, err),
            (23, 0, _) => sift_ca_planstate(
                b0, b1, b2, b3, b4, f0, p0, p1, p2, p3, p4, p5, p6, p7, s0, err,
            ),
            (23, 1, _) => sift_ca_children(
                b0, b1, b2, b3, p0, p1, p2, p3, p4, p5, s0, w0, w1, w2, *p6, err,
            ),
            (23, 2, _) => sift_ca_predicate(b0, p0, p1, p2, p3, p4, p5, s0, s1, w0, w1, w2, err),
            (23, _, _) => sift_ca_attr(b0, b1, b2, b3, *p0, s0, s1, w0, w1, w2, w3, w4),
            (24, 0, _) => sift_ca_plan(b0, b1, b2, b3, p0, p1, p2, p3, p4, p5, p6, p7, s0, *p1),
            (24, 1, _) => sift_ca_join(
                b0, b1, b2, b3, b4, p0, p1, p2, p3, p4, p5, p6, s0, s1, w0, w1, w2, w3, w4, err,
            ),
            (24, 2, _) => sift_ca_ordering(p0, p1, p2, p3, s0, *b0),
            (24, 3, _) => sift_ca_target(b0, *p0, *s1, w0, w1, err),
            (24, 4, _) => sift_ca_statement(b0, b1, p0, p1, p2, p3, p4, p5, p6, s0, *w1),
            (24, _, _) => sift_ca_append(b0, b1, b2, p0, p1, p2, s0, w0, w1, w2, *p0, *p3, err),
            (25, 0, _) => sift_ca_register(*p0, *p1, *p2, err),
            (25, 1, _) => sift_ca_aggref(*b0, *p0, *p1, *p2, *p3, p4, *s0, *w1, *w2, *w3, *w4, err),
            (25, 3, _) => sift_ca_list(*b0, *b1, *b2, *p0, p1, *p2, *s0, *s1, *w1, err),
            (25, 4, _) => sift_ca_custom(*b0, *b1, b2, *b3, *b4, p0, p1, p2, p3, *p0, err),
            (25, 5, _) => sift_ca_change_var(*p0, p1, *s0, err),
            (25, 6, _) => sift_ca_members(*b0, *p0, *p1, *s0, s1),
            (25, _, _) if *b1 => {
                let win = core::mem::take(p0);
                *w0 = 0;
                *b1 = false;
                sift_ca_window(win, p1, w1, w2, w3, w4, s0, b0)
            }
            (25, _, _) => sift_ca_list_number(*p0, *s0, *b0, u0),
            (31, 2, _) => sift_ca_quals(p0, p1, p2, p3, p4, p5, p6, *b0, err),
            (31, 3, _) => sift_ca_expression(*p0, *p1, *p2, p3, *s0, err),
            (31, 4, _) => sift_ca_eval(b0, *p0, *p1, *p2, *p3, p4, *s0, err),
            (31, 8, _) => {
                sift_ca_gen_info(b0, *b1, p0, p1, p2, p3, s0, s1, w0, w1, w2, w3, w4, w5, *p0)
            }
            (31, 6, _) => sift_ca_keep(*p0, *p1, *p2, *u0, err),
            (31, _, _) => sift_ca_each(*p0, *p1, err),
            (32, 0, _) => sift_ca_paths(p0, p1, p2, p3, p4, p5, p6, p7, s0),
            (32, 1, _) => sift_ca_ownership(b0, b1, *p0, *s0, *s0, err),
            (32, 2, _) => {
                sift_ca_path_target(b0, b1, f0, f1, i0, p0, p1, p2, s0, s1, *p3, *p4, err)
            }
            (32, 5, _) => sift_ca_first_path(*b0, *b1, *f0, *f1, *p0, *p1, *p2, p3, *p4, *s1, err),
            (32, 7, _) => sift_ca_first_plan(*p0, *p1, *p2, p3, err),
            (32, 3, _) => sift_ca_sortref(b0, s0, s1, w0, w1, w2, w3, w4, *p0, *p1, *p2, *s0),
            (32, 6, _) => sift_ca_gather(*b0, f0, *p0, *p1, *p2, p3, err),
            (32, 8, 2) => sift_ca_slot(p0, p1, p2, p3, p4, p5, p6, *p1, *p2, *p3),
            (32, 8, _) => sift_ca_scan(*b0, *p0, p1, *s0, err),
            (32, _, _) => sift_ca_rescan(b0, *i0, *p0, *p1, *p2, p3, *s0, *u0, err),
            (33, 0, _) => sift_ca_limit(*p0, u0, err),
            (33, 2, _) => sift_ca_window_clause(*b0, *b1, *p0, *p1, p2, *w1, w2, *w3, err),
            (33, 1, _) => sift_ca_unique(b0, *p1, *s0, *w1, err),
            (33, 3, _) => sift_ca_int_const(p1, *s0, err),
            (33, 5, _) => sift_ca_subquery(*b0, *p0, *p1, *p2, *p3, err),
            (33, 7, _) => sift_ca_distinct(*p0, *p1, *s0, err),
            (33, 4, 0) => sift_ca_row(*p1, p2, err),
            (33, 4, 1) => sift_ca_subscript(*p1, p2, *s1, *w1, *w2, *w3, err),
            (33, 4, 2) => sift_ca_entry(
                *b0, *b1, *b2, *p1, *p2, p3, *p4, p5, *s1, *s2, *s3, *w1, *w2, *w3, err,
            ),
            (33, 4, 3) => sift_ca_build_group_subquery(*p0, *p1, *p2, *p3, p4, err),
            (33, 4, 4) => {
                sift_ca_build_unnest_projection(*p0, *b0, *p1, *p2, *p3, *p4, p5, *s1, err)
            }
            (33, 4, _) => {
                sift_ca_group_target(*b0, *b1, *b2, p0, p1, p2, p3, p4, *s1, *w1, *b2, err)
            }
            (33, _, _) => sift_ca_unwrap(*p1, err),
            (34, 2, _) => sift_ca_fold(*p0, *p1, *p2, *p3, *s0, *w1, err),
            (34, 8, _) => sift_ca_overflow(*b0, b1, *b2, *p0, *p1, *p2, err),
            (34, _, _) => sift_ca_shape(*p0, *p1, err),
            (35, 0, _) => sift_ca_state(b0, p0, p1, p2, p3, p4, p5, p6),
            (35, 1, _) => sift_ca_init(*p0, *p1, p2, p3, *s0, *u0, *u1, *u2, err),
            (35, 2, _) => sift_ca_source(*b0, *p0, *s0, *w1, err),
            (35, 3, _) => sift_ca_child(*b0, *p1, *p2, p3, *s0, err),
            (35, 4, _) => sift_ca_runtime(*b0, *b1, b2, *b3, *p0, *p1, *s0, err),
            (35, 5, 0) => sift_ca_scan_rows(*p0, *p1, *p2, *s0, err),
            (35, 5, 4) => sift_ca_scan_arms(*p0, *p1, *p2, *p3, *s0, err),
            (35, 5, 1) => sift_ca_fetch(*b0, *p0, *s0, err),
            (35, 5, 2) => sift_ca_close(*p0, *s0, err),
            (35, 5, 3) => sift_ca_unnest(*p0, *p1, *p2, *p3, *p4, *s0, err),
            (35, 5, _) => sift_ca_exact(b0, *p0, *p1, *s0, err),
            (35, 6, 0) => sift_ca_enter(*b0, *p0, *p1, err),
            (35, 6, 1) => sift_ca_route(*b0, *p0, *p1, *s1, err),
            (35, 6, 2) => sift_ca_star(*b0, *p0, *p1, *p2, err),
            (35, 6, 3) => sift_ca_batch(*b0, *p0, *p1, err),
            (35, 6, 4) => sift_ca_allowed(b0, *p0, w1, err),
            (35, 6, 5) => sift_ca_describe(*p0, *p1, err),
            (35, 6, 6) => sift_ca_retain(b0, *b1, *p0, *p1, *p2, err),
            (35, 6, 7) => sift_ca_lead(*p0, *p1, p2, err),
            (35, 6, 8) => sift_ca_bounds(i0, *p0, w1, err),
            (35, 6, 9) => sift_ca_rows(*b0, *b1, *p0, err),
            (35, 6, _) => sift_ca_row_batch(*p0, *p1, err),
            (35, 7, 0) => sift_ca_star_open(*p0, s1, *w1, err),
            (35, 7, 1) => sift_ca_bind_star(*b0, *p0, *p1, err),
            (35, 7, 2) => sift_ca_finish(*b0, *p0, *p1, err),
            (35, 7, 3) => sift_ca_topk(*b0, *p0, *p1, err),
            (35, 7, 4) => sift_ca_estimate(*p0, *p1, u0, err),
            (35, 7, 5) => sift_ca_next(b0, *b1, *b2, *p0, *p1, err),
            (35, 7, 6) => sift_ca_order(b0, *b1, *b2, *p0, *p1, err),
            (35, 7, 7) => sift_ca_fallback(*p0, p2, p3, err),
            (35, 7, 8) => sift_ca_rescan_node(*b0, *b1, *b2, *p0, *p1, p2, err),
            (35, 7, _) => sift_ca_end(*b0, *b1, *p0, err),
            (35, 8, _) => sift_ca_fuse_params(b0, *p0, *p1, err),
            (35, _, 10) => sift_ca_explain_info(b0, b1, b2, b3, p0, p1, s0, s1),
            (35, _, 11) => sift_ca_explain_only(*b0, *p0, *p1, *s1, *u0, *u1, *w1),
            (35, _, 16) => sift_ca_clear(*p0),
            (35, _, 0) => sift_ca_execution(
                b0, b1, b2, b3, b4, p0, p1, p2, p3, p4, p5, p6, p7, s0, s1, s2,
            ),
            (35, _, 1) => sift_ca_outputs(p0, p1, p2, p3, p4, p5, p6, s0, s1),
            (35, _, 2) => sift_ca_release(*p0, p1, p2),
            (35, _, 3) => sift_ca_keys(p0, p1, p2, p3, s0, s1),
            (35, _, 4) => sift_ca_source_info(p0, p1, s0, s1, s2, *s1),
            (35, _, 5) => sift_ca_set_keys(*p0, *p1),
            (35, _, 6) => sift_ca_sources(*p0, p1, *s1, err),
            (35, _, 7) => sift_ca_entered(*p0),
            (35, _, 8) => sift_ca_scan_route(*b0, b1, *p0),
            (35, _, 9) => sift_ca_avgs(*p0, *s1),
            (35, _, 12) => sift_ca_ran(*p0, *p1, *p2),
            (35, _, 13) => sift_ca_keep_ctx(b0, *p0, *p1, *s1),
            (35, _, 14) => sift_ca_skipped(b0, p0, p1, p2, p3, u0),
            (35, _, 15) => sift_ca_totals(*p0, *p1, *p2),
            (35, _, 17) => sift_ca_values(p0, p1, p2, p3, p4, p5, p6, *p1),
            (35, _, 18) => sift_ca_deferred(*p0),
            (35, _, _) => sift_ca_done(b0, p0, p1),
            _ => unreachable!(),
        }
    }
}
