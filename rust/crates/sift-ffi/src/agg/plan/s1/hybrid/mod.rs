//! `s1_ast` op 50 (`hyb_plan_inner`) and `s1_exec` op 50 (`hyb_exec_inner`) over `ap_host`.

#[cfg(feature = "host-pg")]
pub(crate) mod exec;
#[cfg(feature = "host-pg")]
pub(crate) mod plan_b;

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_d, op_e, p2u, tfn, u2p};
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, ast_op, bms_q, fd_batch, fd_get, fd_set, fd_set_batch, list_op,
    list_q, make_node_op, mem_op, node_tags,
};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::s1::host::S1Io;

use crate::agg::plan::group::node::sift_agg_group_finish;
use crate::agg::plan::group::node::sift_agg_group_free;
use crate::agg::plan::group::node::sift_agg_group_new;
use crate::agg::plan::group::node::sift_agg_group_next;
use crate::agg::plan::par::coord::sift_agg_par_count_distinct;
use crate::agg::plan::pb::exports::part2::sift_agg_index_prune;
use crate::agg::plan::pb::exports::part2::sift_agg_table_prune;
use crate::agg::plan::pb::exports::sift_agg_plan_shape;
use crate::agg::plan::pb::exports::sift_agg_refuse;
use crate::agg::plan::pb::exports::sift_hybrid_par_add_partial;
use crate::agg::plan::pb::exports::sift_hybrid_par_can_parallel;
use crate::agg::plan::pb::exports::sift_hybrid_par_shape_ok;
use crate::agg::plan::rewrites::path_build::sift_agg_add_path;
use crate::agg::plan::rewrites::path_build::sift_agg_make_parallel_path;
use crate::agg::plan::rewrites::path_build::sift_agg_make_path;
use crate::agg::plan::s1::exports::sift_agg_has_float_sum_avg;
use crate::agg::plan::s1::exports::sift_agg_spec_serial_why;
use crate::agg_pwt_ffi::par_node::sift_agg_par_participants;
use crate::agg_pwt_ffi::par_path_add::sift_agg_par_distinct_why;
use crate::agg1_exec_ffi::par_dsm::sift_agg_par_fit_workers;
use crate::bm25::eval::sift_state_close;
use crate::bm25::eval_api::sift_iter_next;
use crate::bm25::eval_api::sift_plan_bind;
use crate::bm25::eval_api::sift_plan_bind_bridge;
use crate::bm25::eval_api::sift_plan_dir_version;
use crate::bm25::eval_api::sift_plan_docs;
use crate::bm25::eval_api::sift_plan_est_postings;
use crate::bm25::eval_api::sift_state_query;
use crate::bm25::iter::sift_iter_end;
use crate::bm25::par_api::sift_par_estimate;
use crate::bm25::pg_b::exports_plan::is_partition;
use crate::bm25::pg_b::exports_plan::scan_limit;
use crate::bm25::pg_b::exports_plan::score_exprs;
use crate::bm25::pg_b::exports_plan::score_outputs;
use crate::bm25::pg_b::exports_plan::sift_is_score_expr;
use crate::bm25::pg_b::exports_plan::sift_match_clause;
use crate::bm25::pg_b::exports_plan::sift_query_estimate;
use crate::bm25::pg_b::exports_plan::sorted_by_score;
use crate::bm25::rank_api::sift_rank_end;
use crate::ile::host_spec::sift_agg_spec_pack;
use crate::ile::host_spec::sift_agg_spec_unpack;
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::ile::periodic_text::sift_agg_text_index;
use crate::ile::safety_pred::agg_query_has_extern_param;
use crate::ile::unique_key::sift_agg_att_not_null;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_a_accept;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_a_bridge;
use crate::sys::crt::host::hybrid_driver::sift_hybrid_end;
use crate::sys::crt::host::store_host::sift_store_bool_qual;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::crt::host::store_host::sift_store_table_qual;
use crate::sys::csys::store_ops::sift_store_ops_may_own;
use crate::sys::csys::vis::sift_vis_end;
use crate::sys::csys::vis_entry::sift_vis_begin;
use crate::sys::csys::vis_entry::sift_vis_blocks_allvisible;
use crate::sys::csys::vis_entry::sift_vis_filter_page;
use crate::sys::shm::agg_join::exports::sift_query_touches_sift;

