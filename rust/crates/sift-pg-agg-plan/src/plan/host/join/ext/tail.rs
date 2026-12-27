#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{host_op, read_fields, scalar_op};
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn jpg_ext_part(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    macro_rules! join_call {
        ($target:path, $sig:ident, $($index:literal),+) => {
            invoke::call!($target, $sig, a, b, $(g($index)),+)
        };
    }
    let mut out = [0u64; 4];
    match op {
        144 => {
            out[0] = match c {
                0 => join_call!(
                    sift_agg_scope_route_build,
                    ptr_ptr_ptr_u32_int_ptr_ptr_ptr_ptr,
                    0,
                    1,
                    2,
                    3,
                    4,
                    5
                )?,
                1 => join_call!(sift_jrnl_vouches, int_ptr_ptr_ptr_ptr, 0, 1)?,
                2 => join_call!(sift_jrnl_inserted_rows, u64_ptr_ptr_ptr_ptr, 0, 1)?,
                3 => invoke::call!(
                    sift_jrnl_changed,
                    u32_ptr_ptr_ptr_ptr_u32_bool_ptr,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2),
                    0,
                    g(3)
                )?,
                4 => join_call!(sift_mem_alloc, ptr_ptr_size_size, 0)?,
                5 => {
                    let mut ap = SiftApArgs::default();
                    let args = [b, g(0), g(1), g(2)];
                    ap.u[0] = 7;
                    ap.u[1] = 10;
                    ap.p[0] = u2p(a);
                    ap.p[2] = args.as_ptr().cast_mut().cast();
                    operations::scope_exec(&mut ap)?;
                    ap.u[0]
                }
                _ => {
                    let mut ap = SiftApArgs::default();
                    let args = [b, g(0), g(1), g(2), g(3), g(4), g(5), g(6), g(7)];
                    // SiftStoreOps->scope->route_key(b, in[0], in[1], in[2], in[3], in[4], in[5], in[6], in[7])
                    let sc_ops = fd_get(u2p(a), FD_SIFTSTOREOPS_SCOPE);
                    let _ = sc_ops;
                    ap.u[0] = 6;
                    ap.u[1] = 7;
                    ap.p[0] = u2p(a);
                    ap.p[2] = args.as_ptr().cast_mut().cast();
                    operations::scope_exec(&mut ap)?;
                    if ap.u[0] != 0 {
                        // SAFETY: `in[5..=7]` are valid out pointers per caller contract.
                        unsafe {
                            if g(5) != 0 {
                                *u2p(g(5)).cast::<c_int>() = ap.u[1] as i64 as c_int;
                            }
                            if g(6) != 0 {
                                *u2p(g(6)).cast::<u64>() = ap.u[2];
                            }
                            if g(7) != 0 {
                                *u2p(g(7)).cast::<u32>() = ap.u[3] as u32;
                            }
                        }
                    }
                    ap.u[0]
                }
            }
        }
        145 => {
            if c == 0 {
                out[0] = invoke::bool_ptr_ptr(u2p(a), b, g(0))?;
            } else if c == 1 {
                out[0] = invoke::bool_ptr_ptr(u2p(a), b, g(0))?;
            } else {
                out = [
                    p2u(join_cb(7)?),
                    p2u(join_cb(8)?),
                    p2u(join_cb(9)?),
                    p2u(join_cb(10)?),
                ];
            }
        }
        146 => match c {
            0 => {
                join_call!(sift_agg_pgexpr_item, void_ptr_ptr_ptr, 0)?;
            }
            1 => {
                crate::plan::host::inlines::sift_agg_spec_free(u2p(a))?;
            }
            2 => {
                invoke::call!(sift_agg_spec_collect_params, void_ptr_ptr, a, b)?;
            }
            3 => {
                join_call!(sift_agg_arm_refused_cat, void_ptr_u32_u32_ptr, 0, 1)?;
            }
            4 => {
                join_call!(sift_agg_arm_refused_rows, void_ptr_u32_ptr_f64, 0, 1)?;
            }
            5 => {
                invoke::call!(sift_agg_dim_keys_join, void_ptr_ptr, a, b)?;
            }
            6 => {
                join_call!(
                    sift_agg_exists_collect_filter_dims,
                    void_ptr_ptr_ptr_ptr,
                    0,
                    1
                )?;
            }
            7 => {
                join_call!(
                    sift_agg_unnest_tests_beside,
                    void_ptr_ptr_ptr_ptr_ptr,
                    0,
                    1,
                    2
                )?;
            }
            _ => {
                invoke::call!(sift_agg_unnest_exists_seed, bool_ptr_ptr, a, b)?;
            }
        },
        147 => match c {
            0 => {
                let fc = join_cb(0)?;
                let fa = join_cb(1)?;
                invoke::call!(
                    sift_agg_fact_paths,
                    void_ptr_ptr_ptr_ptr_ptr_ptr,
                    a,
                    b,
                    g(0),
                    p2u(fc),
                    p2u(fa),
                    g(1)
                )?;
            }
            1 => {
                let pr = invoke::call!(sift_agg_plan_rows_scan_price, f64_ptr_f64, a, g(0))?;
                invoke::call!(
                    sift_agg_rows_add,
                    void_ptr_u32_f64_f64_f64_ptr_f64_f64,
                    a,
                    b,
                    g(0),
                    g(0),
                    pr,
                    g(1),
                    g(2),
                    g(3)
                )?;
            }
            2 => {
                let hv = if g(0) != 0 {
                    fd_get(u2p(g(0)), FD_GROUPPATHEXTRADATA_HAVINGQUAL)
                } else {
                    0
                };
                invoke::call!(
                    sift_agg_add_join_path,
                    void_ptr_ptr_ptr_ptr_f64_f64_f64,
                    a,
                    b,
                    hv,
                    g(1),
                    g(2),
                    g(3),
                    g(4)
                )?;
            }
            3 => {
                join_call!(
                    sift_agg_star_upper_paths,
                    void_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
                    0,
                    1,
                    2,
                    3,
                    4
                )?;
            }
            4 => {
                invoke::call!(sift_agg_scope_route_price, void_ptr_f64, a, b)?;
            }
            5 => {
                invoke::call!(sift_agg_scope_route_attach, void_ptr, a)?;
            }
            _ => {
                join_call!(sift_agg_order_push_paths, void_ptr_ptr_ptr, 0)?;
            }
        },
        148 => match c {
            0 => {
                join_call!(sift_agg_result_put, void_u32_ptr_u16_u64, 0, 1)?;
            }
            1 => {
                join_call!(sift_agg_group_update, void_ptr_ptr_ptr_ptr, 0, 1)?;
            }
            2 => {
                invoke::call!(sift_agg_group_finish, void_ptr, a)?;
            }
            3 => {
                invoke::call!(sift_agg_group_free, void_ptr, a)?;
            }
            4 => {
                invoke::call!(sift_agg_order_end, void_ptr, a)?;
            }
            5 => {
                invoke::call!(sift_agg_exec_begin, void_ptr_ptr, a, b)?;
            }
            6 => {
                invoke::call!(sift_agg_exec_reset, void_ptr, a)?;
            }
            7 => {
                invoke::call!(sift_agg_rescan_child, void_ptr_ptr, a, b)?;
            }
            _ => {
                crate::plan::host::inlines::sift_cscan_rescan(u2p(a))?;
            }
        },
        149 => match c {
            0 => {
                join_call!(sift_agg_source_enter, void_ptr_bool_ptr, 0)?;
            }
            1 => {
                invoke::call!(sift_agg_input_init_table, void_ptr_ptr, a, b)?;
            }
            2 => {
                invoke::call!(sift_agg_input_init_info, void_ptr_ptr, a, b)?;
            }
            3 => {
                invoke::call!(sift_agg_input_init_rel, void_ptr_ptr, a, b)?;
            }
            4 => {
                let mut ap = SiftApArgs::default();
                host_op!(ap, join_exec, u = [15], p = [u2p(a)])?;
            }
            5 => {
                invoke::call!(sift_asof_close, void_ptr, a)?;
            }
            6 => {
                let cb = join_cb(2)?;
                invoke::call!(sift_gjoin_set_filter, void_ptr_ptr_ptr, a, p2u(cb), b)?;
            }
            7 => {
                join_call!(sift_gjoin_build, void_ptr_ptr_u32_bool_ptr_u32, 0, 1, 2, 3)?;
            }
            8 => {
                invoke::call!(sift_gjoin_build_done, void_ptr, a)?;
            }
            9 => {
                join_call!(sift_gjoin_probe, void_ptr_ptr_u32_bool_ptr_u32, 0, 1, 2, 3)?;
            }
            _ => {
                invoke::call!(sift_gjoin_free, void_ptr, a)?;
            }
        },
        150 => match c {
            0 => {
                join_call!(sift_distinct_row_key, void_ptr_int_ptr_ptr_ptr, 0, 1, 2)?;
            }
            1 => {
                invoke::call!(sift_dkey_null, void_ptr, a)?;
            }
            2 => {
                let cb = join_cb(3)?;
                invoke::call!(
                    sift_jpar_run_build,
                    void_ptr_ptr_ptr_ptr_ptr_ptr,
                    a,
                    b,
                    g(0),
                    p2u(cb),
                    g(1),
                    g(2)
                )?;
            }
            3 => {
                join_call!(sift_jpar_record_stats, void_ptr_ptr_bool, 0)?;
            }
            4 => {
                join_call!(sift_jpar_dsm_init, void_ptr_u64_int, 0)?;
            }
            5 => {
                invoke::call!(sift_jpar_dsm_reinit, void_ptr, a)?;
            }
            6 => {
                invoke::call!(sift_jpar_finish_stats, void_ptr_ptr, a, b)?;
            }
            _ => {
                invoke::call!(sift_jpar_read_stats, void_ptr_ptr, a, b)?;
            }
        },
        151 => match c {
            0 => {
                join_call!(sift_agg_explain_index, void_ptr_u32_bool, 0)?;
            }
            1 => {
                join_call!(sift_agg_explain_count, void_ptr_ptr_i64, 0)?;
            }
            2 => {
                join_call!(sift_agg_explain_join_names, void_ptr_u32_ptr, 0)?;
            }
            3 => {
                invoke::call!(sift_agg_explain_groups, void_ptr_ptr_ptr_ptr, a, b, 0, g(0))?;
            }
            4 => {
                join_call!(sift_agg_scope_route_explain, void_ptr_u32_ptr, 0)?;
            }
            5 => {
                let mut ap = SiftApArgs::default();
                host_op!(ap, join_exec, u = [17], p = [u2p(a), u2p(b)])?;
            }
            6 => {
                let pb = join_call!(sift_conn_probe_begin, ptr_ptr_ptr_i16_ptr, 0, 1)?;
                invoke::call!(
                    sift_conn_probe_batch,
                    void_ptr_ptr_ptr_u32_ptr,
                    pb,
                    g(2),
                    0,
                    g(3),
                    g(4)
                )?;
            }
            #[cfg(feature = "testing")]
            7 => {
                invoke::call!(sift_mem_assert_within, void_ptr, a)?;
            }
            #[cfg(not(feature = "testing"))]
            7 => {}
            8 => {
                let ap = scalar_op(operations::join_exec, &[16])?;
            }
            _ => {
                invoke::void_ptr(u2p(a), b)?;
            }
        },
        152 => match c {
            0 => fd_set_batch(
                u2p(a),
                [
                    (FD_AGGPLAN_ELEM_REL, b),
                    (FD_AGGPLAN_ELEM_MAP, g(0)),
                    (FD_AGGPLAN_ELEM_STREAM, g(1)),
                ],
            ),
            1 => {
                let cur_kr = fd_get(u2p(a), FD_AGGPLAN_KEXPR_RAISES);
                let cur_kf = fd_get(u2p(a), FD_AGGPLAN_EXT_ON_KEEPS_FACT);
                fd_set_batch(
                    u2p(a),
                    [
                        (FD_AGGPLAN_KEXPR_RAISES, u64::from(cur_kr != 0 || b != 0)),
                        (FD_AGGPLAN_EXT_NO_FANOUT, u64::from(g(0) != 0)),
                        (
                            FD_AGGPLAN_EXT_ON_KEEPS_FACT,
                            u64::from(cur_kf != 0 || g(1) != 0),
                        ),
                    ],
                );
            }
            2 => fd_set_batch(
                u2p(a),
                [
                    (FD_AGGPLAN_PG_INPUT, b),
                    (FD_AGGPLAN_CHECK_PATH_AVG, u64::from(g(0) != 0)),
                    (FD_AGGPLAN_SUB_QUAL, g(1)),
                ],
            ),
            3 => fd_set_batch(
                u2p(a),
                [
                    (FD_AGGPLAN_LIFT_ROWS, b),
                    (FD_AGGPLAN_DEAD_DIM_IDX, g(0)),
                    (FD_AGGPLAN_DEAD_DIM_STARTUP, g(1)),
                    (FD_AGGPLAN_DEAD_DIM_TOTAL, g(2)),
                ],
            ),
            _ => fd_set_batch(
                u2p(a),
                [
                    (FD_AGGPLAN_SPEC_KEY_SHARE, b),
                    (FD_AGGPLAN_SPEC_KEY_RUNS, f64::from(g(0) as i32).to_bits()),
                ],
            ),
        },
        153 => {
            read_fields!(
                u2p(a),
                m = FD_CUSTOMPATH_METHODS,
                cp = FD_CUSTOMPATH_CUSTOM_PATHS,
                cpr = FD_CUSTOMPATH_CUSTOM_PRIVATE,
                fl = FD_CUSTOMPATH_FLAGS
            );
            let g5 = crate::plan::host::snapshot::plan_methods();
            let is_grp = m == p2u(g5.group);
            let is_bagg = m == p2u(join_cb(19)?);
            let is_join = m == p2u(join_cb(17)?);
            let is_sip = m == p2u(join_cb(25)?);
            let is_tt = m == p2u(join_cb(26)?) || m == p2u(join_cb(27)?);
            let ap = pg_leaf::is_aggregate(u2p(a))?;
            out = [
                u64::from(is_grp)
                    | (u64::from(is_bagg) << 1)
                    | (u64::from(is_join) << 2)
                    | (u64::from(is_sip) << 3)
                    | (u64::from(is_tt) << 4)
                    | (u64::from(ap != 0) << 5),
                cp,
                cpr,
                fl,
            ];
        }
        154 => {
            if a == 2 {
                pg_leaf::count_join()?;
            } else {
                pg_leaf::ast_check_stack()?;
            }
        }
        155 => {
            if c == 0 {
                out[0] = p2u(pg_leaf::own(u2p(a), u2p(b), u2p(g(0)))?);
            } else {
                pg_leaf::drop_owned(u2p(a))?;
            }
        }
        156 => {
            out[0] = match c {
                0 => invoke::call!(sift_agg_join_dim_quals_raise, bool_ptr_ptr, a, b)?,
                1 => invoke::call!(sift_agg_join_eclasses_raise, bool_ptr_ptr, a, b)?,
                2 => invoke::call!(sift_agg_join_fact_probe_quals, ptr_ptr_ptr, a, b)?,
                3 => join_call!(sift_agg_join_dim_raises, bool_ptr_ptr_ptr, 0)?,
                4 => invoke::call!(sift_agg_join_memoize_params_may_raise, bool_ptr_ptr, a, b)?,
                5 => join_call!(sift_agg_join_rel_raises, bool_ptr_ptr_ptr, 0)?,
                6 => join_call!(
                    sift_agg_join_path_always_read_first,
                    bool_ptr_ptr_ptr_bool,
                    0,
                    1
                )?,
                7 => join_call!(sift_agg_join_dim_always_read, bool_ptr_ptr_ptr, 0)?,
                _ => invoke::call!(initplan_of, ptr_ptr_ptr, a, b)?,
            }
        }
        _ => {}
    }
    Ok(out)
}
