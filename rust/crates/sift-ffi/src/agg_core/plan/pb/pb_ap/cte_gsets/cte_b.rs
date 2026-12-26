#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn op_cte_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let w = a.p[1];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        8 => {
            let [uc, sa, fj, ueb, urr, ma, sd, pd] = fd_batch(
                a.p[0],
                [
                    FD_CTEWALK_UNION_COLLAPSED,
                    FD_CTEWALK_SERIAL_APPEND_NEEDED,
                    FD_CTEWALK_FULL_JOIN_ORDER_NEEDED,
                    FD_CTEWALK_UNION_EXACT_BOUNDED,
                    FD_CTEWALK_UNION_RAISING_RELS,
                    FD_CTEWALK_MATERIALIZED_AGG,
                    FD_CTEWALK_SCOPE_DIMENSIONS,
                    FD_CTEWALK_PLAIN_DIMENSION,
                ],
            );
            let [ml, fn_, sk, hs] = fd_batch(
                a.p[0],
                [
                    FD_CTEWALK_MATERIALIZED_LATERAL,
                    FD_CTEWALK_FOUND,
                    FD_CTEWALK_SCOPE_KEYS,
                    FD_CTEWALK_HOISTED,
                ],
            );
            let fl = uc
                | (sa << 1)
                | (fj << 2)
                | (u64::from(ueb != 0 && urr == 0) << 3)
                | (ma << 4)
                | (u64::from(urr == 0) << 5)
                | (sd << 6)
                | (pd << 7)
                | (ml << 8);
            *a = SiftPbLeafArgs {
                u: [fl, 0, 0, 0, 0, 0, 0, 0],
                i: [fn_ as i64, sk as i64, hs as i64, 0],
                ..Default::default()
            };
        }
        10 => {
            if fd_get(a.p[3], FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
                tfn(
                    32,
                    sift_cte_tag_join_inputs as *mut c_void,
                    &[p2u(a.p[0]), fd_get(a.p[3], FD_CTEWALK_JOIN_ORIGINS)],
                )?;
            }
            tfn(31, sift_cte_move_readers as *mut c_void, &[p2u(a.p[0])])?;
            a.p[0] = u2p(tfn(
                244,
                ptr::null_mut(),
                &[p2u(a.p[0]), p2u(a.p[1]), a.i[0] as u64, p2u(a.p[2])],
            )?);
        }
        11 => {
            let h = u2p(tfn(
                26,
                sift_cte_hit_deferred_fences as *mut c_void,
                &[p2u(a.p[0]), a.i[0] as u64],
            )?);
            *a = SiftPbLeafArgs {
                p: [
                    h,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                i: [
                    if h.is_null() {
                        0
                    } else {
                        bms_q(1, h, ptr::null(), 0) as i64
                    },
                    0,
                    0,
                    0,
                ],
                ..Default::default()
            };
        }
        12 => {
            let mut pq = a.p[2];
            tfn(
                32,
                sift_cte_wrap_deferred_fences as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?;
            if a.u[1] != 0 {
                tfn(
                    32,
                    sift_cte_tag_deferred_fences as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1])],
                )?;
                pq = ast_op(20, a.p[2], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                tfn(
                    31,
                    sift_cte_restore_deferred_fences as *mut c_void,
                    &[p2u(a.p[0])],
                )?;
            }
            let _ = bms_op(11, a.p[1], ptr::null_mut(), 0, 0)?;
            a.p[0] = pq;
        }
        13 => {
            let df = fd_get(w, FD_CTEWALK_DEFERRED_FENCE_RTES);
            let fn_ = u2p(tfn(
                22,
                sift_cte_collect_deferred_fences as *mut c_void,
                &[p2u(a.p[0]), df],
            )?);
            let _ = list_op(28, u2p(df), ptr::null_mut(), 0, 0)?;
            fd_set(w, FD_CTEWALK_DEFERRED_FENCE_RTES, 0);
            let q = if !fn_.is_null() {
                tfn(
                    32,
                    sift_cte_tag_deferred_fences as *mut c_void,
                    &[p2u(fn_), 0],
                )?;
                let cp = ast_op(20, a.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                tfn(
                    31,
                    sift_cte_restore_deferred_fences as *mut c_void,
                    &[p2u(fn_)],
                )?;
                cp
            } else {
                a.p[0]
            };
            *a = SiftPbLeafArgs {
                p: [
                    q,
                    fn_,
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
        14 => {
            a.u[0] = tfn(
                3,
                sift_cte_same_join_order as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    fd_get(a.p[2], FD_CTEWALK_JOIN_ORIGINS),
                ],
            )?
        }
        15 => {
            a.u[0] = tfn(
                2,
                sift_agg_union_scans_safe as *mut c_void,
                &[
                    p2u(a.p[0]),
                    fd_get(w, FD_CTEWALK_UNION_RAISING_RELS),
                    u64::from(a.u[1] != 0),
                ],
            )?
        }
        16 => {
            tfn(
                32,
                sift_cte_tag_join_inputs as *mut c_void,
                &[p2u(a.p[0]), fd_get(w, FD_CTEWALK_JOIN_ORIGINS)],
            )?;
        }
        17 => a.p[0] = mem_op(13, a.p[0], a.p[1], ptr::null_mut(), 0, 0, 0)?,
        18 => {
            let km = tfn(
                23,
                sift_cte_prepare_filters as *mut c_void,
                &[p2u(a.p[0]), 1],
            )?;
            fd_set(w, FD_CTEWALK_KEEP_MATERIALIZED, km);
            let uc = tfn(
                3,
                sift_agg_union_cte_collapse as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(fd_addr(w, FD_CTEWALK_UNION_RAISING_RELS)),
                    p2u(fd_addr(w, FD_CTEWALK_UNION_EXACT_BOUNDED)),
                ],
            )?;
            fd_set(w, FD_CTEWALK_UNION_COLLAPSED, uc);
        }
        19 => {
            let mut vl = ptr::null_mut();
            a.u[0] = tfn(
                225,
                sift_cte_resolve_rte_values_rows as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    p2u(a.p[2]),
                    0,
                    p2u((&mut vl as *mut *mut c_void).cast()),
                ],
            )?;
            a.p[0] = vl;
        }
        20 => {
            let [cp, rt, vl] = [a.p[0], a.p[1], a.p[2]];
            ap.u[1] = 2; // RangeTblEntry
            let vr = make_node_op(&mut ap)?;
            let [ct, ctm, cco, al, er, ifc] = fd_batch(
                rt,
                [
                    FD_RANGETBLENTRY_COLTYPES,
                    FD_RANGETBLENTRY_COLTYPMODS,
                    FD_RANGETBLENTRY_COLCOLLATIONS,
                    FD_RANGETBLENTRY_ALIAS,
                    FD_RANGETBLENTRY_EREF,
                    FD_RANGETBLENTRY_INFROMCL,
                ],
            );
            let cpy = |v: u64| -> Result<u64, SiftError> {
                Ok(p2u(ast_op(
                    20,
                    u2p(v),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                )?
                .p[0]))
            };
            fd_set_batch(
                vr,
                [
                    (FD_RANGETBLENTRY_RTEKIND, 5),
                    (FD_RANGETBLENTRY_VALUES_LISTS, p2u(vl)),
                    (FD_RANGETBLENTRY_COLTYPES, cpy(ct)?),
                    (FD_RANGETBLENTRY_COLTYPMODS, cpy(ctm)?),
                ],
            );
            fd_set_batch(
                vr,
                [
                    (FD_RANGETBLENTRY_COLCOLLATIONS, cpy(cco)?),
                    (FD_RANGETBLENTRY_ALIAS, cpy(al)?),
                    (FD_RANGETBLENTRY_EREF, cpy(er)?),
                    (FD_RANGETBLENTRY_INFROMCL, ifc),
                ],
            );
            list_q(4, u2p(fd_get(cp, FD_QUERY_RTABLE)), a.i[0], vr, 0);
        }
        21 => {
            ap.p = a.p;
            ap.i = a.i;
            a.p[0] = op_d(3, 3, ap)?.p[0];
        }
        22 => {
            a.u[0] = tfn(
                3,
                sift_cte_swapped_join_order as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    fd_get(a.p[2], FD_CTEWALK_JOIN_ORIGINS),
                ],
            )?
        }
        23 => {
            a.u[0] = tfn(
                1,
                sift_cte_fact_has_competing_index as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?
        }
        24 => {
            let lw = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                struct_size(SZ_CTEWALK),
                0,
                0,
            )?;
            let km = tfn(
                23,
                sift_cte_prepare_filters as *mut c_void,
                &[p2u(a.p[0]), 1],
            )?;
            fd_set_batch(
                lw,
                [
                    (FD_CTEWALK_MEMO, p2u(a.p[1])),
                    (FD_CTEWALK_JOIN_ORIGINS, p2u(a.p[2])),
                    (FD_CTEWALK_SHARE_LATERAL, 1),
                    (FD_CTEWALK_KEEP_MATERIALIZED, km),
                ],
            );
            a.p[0] = lw;
        }
        25 => {
            a.d[0] = f64::from_bits(tfn(
                42,
                sift_cte_tuplestore_cost as *mut c_void,
                &[p2u(a.p[0]), fd_get(w, FD_CTEWALK_SHARED_LATERAL_NAMES)],
            )?)
        }
        26 => {
            let mut ma: c_int = 0;
            a.u[0] = tfn(
                1,
                sift_agg_union_buckets_rewrite as *mut c_void,
                &[p2u(a.p[0]), p2u((&mut ma as *mut c_int).cast())],
            )?;
            a.i[0] = i64::from(ma);
        }
        27 => {
            a.p[0] = u2p(tfn(
                244,
                ptr::null_mut(),
                &[p2u(a.p[0]), p2u(a.p[1]), a.i[0] as u64, p2u(a.p[2])],
            )?)
        }
        28 => a.u[0] = u64::from(fd_get(a.p[0], FD_QUERY_ROWMARKS) != 0),
        29 => {
            let [ow, cte, wk] = [a.p[0], a.p[1], a.p[2]];
            ap.p[0] = ow;
            ap.p[1] = cte;
            ap.p[2] = wk;
            if op_d(3, 4, ap)?.u[0] == 0
                || list_q(6, u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)), 0, cte, 0) != 0
            {
                a.u[0] = 0;
                return Ok(());
            }
            let oc = u2p(tfn(21, sift_cte_enter_proof_cx as *mut c_void, &[p2u(wk)])?);
            let [top, sq, fc] = fd_batch(
                wk,
                [
                    FD_CTEWALK_TOP,
                    FD_CTEWALK_SAFE_QUERIES,
                    FD_CTEWALK_FOLDED_CACHE,
                ],
            );
            let kd = tfn(
                139,
                sift_cte_quiet_dimension as *mut c_void,
                &[p2u(cte), top, p2u(ow), sq, fc],
            )?;
            let _ = mem_op(6, oc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            if kd == 0 {
                a.u[0] = 0;
                return Ok(());
            }
            fd_set(wk, FD_CTEWALK_SCOPE_DIMENSIONS, 1);
            if a.u[1] != 0 {
                if kd == 1 {
                    fd_set(wk, FD_CTEWALK_PLAIN_DIMENSION, 1);
                }
                fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
                fd_set(
                    wk,
                    FD_CTEWALK_FOUND,
                    (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                );
            }
            a.u[0] = 1;
        }
        30 => {
            let [pcx, mm, km, hr, fr] = fd_batch(
                w,
                [
                    FD_CTEWALK_PROOF_CX,
                    FD_CTEWALK_MEMO,
                    FD_CTEWALK_KEEP_MATERIALIZED,
                    FD_CTEWALK_HOIST_READS,
                    FD_CTEWALK_FENCE_RTES,
                ],
            );
            if pcx != 0 {
                let _ = mem_op(10, u2p(pcx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            fd_set_batch(
                w,
                [
                    (FD_CTEWALK_PROOF_CX, 0),
                    (FD_CTEWALK_FOLDED_CACHE, 0),
                    (FD_CTEWALK_KEEP_MATERIALIZED, 0),
                ],
            );
            let wq = fd_get(u2p(mm), FD_SCANMEMO_WITH_QUERIES);
            let _ = list_op(28, u2p(wq), ptr::null_mut(), 0, 0)?;
            fd_set(u2p(mm), FD_SCANMEMO_WITH_QUERIES, 0);
            let _ = list_op(28, u2p(km), ptr::null_mut(), 0, 0)?;
            if a.u[1] == 0 {
                let mut h: c_int = fd_get(w, FD_CTEWALK_HOISTED) as c_int;
                for i in 0..list_q(0, u2p(hr), 0, ptr::null_mut(), 0) as i64 {
                    let rd = u2p(list_q(1, u2p(hr), i, ptr::null_mut(), 0));
                    let [ow, cte, deps] = fd_batch(
                        rd,
                        [FD_CTEREAD_KEY_OWNER, FD_CTEREAD_KEY_CTE, FD_CTEREAD_DEPS],
                    );
                    tfn(
                        35,
                        sift_cte_hoist_in_body_and_deps as *mut c_void,
                        &[
                            p2u(a.p[0]),
                            ow,
                            cte,
                            deps,
                            p2u((&mut h as *mut c_int).cast()),
                        ],
                    )?;
                }
                fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
                let _ = list_op(28, u2p(hr), ptr::null_mut(), 0, 0)?;
                fd_set(w, FD_CTEWALK_HOIST_READS, 0);
                for i in 0..list_q(0, u2p(fr), 0, ptr::null_mut(), 0) as i64 {
                    tfn(
                        31,
                        sift_cte_wrap_rte_offset_zero as *mut c_void,
                        &[list_q(1, u2p(fr), i, ptr::null_mut(), 0)],
                    )?;
                }
                let _ = list_op(28, u2p(fr), ptr::null_mut(), 0, 0)?;
                fd_set(w, FD_CTEWALK_FENCE_RTES, 0);
            }
            ap.p[0] = w;
            let _ = op_d(3, 5, ap)?;
        }
        31 => {
            let aw = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                struct_size(SZ_CTEWALK),
                0,
                0,
            )?;
            fd_set(aw, FD_CTEWALK_MEMO, fd_get(a.p[0], FD_CTEWALK_MEMO));
            a.p[0] = aw;
        }
        _ => {}
    }
    Ok(())
}
