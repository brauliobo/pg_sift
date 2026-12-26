#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match op {
        1009 => match a.u[0] {
            0 => {
                tfn(180, sift_xact_touch as *mut c_void, &[])?;
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let cur = g0.p[0];
                if cur != a.p[0] {
                    let _ = mem_op(16, cur, pb_cb(0), cur, 0, 0, 0)?;
                }
                a.p[0] = cur;
            }
            1 => {
                ap.p = a.p;
                ap.u[2] = a.u[1];
                ap.u[3] = a.u[2];
                ap.u[4] = a.u[3];
                ap.i = a.i;
                ap.d = a.d;
                let _ = op_d(1, 0, ap)?;
            }
            2 => {
                let old = mem_op(6, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let nt = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    struct_size(SZ_SIFTREFUSALNOTE),
                    0,
                    0,
                )?;
                let arm = tfn(245, pnstrdup as *mut c_void, &[p2u(a.p[2]), a.u[1]])?;
                let rsn = tfn(245, pnstrdup as *mut c_void, &[p2u(a.p[4]), a.u[2]])?;
                let cand = if a.p[5].is_null() {
                    0
                } else {
                    p2u(mem_op(
                        4,
                        a.p[5],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                    )?)
                };
                let (coid, cam) = (a.u[3], a.u[4]);
                let cname = if coid != 0 {
                    let rn = u2p(tfn(67, get_rel_name as *mut c_void, &[coid])?);
                    if !rn.is_null() {
                        p2u(mem_op(4, rn, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?)
                    } else {
                        0
                    }
                } else {
                    0
                };
                let cam_n = if cam != 0 {
                    let an = u2p(tfn(67, get_am_name as *mut c_void, &[cam])?);
                    if !an.is_null() {
                        p2u(mem_op(4, an, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?)
                    } else {
                        0
                    }
                } else {
                    0
                };
                fd_set_batch(
                    nt,
                    [
                        (FD_SIFTREFUSALNOTE_ARM, arm),
                        (FD_SIFTREFUSALNOTE_SLUG, p2u(a.p[3])),
                        (FD_SIFTREFUSALNOTE_REASON, rsn),
                        (FD_SIFTREFUSALNOTE_CANDIDATE, cand),
                    ],
                );
                fd_set_batch(
                    nt,
                    [
                        (FD_SIFTREFUSALNOTE_CANDIDATE_OID, coid),
                        (FD_SIFTREFUSALNOTE_CANDIDATE_NAME, cname),
                        (FD_SIFTREFUSALNOTE_CANDIDATE_AM, cam_n),
                        (FD_SIFTREFUSALNOTE_CUBE_ORDINAL, a.i[0] as u64),
                    ],
                );
                fd_set_batch(
                    nt,
                    [
                        (FD_SIFTREFUSALNOTE_SCAN_COST, a.d[0].to_bits()),
                        (FD_SIFTREFUSALNOTE_NORMAL_COST, a.d[1].to_bits()),
                        (FD_SIFTREFUSALNOTE_COVERAGE, a.d[2].to_bits()),
                        (FD_SIFTREFUSALNOTE_LINKED_RATIO, a.d[3].to_bits()),
                    ],
                );
                let lst = list_op(0, a.p[1], nt, 0, 0)?.p[0];
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                a.p[0] = lst;
            }
            3 => {
                ap.p = a.p;
                ap.u[2] = a.u[1];
                ap.u[3] = a.u[2];
                let _ = op_d(1, 2, ap)?;
            }
            4 => {
                tfn(
                    209,
                    sift_stats_refusal as *mut c_void,
                    &[a.i[0] as u64, (-1i64) as u64],
                )?;
            }
            5 => {
                tfn(180, sift_xact_touch as *mut c_void, &[])?;
            }
            6 => {
                a.p[0] = u2p(tfn(
                    21,
                    sift_plan_extra_children as *mut c_void,
                    &[p2u(a.p[0])],
                )?)
            }
            7 => a.u[0] = tfn(0, sift_agg_scope_planned as *mut c_void, &[p2u(a.p[0])])?,
            8 => {
                a.u[0] = tfn(
                    0,
                    sift_agg_scope_scan_planned as *mut c_void,
                    &[p2u(a.p[0])],
                )?
            }
            9 => {
                let [rt, pi] = fd_batch(a.p[0], [FD_PLANNEDSTMT_RTABLE, FD_PLANNEDSTMT_PERMINFOS]);
                tfn(2, ExecCheckPermissions as *mut c_void, &[rt, pi, 1])?;
                a.p[0] = u2p(tfn(
                    21,
                    sift_agg_scope_placed as *mut c_void,
                    &[p2u(a.p[0])],
                )?);
            }
            10 => a.u[0] = tfn(62, tuplestore_tuple_count as *mut c_void, &[p2u(a.p[0])])?,
            11 => {
                let p = a.p[0];
                a.u[0] = tfn(0, sift_agg_scope_planned as *mut c_void, &[p2u(p)])?;
                a.p[0] = u2p(tfn(21, sift_agg_scope_unread as *mut c_void, &[p2u(p)])?);
            }
            12 => {
                ap.p[0] = a.p[0];
                let r = op_d(1, 3, ap)?;
                a.p[0] = r.p[0];
                a.p[1] = r.p[1];
            }
            13 => {
                ap.p = a.p;
                ap.u[2] = a.u[1];
                let _ = op_d(1, 4, ap)?;
            }
            14 => {
                let [sl, co] = fd_batch(
                    a.p[0],
                    [FD_SIFTREFUSALNOTE_SLUG, FD_SIFTREFUSALNOTE_CANDIDATE_OID],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(sl),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [co, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            _ => {}
        },
        1010 => match a.u[0] {
            0 => {
                a.p[0] = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    struct_size(SZ_SIFTSCOPESPECS),
                    0,
                    0,
                )?
            }
            1 => {
                let all = a.p[0];
                // SAFETY: `a.p[1]` is a valid `*const SiftRsScopeSpecView`.
                let vw = unsafe { &*a.p[1].cast::<SiftRsScopeSpecView>() };
                let sp = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    struct_size(SZ_SIFTSCOPESPEC),
                    0,
                    0,
                )?;
                let kn = p2u(mem_op(
                    4,
                    vw.key_name.cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?);
                let fk = p2u(mem_op(
                    4,
                    vw.fk.cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?);
                let txt = p2u(mem_op(
                    4,
                    vw.raw_text.cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?);
                fill_scope_rel(fd_addr(sp, FD_SIFTSCOPESPEC_REL), &vw.rel)?;
                let jn = if vw.has_joined {
                    let r = mem_op(
                        1,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        struct_size(SZ_SIFTSCOPEREL),
                        0,
                        0,
                    )?;
                    fill_scope_rel(r, &vw.joined)?;
                    p2u(r)
                } else {
                    0
                };
                let via = if vw.has_via {
                    let r = mem_op(
                        1,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        struct_size(SZ_SIFTSCOPEREL),
                        0,
                        0,
                    )?;
                    fill_scope_rel(r, &vw.via)?;
                    p2u(r)
                } else {
                    0
                };
                fd_set_batch(
                    sp,
                    [
                        (FD_SIFTSCOPESPEC_KEY_NAME, kn),
                        (FD_SIFTSCOPESPEC_FK, fk),
                        (FD_SIFTSCOPESPEC_JOINED, jn),
                        (FD_SIFTSCOPESPEC_VIA, via),
                    ],
                );
                fd_set_batch(
                    sp,
                    [
                        (FD_SIFTSCOPESPEC_COLS, p2u(a.p[2])),
                        (
                            FD_SIFTSCOPESPEC_MAX_MULTIPLICITY,
                            vw.max_multiplicity.to_bits(),
                        ),
                        (FD_SIFTSCOPESPEC_TEXT, txt),
                        (FD_SIFTSCOPESPEC_TEXT, txt),
                    ],
                );
                let n = fd_get(all, FD_SIFTSCOPESPECS_N);
                arr_rw(fd_addr(all, FD_SIFTSCOPESPECS_S), 8, n, true, p2u(sp));
                fd_set(all, FD_SIFTSCOPESPECS_N, n + 1);
            }
            2 => a.p[0] = u2p(tfn(21, sift_scope_am_pairs as *mut c_void, &[p2u(a.p[0])])?),
            3 => {
                let s0 = unsafe { core::ffi::CStr::from_ptr(a.p[0].cast()) }
                    .to_str()
                    .unwrap_or("");
                let s1 = unsafe { core::ffi::CStr::from_ptr(a.p[1].cast()) }
                    .to_str()
                    .unwrap_or("");
                let msg = format!("_scope: {s0} -> {s1}\0");
                a.p[0] = mem_op(
                    4,
                    msg.as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?;
            }
            4 => {
                a.p[0] = u2p(tfn(
                    21,
                    sift_col_options_scope as *mut c_void,
                    &[p2u(a.p[0])],
                )?)
            }
            5 => {
                a.p[0] = u2p(tfn(
                    21,
                    sift_table_scope_option as *mut c_void,
                    &[p2u(a.p[0])],
                )?)
            }
            13 => {
                tfn(31, sift_cache_delete_context as *mut c_void, &[p2u(a.p[0])])?;
                // SAFETY: `a.p[1]` is valid writable slice of `a.u[1]` bytes.
                unsafe { ptr::write_bytes(a.p[1].cast::<u8>(), 0, a.u[1] as usize) };
            }
            14 => {
                tfn(31, sift_cache_register as *mut c_void, &[p2u(a.p[0])])?;
            }
            6..=12 => {
                ap.p = a.p;
                ap.u[2] = a.u[1];
                ap.u[3] = a.u[2];
                ap.i = a.i;
                let r = op_d(2, a.u[0] - 4, ap)?;
                a.p = r.p;
                a.u = r.u;
                a.i = r.i;
            }
            _ => {}
        },
        1011 => match a.u[0] {
            0 => a.u[0] = tfn(1, rel_secured as *mut c_void, &[p2u(a.p[0]), p2u(a.p[1])])?,
            1 => {
                a.u[0] = u64::from(
                    tfn(22, score_exprs as *mut c_void, &[p2u(a.p[0]), p2u(a.p[1])])? != 0,
                )
            }
            2 => {
                let p0 = fd_get(a.p[0], FD_RELOPTINFO_PAGES) as u32 as f64;
                let p1 = fd_get(a.p[1], FD_INDEXOPTINFO_PAGES) as u32 as f64;
                a.i[0] = tfn(
                    210,
                    compute_parallel_worker as *mut c_void,
                    &[
                        p2u(a.p[0]),
                        (-1.0f64).to_bits(),
                        p1.max(p0).to_bits(),
                        a.i[0] as u64,
                    ],
                )? as i64;
            }
            _ => {
                ap.u[0] = 0;
                ap.u[1] = 21;
                ap.p[0] = a.p[1];
                let par = make_node_op(&mut ap)?;
                crate::agg_plan_ffi::ap_host::fd_set_batch(
                    par,
                    [
                        (FD_PATH_PARALLEL_AWARE, 1),
                        (FD_PATH_PARALLEL_SAFE, 1),
                        (FD_PATH_PARALLEL_WORKERS, a.i[0] as u64),
                        (FD_PATH_ROWS, a.d[0].to_bits()),
                    ],
                );
                crate::agg_plan_ffi::ap_host::fd_set_batch(
                    par,
                    [
                        (FD_PATH_STARTUP_COST, a.d[1].to_bits()),
                        (FD_PATH_TOTAL_COST, a.d[2].to_bits()),
                    ],
                );
                let mut pa = SiftApArgs::default();
                pa.u[0] = 1;
                pa.p[0] = a.p[0];
                pa.p[1] = par;
                ap_op(200, &mut pa)?;
            }
        },
        1013 => {
            let q = p2u(a.p[0]);
            a.u[0] = match a.u[0] {
                0 => u64::from(
                    crate::agg_plan_ffi::ap_inlines::sift_pt_run(
                        1,
                        ptr::null_mut(),
                        Some(crate::agg_plan_ffi::ap_inlines::pb_all_rewrite_ext_cb),
                        &[q],
                    )? != 0,
                ),
                1 => u64::from(
                    crate::agg_plan_ffi::ap_inlines::sift_pt_run(2, ptr::null_mut(), None, &[q])?
                        != 0,
                ),
                2 => tfn(0, sift_agg_having_filter_push as *mut c_void, &[q])?,
                3 => tfn(0, sift_agg_distinct_key_presence as *mut c_void, &[q])?,
                4 => tfn(0, sift_agg_cte_lineage_rewrite as *mut c_void, &[q])?,
                5 => tfn(0, sift_agg_inline_laterals as *mut c_void, &[q])?,
                6 => tfn(0, sift_agg_inline_mappings as *mut c_void, &[q])?,
                7 => tfn(0, sift_agg_place_dimension_unnests as *mut c_void, &[q])?,
                8 => tfn(0, sift_agg_flat_decorrelate as *mut c_void, &[q])?,
                9 => tfn(12, sift_agg_mark_join_unnest as *mut c_void, &[q, 1])?,
                10 => tfn(0, sift_agg_exists_lookup_rewrite as *mut c_void, &[q])?,
                11 => tfn(0, sift_agg_invert_parents as *mut c_void, &[q])?,
                12 => tfn(0, sift_agg_left_join_partials as *mut c_void, &[q])?,
                14 => tfn(0, sift_agg_lateral_union as *mut c_void, &[q])?,
                15 => u64::from(
                    crate::agg_plan_ffi::ap_inlines::sift_pt_run(
                        17,
                        ptr::null_mut(),
                        Some(crate::agg_plan_ffi::ap_inlines::pb_shared_reduce_ext_cb),
                        &[q],
                    )? != 0,
                ),
                16 => tfn(0, sift_agg_union_partials as *mut c_void, &[q])?,
                17 => tfn(0, sift_agg_window_cut as *mut c_void, &[q])?,
                18 => tfn(0, sift_agg_first_value_distinct as *mut c_void, &[q])?,
                19 => tfn(0, sift_agg_key_push as *mut c_void, &[q])?,
                20 => tfn(0, sift_agg_pk_strip as *mut c_void, &[q])?,
                22 => tfn(0, sift_agg_distinct_semi_scope as *mut c_void, &[q])?,
                99 => tfn(0, sift_cte_prune_materialized_outputs as *mut c_void, &[q])?,
                _ => 0,
            };
        }
        1014 => match a.u[0] {
            0 => {
                *a = SiftPbLeafArgs {
                    u: [
                        tfn(9, agg_node_has_outer_ref as *mut c_void, &[p2u(a.p[0]), 0])?,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                    ..Default::default()
                }
            }
            1 => {
                *a = SiftPbLeafArgs {
                    u: [
                        tfn(
                            1,
                            sift_cte_planner_replaces as *mut c_void,
                            &[p2u(a.p[0]), 0],
                        )?,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                    ..Default::default()
                }
            }
            2 => {
                let te = ast_op(
                    50,
                    a.p[0],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    a.i[0],
                    0,
                )?
                .p[0];
                if !te.is_null() {
                    let [ex, rj, sgr] = fd_batch(
                        te,
                        [
                            FD_TARGETENTRY_EXPR,
                            FD_TARGETENTRY_RESJUNK,
                            FD_TARGETENTRY_RESSORTGROUPREF,
                        ],
                    );
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(ex),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [1 | (rj << 1), sgr, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            3 => {
                ap.u[0] = 12;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap_op(201, &mut ap)?;
                *a = SiftPbLeafArgs {
                    p: [
                        ap.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            }
            4 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(
                            45,
                            a.p[0],
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            2 | 4 | 8,
                            0,
                        )?
                        .p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            5 => {
                *a = SiftPbLeafArgs {
                    u: [
                        tfn(
                            9,
                            sift_cte_quals_ec_safe as *mut c_void,
                            &[p2u(a.p[0]), a.i[0] as u8 as u64],
                        )?,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                    ..Default::default()
                }
            }
            6 => {
                *a = SiftPbLeafArgs {
                    p: [
                        ast_op(23, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            7 => {
                *a = SiftPbLeafArgs {
                    u: [
                        ast_op(11, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                    ..Default::default()
                }
            }
            8 => {
                *a = SiftPbLeafArgs {
                    u: [
                        tfn(0, sift_cte_inlined as *mut c_void, &[p2u(a.p[0])])?,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                    ..Default::default()
                }
            }
            9 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(tfn(
                            22,
                            sift_cte_folded_query_cached as *mut c_void,
                            &[p2u(a.p[0]), p2u(a.p[1])],
                        )?),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                }
            }
            _ => *a = SiftPbLeafArgs::default(),
        },
        1015 => match a.u[0] {
            0 => {
                let mut oa = SiftApArgs::default();
                oa.u[0] = 7;
                oa.p[0] = c"+".as_ptr().cast_mut().cast();
                oa.u[1] = 1082;
                oa.u[2] = 23;
                ap_op(102, &mut oa)?;
                ap.u[0] = 3;
                ap.u[1] = oa.u[0];
                ap.u[2] = 1082;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.i[0] = 1;
                a.p[0] = make_node_op(&mut ap)?;
            }
            1 => {
                ap.p[0] = a.p[0];
                ap.u[2] = 3;
                let p = op_d(4, 0, ap)?.p[0];
                let [rt, rl, out] = fd_batch(p, [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL, FD_AGGPLAN_OUT]);
                let [parse, pr] =
                    fd_batch(u2p(rt), [FD_PLANNERINFO_PARSE, FD_PLANNERINFO_PARENT_ROOT]);
                let bri = if rl != 0 {
                    fd_get(u2p(rl), FD_RELOPTINFO_BASERESTRICTINFO)
                } else {
                    0
                };
                let oex = if out != 0 {
                    let rtg = fd_get(u2p(out), FD_RELOPTINFO_RELTARGET);
                    if rtg != 0 {
                        fd_get(u2p(rtg), FD_PATHTARGET_EXPRS)
                    } else {
                        0
                    }
                } else {
                    0
                };
                // SAFETY: `a.p[4]` is `*mut [u64; 4]`.
                let o = unsafe { core::slice::from_raw_parts_mut(a.p[4].cast::<u64>(), 4) };
                o[0] = parse;
                o[1] = bri;
                o[2] = oex;
                o[3] = u64::from(pr != 0);
            }
            2 => {
                // SAFETY: `a.p[2]` is `*const [i32; 2]`, `a.p[4]` is `*mut u64`.
                let [i0, i1] = unsafe { [*a.p[2].cast::<i32>(), *a.p[2].cast::<i32>().add(1)] };
                let r = tfn(
                    212,
                    agg_date_in_range as *mut c_void,
                    &[a.u[1], i0 as u64, i1 as u64, 0, a.u[2], a.u[3]],
                )?;
                unsafe { *a.p[4].cast::<u64>() = r };
            }
            3 => {
                let r = tfn(22, agg_append_and_quals as *mut c_void, &[a.u[1], a.u[2]])?;
                unsafe { *a.p[4].cast::<u64>() = r };
            }
            4 => {
                ap.p = a.p;
                ap.u[2] = 0;
                let r = op_d(4, 0, ap)?;
                a.p = r.p;
                a.u = r.u;
            }
            5 => {
                ap.p = a.p;
                ap.u[2] = 1;
                ap.u[3] = a.u[1];
                let _ = op_d(4, 0, ap)?;
            }
            _ => {
                ap.p = a.p;
                ap.u[2] = 2;
                a.u[0] = op_d(4, 0, ap)?.u[0];
            }
        },
        1016 => {
            tfn(
                213,
                sift_shared_reduce_build_ext as *mut c_void,
                &[
                    a.u[1],
                    a.u[2],
                    a.u[3],
                    a.i[0] as u64,
                    p2u(a.p[1]),
                    a.i[1] as u64,
                    p2u(a.p[2]),
                    a.i[2] as u64,
                    p2u(a.p[4]),
                ],
            )?;
        }
        1017 => {
            ap.p = a.p;
            a.p[0] = op_d(1, 8, ap)?.p[0];
        }
        1018 => {
            ap.p[0] = a.p[0];
            ap.u[2] = a.u[0];
            let _ = op_d(4, 6, ap)?;
        }
        1019 => {
            let _ = op_d(1, 5, ap)?;
        }
        1020 => {
            ap.p = a.p;
            ap.u[2] = a.u[0];
            ap.u[3] = a.u[1];
            let r = op_d(4, 1, ap)?;
            a.d[0] = r.d[0];
            a.d[1] = r.d[1];
        }
        _ => {}
    }
    Ok(())
}
