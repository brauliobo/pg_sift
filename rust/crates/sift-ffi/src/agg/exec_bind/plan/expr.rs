use sift_pg_agg_exec::host::PlanExprHooks;
pub const PLAN_EXPR: PlanExprHooks = PlanExprHooks {
    sift_rs_acc_wide_overflow_err: crate::agg::plan::expr::acc_wide::sift_rs_acc_wide_overflow_err,
    sift_rs_vcal_date_to_ts: crate::agg::plan::expr::calendar::sift_rs_vcal_date_to_ts,
    sift_rs_vcal_date_trunc: |d, a, n, unit, zone_from, zone_off, chk| {
        crate::agg::plan::expr::calendar::sift_rs_vcal_date_trunc(
            crate::agg::plan::expr::calendar::SiftRsVcalDateTruncArgs {
                d: d.as_mut_ptr(),
                a: a.as_ptr(),
                n,
                unit,
                zone_from: if zone_from.is_empty() { core::ptr::null() } else { zone_from.as_ptr() },
                zone_off: if zone_off.is_empty() { core::ptr::null() } else { zone_off.as_ptr() },
                zone_n: zone_from.len().min(zone_off.len()) as i32,
                chk: chk.as_ptr(),
            },
        )
    },
    sift_rs_vcal_extract: |out, a, is_date, n, field, zone_from, zone_off, chk, special| {
        crate::agg::plan::expr::calendar::sift_rs_vcal_extract(
            crate::agg::plan::expr::calendar::SiftRsVcalExtractArgs {
                out: out.cast(),
                a: a.cast(),
                is_date,
                n,
                field,
                zone_from: if zone_from.is_empty() { core::ptr::null() } else { zone_from.as_ptr() },
                zone_off: if zone_off.is_empty() { core::ptr::null() } else { zone_off.as_ptr() },
                zone_n: zone_from.len().min(zone_off.len()) as i32,
                chk: chk.as_ptr(),
                special: special.as_mut_ptr(),
            },
        )
    },
    vcal_extract_scale: crate::agg::plan::expr::calendar::vcal_extract_scale,
    #[cfg(feature = "host-pg")]
    sift_agg_input_add_text: crate::agg::plan::expr::lower::sift_agg_input_add_text,
    #[cfg(feature = "host-pg")]
    sift_agg_input_add_value: crate::agg::plan::expr::lower::sift_agg_input_add_value,
    #[cfg(feature = "host-pg")]
    sift_agg_input_add_var: crate::agg::plan::expr::lower::sift_agg_input_add_var,
    #[cfg(feature = "host-pg")]
    sift_agg_input_attno: crate::agg::plan::expr::lower::sift_agg_input_attno,
    #[cfg(feature = "host-pg")]
    sift_agg_input_bind: crate::agg::plan::expr::lower::sift_agg_input_bind,
    #[cfg(feature = "host-pg")]
    sift_agg_input_init_rel: crate::agg::plan::expr::lower::sift_agg_input_init_rel,
    #[cfg(feature = "host-pg")]
    sift_agg_input_init_table: crate::agg::plan::expr::lower::sift_agg_input_init_table,
    #[cfg(feature = "host-pg")]
    sift_agg_vec_type: crate::agg::plan::expr::lower::sift_agg_vec_type,
    #[cfg(feature = "host-pg")]
    sift_agg_vexpr_filter: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::expr::lower::sift_agg_vexpr_filter(a0, a1, a2.cast(), a3)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_vexpr_quals: crate::agg::plan::expr::lower::sift_agg_vexpr_quals,
    #[cfg(feature = "host-pg")]
    sift_vn_prefix_of: crate::agg::plan::expr::numeric::sift_vn_prefix_of,
    #[cfg(feature = "host-pg")]
    vx_ext_arith_f32: |o, x, y, c, bk, code, chk, n, f| {
        crate::agg::plan::expr::vector::vx_ext_arith_f32(crate::agg::plan::expr::vector::VxExtArithF32Args {
            o,
            x,
            y,
            c,
            bk,
            code,
            chk: chk.as_ptr(),
            n,
            f,
        })
    },
    #[cfg(feature = "host-pg")]
    vx_ext_arith_i16: |o, x, y, c, bk, code, chk, n, f| {
        crate::agg::plan::expr::vector::vx_ext_arith_i16(crate::agg::plan::expr::vector::VxExtArithI16Args {
            o,
            x,
            y,
            c,
            bk,
            code,
            chk: chk.as_ptr(),
            n,
            f,
        })
    },
    #[cfg(feature = "host-pg")]
    vx_ext_load_str_col: crate::agg::plan::expr::vector::vx_ext_load_str_col,
    #[cfg(feature = "host-pg")]
    vx_ext_load_str_const: crate::agg::plan::expr::vector::vx_ext_load_str_const,
    #[cfg(feature = "host-pg")]
    sift_agg_numeric_from_i128: crate::agg::plan::expr::vector_runtime::sift_agg_numeric_from_i128,
};
