#![allow(unused_imports)]
use super::*;
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::{host_op, pack};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

fn star_join_parts() -> u64 {
    crate::plan::host::snapshot::store_settings().block_limits >> 32
}

pub fn star_leaves_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [sub, i1, ..] = io.i;
    let [a0, a1, a2, a3, a4, _] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        0 => scan_state(io, 0),
        1 => {
            let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
            match i1 {
                2 => {
                    let rd = fd_get(u2p(a0), FD_INDEXSCANSTATE_ISS_RELATIONDESC);
                    let [iob, iqo, qual, idx] = fd_batch(pl, INDEX_QUALS_FIELDS);
                    if rd == 0 || iob != 0 {
                        return Ok(0);
                    }
                    io.out[1..4].copy_from_slice(&[iqo, qual, idx]);
                    Ok(rd)
                }
                3 => {
                    let [bmo, qual] =
                        fd_batch(pl, [FD_BITMAPHEAPSCAN_BITMAPQUALORIG, FD_PLAN_QUAL]);
                    io.out[1..3].copy_from_slice(&[bmo, qual]);
                    Ok(fd_get(u2p(a0), FD_PLANSTATE_LEFTTREE))
                }
                4 => {
                    let rd = fd_get(u2p(a0), FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC);
                    let [iob, itl, iq, rq] = fd_batch(pl, INDEX_ONLY_QUALS_FIELDS);
                    if rd == 0 || iob != 0 {
                        return Ok(0);
                    }
                    io.out[1..4].copy_from_slice(&[itl, iq, rq]);
                    Ok(rd)
                }
                _ => Ok(fd_get(pl, FD_PLAN_QUAL)),
            }
        }
        2 => {
            pack!(ap, p = [u2p(a0)], i = [1]);
            let r = op_e(operations::star_exec, 2, ap)?;
            io.out[1..3].copy_from_slice(&[p2u(r.p[0]), r.u[1]]);
            Ok(r.u[0])
        }
        3 => {
            let tuple_attr = inspect::tuple_attr(u2p(a1), i1 - 1);
            let v = pg_leaf::make_var(
                1,
                i1,
                tuple_attr.ty,
                tuple_attr.typmod as i64,
                tuple_attr.collation,
                0,
            )?;
            invoke::call!(sift_agg_input_add_value, int_ptr_ptr, a0, p2u(v))
        }
        4 => match i1 {
            0 => {
                let ops =
                    invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, a0, u64::from(a1 != 0))?;
                if ops == 0 {
                    return Ok(0);
                }
                let nm = fd_get(u2p(ops), FD_SIFTSTOREOPS_NAME);
                io.out[1] = u64::from(
                    nm != 0 && unsafe { CStr::from_ptr(u2p(nm).cast()) }.to_bytes() == b"f1",
                );
                Ok(1)
            }
            1 => {
                let ap = pg_leaf::index_open(a0, 1)?;
                let ix = ap;
                let mut r2 = SiftApArgs::default();
                r2.p[0] = ix;
                r2.i[0] = 2;
                let r = op_e(operations::star_exec, 2, r2)?;
                io.out[1] = r.u[2];
                Ok(p2u(ix))
            }
            2 => invoke::call!(sift_agg_input_init_rel, void_ptr_ptr, a2, a3).map(|_| 0),
            3 => invoke::call!(sift_agg_input_init_table, void_ptr_ptr, a2, a3).map(|_| 0),
            4 => {
                pg_leaf::index_close(u2p(a2), 1)?;
                Ok(0)
            }
            _ => {
                pg_leaf::table_close(u2p(a2), 1)?;
                Ok(0)
            }
        },
        5 => {
            let opened = if a1 != 0 {
                pg_leaf::table_open(a0, 1)?
            } else {
                pg_leaf::index_open(a0, 1)?
            };
            let r = opened;
            let snap = fd_get(u2p(a2), FD_ESTATE_ES_SNAPSHOT);
            invoke::call!(
                sift_agg_source_enter,
                void_ptr_bool_ptr,
                p2u(r),
                u64::from(a1 != 0),
                snap
            )?;
            io.out[1] = invoke::call!(sift_agg_rel_open, ptr_ptr_ptr_ptr_bool, a2, a3, a4, 0)?;
            Ok(p2u(r))
        }
        6 => {
            let atts = pg_leaf::ast_varattnos(u2p(a0), a1)?;
            Ok(p2u(if a2 != 0 {
                pg_leaf::bms_add_members(u2p(a2), atts)?
            } else {
                atts
            }))
        }
        7 => {
            let ap = pg_leaf::index_predicate(u2p(a0))?;
            Ok(p2u(ap))
        }
        8 => {
            let ap = pg_leaf::relation_indexes(u2p(a0))?;
            Ok(p2u(ap))
        }
        9 => Ok(crate::plan::host::client::list_oid(u2p(a0), i1)),
        10 => {
            let relation_info = inspect::relation_info(u2p(a0));
            Ok(relation_info.oid)
        }
        11 => invoke::call!(sift_agg_input_bind, void_ptr_ptr, a0, a1).map(|_| 0),
        12 => {
            host_op!(ap, join_exec, u = [14], p = [u2p(a0), u2p(a1)])?;
            Ok(ap.u[0])
        }
        13 => {
            host_op!(ap, join_exec, u = [15, a1, a2], p = [u2p(a0)], i = [1])?;
            Ok(0)
        }
        14 => {
            host_op!(ap, join_exec, u = [15], p = [u2p(a0)])?;
            Ok(0)
        }
        15 => Ok(fd_get(u2p(a0), FD_PLANSTATE_STATE)),
        16 => Ok(fd_get(u2p(a0), FD_ESTATE_ES_PARAM_LIST_INFO)),
        17 => Ok(fd_get(
            u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN)),
            FD_INDEXONLYSCAN_INDEXID,
        )),
        _ => Ok(fd_get(u2p(a0), FD_ESTATE_ES_QUERY_CXT)),
    }
}

