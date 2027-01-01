use sift_pg_agg_plan::hooks::F1Hooks;
pub const PLAN_F1: F1Hooks = F1Hooks {
    sift_conn_keys_free: |a0| unsafe { crate::f1::conn::sift_conn_keys_free(&mut *a0.cast()) },
    sift_conn_why_name: |why| crate::f1::conn::sift_conn_why_name(why).as_ptr(),
    sift_conn_probe_batch: |run, keys, one| unsafe {
        crate::f1::conn::pg::fill::sift_conn_probe_batch(&mut *run.cast(), keys, &[], one)
    },
    sift_conn_probe_begin: |a0, a1, a2, a3| unsafe {
        crate::f1::conn::pg::fill::sift_conn_probe_begin(sift_pg_base::pg::context(a0), &*a1, a2, &*a3)
            .map_or(core::ptr::null_mut(), |p| core::ptr::from_mut(p).cast())
    },
    sift_col_w128_to_decimal: crate::f1::core::wide::sift_col_w128_to_decimal,
    sift_scope_members: crate::f1::leaf::b3_exports::sift_scope_members,
};
