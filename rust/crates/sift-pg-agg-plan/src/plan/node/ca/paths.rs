use super::*;
request!(
    Paths {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        arg6: Ptr,
        arg7: Ptr,
        index0: i32
    } | a,
    _err | sift_ca_paths(
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        &raw mut a.arg3,
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        (&raw mut a.arg6).cast(),
        (&raw mut a.arg7).cast(),
        &raw mut a.index0
    )
);
request!(
    Ownership {
        flag0: bool,
        flag1: bool,
        arg0: Ptr,
        index0: i32
    } | a,
    err | sift_ca_ownership(
        &raw mut a.flag0,
        &raw mut a.flag1,
        a.arg0.cast(),
        a.index0,
        a.index0,
        err
    )
);
request!(
    PathTarget {
        flag0: bool,
        flag1: bool,
        cost0: f64,
        cost1: f64,
        number0: i64,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index0: i32,
        index1: i32
    } | a,
    err | sift_ca_path_target(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.cost0,
        &raw mut a.cost1,
        &raw mut a.number0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        &raw mut a.index0,
        &raw mut a.index1,
        a.arg3.cast(),
        a.arg4.cast(),
        err
    )
);
request!(
    FirstPath {
        flag0: bool,
        flag1: bool,
        cost0: f64,
        cost1: f64,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index1: i32
    } | a,
    err | sift_ca_first_path(
        a.flag0,
        a.flag1,
        a.cost0,
        a.cost1,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        (&raw mut a.arg3).cast(),
        a.arg4,
        a.index1,
        err
    )
);
request!(
    FirstPlan {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr
    } | a,
    err | sift_ca_first_plan(
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        (&raw mut a.arg3).cast(),
        err
    )
);
request!(
    Sortref {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    _err | sift_ca_sortref(
        &raw mut a.flag0,
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.index0
    )
);
request!(
    Gather {
        flag0: bool,
        cost0: f64,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr
    } | a,
    err | sift_ca_gather(
        a.flag0,
        &raw mut a.cost0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        (&raw mut a.arg3).cast(),
        err
    )
);
request!(
    Slot {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        arg6: Ptr
    } | a,
    _err | sift_ca_slot(
        &raw mut a.arg0,
        &raw mut a.arg1,
        &raw mut a.arg2,
        &raw mut a.arg3,
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        (&raw mut a.arg6).cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast()
    )
);
request!(
    Scan {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32
    } | a,
    err | sift_ca_scan(
        a.flag0,
        a.arg0.cast(),
        (&raw mut a.arg1).cast(),
        a.index0,
        err
    )
);
request!(
    Rescan {
        flag0: bool,
        number0: i64,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        value0: u64
    } | a,
    err | sift_ca_rescan(
        &raw mut a.flag0,
        a.number0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        (&raw mut a.arg3).cast(),
        a.index0,
        a.value0,
        err
    )
);
request!(
    Limit {
        arg0: Ptr,
        value0: u64
    } | a,
    err | sift_ca_limit(a.arg0.cast(), &raw mut a.value0, err)
);
request!(
    WindowClause {
        flag0: bool,
        flag1: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        oid1: u32,
        oid2: u32,
        oid3: u32
    } | a,
    err | sift_ca_window_clause(
        a.flag0,
        a.flag1,
        a.arg0.cast(),
        a.arg1.cast(),
        &raw mut a.arg2,
        a.oid1,
        &raw mut a.oid2,
        a.oid3,
        err
    )
);
request!(
    Unique {
        flag0: bool,
        arg1: Ptr,
        index0: i32,
        oid1: u32
    } | a,
    err | sift_ca_unique(&raw mut a.flag0, a.arg1.cast(), a.index0, a.oid1, err)
);
request!(
    IntConst {
        arg1: Ptr,
        index0: i32
    } | a,
    err | sift_ca_int_const((&raw mut a.arg1).cast(), a.index0, err)
);
request!(
    Subquery {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr
    } | a,
    err | sift_ca_subquery(
        a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        err
    )
);
request!(
    Distinct {
        arg0: Ptr,
        arg1: Ptr,
        index0: i32
    } | a,
    err | sift_ca_distinct(a.arg0.cast(), a.arg1.cast(), a.index0, err)
);
request!(
    Row {
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_row(a.arg1.cast(), (&raw mut a.arg2).cast(), err)
);
request!(
    Subscript {
        arg1: Ptr,
        arg2: Ptr,
        index1: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32
    } | a,
    err | sift_ca_subscript(
        a.arg1.cast(),
        (&raw mut a.arg2).cast(),
        a.index1,
        a.oid1,
        a.oid2,
        a.oid3,
        err
    )
);
request!(
    Entry {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        index1: i32,
        index2: i32,
        index3: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32
    } | a,
    err | sift_ca_entry(
        a.flag0,
        a.flag1,
        a.flag2,
        a.arg1.cast(),
        a.arg2.cast(),
        &raw mut a.arg3,
        a.arg4.cast(),
        (&raw mut a.arg5).cast(),
        a.index1,
        a.index2,
        a.index3,
        a.oid1,
        a.oid2,
        a.oid3,
        err
    )
);
request!(
    BuildGroupSubquery {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr
    } | a,
    err | sift_ca_build_group_subquery(
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        (&raw mut a.arg4).cast(),
        err
    )
);
request!(
    BuildUnnestProjection {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        index1: i32
    } | a,
    err | sift_ca_build_unnest_projection(
        a.arg0.cast(),
        a.flag0,
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        a.arg4,
        (&raw mut a.arg5).cast(),
        a.index1,
        err
    )
);
request!(
    GroupTarget {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index1: i32,
        oid1: u32
    } | a,
    err | sift_ca_group_target(
        a.flag0,
        a.flag1,
        a.flag2,
        (&raw mut a.arg0).cast(),
        &raw mut a.arg1,
        (&raw mut a.arg2).cast(),
        &raw mut a.arg3,
        (&raw mut a.arg4).cast(),
        a.index1,
        a.oid1,
        a.flag2,
        err
    )
);
request!(
    Unwrap { arg1: Ptr } | a,
    err | sift_ca_unwrap(a.arg1.cast(), err)
);
request!(
    Fold {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        oid1: u32
    } | a,
    err | sift_ca_fold(
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        a.index0,
        a.oid1,
        err
    )
);
request!(
    Overflow {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_overflow(
        a.flag0,
        &raw mut a.flag1,
        a.flag2,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2,
        err
    )
);
request!(
    Shape {
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_shape(a.arg0.cast(), a.arg1.cast(), err)
);