pub fn star_run_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [sub, i1, ..] = io.i;
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        0 => {
            pack!(
                ap,
                p = [a0, a2, a3, a5].map(u2p),
                u[1] = [a1, a4],
                i = [4, i1]
            );
            Ok(op_e(operations::star_exec, 2, ap)?.u[0])
        }
        1 => {
            if i1 == 0 {
                let [context, slot, copy, scan] = lazy::first_row(u2p(a0), u2p(a1))?;
                io.out[1..4].copy_from_slice(&[p2u(slot), p2u(copy), p2u(scan)]);
                return Ok(p2u(context));
            }
            pack!(ap, p = [u2p(a0), u2p(a1)], i = [13, i1]);
            let r = op_e(operations::star_exec, 3, ap)?;
            if i1 == 1 {
                Ok(r.u[0])
            } else {
                io.out[1] = p2u(r.p[0]);
                Ok(0)
            }
        }
        2 => match i1 {
            0 => {
                let [qcx, css] = fd_batch(u2p(a0), [FD_SIFTAGGSTARRUN_QCX, FD_SIFTAGGSTARRUN_CSS]);
                let old = pg_leaf::switch(u2p(qcx));
                let pl = u2p(fd_get(u2p(css), FD_PLANSTATE_PLAN));
                let es = fd_get(u2p(css), FD_PLANSTATE_STATE);
                let cp = crate::plan::host::client::list_ptr(
                    u2p(fd_get(pl, FD_CUSTOMSCAN_CUSTOM_PLANS)),
                    a1 as i64,
                );
                let ap = pg_leaf::init_node(u2p(cp), u2p(es), 0)?;
                let ps = ap;
                let cps = u2p(fd_get(u2p(css), FD_CUSTOMSCANSTATE_CUSTOM_PS));
                let nw = pg_leaf::append(cps, ps)?;
                fd_set(u2p(css), FD_CUSTOMSCANSTATE_CUSTOM_PS, p2u(nw));
                let _ = pg_leaf::switch(old);
                Ok(p2u(ps))
            }
            1 => {
                let css = fd_get(u2p(a0), FD_SIFTAGGSTARRUN_CSS);
                Ok(fd_get(u2p(css), FD_CUSTOMSCANSTATE_CUSTOM_PS))
            }
            2..=5 => {
                let pss = fd_addr(u2p(a0), FD_SIFTAGGSTARRUN_PS);
                let ps = arr_rw(pss, 8, a1, false, 0);
                if ps == 0 {
                    return Ok(0);
                }
                match i1 {
                    2 => Ok(u64::from(fd_get(u2p(ps), FD_PLANSTATE_CHGPARAM) != 0)),
                    3 => {
                        let [es, pl] = fd_batch(u2p(ps), [FD_PLANSTATE_STATE, FD_PLANSTATE_PLAN]);
                        let pst = fd_get(u2p(es), FD_ESTATE_ES_PLANNEDSTMT);
                        Ok(u64::from(
                            invoke::call!(sift_agg_subplan_is_quiet, bool_ptr_ptr, pst, pl)? == 0,
                        ))
                    }
                    4 => {
                        let pl = fd_get(u2p(ps), FD_PLANSTATE_PLAN);
                        Ok(fd_get(u2p(pl), FD_PLAN_TOTAL_COST))
                    }
                    _ => {
                        let pl = fd_get(u2p(ps), FD_PLANSTATE_PLAN);
                        if pl == 0 {
                            return Ok(0);
                        }
                        let [pw, pr] = fd_batch(u2p(pl), [FD_PLAN_PLAN_WIDTH, FD_PLAN_PLAN_ROWS]);
                        io.out[1] = (pw as i64).max(0) as u64;
                        Ok(pr)
                    }
                }
            }
            _ => {
                fd_set(u2p(a1), FD_SIFTAGGPIPE_HELD, a2 & 0xFFFF_FFFF);
                Ok(0)
            }
        },
        3 => match i1 {
            0 => invoke::call!(sift_star_shape_of, void_ptr_int_u64_ptr, a0, a1, a2, a3).map(|_| 0),
            1 => invoke::call!(sift_star_dim_free, void_ptr, a0).map(|_| 0),
            2 => invoke::call!(sift_star_dim_finish, void_ptr, a0).map(|_| 0),
            3 => invoke::call!(sift_star_dim_add, bool_ptr_ptr, a0, a1),
            4 => invoke::call!(sift_star_dim_add_key, bool_ptr_ptr, a0, a1),
            5 => Ok(crate::plan::host::inlines::sift_star_dim_peak_extra(u2p(
                a0,
            ))),
            6 => Ok(u64::from(
                crate::plan::host::inlines::sift_star_dense_shape(u2p(a0)),
            )),
            7 => invoke::call!(
                sift_star_take_row,
                bool_ptr_int_ptr_ptr_bool_ptr,
                a0,
                a1,
                a2,
                a3,
                u64::from(a4 != 0),
                a5
            ),
            8 => invoke::call!(sift_star_intersect_empty, bool_ptr, a0),
            _ => {
                // SAGG_SRC_ATTR == 0, SAGG_SRC_ELEM == 2
                let src = if a1 != 0 { 0u64 } else { 2u64 };
                if a1 != 0 {
                    invoke::call!(
                        sift_star_intersect_pushes,
                        int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr,
                        a0,
                        src,
                        1,
                        a2,
                        a3,
                        a4,
                        a5,
                        io.i[2] as u64
                    )
                } else {
                    invoke::call!(
                        sift_star_intersect_pushes,
                        int_ptr_u32_bool_ptr_ptr_ptr_ptr_ptr,
                        a0,
                        src,
                        0,
                        a2,
                        0,
                        a3,
                        a4,
                        a5
                    )
                }
            }
        },
        4 => match i1 {
            0 => invoke::call!(sift_star_radix_new, ptr_ptr, a0),
            1 => invoke::call!(sift_star_radix_free, void_ptr, a0).map(|_| 0),
            2 => {
                invoke::call!(
                    sift_star_radix_put,
                    void_ptr_ptr_ptr_bool,
                    a0,
                    a1,
                    a2,
                    u64::from(a3 != 0)
                )?;
                Ok(0)
            }
            3 => invoke::call!(sift_star_radix_spill_dim, void_ptr_ptr_u32, a0, a1, a2).map(|_| 0),
            4 => {
                let mut ok = false;
                let r = invoke::call!(
                    sift_star_radix_fit,
                    bool_ptr_u32_ptr_ptr_u32_bool_ptr_ptr,
                    a0,
                    a1,
                    a2,
                    a3,
                    star_join_parts(),
                    u64::from(a4 != 0),
                    a5,
                    p2u((&mut ok as *mut bool).cast())
                )?;
                io.out[1] = u64::from(ok);
                Ok(r)
            }
            5 => {
                let mut ok = false;
                let r = invoke::call!(
                    sift_star_radix_load,
                    bool_ptr_u32_ptr_ptr_bool_bool_bool_ptr,
                    a0,
                    a1,
                    a2,
                    a3,
                    u64::from((a4 & 1) != 0),
                    u64::from((a4 & 2) != 0),
                    u64::from((a4 & 4) != 0),
                    p2u((&mut ok as *mut bool).cast())
                )?;
                io.out[1] = u64::from(ok);
                Ok(r)
            }
            6 => {
                // SAFETY: `sift_ap_s1_cb(4)` returns static fn ptr `ap_s1_star_emit_nulls`.
                let cb = unsafe { sift_ap_s1_cb(4) };
                invoke::call!(
                    sift_star_radix_stream_nulls,
                    void_ptr_ptr_int_ptr_ptr,
                    a0,
                    a1,
                    a2,
                    p2u(cb),
                    a3
                )?;
                Ok(0)
            }
            _ => {
                let [ps, nn] = fd_batch(u2p(a0), [FD_SIFTSTARRADIX_PARTS, FD_SIFTSTARRADIX_NNULL]);
                io.out[1] = u64::from(ps != 0);
                Ok(nn)
            }
        },
        5 => match i1 {
            0 => invoke::call!(sift_agg_found_serves, bool_ptr_ptr, a0, a1),
            1 => invoke::call!(
                sift_agg_found_open,
                ptr_ptr_ptr_int_ptr_ptr_ptr,
                a0,
                a1,
                a2,
                a3,
                a4,
                a5
            ),
            2 => invoke::call!(sift_agg_found_flat_map, ptr_ptr_ptr, a0, a1),
            3 => {
                invoke::found_column(a0, a1)?;
                Ok(0)
            }
            4 => invoke::call!(sift_dimcache_keyed_open, ptr_ptr_ptr, a0, a1),
            5 => invoke::call!(sift_dimcache_keyed_next, ptr_ptr, a0),
            6 => invoke::call!(sift_dimcache_keyed_close, void_ptr, a0).map(|_| 0),
            7 => invoke::call!(sift_dimcache_try, ptr_ptr_ptr_ptr_ptr, a0, a1, a2, a3),
            8 => invoke::call!(sift_dimcache_find, bool_ptr_u64_ptr, a0, a1, a2),
            9 => invoke::call!(sift_dimcache_stamped, bool_ptr, a0),
            10 => invoke::call!(sift_dimcache_read_cx, ptr_ptr, a0),
            _ => invoke::call!(sift_dimcache_keep, bool_ptr_ptr, a0, a1),
        },
        _ => match i1 {
            0 => {
                let mut ld = false;
                let r = invoke::call!(
                    sift_agg_shared_dim_open,
                    ptr_ptr_ptr_ptr_ptr_ptr,
                    a0,
                    a1,
                    a2,
                    a3,
                    p2u((&mut ld as *mut bool).cast())
                )?;
                io.out[1] = u64::from(ld);
                Ok(r)
            }
            1 => invoke::call!(sift_agg_shared_dim_abort, void_ptr, a0).map(|_| 0),
            2 => invoke::call!(sift_agg_shared_dim_cx, ptr_ptr, a0),
            3 => invoke::call!(sift_agg_shared_dim_publish, void_ptr_ptr, a0, a1).map(|_| 0),
            4 => {
                invoke::call!(
                    sift_mem_init,
                    void_ptr_ptr_ptr_bool_u32_u32_u32,
                    a0,
                    p2u(c"agg_lookup".as_ptr().cast()),
                    a1,
                    0,
                    1,
                    1,
                    2
                )?;
                Ok(0)
            }
            5 => invoke::call!(sift_mem_used, u64_ptr, a0).map(|_| 0),
            6 => {
                if a0 != 0 {
                    invoke::call!(sift_mem_trim_os, void)?;
                } else {
                    invoke::call!(sift_mem_release_os, void_u64, a1)?;
                }
                Ok(0)
            }
            7 => {
                crate::plan::host::inlines::sift_agg_budget_update(u2p(a0), 2, u2p(a1).cast(), a2);
                Ok(0)
            }
            8 => Ok(crate::plan::host::inlines::sift_agg_budget_room(
                u2p(a0),
                a1,
            )),
            9 => invoke::call!(sift_agg_pipe_finish, void_ptr, a0).map(|_| 0),
            10 => lazy::bind_pipe(u2p(a0), u2p(a2), u2p(a3), a1, a4, a5).map(|_| 0),
            11 => Ok(star_join_parts()),
            12 => {
                let ap = pg_leaf::hash_limit()?;
                Ok(ap)
            }
            _ => {
                pack!(ap, p = [u2p(a0)], i = [2]);
                Ok(op_e(operations::star_exec, 2, ap)?.d[0].to_bits())
            }
        },
    }
}

const INDEX_QUALS_FIELDS: [u16; 4] = [
    FD_INDEXSCAN_INDEXORDERBY,
    FD_INDEXSCAN_INDEXQUALORIG,
    FD_PLAN_QUAL,
    FD_INDEXSCAN_INDEXID,
];
const INDEX_ONLY_QUALS_FIELDS: [u16; 4] = [
    FD_INDEXONLYSCAN_INDEXORDERBY,
    FD_INDEXONLYSCAN_INDEXTLIST,
    FD_INDEXONLYSCAN_INDEXQUAL,
    FD_INDEXONLYSCAN_RECHECKQUAL,
];
