#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::read;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn op_cte_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let w = a.p[1];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        8 => {
            let [uc, sa, fj, ueb, urr, ma, sd, pd] = fd_batch(a.p[0], CTE_WALK_FIELDS);
            let [ml, fn_, sk, hs] = fd_batch(a.p[0], CTE_MATERIALIZATION_FIELDS);
            let fl = uc
                | (sa << 1)
                | (fj << 2)
                | (u64::from(ueb != 0 && urr == 0) << 3)
                | (ma << 4)
                | (u64::from(urr == 0) << 5)
                | (sd << 6)
                | (pd << 7)
                | (ml << 8);
            *a = SiftPbLeafArgs::default()
                .with_u(&[fl])
                .with_i(&[fn_ as i64, sk as i64, hs as i64]);
        }
        10 => {
            if fd_get(a.p[3], FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
                invoke::call!(
                    sift_cte_tag_join_inputs,
                    void_ptr_ptr,
                    p2u(a.p[0]),
                    fd_get(a.p[3], FD_CTEWALK_JOIN_ORIGINS)
                )?;
            }
            invoke::call!(sift_cte_move_readers, void_ptr, p2u(a.p[0]))?;
            a.p[0] = u2p(invoke::hybrid_plan(
                ptr::null_mut(),
                p2u(a.p[0]),
                p2u(a.p[1]),
                a.i[0] as u64,
                p2u(a.p[2]),
            )?);
        }
        11 => {
            let h = u2p(invoke::call!(
                sift_cte_hit_deferred_fences,
                ptr_ptr_int,
                p2u(a.p[0]),
                a.i[0] as u64
            )?);
            *a = SiftPbLeafArgs::default()
                .with_p(&[h])
                .with_i(&[if h.is_null() {
                    0
                } else {
                    crate::plan::host::client::bitmap(h).count() as i64
                }]);
        }
        12 => {
            let mut pq = a.p[2];
            invoke::call!(
                sift_cte_wrap_deferred_fences,
                void_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1])
            )?;
            if a.u[1] != 0 {
                invoke::call!(
                    sift_cte_tag_deferred_fences,
                    void_ptr_ptr,
                    p2u(a.p[0]),
                    p2u(a.p[1])
                )?;
                pq = pg_leaf::ast_copy(a.p[2])?;
                invoke::call!(sift_cte_restore_deferred_fences, void_ptr, p2u(a.p[0]))?;
            }
            let _ = pg_leaf::bms_free(a.p[1])?;
            a.p[0] = pq;
        }
        13 => {
            let df = fd_get(w, FD_CTEWALK_DEFERRED_FENCE_RTES);
            let fn_ = u2p(invoke::call!(
                sift_cte_collect_deferred_fences,
                ptr_ptr_ptr,
                p2u(a.p[0]),
                df
            )?);
            let _ = pg_leaf::free_list(u2p(df))?;
            fd_set(w, FD_CTEWALK_DEFERRED_FENCE_RTES, 0);
            let q = if !fn_.is_null() {
                invoke::call!(sift_cte_tag_deferred_fences, void_ptr_ptr, p2u(fn_), 0)?;
                let cp = pg_leaf::ast_copy(a.p[0])?;
                invoke::call!(sift_cte_restore_deferred_fences, void_ptr, p2u(fn_))?;
                cp
            } else {
                a.p[0]
            };
            *a = SiftPbLeafArgs::default().with_p(&[q, fn_]);
        }
        14 | 22 => {
            let compare = if a.u[0] == 14 {
                sift_cte_same_join_order as *mut c_void
            } else {
                sift_cte_swapped_join_order as *mut c_void
            };
            let origins = fd_get(a.p[2], FD_CTEWALK_JOIN_ORIGINS);
            a.u[0] = invoke::bool_ptr_ptr_ptr(compare, p2u(a.p[0]), p2u(a.p[1]), origins)?;
        }
        15 => {
            a.u[0] = invoke::call!(
                sift_agg_union_scans_safe,
                bool_ptr_ptr_bool,
                p2u(a.p[0]),
                fd_get(w, FD_CTEWALK_UNION_RAISING_RELS),
                u64::from(a.u[1] != 0)
            )?
        }
        16 => {
            invoke::call!(
                sift_cte_tag_join_inputs,
                void_ptr_ptr,
                p2u(a.p[0]),
                fd_get(w, FD_CTEWALK_JOIN_ORIGINS)
            )?;
        }
        17 => a.p[0] = pg_leaf::create_context(a.p[0], a.p[1])?,
        18 => {
            let km = invoke::call!(sift_cte_prepare_filters, ptr_ptr_bool, p2u(a.p[0]), 1)?;
            fd_set(w, FD_CTEWALK_KEEP_MATERIALIZED, km);
            let uc = invoke::call!(
                sift_agg_union_cte_collapse,
                bool_ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(fd_addr(w, FD_CTEWALK_UNION_RAISING_RELS)),
                p2u(fd_addr(w, FD_CTEWALK_UNION_EXACT_BOUNDED))
            )?;
            fd_set(w, FD_CTEWALK_UNION_COLLAPSED, uc);
        }
        19 => {
            let mut vl = ptr::null_mut();
            a.u[0] = invoke::call!(
                sift_cte_resolve_rte_values_rows,
                bool_ptr_ptr_ptr_int_ptr,
                p2u(a.p[0]),
                p2u(a.p[1]),
                p2u(a.p[2]),
                0,
                p2u((&mut vl as *mut *mut c_void).cast())
            )?;
            a.p[0] = vl;
        }
        20 => {
            let [cp, rt, vl] = [a.p[0], a.p[1], a.p[2]];
            let vr = pg_leaf::make_or_copy(2, core::ptr::null_mut())?;
            read_fields!(
                rt,
                ct = FD_RANGETBLENTRY_COLTYPES,
                ctm = FD_RANGETBLENTRY_COLTYPMODS,
                cco = FD_RANGETBLENTRY_COLCOLLATIONS,
                al = FD_RANGETBLENTRY_ALIAS,
                er = FD_RANGETBLENTRY_EREF,
                ifc = FD_RANGETBLENTRY_INFROMCL
            );
            let cpy = |v: u64| -> Result<u64, SiftError> { Ok(p2u(pg_leaf::ast_copy(u2p(v))?)) };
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
            crate::plan::host::client::list_replace(u2p(read::query_rtable(cp as u64)), a.i[0], vr);
        }
        21 => {
            ap.p = a.p;
            ap.i = a.i;
            a.p[0] = op_d(3, 3, ap)?.p[0];
        }

        23 => {
            a.u[0] = invoke::call!(
                sift_cte_fact_has_competing_index,
                bool_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1])
            )?
        }
        24 => {
            let lw = pg_leaf::alloc_zero(struct_size(SZ_CTEWALK))?;
            let km = invoke::call!(sift_cte_prepare_filters, ptr_ptr_bool, p2u(a.p[0]), 1)?;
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
            a.d[0] = f64::from_bits(invoke::call!(
                sift_cte_tuplestore_cost,
                f64_ptr_ptr,
                p2u(a.p[0]),
                fd_get(w, FD_CTEWALK_SHARED_LATERAL_NAMES)
            )?)
        }
        26 => {
            let mut ma: c_int = 0;
            a.u[0] = invoke::call!(
                sift_agg_union_buckets_rewrite,
                bool_ptr_ptr,
                p2u(a.p[0]),
                p2u((&mut ma as *mut c_int).cast())
            )?;
            a.i[0] = i64::from(ma);
        }
        27 => {
            a.p[0] = u2p(invoke::hybrid_plan(
                ptr::null_mut(),
                p2u(a.p[0]),
                p2u(a.p[1]),
                a.i[0] as u64,
                p2u(a.p[2]),
            )?)
        }
        28 => a.u[0] = u64::from(fd_get(a.p[0], FD_QUERY_ROWMARKS) != 0),
        29 => {
            let [ow, cte, wk] = [a.p[0], a.p[1], a.p[2]];
            ap.p[0] = ow;
            ap.p[1] = cte;
            ap.p[2] = wk;
            if op_d(3, 4, ap)?.u[0] == 0
                || crate::plan::host::client::contains_ptr(
                    u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)),
                    cte,
                ) != 0
            {
                a.u[0] = 0;
                return Ok(());
            }
            let oc = u2p(crate::plan::cte::scan::enter_proof_cx_rs(p2u(wk))?);
            read_fields!(
                wk,
                top = FD_CTEWALK_TOP,
                sq = FD_CTEWALK_SAFE_QUERIES,
                fc = FD_CTEWALK_FOLDED_CACHE
            );
            let kd = invoke::call!(
                sift_cte_quiet_dimension,
                u32_ptr_ptr_ptr_ptr_ptr,
                p2u(cte),
                top,
                p2u(ow),
                sq,
                fc
            )?;
            let _ = pg_leaf::switch(oc);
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
            read_fields!(
                w,
                pcx = FD_CTEWALK_PROOF_CX,
                mm = FD_CTEWALK_MEMO,
                km = FD_CTEWALK_KEEP_MATERIALIZED,
                hr = FD_CTEWALK_HOIST_READS,
                fr = FD_CTEWALK_FENCE_RTES
            );
            if pcx != 0 {
                let _ = pg_leaf::delete_context(u2p(pcx))?;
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
            let _ = pg_leaf::free_list(u2p(wq))?;
            fd_set(u2p(mm), FD_SCANMEMO_WITH_QUERIES, 0);
            let _ = pg_leaf::free_list(u2p(km))?;
            if a.u[1] == 0 {
                let mut h: c_int = fd_get(w, FD_CTEWALK_HOISTED) as c_int;
                for i in 0..list_length(u2p(hr)) as i64 {
                    let rd = u2p(list_ptr(u2p(hr), i));
                    read_fields!(
                        rd,
                        ow = FD_CTEREAD_KEY_OWNER,
                        cte = FD_CTEREAD_KEY_CTE,
                        deps = FD_CTEREAD_DEPS
                    );
                    invoke::call!(
                        sift_cte_hoist_in_body_and_deps,
                        void_ptr_ptr_ptr_ptr_ptr,
                        p2u(a.p[0]),
                        ow,
                        cte,
                        deps,
                        p2u((&mut h as *mut c_int).cast())
                    )?;
                }
                fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
                let _ = pg_leaf::free_list(u2p(hr))?;
                fd_set(w, FD_CTEWALK_HOIST_READS, 0);
                for i in 0..list_length(u2p(fr)) as i64 {
                    invoke::call!(
                        sift_cte_wrap_rte_offset_zero,
                        void_ptr,
                        list_ptr(u2p(fr), i)
                    )?;
                }
                let _ = pg_leaf::free_list(u2p(fr))?;
                fd_set(w, FD_CTEWALK_FENCE_RTES, 0);
            }
            ap.p[0] = w;
            let _ = op_d(3, 5, ap)?;
        }
        31 => {
            let aw = pg_leaf::alloc_zero(struct_size(SZ_CTEWALK))?;
            fd_set(aw, FD_CTEWALK_MEMO, fd_get(a.p[0], FD_CTEWALK_MEMO));
            a.p[0] = aw;
        }
        _ => {}
    }
    Ok(())
}

const CTE_WALK_FIELDS: [u16; 8] = [
    FD_CTEWALK_UNION_COLLAPSED,
    FD_CTEWALK_SERIAL_APPEND_NEEDED,
    FD_CTEWALK_FULL_JOIN_ORDER_NEEDED,
    FD_CTEWALK_UNION_EXACT_BOUNDED,
    FD_CTEWALK_UNION_RAISING_RELS,
    FD_CTEWALK_MATERIALIZED_AGG,
    FD_CTEWALK_SCOPE_DIMENSIONS,
    FD_CTEWALK_PLAIN_DIMENSION,
];
const CTE_MATERIALIZATION_FIELDS: [u16; 4] = [
    FD_CTEWALK_MATERIALIZED_LATERAL,
    FD_CTEWALK_FOUND,
    FD_CTEWALK_SCOPE_KEYS,
    FD_CTEWALK_HOISTED,
];
