#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::abi::consts::{PVC_RECURSE_AGGREGATES, PVC_RECURSE_WINDOWFUNCS};
use crate::plan::host::inlines::{copy_string, pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match op {
        1009 => match a.u[0] {
            0 => {
                invoke::call!(sift_xact_touch, void)?;
                let g0 = crate::plan::host::snapshot::planner_settings();
                let cur = g0.current_context;
                if cur != a.p[0] {
                    let _ = pg_leaf::on_reset(cur, pb_cb(0), cur)?;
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
                let old = pg_leaf::switch(a.p[0]);
                let nt = pg_leaf::alloc_zero(struct_size(SZ_SIFTREFUSALNOTE))?;
                let arm = invoke::call!(pnstrdup, ptr_ptr_u64, p2u(a.p[2]), a.u[1])?;
                let rsn = invoke::call!(pnstrdup, ptr_ptr_u64, p2u(a.p[4]), a.u[2])?;
                let cand = if a.p[5].is_null() {
                    0
                } else {
                    p2u(copy_string(a.p[5])?)
                };
                let (coid, cam) = (a.u[3], a.u[4]);
                let copy_name = |oid, lookup| -> Result<u64, SiftError> {
                    if oid == 0 {
                        return Ok(0);
                    }
                    let name = u2p(invoke::ptr_u32(lookup, oid)?);
                    if name.is_null() {
                        Ok(0)
                    } else {
                        Ok(p2u(copy_string(name)?))
                    }
                };
                let cname = copy_name(coid, get_rel_name as *mut c_void)?;
                let cam_n = copy_name(cam, get_am_name as *mut c_void)?;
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
                let lst = pg_leaf::append(a.p[1], nt)?;
                let _ = pg_leaf::switch(old);
                a.p[0] = lst;
            }
            3 => {
                ap.p = a.p;
                pack!(ap, u[2] = [a.u[1], a.u[2]]);
                let _ = op_d(1, 2, ap)?;
            }
            4 => {
                invoke::call!(
                    sift_stats_refusal,
                    void_u32_int,
                    a.i[0] as u64,
                    (-1i64) as u64
                )?;
            }
            5 => {
                invoke::call!(sift_xact_touch, void)?;
            }
            6 => {
                a.p[0] = u2p(invoke::call!(
                    sift_plan_extra_children,
                    ptr_ptr,
                    p2u(a.p[0])
                )?)
            }
            7 => a.u[0] = invoke::call!(sift_agg_scope_planned, bool_ptr, p2u(a.p[0]))?,
            8 => a.u[0] = invoke::call!(sift_agg_scope_scan_planned, bool_ptr, p2u(a.p[0]))?,
            9 => {
                let [rt, pi] = fd_batch(a.p[0], [FD_PLANNEDSTMT_RTABLE, FD_PLANNEDSTMT_PERMINFOS]);
                invoke::call!(ExecCheckPermissions, bool_ptr_ptr_bool, rt, pi, 1)?;
                a.p[0] = u2p(invoke::call!(sift_agg_scope_placed, ptr_ptr, p2u(a.p[0]))?);
            }
            10 => a.u[0] = invoke::call!(tuplestore_tuple_count, u64_ptr, p2u(a.p[0]))?,
            11 => {
                let p = a.p[0];
                a.u[0] = invoke::call!(sift_agg_scope_planned, bool_ptr, p2u(p))?;
                a.p[0] = u2p(invoke::call!(sift_agg_scope_unread, ptr_ptr, p2u(p))?);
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
                *a = SiftPbLeafArgs::default().with_p(&[u2p(sl)]).with_u(&[co]);
            }
            _ => {}
        },
        1010 => match a.u[0] {
            0 => a.p[0] = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPESPECS))?,
            1 => {
                let all = a.p[0];
                // SAFETY: `a.p[1]` is a valid `*const SiftRsScopeSpecView`.
                let vw = unsafe { &*a.p[1].cast::<SiftRsScopeSpecView>() };
                let sp = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPESPEC))?;
                let kn = p2u(copy_string(vw.key_name.cast_mut().cast())?);
                let fk = p2u(copy_string(vw.fk.cast_mut().cast())?);
                let txt = p2u(copy_string(vw.raw_text.cast_mut().cast())?);
                fill_scope_rel(fd_addr(sp, FD_SIFTSCOPESPEC_REL), &vw.rel)?;
                let jn = if vw.has_joined {
                    let r = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
                    fill_scope_rel(r, &vw.joined)?;
                    p2u(r)
                } else {
                    0
                };
                let via = if vw.has_via {
                    let r = pg_leaf::alloc_zero(struct_size(SZ_SIFTSCOPEREL))?;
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
                    ],
                );
                let n = fd_get(all, FD_SIFTSCOPESPECS_N);
                arr_rw(fd_addr(all, FD_SIFTSCOPESPECS_S), 8, n, true, p2u(sp));
                fd_set(all, FD_SIFTSCOPESPECS_N, n + 1);
            }
            2 => a.p[0] = u2p(invoke::call!(sift_scope_am_pairs, ptr_ptr, p2u(a.p[0]))?),
            3 => {
                let s0 = unsafe { core::ffi::CStr::from_ptr(a.p[0].cast()) }
                    .to_str()
                    .unwrap_or("");
                let s1 = unsafe { core::ffi::CStr::from_ptr(a.p[1].cast()) }
                    .to_str()
                    .unwrap_or("");
                let msg = format!("_scope: {s0} -> {s1}\0");
                a.p[0] = copy_string(msg.as_ptr().cast_mut().cast())?;
            }
            4 => a.p[0] = u2p(invoke::call!(sift_col_options_scope, ptr_ptr, p2u(a.p[0]))?),
            5 => {
                a.p[0] = u2p(invoke::call!(
                    sift_table_scope_option,
                    ptr_ptr,
                    p2u(a.p[0])
                )?)
            }
            13 => {
                invoke::call!(sift_cache_delete_context, void_ptr, p2u(a.p[0]))?;
                // SAFETY: `a.p[1]` is valid writable slice of `a.u[1]` bytes.
                unsafe { ptr::write_bytes(a.p[1].cast::<u8>(), 0, a.u[1] as usize) };
            }
            14 => {
                invoke::call!(sift_cache_register, void_ptr, p2u(a.p[0]))?;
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
            0 => a.u[0] = invoke::call!(rel_secured, bool_ptr_ptr, p2u(a.p[0]), p2u(a.p[1]))?,
            1 => {
                a.u[0] = u64::from(
                    invoke::call!(score_exprs, ptr_ptr_ptr, p2u(a.p[0]), p2u(a.p[1]))? != 0,
                )
            }
            2 => {
                let p0 = fd_get(a.p[0], FD_RELOPTINFO_PAGES) as u32 as f64;
                let p1 = fd_get(a.p[1], FD_INDEXOPTINFO_PAGES) as u32 as f64;
                a.i[0] = invoke::call!(
                    compute_parallel_worker,
                    int_ptr_f64_f64_int,
                    p2u(a.p[0]),
                    (-1.0f64).to_bits(),
                    p1.max(p0).to_bits(),
                    a.i[0] as u64
                )? as i64;
            }
            _ => {
                let par = pg_leaf::make_or_copy(21, a.p[1])?;
                crate::plan::host::client::fd_set_batch(
                    par,
                    [
                        (FD_PATH_PARALLEL_AWARE, 1),
                        (FD_PATH_PARALLEL_SAFE, 1),
                        (FD_PATH_PARALLEL_WORKERS, a.i[0] as u64),
                        (FD_PATH_ROWS, a.d[0].to_bits()),
                    ],
                );
                crate::plan::host::client::fd_set_batch(
                    par,
                    [
                        (FD_PATH_STARTUP_COST, a.d[1].to_bits()),
                        (FD_PATH_TOTAL_COST, a.d[2].to_bits()),
                    ],
                );
                pg_leaf::add_partial_path(a.p[0], par)?;
            }
        },
        1013 => {
            use crate::plan::{bridge::pt_bridge::PtRestHost, pb::rules_cte};
            use sift_cost::plan_tail::{all_rewrite, shared_reduce};
            let q = p2u(a.p[0]);
            a.u[0] = match a.u[0] {
                0 => u64::from(all_rewrite::run_all_sublink_rewrite(
                    &PtRestHost::new(rules_cte::all_rewrite_ext),
                    q,
                )?),
                1 => u64::from(all_rewrite::run_having_to_where(
                    &PtRestHost::new(|_, _, _, _, _, _, _| Ok([0; 4])),
                    q,
                )?),
                2 => invoke::call!(sift_agg_having_filter_push, bool_ptr, q)?,
                3 => invoke::call!(sift_agg_distinct_key_presence, bool_ptr, q)?,
                4 => invoke::call!(sift_agg_cte_lineage_rewrite, bool_ptr, q)?,
                5 => invoke::call!(sift_agg_inline_laterals, bool_ptr, q)?,
                6 => invoke::call!(sift_agg_inline_mappings, bool_ptr, q)?,
                7 => invoke::call!(sift_agg_place_dimension_unnests, bool_ptr, q)?,
                8 => invoke::call!(sift_agg_flat_decorrelate, bool_ptr, q)?,
                9 => invoke::call!(sift_agg_mark_join_unnest, bool_ptr_bool, q, 1)?,
                10 => invoke::call!(sift_agg_exists_lookup_rewrite, bool_ptr, q)?,
                11 => invoke::call!(sift_agg_invert_parents, bool_ptr, q)?,
                12 => invoke::call!(sift_agg_left_join_partials, bool_ptr, q)?,
                14 => invoke::call!(sift_agg_lateral_union, bool_ptr, q)?,
                15 => u64::from(shared_reduce::run_shared_fact_reduce(
                    &PtRestHost::new(rules_cte::shared_reduce_ext),
                    q,
                )?),
                16 => invoke::call!(sift_agg_union_partials, bool_ptr, q)?,
                17 => invoke::call!(sift_agg_window_cut, bool_ptr, q)?,
                18 => invoke::call!(sift_agg_first_value_distinct, bool_ptr, q)?,
                19 => invoke::call!(sift_agg_key_push, bool_ptr, q)?,
                20 => invoke::call!(sift_agg_pk_strip, bool_ptr, q)?,
                22 => invoke::call!(sift_agg_distinct_semi_scope, bool_ptr, q)?,
                99 => invoke::call!(sift_cte_prune_materialized_outputs, bool_ptr, q)?,
                _ => 0,
            };
        }
        1014 => match a.u[0] {
            0 => {
                *a = SiftPbLeafArgs::default().with_u(&[invoke::call!(
                    agg_node_has_outer_ref,
                    bool_ptr_u32,
                    p2u(a.p[0]),
                    0
                )?])
            }
            1 => {
                *a = SiftPbLeafArgs::default().with_u(&[invoke::call!(
                    sift_cte_planner_replaces,
                    bool_ptr_ptr,
                    p2u(a.p[0]),
                    0
                )?])
            }
            2 => {
                let te = pg_leaf::ast_tle_by_resno(a.p[0], a.i[0]);
                if !te.is_null() {
                    read_fields!(
                        te,
                        ex = FD_TARGETENTRY_EXPR,
                        rj = FD_TARGETENTRY_RESJUNK,
                        sgr = FD_TARGETENTRY_RESSORTGROUPREF
                    );
                    *a = SiftPbLeafArgs::default()
                        .with_p(&[u2p(ex)])
                        .with_u(&[1 | (rj << 1), sgr]);
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            3 => {
                let ap = pg_leaf::sort_expression(a.p[0], a.p[1])?;
                *a = SiftPbLeafArgs::default().with_p(&[ap]);
            }
            4 => {
                *a = SiftPbLeafArgs::default().with_p(&[pull_vars(
                    a.p[0],
                    PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS,
                )?])
            }
            5 => {
                *a = SiftPbLeafArgs::default().with_u(&[invoke::call!(
                    sift_cte_quals_ec_safe,
                    bool_ptr_u8,
                    p2u(a.p[0]),
                    a.i[0] as u8 as u64
                )?])
            }
            6 => *a = SiftPbLeafArgs::default().with_p(&[pg_leaf::ast_ands_implicit(a.p[0])?]),
            7 => *a = SiftPbLeafArgs::default().with_u(&[pg_leaf::ast_window(a.p[0])?]),
            8 => {
                *a = SiftPbLeafArgs::default().with_u(&[invoke::call!(
                    sift_cte_inlined,
                    bool_ptr,
                    p2u(a.p[0])
                )?])
            }
            9 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(invoke::call!(
                    sift_cte_folded_query_cached,
                    ptr_ptr_ptr,
                    p2u(a.p[0]),
                    p2u(a.p[1])
                )?)])
            }
            _ => *a = SiftPbLeafArgs::default(),
        },
        1015 => match a.u[0] {
            0 => {
                let oa = pg_leaf::lookup_operator(1082, 23, 0, c"+".as_ptr().cast_mut().cast())?;
                a.p[0] = pg_leaf::make_op(oa, 1082, 0, a.p[0], a.p[1], 0, 0, 1)?;
            }
            1 => {
                ap.p[0] = a.p[0];
                ap.u[2] = 3;
                let p = op_d(4, 0, ap)?.p[0];
                read_fields!(
                    p,
                    rt = FD_AGGPLAN_ROOT,
                    rl = FD_AGGPLAN_REL,
                    out = FD_AGGPLAN_OUT
                );
                let [parse, pr] =
                    fd_batch(u2p(rt), [FD_PLANNERINFO_PARSE, FD_PLANNERINFO_PARENT_ROOT]);
                let bri = fd_get(u2p(rl), FD_RELOPTINFO_BASERESTRICTINFO);
                let oex = if out != 0 {
                    let rtg = fd_get(u2p(out), FD_RELOPTINFO_RELTARGET);
                    fd_get(u2p(rtg), FD_PATHTARGET_EXPRS)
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
                let r = invoke::call!(
                    agg_date_in_range,
                    bool_ptr_i32_i32_bool_ptr_ptr,
                    a.u[1],
                    i0 as u64,
                    i1 as u64,
                    0,
                    a.u[2],
                    a.u[3]
                )?;
                unsafe { *a.p[4].cast::<u64>() = r };
            }
            3 => {
                let r = invoke::call!(agg_append_and_quals, ptr_ptr_ptr, a.u[1], a.u[2])?;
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
                pack!(ap, u[2] = [1, a.u[1]]);
                let _ = op_d(4, 0, ap)?;
            }
            _ => unreachable!(),
        },
        1017 => {
            ap.p = a.p;
            a.p[0] = op_d(1, 8, ap)?.p[0];
        }
        1018 => {
            pack!(ap, p = [a.p[0]], u[2] = [a.u[0]]);
            let _ = op_d(4, 6, ap)?;
        }
        1019 => {
            let _ = op_d(1, 5, ap)?;
        }
        1020 => {
            ap.p = a.p;
            pack!(ap, u[2] = [a.u[0], a.u[1]]);
            let r = op_d(4, 1, ap)?;
            a.d[0] = r.d[0];
            a.d[1] = r.d[1];
        }
        _ => {}
    }
    Ok(())
}
