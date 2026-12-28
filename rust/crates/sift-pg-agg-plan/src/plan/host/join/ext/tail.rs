use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::inlines::scalar_op;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, operations, pg};
use core::ffi::c_void;
use core::ptr;
pub fn jrnl_vouches(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::int_ptr_ptr_ptr_ptr(
        sift_jrnl_vouches as *mut c_void,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn jrnl_inserted_rows(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::u64_ptr_ptr_ptr_ptr(
        sift_jrnl_inserted_rows as *mut c_void,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn jrnl_changed(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
    value3: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::u32_ptr_ptr_ptr_ptr_u32_bool_ptr(
        sift_jrnl_changed as *mut c_void,
        a,
        b,
        value0,
        value1,
        16384,
        0,
        value3,
    )?)
}
pub fn mem_alloc(a: *mut c_void, b: *mut c_void, value0: u64) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_size_size(
        sift_mem_alloc as *mut c_void,
        a,
        (b) as usize as u64,
        value0,
    )?)
}
#[derive(Debug)]
pub struct ScopeRouteBuildArgs {
    pub a: *mut c_void,
    pub b: *mut c_void,
    pub value0: u64,
    pub value1: u64,
    pub value2: *mut c_void,
    pub value3: *mut c_void,
    pub value4: *mut c_void,
    pub value5: *mut c_void,
}
pub fn scope_route_build(
    ScopeRouteBuildArgs {
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
        value5,
    }: ScopeRouteBuildArgs,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_u32_int_ptr_ptr_ptr_ptr(
        sift_agg_scope_route_build as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
        value5,
    )?)
}
pub fn scope_route_explain_choice(
    a: u64,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    let args = [b, value0, value1, 2];
    ap.u[0] = 7;
    ap.u[1] = 10;
    ap.p[0] = u2p(a);
    ap.p[2] = args.as_ptr().cast_mut().cast();
    operations::scope_exec(&mut ap)?;
    Ok(ap.u[0])
}
#[derive(Debug)]
pub struct ScopeRouteProbeArgs {
    pub a: *mut c_void,
    pub b: *mut c_void,
    pub value0: *mut c_void,
    pub value1: *mut c_void,
    pub value2: *mut c_void,
    pub value3: u64,
    pub value4: u64,
    pub value5: *mut c_void,
    pub value6: *mut c_void,
    pub value7: *mut c_void,
}
pub fn scope_route_probe(
    ScopeRouteProbeArgs {
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
        value5,
        value6,
        value7,
    }: ScopeRouteProbeArgs,
) -> Result<u64, SiftError> {
    Ok({
        let mut ap = SiftApArgs::default();
        let args = [
            b,
            value0,
            value1,
            value2,
            value3 as usize as *mut c_void,
            value4 as usize as *mut c_void,
            value5,
            value6,
            value7,
        ];
        let sc_ops = fd_ptr(a, FD_SIFTSTOREOPS_SCOPE);
        let _ = sc_ops;
        ap.u[0] = 6;
        ap.u[1] = 7;
        ap.p[0] = a;
        ap.p[2] = args.as_ptr().cast_mut().cast();
        operations::scope_exec(&mut ap)?;
        if ap.u[0] != 0 {
            unsafe {
                if !value5.is_null() {
                    *value5.cast::<c_int>() = ap.u[1] as i64 as i32;
                }
                if !value6.is_null() {
                    *value6.cast::<u64>() = ap.u[2];
                }
                if !value7.is_null() {
                    *value7.cast::<u32>() = ap.u[3] as u32;
                }
            }
        }
        ap.u[0]
    })
}
pub fn callback(
    a: *mut c_void,
    b: *mut c_void,
    c: u64,
    inp: &[*mut c_void],
) -> Result<[*mut c_void; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(ptr::null_mut::<c_void>());
    let mut out = [ptr::null_mut::<c_void>(); 4];
    if c == 0 {
        out[0] = invoke::bool_ptr_ptr(a, b, g(0))? as usize as *mut c_void;
    } else if c == 1 {
        out[0] = invoke::bool_ptr_ptr(a, b, g(0))? as usize as *mut c_void;
    } else {
        out = [join_cb(7)?, join_cb(8)?, join_cb(9)?, join_cb(10)?];
    };
    Ok(out)
}
pub fn exists_collect_filter_dims(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr_ptr(
        sift_agg_exists_collect_filter_dims as *mut c_void,
        a,
        b,
        value0,
        value1,
    )?;
    Ok(0)
}
pub fn dim_keys_join(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_agg_dim_keys_join as *mut c_void, a, b)?;
    Ok(0)
}
pub fn spec_collect_params(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_agg_spec_collect_params as *mut c_void, a, b)?;
    Ok(0)
}
pub fn arm_refused_cat(a: *mut c_void, value1: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_u32_u32_ptr(sift_agg_arm_refused_cat as *mut c_void, a, 12, 1, value1)?;
    Ok(0)
}
pub fn spec_free(a: *mut c_void) -> Result<u64, SiftError> {
    crate::plan::host::inlines::sift_agg_spec_free(a)?;
    Ok(0)
}
pub fn pgexpr_item(a: *mut c_void, b: *mut c_void, value0: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr(sift_agg_pgexpr_item as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn arm_refused_rows(a: *mut c_void, value1: u64) -> Result<u64, SiftError> {
    invoke::void_ptr_u32_ptr_f64(
        sift_agg_arm_refused_rows as *mut c_void,
        a,
        12,
        ptr::null_mut(),
        value1,
    )?;
    Ok(0)
}
pub fn unnest_tests_beside(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
    value2: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr_ptr_ptr(
        sift_agg_unnest_tests_beside as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
    )?;
    Ok(0)
}
pub fn unnest_exists_seed(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(sift_agg_unnest_exists_seed as *mut c_void, a, b)?;
    Ok(0)
}
pub fn scope_route_price(a: *mut c_void, b: u64) -> Result<u64, SiftError> {
    invoke::void_ptr_f64(sift_agg_scope_route_price as *mut c_void, a, b)?;
    Ok(0)
}
pub fn scope_route_attach(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_agg_scope_route_attach as *mut c_void, a)?;
    Ok(0)
}
pub fn add_fact_paths(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<u64, SiftError> {
    let fc = join_cb(0)?;
    let fa = join_cb(1)?;
    invoke::void_ptr_ptr_ptr_ptr_ptr_ptr(
        sift_agg_fact_paths as *mut c_void,
        a,
        b,
        value0,
        fc,
        fa,
        value1,
    )?;
    Ok(0)
}
pub fn star_upper_paths(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
    value2: *mut c_void,
    value3: *mut c_void,
    value4: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_ptr(
        sift_agg_star_upper_paths as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
    )?;
    Ok(0)
}
pub fn order_push_paths(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr(sift_agg_order_push_paths as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn plan_rows_scan_price(
    a: *mut c_void,
    b: u64,
    value0: u64,
    value1: *mut c_void,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    let pr = invoke::f64_ptr_f64(sift_agg_plan_rows_scan_price as *mut c_void, a, value0)?;
    invoke::void_ptr_u32_f64_f64_f64_ptr_f64_f64(
        sift_agg_rows_add as *mut c_void,
        a,
        b,
        value0,
        value0,
        pr,
        value1,
        value2,
        value3,
    )?;
    Ok(0)
}
pub fn add_join_path(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<u64, SiftError> {
    let hv = if !value0.is_null() {
        fd_ptr(value0, FD_GROUPPATHEXTRADATA_HAVINGQUAL)
    } else {
        ptr::null_mut::<c_void>()
    };
    crate::plan::rewrites::plan_paths::add_join_path_impl(
        a.cast(),
        b,
        hv,
        value1,
        f64::from_bits(value2),
        f64::from_bits(value3),
        f64::from_bits(value4),
    )?;
    Ok(0)
}
pub fn cscan_rescan(a: *mut c_void) -> Result<u64, SiftError> {
    crate::plan::host::inlines::sift_cscan_rescan(a)?;
    Ok(0)
}
pub fn group_update(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr_ptr(sift_agg_group_update as *mut c_void, a, b, value0, value1)?;
    Ok(0)
}
pub fn group_finish(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_agg_group_finish as *mut c_void, a)?;
    Ok(0)
}
pub fn group_free(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_agg_group_free as *mut c_void, a)?;
    Ok(0)
}
pub fn rescan_child(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_agg_rescan_child as *mut c_void, a, b)?;
    Ok(0)
}
pub fn result_put(a: u64, b: *mut c_void, value0: u64, value1: u64) -> Result<u64, SiftError> {
    invoke::void_u32_ptr_u16_u64(sift_agg_result_put as *mut c_void, a, b, value0, value1)?;
    Ok(0)
}
pub fn exec_begin(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_agg_exec_begin as *mut c_void, a, b)?;
    Ok(0)
}
pub fn order_end(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_agg_order_end as *mut c_void, a)?;
    Ok(0)
}
pub fn exec_reset(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_agg_exec_reset as *mut c_void, a)?;
    Ok(0)
}
pub fn source_enter(a: *mut c_void, b: u64, value0: u64) -> Result<u64, SiftError> {
    invoke::void_ptr_bool_ptr(
        sift_agg_source_enter as *mut c_void,
        a,
        b,
        value0 as usize as *mut c_void,
    )?;
    Ok(0)
}
pub fn asof_close(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_asof_close as *mut c_void, a)?;
    Ok(0)
}
pub fn source_rescan(a: *mut c_void) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    host_op!(ap, join_exec, u = [15], p = [a])?;
    Ok(0)
}
pub fn input_init_table(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_init_table as *mut c_void, a, b)?;
    Ok(0)
}
pub fn input_init_info(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_agg_input_init_info as *mut c_void, a, b)?;
    Ok(0)
}
pub fn gjoin_build(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: u64,
    value2: *mut c_void,
    value3: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_u32_bool_ptr_u32(
        sift_gjoin_build as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        (value3) as usize as u64,
    )?;
    Ok(0)
}
pub fn set_join_filter(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    let cb = join_cb(2)?;
    invoke::void_ptr_ptr_ptr(sift_gjoin_set_filter as *mut c_void, a, cb, b)?;
    Ok(0)
}
pub fn gjoin_build_done(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_gjoin_build_done as *mut c_void, a)?;
    Ok(0)
}
pub fn gjoin_free(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_gjoin_free as *mut c_void, a)?;
    Ok(0)
}
pub fn gjoin_probe(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: u64,
    value2: *mut c_void,
    value3: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_u32_bool_ptr_u32(
        sift_gjoin_probe as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        (value3) as usize as u64,
    )?;
    Ok(0)
}
pub fn source(a: *mut c_void, b: *mut c_void, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);

    let out = [0u64; 4];
    match c {
        0 => {
            invoke::void_ptr_bool_ptr(
                sift_agg_source_enter as *mut c_void,
                a,
                (b) as usize as u64,
                g(0) as usize as *mut c_void,
            )?;
        }
        1 => {
            invoke::void_ptr_ptr(sift_agg_input_init_table as *mut c_void, a, b)?;
        }
        2 => {
            invoke::void_ptr_ptr(sift_agg_input_init_info as *mut c_void, a, b)?;
        }
        3 => {
            invoke::void_ptr_ptr(sift_agg_input_init_rel as *mut c_void, a, b)?;
        }
        4 => {
            let mut ap = SiftApArgs::default();
            host_op!(ap, join_exec, u = [15], p = [a])?;
        }
        5 => {
            invoke::void_ptr(sift_asof_close as *mut c_void, a)?;
        }
        6 => {
            let cb = join_cb(2)?;
            invoke::void_ptr_ptr_ptr(sift_gjoin_set_filter as *mut c_void, a, cb, b)?;
        }
        7 => {
            invoke::void_ptr_ptr_u32_bool_ptr_u32(
                sift_gjoin_build as *mut c_void,
                a,
                b,
                g(0),
                g(1),
                g(2) as usize as *mut c_void,
                g(3),
            )?;
        }
        8 => {
            invoke::void_ptr(sift_gjoin_build_done as *mut c_void, a)?;
        }
        9 => {
            invoke::void_ptr_ptr_u32_bool_ptr_u32(
                sift_gjoin_probe as *mut c_void,
                a,
                b,
                g(0),
                g(1),
                g(2) as usize as *mut c_void,
                g(3),
            )?;
        }
        _ => {
            invoke::void_ptr(sift_gjoin_free as *mut c_void, a)?;
        }
    };
    Ok(out)
}
pub fn dkey_null(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_dkey_null as *mut c_void, a)?;
    Ok(0)
}
pub fn distinct_row_key(
    a: *mut c_void,
    b: u64,
    value0: *mut c_void,
    value1: *mut c_void,
    value2: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_int_ptr_ptr_ptr(
        sift_distinct_row_key as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
    )?;
    Ok(0)
}
pub fn run_parallel_build(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
    value2: *mut c_void,
) -> Result<u64, SiftError> {
    let cb = join_cb(3)?;
    invoke::void_ptr_ptr_ptr_ptr_ptr_ptr(
        sift_jpar_run_build as *mut c_void,
        a,
        b,
        value0,
        cb,
        value1,
        value2,
    )?;
    Ok(0)
}
pub fn jpar_record_stats(a: *mut c_void, b: *mut c_void, value0: u64) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_bool(sift_jpar_record_stats as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn jpar_read_stats(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_jpar_read_stats as *mut c_void, a, b)?;
    Ok(0)
}
pub fn jpar_dsm_init(a: *mut c_void, b: u64, value0: u64) -> Result<u64, SiftError> {
    invoke::void_ptr_u64_int(sift_jpar_dsm_init as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn jpar_dsm_reinit(a: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(sift_jpar_dsm_reinit as *mut c_void, a)?;
    Ok(0)
}
pub fn jpar_finish_stats(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr(sift_jpar_finish_stats as *mut c_void, a, b)?;
    Ok(0)
}
pub fn explain_index(a: *mut c_void, b: u64, value0: u64) -> Result<u64, SiftError> {
    invoke::void_ptr_u32_bool(sift_agg_explain_index as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn explain_with_callback(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr(a, b)?;
    Ok(0)
}
pub fn conn_probe_begin(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: *mut c_void,
    value2: *mut c_void,
    value3: u64,
    value4: *mut c_void,
) -> Result<u64, SiftError> {
    let pb =
        invoke::ptr_ptr_ptr_i16_ptr(sift_conn_probe_begin as *mut c_void, a, b, value0, value1)?;
    invoke::void_ptr_ptr_ptr_u32_ptr(
        sift_conn_probe_batch as *mut c_void,
        pb,
        value2,
        ptr::null_mut(),
        value3,
        value4,
    )?;
    Ok(0)
}
pub fn check_interrupts() -> Result<u64, SiftError> {
    scalar_op(operations::join_exec, &[16])?;
    Ok(0)
}
pub fn mem_assert_within(a: *mut c_void) -> Result<u64, SiftError> {
    #[cfg(feature = "testing")]
    invoke::void_ptr(sift_mem_assert_within as *mut c_void, a)?;
    #[cfg(not(feature = "testing"))]
    let _ = a;
    Ok(0)
}
pub fn explain_join_names(a: *mut c_void, b: u64, value0: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_u32_ptr(sift_agg_explain_join_names as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn explain_groups(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    invoke::void_ptr_ptr_ptr_ptr(
        sift_agg_explain_groups as *mut c_void,
        a,
        b,
        ptr::null_mut(),
        value0,
    )?;
    Ok(0)
}
pub fn scope_route_explain(a: *mut c_void, b: u64, value0: *mut c_void) -> Result<u64, SiftError> {
    invoke::void_ptr_u32_ptr(sift_agg_scope_route_explain as *mut c_void, a, b, value0)?;
    Ok(0)
}
pub fn explain_filter(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    host_op!(ap, join_exec, u = [17], p = [a, b])?;
    Ok(0)
}
pub fn set_plan_input(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: *mut c_void,
) -> Result<u64, SiftError> {
    fd_set_ptr(a, FD_AGGPLAN_PG_INPUT, b);
    fd_set(a, FD_AGGPLAN_CHECK_PATH_AVG, u64::from(value0 != 0));
    fd_set_ptr(a, FD_AGGPLAN_SUB_QUAL, value1);
    Ok(0)
}
pub fn set_plan_key_share(a: *mut c_void, b: u64, value0: u64) -> Result<u64, SiftError> {
    fd_set(a, FD_AGGPLAN_SPEC_KEY_SHARE, b);
    fd_set(
        a,
        FD_AGGPLAN_SPEC_KEY_RUNS,
        f64::from(value0 as i32).to_bits(),
    );
    Ok(0)
}
pub fn set_plan_dead_dimension(
    a: *mut c_void,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    fd_set(a, FD_AGGPLAN_LIFT_ROWS, b);
    fd_set(a, FD_AGGPLAN_DEAD_DIM_IDX, value0);
    fd_set(a, FD_AGGPLAN_DEAD_DIM_STARTUP, value1);
    fd_set(a, FD_AGGPLAN_DEAD_DIM_TOTAL, value2);
    Ok(0)
}
pub fn set_aggplan_elem_rel_fields(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: u64,
) -> Result<u64, SiftError> {
    fd_set_ptr(a, FD_AGGPLAN_ELEM_REL, b);
    fd_set_ptr(a, FD_AGGPLAN_ELEM_MAP, value0);
    fd_set(a, FD_AGGPLAN_ELEM_STREAM, value1);
    Ok(0)
}
pub fn set_aggplan_kexpr_raises_fields(
    a: *mut c_void,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<u64, SiftError> {
    let cur_kr = fd_get(a, FD_AGGPLAN_KEXPR_RAISES);
    let cur_kf = fd_get(a, FD_AGGPLAN_EXT_ON_KEEPS_FACT);
    fd_set(a, FD_AGGPLAN_KEXPR_RAISES, u64::from(cur_kr != 0 || b != 0));
    fd_set(a, FD_AGGPLAN_EXT_NO_FANOUT, u64::from(value0 != 0));
    fd_set(
        a,
        FD_AGGPLAN_EXT_ON_KEEPS_FACT,
        u64::from(cur_kf != 0 || value1 != 0),
    );
    Ok(0)
}
pub fn custom_path(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let m = fd_ptr(a, FD_CUSTOMPATH_METHODS);
    let cp = fd_get(a, FD_CUSTOMPATH_CUSTOM_PATHS);
    let cpr = fd_get(a, FD_CUSTOMPATH_CUSTOM_PRIVATE);
    let fl = fd_get(a, FD_CUSTOMPATH_FLAGS);
    let g5 = snapshot::plan_methods();
    let is_grp = m == g5.group;
    let is_bagg = m == join_cb(19)?;
    let is_join = m == join_cb(17)?;
    let is_sip = m == join_cb(25)?;
    let is_tt = m == join_cb(26)? || m == join_cb(27)?;
    let ap = pg::is_aggregate(a)?;
    Ok([
        u64::from(is_grp)
            | (u64::from(is_bagg) << 1)
            | (u64::from(is_join) << 2)
            | (u64::from(is_sip) << 3)
            | (u64::from(is_tt) << 4)
            | (u64::from(ap != 0) << 5),
        cp,
        cpr,
        fl,
    ])
}
pub fn count(a: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    if a == 2 {
        pg::count_join()?;
    } else {
        pg::ast_check_stack()?;
    };
    Ok(out)
}
pub fn join_dim_quals_raise(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_join_dim_quals_raise as *mut c_void,
        a,
        b,
    )?)
}
pub fn join_rel_raises(a: *mut c_void, b: *mut c_void, value0: u64) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_join_rel_raises as *mut c_void,
        a,
        b,
        value0 as usize as *mut c_void,
    )?)
}
pub fn join_eclasses_raise(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_join_eclasses_raise as *mut c_void,
        a,
        b,
    )?)
}
pub fn join_dim_always_read(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_join_dim_always_read as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn join_path_always_read_first(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr_bool(
        sift_agg_join_path_always_read_first as *mut c_void,
        a,
        b,
        value0,
        0,
    )?)
}
pub fn join_dim_raises(a: u64, b: *mut c_void, value0: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_join_dim_raises as *mut c_void,
        a as usize as *mut c_void,
        b,
        value0,
    )?)
}
pub fn join_memoize_params_may_raise(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_join_memoize_params_may_raise as *mut c_void,
        a,
        b,
    )?)
}
pub fn initplan_of(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        crate::ile::safety_pred::initplan_of as *mut c_void,
        a,
        b,
    )?)
}
pub fn join_fact_probe_quals(a: u64, b: u64) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_agg_join_fact_probe_quals as *mut c_void,
        a as usize as *mut c_void,
        b as usize as *mut c_void,
    )?)
}
pub fn explain_count(
    state: *mut c_void,
    label: &core::ffi::CStr,
    count: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_i64(
        sift_agg_explain_count as *mut c_void,
        state,
        label.as_ptr().cast_mut().cast(),
        count,
    )?;
    Ok(())
}