use crate::agg::plan::host::externs::sift_ap_s1_cb;
use crate::agg::plan::host::externs::sift_col_rel;
use crate::agg::plan::host::externs::sift_vis_nblocks;
use crate::agg_pwt_ffi::pg_sys::create_gather_path;

unsafe extern "C" {}

pub(crate) use crate::agg::plan::s1::hybrid::exec::hyb_exec_leaf;

pub(crate) fn hyb_scratch_ptrs(sc: u64) -> Result<[*mut c_void; 5], SiftError> {
    let mut ap = SiftApArgs::default();
    ap.p[3] = u2p(sc);
    ap.i[0] = 9;
    let r = op_d(11, ap)?;
    Ok([r.p[0], r.p[1], r.p[2], r.p[3], r.p[4]])
}

pub(crate) fn hyb_serves(ops: *mut c_void) -> bool {
    if ops.is_null() {
        return false;
    }
    let hy = u2p(fd_get(ops, FD_SIFTSTOREOPS_HYBRID));
    !hy.is_null()
        && fd_get(hy, FD_SIFTHYBRIDOPS_SCAN) != 0
        && fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_BEGIN) != 0
}

pub(crate) fn hyb_plan_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [k, sub, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match k {
        0 => {
            let ok = (sub == 0 || tfn(3, sift_agg_plan_shape as *mut c_void, &[a0, a1, a2])? != 0)
                && a3 != 0
                && tfn(
                    143,
                    sift_hybrid_par_shape_ok as *mut c_void,
                    &[a0, a1, a3, u64::from(sub != 0)],
                )? != 0;
            io.out[1] = tfn(22, score_exprs as *mut c_void, &[a0, a1])?;
            let [relid, il] = fd_batch(u2p(a1), [FD_RELOPTINFO_RELID, FD_RELOPTINFO_INDEXLIST]);
            let touches = tfn(0, sift_query_touches_sift as *mut c_void, &[a0])?;
            io.out[2] = relid | (touches << 32);
            io.out[3] = il;
            let is_part = tfn(0, is_partition as *mut c_void, &[a1])?;
            let sing = bms_q(
                9,
                u2p(fd_get(u2p(a0), FD_PLANNERINFO_ALL_BASERELS)),
                ptr::null(),
                0,
            ) == 1;
            let mut g7 = SiftApArgs::default();
            g7.u[0] = 7;
            ap_q(10, &mut g7);
            Ok(u64::from(ok) | (is_part << 1) | (u64::from(sing) << 2) | (g7.u[5] << 32))
        }
        1 => {
            let [pred, pok, hyp, am, oid, nc, nkc, ik] = fd_batch(
                u2p(a0),
                [
                    FD_INDEXOPTINFO_INDPRED,
                    FD_INDEXOPTINFO_PREDOK,
                    FD_INDEXOPTINFO_HYPOTHETICAL,
                    FD_INDEXOPTINFO_RELAM,
                    FD_INDEXOPTINFO_INDEXOID,
                    FD_INDEXOPTINFO_NCOLUMNS,
                    FD_INDEXOPTINFO_NKEYCOLUMNS,
                    FD_INDEXOPTINFO_INDEXKEYS,
                ],
            );
            let opf = fd_get(u2p(a0), FD_INDEXOPTINFO_OPFAMILY);
            let cand = (pred == 0 || pok != 0) && hyp == 0 && {
                tfn(7, sift_store_ops_may_own as *mut c_void, &[am, 0])? != 0
                    && hyb_serves(u2p(tfn(
                        27,
                        sift_store_ops_for_oid as *mut c_void,
                        &[oid, 0],
                    )?))
            };
            let ti = tfn(0, sift_agg_text_index as *mut c_void, &[a0])?;
            io.out[1] = ti
                | (u64::from(cand) << 1)
                | (u64::from(am == 403 && pred == 0) << 2)
                | (u64::from(pred != 0) << 3)
                | ((nkc as u32 as u64) << 32);
            io.out[2] = ik;
            io.out[3] = opf;
            Ok(oid | ((nc as u32 as u64) << 32))
        }
        2 => {
            let [cl, pc] = fd_batch(
                u2p(a0),
                [FD_RESTRICTINFO_CLAUSE, FD_RESTRICTINFO_PSEUDOCONSTANT],
            );
            let vol = ast_op(6, u2p(cl), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0];
            let is_or = ast_op(2, u2p(cl), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0];
            ap.p[0] = u2p(cl);
            ap.u[1] = a1;
            ap.i[0] = 0;
            let has_sc = op_d(11, ap)?.u[0];
            io.out[1] = pc | (vol << 1) | (is_or << 2) | (has_sc << 3);
            io.out[2] = if is_or != 0 {
                list_q(
                    0,
                    u2p(fd_get(u2p(cl), FD_BOOLEXPR_ARGS)),
                    0,
                    ptr::null_mut(),
                    0,
                )
            } else {
                0
            };
            Ok(cl)
        }
        3 => {
            let mut q = ptr::null_mut::<c_void>();
            let ok = tfn(
                3,
                sift_match_clause as *mut c_void,
                &[a0, a1, p2u((&mut q as *mut *mut c_void).cast())],
            )?;
            io.out[1] = p2u(q);
            Ok(ok)
        }
        4 => {
            io.out[1] = fd_get(
                u2p(a0),
                if sub != 0 {
                    FD_PLANNERINFO_INIT_PLANS
                } else {
                    FD_PLANNERINFO_PROCESSED_TLIST
                },
            );
            io.out[2] = if sub != 0 {
                fd_get(
                    u2p(fd_get(u2p(a0), FD_PLANNERINFO_GLOB)),
                    FD_PLANNERGLOBAL_SUBPLANS,
                )
            } else if a2 != 0 {
                fd_get(u2p(a2), FD_GROUPPATHEXTRADATA_HAVINGQUAL)
            } else {
                0
            };
            io.out[3] = if a1 != 0 {
                if sub != 0 {
                    let mut ra = SiftApArgs::default();
                    ra.u[0] = 3;
                    ra.p[0] = u2p(a0);
                    ra.u[1] = fd_get(u2p(a1), FD_RELOPTINFO_RELID);
                    ap_op(201, &mut ra)?;
                    p2u(ra.p[0])
                } else {
                    fd_get(u2p(a1), FD_RELOPTINFO_BASERESTRICTINFO)
                }
            } else {
                0
            };
            Ok(if a1 != 0 {
                if sub != 0 {
                    fd_get(u2p(a1), FD_RELOPTINFO_PATHLIST)
                } else {
                    fd_get(
                        u2p(fd_get(u2p(a1), FD_RELOPTINFO_RELTARGET)),
                        FD_PATHTARGET_EXPRS,
                    )
                }
            } else {
                0
            })
        }
        5 => {
            let rid = fd_get(u2p(a0), FD_RANGETBLENTRY_RELID);
            let ops = if crate::agg::plan::host::inlines::sift_relid_is_sift_table(rid)? {
                u2p(tfn(27, sift_store_ops_for_oid as *mut c_void, &[rid, 1])?)
            } else {
                ptr::null_mut()
            };
            let tbl = hyb_serves(ops)
                && fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0
                && tfn(232, u2p(fd_get(ops, FD_SIFTSTOREOPS_SCHEMA)), &[rid, 1, a1])? != 0;
            let nk = tbl
                && fd_get(
                    u2p(fd_get(ops, FD_SIFTSTOREOPS_HYBRID)),
                    FD_SIFTHYBRIDOPS_NUMERIC_KEYS,
                ) != 0;
            io.out[1] = rid;
            Ok(u64::from(tbl) | (u64::from(nk) << 1))
        }
        6 => match sub {
            0 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.u[1] = a2;
                ap.u[2] = a3;
                ap.i[0] = 3;
                ap.i[1] = 0;
                Ok(op_d(11, ap)?.u[0])
            }
            1 => Ok(u64::from(
                crate::agg::plan::host::inlines::sift_collate_is_c(a2)?,
            )),
            2 => tfn(21, sift_store_bool_qual as *mut c_void, &[a2]),
            3 => {
                let opf = crate::agg::plan::host::client::arr_rw(u2p(a0), 4, a3, false, 0);
                ap.u[0] = 8;
                ap.u[1] = a2;
                ap.u[2] = opf;
                ap_op(102, &mut ap)?;
                Ok(ap.u[0])
            }
            4 => {
                ap.u[1] = a2;
                ap.i[0] = 3;
                ap.i[1] = 3;
                Ok(op_d(11, ap)?.u[0])
            }
            5 => tfn(22, sift_store_table_qual as *mut c_void, &[a0, a1]),
            6 => {
                ap.p[1] = u2p(a1);
                ap.p[2] = u2p(a2);
                ap.u[2] = a3;
                ap.i[0] = 3;
                ap.i[1] = 2;
                Ok(op_d(11, ap)?.u[0])
            }
            7 => {
                let [ct, cv] = fd_batch(u2p(a2), [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
                let f = if ct == 700 {
                    ap.u[0] = 9;
                    ap.u[1] = cv;
                    ap_op(106, &mut ap)?;
                    ap.d[0]
                } else {
                    f64::from_bits(cv)
                };
                Ok(u64::from(!f.is_nan()))
            }
            10 => {
                if a2 == 0 {
                    return Ok(0);
                }
                if node_tags(u2p(a2), false).1 == 7 && fd_get(u2p(a2), FD_CONST_CONSTISNULL) != 0 {
                    return Ok(0);
                }
                Ok(u64::from(
                    ast_op(4, u2p(a2), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0] == 0
                        && ast_op(6, u2p(a2), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]
                            == 0
                        && ast_op(8, u2p(a2), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]
                            == 0,
                ))
            }
            _ => {
                if ast_op(7, u2p(a2), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0] != 0 {
                    return Ok(1);
                }
                ap.p[0] = u2p(a2);
                ap.u[1] = a3;
                ap.i[0] = 0;
                Ok(op_d(11, ap)?.u[0])
            }
        },
        7 => match sub {
            0 => {
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let mut g6 = SiftApArgs::default();
                g6.u[0] = 6;
                ap_q(10, &mut g6);
                let mut g7 = SiftApArgs::default();
                g7.u[0] = 7;
                ap_q(10, &mut g7);
                let en_nl_ix = ((g6.u[6] >> 2) & 1) != 0 && ((g6.u[6] >> 3) & 1) != 0;
                io.out[1] = g0.i[2] as u64;
                io.out[2] = (g0.i[1] as u32 as u64)
                    | (u64::from(en_nl_ix) << 32)
                    | ((g7.u[0] & 0xFFFF) << 40);
                io.f = [g6.d[2], g0.d[0], g0.d[4], g0.d[1]];
                Ok(g0.i[0] as u64)
            }
            1 => {
                io.out[1] = fd_get(u2p(a0), FD_SUBPLAN_PLAN_ID) as u32 as u64;
                Ok(list_q(
                    7,
                    u2p(fd_get(u2p(a0), FD_SUBPLAN_SETPARAM)),
                    a1 as i32 as i64,
                    ptr::null_mut(),
                    0,
                ))
            }
            2 => {
                io.f[0] = f64::from_bits(fd_get(u2p(a0), FD_PLAN_PLAN_ROWS));
                let lim = if node_tags(u2p(a0), false).2 == 30 {
                    fd_get(u2p(a0), FD_LIMIT_LIMITCOUNT)
                } else {
                    0
                };
                let is_c = lim != 0 && node_tags(u2p(lim), false).1 == 7;
                io.out[1] = if is_c {
                    fd_get(u2p(lim), FD_CONST_CONSTVALUE)
                } else {
                    0
                };
                Ok(u64::from(is_c))
            }
            3 => {
                let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
                let ok = tfn(3, sorted_by_score as *mut c_void, &[a0, a1, p2u(pk_ptr)])?;
                io.out[1] = tfn(238, scan_limit as *mut c_void, &[a0, 1])?;
                let se = tfn(22, score_exprs as *mut c_void, &[a0, a1])?;
                Ok(ok | (u64::from(se != 0) << 1))
            }
            _ => {
                io.f[0] = f64::from_bits(fd_get(u2p(a0), FD_PATH_TOTAL_COST));
                Ok(0)
            }
        },
        8 => match sub {
            0 | 1 => {
                ap.u[0] = u64::from(sub == 0);
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.i[0] = a2 as i64;
                ap.i[1] = 0;
                ap_op(105, &mut ap)?;
                io.f[0] = ap.d[0];
                Ok(0)
            }
            2 => {
                let [avf, pgs, tups] = fd_batch(
                    u2p(a0),
                    [
                        FD_RELOPTINFO_ALLVISFRAC,
                        FD_RELOPTINFO_PAGES,
                        FD_RELOPTINFO_TUPLES,
                    ],
                );
                let mut docs = f64::from_bits(tups).max(1.0) * io.f[0];
                let mut posts = docs;
                let mut dict = 0.0f64;
                let ok = tfn(
                    151,
                    sift_query_estimate as *mut c_void,
                    &[
                        a1,
                        a2,
                        p2u((&mut docs as *mut f64).cast()),
                        p2u((&mut posts as *mut f64).cast()),
                        p2u((&mut dict as *mut f64).cast()),
                    ],
                )?;
                io.f = [docs, posts, dict, f64::from_bits(avf)];
                io.out[1] = pgs;
                io.out[2] = tups;
                Ok(ok)
            }
            _ => {
                let s = if a4 != 0 {
                    let ld = tfn(189, sift_agg_table_lead as *mut c_void, &[a3])?;
                    tfn(190, sift_agg_table_prune as *mut c_void, &[a0, a1, a2, ld])?
                } else {
                    tfn(191, sift_agg_index_prune as *mut c_void, &[a0, a1, a3, a2])?
                };
                io.f[0] = f64::from_bits(s);
                Ok(0)
            }
        },
        9 => {
            let ls = u2p(a2);
            let l = |i| list_q(1, ls, i, ptr::null_mut(), 0);
            tfn(
                192,
                sift_hybrid_par_can_parallel as *mut c_void,
                &[
                    a0,
                    a1,
                    u64::from((a3 & 1) != 0),
                    u64::from((a3 & 2) != 0),
                    sub as u64,
                    l(0),
                    l(1),
                    l(2),
                    l(3),
                ],
            )
        }
        10 => {
            let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
            let pk = if (sub & 1) != 0 {
                let p = unsafe { *pk_ptr.cast::<*mut c_void>() };
                list_op(5, p, ptr::null_mut(), 0, 0)?.p[0]
            } else {
                ptr::null_mut()
            };
            let meth = unsafe { sift_ap_s1_cb(0) };
            let cp = u2p(tfn(
                239,
                sift_agg_make_path as *mut c_void,
                &[
                    a1,
                    p2u(meth),
                    io.f[0].to_bits(),
                    io.f[1].to_bits(),
                    io.f[2].to_bits(),
                    p2u(pk),
                    a4,
                    0,
                ],
            )?);
            fd_set(cp, FD_PATH_PARALLEL_SAFE, u64::from((sub & 2) != 0));
            if (sub & 4) != 0 {
                let rw = fd_get(cp, FD_PATH_ROWS);
                tfn(
                    240,
                    sift_hybrid_par_add_partial as *mut c_void,
                    &[a0, a1, a3, p2u(cp), io.f[1].to_bits(), rw],
                )?;
            }
            ap.u[0] = 0;
            ap.p[0] = u2p(a1);
            ap.p[1] = cp;
            ap_op(200, &mut ap)?;
            Ok(0)
        }
        11 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.p[4] = u2p(a4);
            ap.i[0] = 6;
            ap.i[1] = sub;
            let r = op_d(11, ap)?;
            io.out[1] = p2u(r.p[0]);
            io.out[2] = p2u(r.p[1]);
            Ok(r.u[0])
        }
        12 => {
            if sub < 0 {
                tfn(81, sift_agg_refuse as *mut c_void, &[p2u(c"search".as_ptr().cast()), 11, p2u(c"a scan of a btree on the other conditions reads fewer rows than the scan walks postings".as_ptr().cast()), 0.0f64.to_bits(), (-1.0f64).to_bits()])?;
                return Ok(0);
            }
            if sub == 0 {
                io.f[0] = 1.0;
            } else {
                let [_, _, _, _, ge_ptr] = hyb_scratch_ptrs(a2)?;
                let mut eg = SiftApArgs::default();
                eg.u[0] = 3;
                eg.p[0] = u2p(a0);
                eg.p[1] = unsafe { *ge_ptr.cast::<*mut c_void>() };
                eg.d[0] = io.f[1];
                ap_op(105, &mut eg)?;
                io.f[0] = eg.d[0];
            }
            Ok(if a3 != 0 {
                tfn(
                    11,
                    sift_agg_search_key_first as *mut c_void,
                    &[a0, a1, io.f[2].to_bits()],
                )?
            } else {
                0
            })
        }
        _ => return plan_b::hyb_plan_leaf_part(io),
    }
}
