use crate::shared::pg_host::CTgvIo;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    fn sift_two_pg_strip(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_var(
        flag0: *mut bool,
        index1: *mut i64,
        index2: *mut i64,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        value0: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_placeholder(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_independent(
        flag0: *mut bool,
        arg0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_constant(flag0: *mut bool, arg0: *mut c_void) -> SiftStatus;
    fn sift_two_pg_kind(index1: *mut i64, arg0: *mut c_void) -> SiftStatus;
    fn sift_two_pg_target(arg0: *mut c_void, arg1: *mut *mut c_void) -> SiftStatus;
    fn sift_two_pg_hashable(
        flag0: *mut bool,
        value0: u64,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_join(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_path(
        flag0: *mut bool,
        flag1: *mut bool,
        index1: *mut i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        value0: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_unique(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_groups(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_literal(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_subquery(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_append(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        index1: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        value0: u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_columns(
        flag0: *mut bool,
        index1: *mut i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_scan(
        arg0: *mut *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_dim_vars(
        flag0: bool,
        index1: i64,
        index2: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_notnull(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_base_rel(
        flag0: *mut bool,
        index1: i64,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_restriction(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_relkind(
        flag0: *mut bool,
        index1: *mut i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_relid(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        value0: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_cost(cost0: *mut f64, arg0: *mut c_void) -> SiftStatus;
    fn sift_two_pg_targets(arg0: *mut c_void, arg1: *mut *mut c_void) -> SiftStatus;
    fn sift_two_pg_parallel(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_safe(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_replace(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_tle(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_append_list(arg0: *mut c_void, arg1: *mut *mut c_void) -> SiftStatus;
    fn sift_two_pg_grouping(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_sort(flag0: *mut bool, arg0: *mut c_void, value0: *mut u64) -> SiftStatus;
    fn sift_two_pg_grouping_sets(arg0: *mut c_void, arg1: *mut *mut c_void) -> SiftStatus;
    fn sift_two_pg_dim(
        index1: i64,
        arg0: *mut *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_rows(
        flag0: *mut bool,
        flag1: *mut bool,
        cost0: *mut f64,
        cost1: *mut f64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_costs(
        flag0: *mut bool,
        cost0: *mut f64,
        cost1: *mut f64,
        arg0: *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_eligible(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_private(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_project(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_fold(
        flag0: bool,
        flag1: bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_qual(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_null_slot(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_next(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_spill(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_probe(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_pair_source(
        flag0: *mut bool,
        flag1: *mut bool,
        index1: *mut i64,
        index2: *mut i64,
        index3: *mut i64,
        index4: *mut i64,
        index5: *mut i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
        value2: *mut u64,
        value3: *mut u64,
        value4: *mut u64,
        value5: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_rewrite(
        flag0: *mut bool,
        index1: *mut i64,
        index2: *mut i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
        value2: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_compatible(
        flag0: bool,
        flag1: *mut bool,
        index1: i64,
        index2: i64,
        arg0: *mut *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: *mut c_void,
        value0: u64,
        value1: u64,
        value2: *mut u64,
        value3: *mut u64,
        value4: *mut u64,
        value5: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_bind(
        flag0: *mut bool,
        index1: i64,
        index2: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        arg5: *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_key(
        flag0: *mut bool,
        flag1: *mut bool,
        index1: i64,
        index2: i64,
        index3: i64,
        index4: *mut i64,
        index5: *mut i64,
        arg0: *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_same_dim(
        flag0: *mut bool,
        index1: i64,
        index2: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_single(flag0: *mut bool, arg0: *mut c_void, arg1: *mut c_void) -> SiftStatus;
    fn sift_two_pg_aggregate(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        index1: i64,
        index2: *mut i64,
        index3: *mut i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
    ) -> SiftStatus;
    fn sift_two_pg_size(value0: *mut u64) -> SiftStatus;
    fn sift_two_pg_dist_id(arg0: *mut c_void, value0: *mut u64) -> SiftStatus;
    fn sift_two_pg_disjoint(
        flag0: bool,
        index1: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_bail(
        flag0: bool,
        flag1: *mut bool,
        index1: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        arg4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_bind_star(flag0: bool, arg0: *mut c_void) -> SiftStatus;
    fn sift_two_pg_agg_info(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        index1: *mut i64,
        arg0: *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_agg_arg(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_genref(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_builtin(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: *mut bool,
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_begin(
        index1: i64,
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_exec(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_two_pg_slots(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_two_pg_estate(arg0: *mut c_void, arg1: *mut *mut c_void) -> SiftStatus;
}
#[inline]
pub unsafe fn two_host(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let [p0, p1, p2, p3, p4, p5, ..] = &mut (*io).p;
        let [u0, u1, u2, u3, u4, u5, ..] = &mut (*io).u;
        let [i0, i1, i2, i3, i4, i5, ..] = &mut (*io).i;
        let [b0, b1, b2, b3, b4, ..] = &mut (*io).b;
        let [f0, f1, ..] = &mut (*io).f;

        match (op, *i0) {
            (3, 4) => sift_two_pg_strip(*p0, p1, err),
            (3, 6) => sift_two_pg_var(b0, i1, i2, *p0, p1, u0),
            (3, 7) => sift_two_pg_placeholder(b0, b1, *p0, err),
            (3, 9) => sift_two_pg_independent(b0, *p0, err),
            (3, 10) => sift_two_pg_constant(b0, *p0),
            (3, 12) => sift_two_pg_kind(i1, *p0),
            (3, _) => sift_two_pg_target(*p0, p1),
            (4, _) => sift_two_pg_hashable(b0, *u0, *u1, err),
            (5, 0) => sift_two_pg_join(b0, b1, *p0, p1, p2, u0, u1, err),
            (5, 1) => sift_two_pg_path(b0, b1, i1, *p0, *p1, p2, p3, p4, u0),
            (5, 2) => sift_two_pg_unique(b0, b1, *p0, *p1, *p2, p3),
            (5, 14) => sift_two_pg_groups(*p0, p1, err),
            (5, 16) => sift_two_pg_literal(*p0, *p1, *p2, p3, err),
            (5, 19) => sift_two_pg_subquery(b0, b1, *p0, p1, p2, u0, err),
            (5, 23) => sift_two_pg_append(b0, b1, b2, *i1, *p0, *p1, *p2, p3, p4, *u0, u1, err),
            (5, 24) => sift_two_pg_columns(b0, i1, *p0, *p1, p2, *u0, err),
            (5, 35) => sift_two_pg_scan(p0, *p1, *p2, *p3, *p4, *p5, err),
            (5, 11) => sift_two_pg_dim_vars(*b0, *i1, *i2, *p0, *p1, *p2, *p3, p4, err),
            (5, 15) => sift_two_pg_notnull(b0, *p0, *p1, err),
            (5, 7) => sift_two_pg_base_rel(b0, *i1, *p0, p1, err),
            (5, 3) => sift_two_pg_restriction(b0, *p0, p1),
            (5, 6) => sift_two_pg_relkind(b0, i1, *p0, *p1, p2),
            (5, 8) => sift_two_pg_relid(b0, *p0, *p1, p2, u0),
            (5, 9) => sift_two_pg_cost(f0, *p0),
            (5, 10) => sift_two_pg_targets(*p0, p1),
            (5, 12) => sift_two_pg_parallel(b0, *p0, *p1, *p2, *p3, *p4, err),
            (5, 13) => sift_two_pg_safe(b0, *p0, *p1, *p2, *p3, err),
            (5, 18) => sift_two_pg_replace(*p0, *p1, p2, err),
            (5, 20) => sift_two_pg_tle(*p0, *p1, p2, err),
            (5, 22) => sift_two_pg_append_list(*p0, p1),
            (5, 25) => sift_two_pg_grouping(b0, b1, b2, *p0, p1),
            (5, 26) => sift_two_pg_sort(b0, *p0, u0),
            (5, 28) => sift_two_pg_grouping_sets(*p0, p1),
            (5, 29) => sift_two_pg_dim(*i1, p0, *p1, *p2, *p3, *p4, *p5, *u0, err),
            (5, 30) => sift_two_pg_rows(b0, b1, f0, f1, *p0, *p1, *p2),
            (5, 31) => sift_two_pg_costs(b0, f0, f1, *p0),
            (5, 32) => sift_two_pg_eligible(b0, *p0, *p1, *p3, p4),
            (5, _) => sift_two_pg_private(*p0, *p1, p2, err),
            (6, 17) => sift_two_pg_project(b0, *p0, *p1, *p2, p3, err),
            (6, 22) => sift_two_pg_fold(*b0, *b1, *p0, *p1, *p2, p3, p4, err),
            (6, 0) => sift_two_pg_qual(b0, *p0, *p1, *p2, *p3, err),
            (6, 2) => sift_two_pg_null_slot(*p0, p1, err),
            (6, 4) => sift_two_pg_next(b0, *p0, p1, err),
            (6, 6) => sift_two_pg_spill(*p0, *p1, *p2, *p3, err),
            (6, _) => sift_two_pg_probe(*p0, *p1, *p2, *p3, err),
            (9, 2) => sift_two_pg_pair_source(
                b0, b1, i1, i2, i3, i4, i5, *p0, *p1, p2, p3, p4, p5, u0, u1, u2, u3, u4, u5,
            ),
            (9, 4) => sift_two_pg_rewrite(b0, i1, i2, *p0, *p1, *p2, *p3, *p4, *p5, u0, u1, u2),
            (9, 5) => sift_two_pg_compatible(
                *b0, b1, *i1, *i2, p0, *p1, *p2, *p3, *p4, *p5, *u0, *u1, u2, u3, u4, u5, err,
            ),
            (9, 8) => sift_two_pg_bind(b0, *i1, *i2, *p0, *p1, *p2, *p3, *p4, *p5, *u0, err),
            (9, 0) => sift_two_pg_key(b0, b1, *i1, *i2, *i3, i4, i5, *p0, u0, u1),
            (9, 1) => sift_two_pg_same_dim(b0, *i1, *i2, *p0, *p1, *p2, err),
            (9, 3) => sift_two_pg_single(b0, *p0, *p1),
            (9, 6) => sift_two_pg_aggregate(b0, b1, b2, *i1, i2, i3, *p0, *p1, u0, u1),
            (9, 9) => sift_two_pg_size(u0),
            (9, 10) => sift_two_pg_dist_id(*p0, u0),
            (9, 11) => sift_two_pg_disjoint(*b0, *i1, *p0, *p1, *p2, *p3),
            (9, 12) => sift_two_pg_bail(*b0, b1, *i1, *p0, *p1, *p2, *p3, *p4, err),
            (9, _) => sift_two_pg_bind_star(*b0, *p0),
            (10, 1) => sift_two_pg_agg_info(b0, b1, b2, i1, *p0, u0, u1, err),
            (10, 3) => sift_two_pg_agg_arg(*p0, p1, u0, err),
            (10, 5) => sift_two_pg_genref(b0, *p0, *p1, *p2, *p3, err),
            (10, _) => sift_two_pg_builtin(b0, b1, b2, b3, b4, *p0, p1, err),
            (12, 1) => sift_two_pg_begin(*i1, *p0, *p1, err),
            (12, 6) => sift_two_pg_exec(*p0, p1, err),
            (12, 0) => sift_two_pg_slots(*p0, p1, p2),
            (12, _) => sift_two_pg_estate(*p0, p1),
            _ => unreachable!(),
        }
    }
}
