#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(crate) fn jpg_ext_part(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    inp: &[u64],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    macro_rules! tf {
        ($sig:expr, $fn:expr $(, $arg:expr)*) => {
            try_fn($sig, $fn as *const () as *mut c_void, &[$($arg),*])?[0]
        };
    }
    match op {
        144 => {
            out[0] = match c {
                0 => tf!(
                    105,
                    sift_agg_scope_route_build,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2),
                    g(3),
                    g(4),
                    g(5)
                ),
                1 => tf!(410, sift_jrnl_vouches, a, b, g(0), g(1)),
                2 => tf!(129, sift_jrnl_inserted_rows, a, b, g(0), g(1)),
                3 => tf!(106, sift_jrnl_changed, a, b, g(0), g(1), g(2), 0, g(3)),
                4 => tf!(264, sift_mem_alloc, a, b, g(0)),
                5 => {
                    let mut ap = SiftApArgs::default();
                    let args = [b, g(0), g(1), g(2)];
                    ap.u[0] = 7;
                    ap.u[1] = 10;
                    ap.p[0] = u2p(a);
                    ap.p[2] = args.as_ptr().cast_mut().cast();
                    ap_op(405, &mut ap)?;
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
                    ap_op(405, &mut ap)?;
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
                out[0] = try_fn(1, u2p(a), &[b, g(0)])?[0];
            } else if c == 1 {
                out[0] = try_fn(1, u2p(a), &[b, g(0)])?[0];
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
                tf!(33, sift_agg_pgexpr_item, a, b, g(0));
            }
            1 => {
                crate::agg::plan::host::inlines::sift_agg_spec_free(u2p(a))?;
            }
            2 => {
                tf!(32, sift_agg_spec_collect_params, a, b);
            }
            3 => {
                tf!(145, sift_agg_arm_refused_cat, a, b, g(0), g(1));
            }
            4 => {
                tf!(80, sift_agg_arm_refused_rows, a, b, g(0), g(1));
            }
            5 => {
                tf!(32, sift_agg_dim_keys_join, a, b);
            }
            6 => {
                tf!(34, sift_agg_exists_collect_filter_dims, a, b, g(0), g(1));
            }
            7 => {
                tf!(35, sift_agg_unnest_tests_beside, a, b, g(0), g(1), g(2));
            }
            _ => {
                tf!(1, sift_agg_unnest_exists_seed, a, b);
            }
        },
        147 => match c {
            0 => {
                let fc = join_cb(0)?;
                let fa = join_cb(1)?;
                tf!(36, sift_agg_fact_paths, a, b, g(0), p2u(fc), p2u(fa), g(1));
            }
            1 => {
                let pr = tf!(43, sift_agg_plan_rows_scan_price, a, g(0));
                tf!(
                    107,
                    sift_agg_rows_add,
                    a,
                    b,
                    g(0),
                    g(0),
                    pr,
                    g(1),
                    g(2),
                    g(3)
                );
            }
            2 => {
                let hv = if g(0) != 0 {
                    fd_get(u2p(g(0)), FD_GROUPPATHEXTRADATA_HAVINGQUAL)
                } else {
                    0
                };
                tf!(
                    108,
                    sift_agg_add_join_path,
                    a,
                    b,
                    hv,
                    g(1),
                    g(2),
                    g(3),
                    g(4)
                );
            }
            3 => {
                tf!(
                    109,
                    sift_agg_star_upper_paths,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2),
                    g(3),
                    g(4)
                );
            }
            4 => {
                tf!(136, sift_agg_scope_route_price, a, b);
            }
            5 => {
                tf!(31, sift_agg_scope_route_attach, a);
            }
            _ => {
                tf!(33, sift_agg_order_push_paths, a, b, g(0));
            }
        },
        148 => match c {
            0 => {
                tf!(115, sift_agg_result_put, a, b, g(0), g(1));
            }
            1 => {
                tf!(34, sift_agg_group_update, a, b, g(0), g(1));
            }
            2 => {
                tf!(31, sift_agg_group_finish, a);
            }
            3 => {
                tf!(31, sift_agg_group_free, a);
            }
            4 => {
                tf!(31, sift_agg_order_end, a);
            }
            5 => {
                tf!(32, sift_agg_exec_begin, a, b);
            }
            6 => {
                tf!(31, sift_agg_exec_reset, a);
            }
            7 => {
                tf!(32, sift_agg_rescan_child, a, b);
            }
            _ => {
                crate::agg::plan::host::inlines::sift_cscan_rescan(u2p(a))?;
            }
        },
        149 => match c {
            0 => {
                tf!(146, sift_agg_source_enter, a, b, g(0));
            }
            1 => {
                tf!(32, sift_agg_input_init_table, a, b);
            }
            2 => {
                tf!(32, sift_agg_input_init_info, a, b);
            }
            3 => {
                tf!(32, sift_agg_input_init_rel, a, b);
            }
            4 => {
                let mut ap = SiftApArgs::default();
                ap.u[0] = 15;
                ap.p[0] = u2p(a);
                ap_op(406, &mut ap)?;
            }
            5 => {
                tf!(31, sift_asof_close, a);
            }
            6 => {
                let cb = join_cb(2)?;
                tf!(33, sift_gjoin_set_filter, a, p2u(cb), b);
            }
            7 => {
                tf!(110, sift_gjoin_build, a, b, g(0), g(1), g(2), g(3));
            }
            8 => {
                tf!(31, sift_gjoin_build_done, a);
            }
            9 => {
                tf!(110, sift_gjoin_probe, a, b, g(0), g(1), g(2), g(3));
            }
            _ => {
                tf!(31, sift_gjoin_free, a);
            }
        },
        150 => match c {
            0 => {
                tf!(147, sift_distinct_row_key, a, b, g(0), g(1), g(2));
            }
            1 => {
                tf!(31, sift_dkey_null, a);
            }
            2 => {
                let cb = join_cb(3)?;
                tf!(36, sift_jpar_run_build, a, b, g(0), p2u(cb), g(1), g(2));
            }
            3 => {
                tf!(131, sift_jpar_record_stats, a, b, g(0));
            }
            4 => {
                tf!(125, sift_jpar_dsm_init, a, b, g(0));
            }
            5 => {
                tf!(31, sift_jpar_dsm_reinit, a);
            }
            6 => {
                tf!(32, sift_jpar_finish_stats, a, b);
            }
            _ => {
                tf!(32, sift_jpar_read_stats, a, b);
            }
        },
        151 => match c {
            0 => {
                tf!(132, sift_agg_explain_index, a, b, g(0));
            }
            1 => {
                tf!(130, sift_agg_explain_count, a, b, g(0));
            }
            2 => {
                tf!(72, sift_agg_explain_join_names, a, b, g(0));
            }
            3 => {
                tf!(34, sift_agg_explain_groups, a, b, 0, g(0));
            }
            4 => {
                tf!(72, sift_agg_scope_route_explain, a, b, g(0));
            }
            5 => {
                let mut ap = SiftApArgs::default();
                ap.u[0] = 17;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(406, &mut ap)?;
            }
            6 => {
                let pb = tf!(122, sift_conn_probe_begin, a, b, g(0), g(1));
                tf!(38, sift_conn_probe_batch, pb, g(2), 0, g(3), g(4));
            }
            #[cfg(feature = "testing")]
            7 => {
                tf!(31, sift_mem_assert_within, a);
            }
            #[cfg(not(feature = "testing"))]
            7 => {}
            8 => {
                let mut ap = SiftApArgs::default();
                ap.u[0] = 16;
                ap_op(406, &mut ap)?;
            }
            _ => {
                try_fn(31, u2p(a), &[b])?;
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
            let [m, cp, cpr, fl] = fd_batch(
                u2p(a),
                [
                    FD_CUSTOMPATH_METHODS,
                    FD_CUSTOMPATH_CUSTOM_PATHS,
                    FD_CUSTOMPATH_CUSTOM_PRIVATE,
                    FD_CUSTOMPATH_FLAGS,
                ],
            );
            let mut g5 = SiftApArgs::default();
            g5.u[0] = 5;
            ap_q(10, &mut g5);
            let is_grp = m == p2u(g5.p[0]);
            let is_bagg = m == p2u(join_cb(19)?);
            let is_join = m == p2u(join_cb(17)?);
            let is_sip = m == p2u(join_cb(25)?);
            let is_tt = m == p2u(join_cb(26)?) || m == p2u(join_cb(27)?);
            let mut ap = SiftApArgs::default();
            ap.u[0] = 3;
            ap.i[0] = 12;
            ap.p[0] = u2p(a);
            ap_op(202, &mut ap)?;
            out = [
                u64::from(is_grp)
                    | (u64::from(is_bagg) << 1)
                    | (u64::from(is_join) << 2)
                    | (u64::from(is_sip) << 3)
                    | (u64::from(is_tt) << 4)
                    | (u64::from(ap.u[0] != 0) << 5),
                cp,
                cpr,
                fl,
            ];
        }
        154 => {
            if a == 2 {
                let mut ap = SiftApArgs::default();
                ap.u[0] = 3;
                ap.i[0] = 0;
                ap_op(202, &mut ap)?;
            } else {
                crate::agg::plan::host::client::ast_op(
                    33,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                )?;
            }
        }
        155 => {
            if c == 0 {
                out[0] = p2u(mem_op(14, u2p(a), u2p(b), u2p(g(0)), 0, 0, 0)?);
            } else {
                mem_op(15, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
        }
        156 => {
            out[0] = match c {
                0 => tf!(1, sift_agg_join_dim_quals_raise, a, b),
                1 => tf!(1, sift_agg_join_eclasses_raise, a, b),
                2 => tf!(22, sift_agg_join_fact_probe_quals, a, b),
                3 => tf!(3, sift_agg_join_dim_raises, a, b, g(0)),
                4 => tf!(1, sift_agg_join_memoize_params_may_raise, a, b),
                5 => tf!(3, sift_agg_join_rel_raises, a, b, g(0)),
                6 => tf!(143, sift_agg_join_path_always_read_first, a, b, g(0), g(1)),
                7 => tf!(3, sift_agg_join_dim_always_read, a, b, g(0)),
                _ => tf!(22, initplan_of, a, b),
            }
        }
        _ => {}
    }
    Ok(out)
}
