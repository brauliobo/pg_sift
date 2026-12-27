//! `s1_ast` op 50 (`hyb_plan_inner`) and `s1_exec` op 50 (`hyb_exec_inner`) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod custom_scan;
#[cfg(feature = "host-pg")]
pub mod exec;

use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_d, op_e, p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, fd_batch, fd_get, fd_set, fd_set_batch, list_ptr, node_tags, read,
};
use crate::plan::host::fields::*;
use crate::plan::s1::host::S1Io;

use crate::hooks::is_partition;
use crate::hooks::scan_limit;
use crate::hooks::score_exprs;
use crate::hooks::score_outputs;
use crate::hooks::sift_agg_par_distinct_why;
use crate::hooks::sift_agg_par_fit_workers;
use crate::hooks::sift_agg_par_participants;
use crate::hooks::sift_hybrid_a_accept;
use crate::hooks::sift_hybrid_a_bridge;
use crate::hooks::sift_hybrid_end;
use crate::hooks::sift_is_score_expr;
use crate::hooks::sift_iter_end;
use crate::hooks::sift_iter_next;
use crate::hooks::sift_match_clause;
use crate::hooks::sift_par_estimate;
use crate::hooks::sift_plan_bind;
use crate::hooks::sift_plan_bind_bridge;
use crate::hooks::sift_plan_dir_version;
use crate::hooks::sift_plan_docs;
use crate::hooks::sift_plan_est_postings;
use crate::hooks::sift_query_estimate;
use crate::hooks::sift_query_touches_sift;
use crate::hooks::sift_rank_end;
use crate::hooks::sift_state_close;
use crate::hooks::sift_state_query;
use crate::hooks::sift_store_bool_qual;
use crate::hooks::sift_store_ops_for_oid;
use crate::hooks::sift_store_ops_may_own;
use crate::hooks::sift_store_table_qual;
use crate::hooks::sift_vis_begin;
use crate::hooks::sift_vis_blocks_allvisible;
use crate::hooks::sift_vis_end;
use crate::hooks::sift_vis_filter_page;
use crate::hooks::sorted_by_score;
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::ile::periodic_text::sift_agg_text_index;
use crate::plan::group::node::sift_agg_group_finish;
use crate::plan::group::node::sift_agg_group_free;
use crate::plan::group::node::sift_agg_group_new;
use crate::plan::group::node::sift_agg_group_next;
use crate::plan::par::coord::sift_agg_par_count_distinct;
use crate::plan::pb::exports::part2::sift_agg_index_prune;
use crate::plan::pb::exports::part2::sift_agg_table_prune;
use crate::plan::pb::exports::sift_agg_plan_shape;
use crate::plan::pb::exports::sift_agg_refuse;
use crate::plan::pb::exports::sift_hybrid_par_add_partial;
use crate::plan::pb::exports::sift_hybrid_par_can_parallel;
use crate::plan::pb::exports::sift_hybrid_par_shape_ok;
use crate::plan::rewrites::path_build::sift_agg_add_path;
use crate::plan::rewrites::path_build::sift_agg_make_parallel_path;
use crate::plan::rewrites::path_build::sift_agg_make_path;
use crate::plan::s1::exports::sift_agg_has_float_sum_avg;
use crate::plan::s1::exports::sift_agg_spec_serial_why;

use crate::hooks::sift_col_rel;
use crate::plan::host::externs::sift_ap_s1_cb;
use sift_pg_agg_abi::externs::create_gather_path;
use sift_pg_agg_abi::externs::sift_vis_nblocks;

pub use crate::plan::s1::hybrid::exec::hyb_exec_leaf;

pub fn hyb_scratch_ptrs(sc: u64) -> Result<[*mut c_void; 5], SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(ap, p[3] = [u2p(sc)], i = [9]);
    let r = op_d(11, ap)?;
    Ok([r.p[0], r.p[1], r.p[2], r.p[3], r.p[4]])
}

pub fn hyb_serves(ops: *mut c_void) -> bool {
    if ops.is_null() {
        return false;
    }
    let hy = u2p(fd_get(ops, FD_SIFTSTOREOPS_HYBRID));
    !hy.is_null()
        && fd_get(hy, FD_SIFTHYBRIDOPS_SCAN) != 0
        && fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_BEGIN) != 0
}

pub fn hyb_plan_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, _a5] = io.a;
    let [k, sub, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match k {
        0 => {
            let ok = (sub == 0
                || invoke::call!(sift_agg_plan_shape, bool_ptr_ptr_ptr, a0, a1, a2)? != 0)
                && a3 != 0
                && invoke::call!(
                    sift_hybrid_par_shape_ok,
                    bool_ptr_ptr_ptr_bool,
                    a0,
                    a1,
                    a3,
                    u64::from(sub != 0)
                )? != 0;
            io.out[1] = invoke::call!(score_exprs, ptr_ptr_ptr, a0, a1)?;
            let [relid, il] = fd_batch(u2p(a1), [FD_RELOPTINFO_RELID, FD_RELOPTINFO_INDEXLIST]);
            let touches = invoke::call!(sift_query_touches_sift, bool_ptr, a0)?;
            io.out[2] = relid | (touches << 32);
            io.out[3] = il;
            let is_part = invoke::call!(is_partition, bool_ptr, a1)?;
            let sing = crate::plan::host::client::bitmap(
                u2p(fd_get(u2p(a0), FD_PLANNERINFO_ALL_BASERELS)).cast(),
            )
            .membership()
                == 1;
            let g7 = crate::plan::host::snapshot::store_settings();
            Ok(u64::from(ok) | (is_part << 1) | (u64::from(sing) << 2) | (g7.format_version << 32))
        }
        1 => {
            read_fields!(
                u2p(a0),
                pred = FD_INDEXOPTINFO_INDPRED,
                pok = FD_INDEXOPTINFO_PREDOK,
                hyp = FD_INDEXOPTINFO_HYPOTHETICAL,
                am = FD_INDEXOPTINFO_RELAM,
                oid = FD_INDEXOPTINFO_INDEXOID,
                nc = FD_INDEXOPTINFO_NCOLUMNS,
                nkc = FD_INDEXOPTINFO_NKEYCOLUMNS,
                ik = FD_INDEXOPTINFO_INDEXKEYS
            );
            let opf = fd_get(u2p(a0), FD_INDEXOPTINFO_OPFAMILY);
            let cand = (pred == 0 || pok != 0) && hyp == 0 && {
                invoke::call!(sift_store_ops_may_own, bool_u32_bool, am, 0)? != 0
                    && hyb_serves(u2p(invoke::call!(
                        sift_store_ops_for_oid,
                        ptr_u32_bool,
                        oid,
                        0
                    )?))
            };
            let ti = invoke::call!(sift_agg_text_index, bool_ptr, a0)?;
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
            let vol = pg_leaf::ast_volatile(u2p(cl))?;
            let is_or = pg_leaf::ast_is_or(u2p(cl));
            ap.p[0] = u2p(cl);
            ap.u[1] = a1;
            ap.i[0] = 0;
            let has_sc = op_d(11, ap)?.u[0];
            io.out[1] = pc | (vol << 1) | (is_or << 2) | (has_sc << 3);
            io.out[2] = if is_or != 0 {
                crate::plan::host::client::list_length(
                    u2p(fd_get(u2p(cl), FD_BOOLEXPR_ARGS)).cast(),
                )
            } else {
                0
            };
            Ok(cl)
        }
        3 => {
            let mut q = ptr::null_mut::<c_void>();
            let ok = invoke::call!(
                sift_match_clause,
                bool_ptr_ptr_ptr,
                a0,
                a1,
                p2u((&mut q as *mut *mut c_void).cast())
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
            } else {
                fd_get(u2p(a2), FD_GROUPPATHEXTRADATA_HAVINGQUAL)
            };
            io.out[3] = if a1 != 0 {
                if sub != 0 {
                    let ra = pg_leaf::planner_rte(u2p(a0), read::relopt_relid(a1))?;
                    p2u(ra)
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
            let rid = read::rte_relid(a0);
            let ops = if crate::plan::host::inlines::sift_relid_is_sift_table(rid)? {
                u2p(invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, rid, 1)?)
            } else {
                ptr::null_mut()
            };
            let tbl = hyb_serves(ops)
                && fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0
                && invoke::bool_u32_bool_ptr(u2p(fd_get(ops, FD_SIFTSTOREOPS_SCHEMA)), rid, 1, a1)?
                    != 0;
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
                pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2, a3], i = [3, 0]);
                Ok(op_d(11, ap)?.u[0])
            }
            1 => Ok(u64::from(crate::plan::host::inlines::sift_collate_is_c(
                a2,
            )?)),
            2 => invoke::call!(sift_store_bool_qual, ptr_ptr, a2),
            3 => {
                let opf = crate::plan::host::client::arr_rw(u2p(a0), 4, a3, false, 0);
                let ap = pg_leaf::operator_strategy(a2, opf)?;
                Ok(ap)
            }
            4 => {
                pack!(ap, u[1] = [a2], i = [3, 3]);
                Ok(op_d(11, ap)?.u[0])
            }
            5 => invoke::call!(sift_store_table_qual, ptr_ptr_ptr, a0, a1),
            6 => {
                pack!(ap, p[1] = [u2p(a1), u2p(a2)], u[2] = [a3], i = [3, 2]);
                Ok(op_d(11, ap)?.u[0])
            }
            7 => {
                let [ct, cv] = fd_batch(u2p(a2), [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
                let f = if ct == 700 {
                    pg_leaf::widen(cv)?
                } else {
                    f64::from_bits(cv)
                };
                Ok(u64::from(!f.is_nan()))
            }
            10 => {
                if a2 == 0 {
                    return Ok(0);
                }
                if node_tags(u2p(a2), false).1 == 7 && read::const_isnull(a2) != 0 {
                    return Ok(0);
                }
                Ok(u64::from(
                    pg_leaf::ast_has_vars(u2p(a2))? == 0
                        && pg_leaf::ast_volatile(u2p(a2))? == 0
                        && pg_leaf::ast_subplans(u2p(a2))? == 0,
                ))
            }
            _ => {
                if pg_leaf::ast_mutable(u2p(a2))? != 0 {
                    return Ok(1);
                }
                pack!(ap, p = [u2p(a2)], u[1] = [a3], i = [0]);
                Ok(op_d(11, ap)?.u[0])
            }
        },
        7 => match sub {
            0 => {
                let g0 = crate::plan::host::snapshot::planner_settings();
                let g6 = crate::plan::host::snapshot::path_settings();
                let g7 = crate::plan::host::snapshot::store_settings();
                let en_nl_ix = ((g6.flags >> 2) & 1) != 0 && ((g6.flags >> 3) & 1) != 0;
                io.out[1] = g0.cache_pages as u64;
                io.out[2] = (g0.max_workers as u32 as u64)
                    | (u64::from(en_nl_ix) << 32)
                    | ((g7.block_limits & 0xFFFF) << 40);
                io.f = [
                    g6.granule_rows,
                    g0.operator_cost,
                    g0.random_cost,
                    g0.tuple_cost,
                ];
                Ok(g0.work_mem as u64)
            }
            1 => {
                io.out[1] = fd_get(u2p(a0), FD_SUBPLAN_PLAN_ID) as u32 as u64;
                Ok(crate::plan::host::client::contains_int(
                    u2p(fd_get(u2p(a0), FD_SUBPLAN_SETPARAM)).cast(),
                    a1 as i32 as i64,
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
                io.out[1] = if is_c { read::const_value(lim) } else { 0 };
                Ok(u64::from(is_c))
            }
            3 => {
                let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
                let ok = invoke::call!(sorted_by_score, bool_ptr_ptr_ptr, a0, a1, p2u(pk_ptr))?;
                io.out[1] = invoke::call!(scan_limit, i64_ptr_bool, a0, 1)?;
                let se = invoke::call!(score_exprs, ptr_ptr_ptr, a0, a1)?;
                Ok(ok | (u64::from(se != 0) << 1))
            }
            _ => {
                io.f[0] = f64::from_bits(read::path_total(a0));
                Ok(0)
            }
        },
        8 => match sub {
            0 | 1 => {
                let select = if sub == 0 {
                    pg_leaf::clause_selectivity
                } else {
                    pg_leaf::clauselist_selectivity
                };
                io.f[0] = select(u2p(a0), u2p(a1), a2 as i64, 0, core::ptr::null_mut())?;
                Ok(0)
            }
            2 => {
                read_fields!(
                    u2p(a0),
                    avf = FD_RELOPTINFO_ALLVISFRAC,
                    pgs = FD_RELOPTINFO_PAGES,
                    tups = FD_RELOPTINFO_TUPLES
                );
                let mut docs = f64::from_bits(tups).max(1.0) * io.f[0];
                let mut posts = docs;
                let mut dict = 0.0f64;
                let ok = invoke::call!(
                    sift_query_estimate,
                    bool_ptr_ptr_ptr_ptr_ptr,
                    a1,
                    a2,
                    p2u((&raw mut docs).cast()),
                    p2u((&raw mut posts).cast()),
                    p2u((&raw mut dict).cast())
                )?;
                io.f = [docs, posts, dict, f64::from_bits(avf)];
                io.out[1..3].copy_from_slice(&[pgs, tups]);
                Ok(ok)
            }
            _ => {
                let s = if a4 != 0 {
                    let ld = invoke::call!(sift_agg_table_lead, i16_u32, a3)?;
                    invoke::call!(sift_agg_table_prune, f64_ptr_u32_ptr_i16, a0, a1, a2, ld)?
                } else {
                    invoke::call!(sift_agg_index_prune, f64_ptr_ptr_ptr_ptr, a0, a1, a3, a2)?
                };
                io.f[0] = f64::from_bits(s);
                Ok(0)
            }
        },
        9 => {
            let ls = u2p(a2);
            let l = |i| list_ptr(ls.cast(), i);
            invoke::call!(
                sift_hybrid_par_can_parallel,
                bool_ptr_ptr_bool_bool_i64_ptr_ptr_ptr_ptr,
                a0,
                a1,
                u64::from((a3 & 1) != 0),
                u64::from((a3 & 2) != 0),
                sub as u64,
                l(0),
                l(1),
                l(2),
                l(3)
            )
        }
        10 => {
            let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
            let pk = if (sub & 1) != 0 {
                let p = unsafe { *pk_ptr.cast::<*mut c_void>() };
                pg_leaf::list1(p)?
            } else {
                ptr::null_mut()
            };
            let meth = unsafe { sift_ap_s1_cb(0) };
            let cp = u2p(invoke::call!(
                sift_agg_make_path,
                ptr_ptr_ptr_f64_f64_f64_ptr_ptr_ptr,
                a1,
                p2u(meth),
                io.f[0].to_bits(),
                io.f[1].to_bits(),
                io.f[2].to_bits(),
                p2u(pk),
                a4,
                0
            )?);
            fd_set(cp, FD_PATH_PARALLEL_SAFE, u64::from((sub & 2) != 0));
            if (sub & 4) != 0 {
                let rw = read::path_rows(cp as u64);
                invoke::call!(
                    sift_hybrid_par_add_partial,
                    void_ptr_ptr_ptr_ptr_f64_f64,
                    a0,
                    a1,
                    a3,
                    p2u(cp),
                    io.f[1].to_bits(),
                    rw
                )?;
            }
            pg_leaf::add_path(u2p(a1), cp)?;
            Ok(0)
        }
        11 => {
            pack!(ap, p = [a0, a1, a2, a3, a4].map(u2p), i = [6, sub]);
            let r = op_d(11, ap)?;
            io.out[1..3].copy_from_slice(&[p2u(r.p[0]), p2u(r.p[1])]);
            Ok(r.u[0])
        }
        12 => {
            if sub < 0 {
                invoke::call!(sift_agg_refuse, void_ptr_u32_ptr_f64_f64, p2u(c"search".as_ptr().cast()), 11, p2u(c"a scan of a btree on the other conditions reads fewer rows than the scan walks postings".as_ptr().cast()), 0.0f64.to_bits(), (-1.0f64).to_bits())?;
                return Ok(0);
            }
            if sub == 0 {
                io.f[0] = 1.0;
            } else {
                let [_, _, _, _, ge_ptr] = hyb_scratch_ptrs(a2)?;
                let eg = pg_leaf::estimate_groups(
                    u2p(a0),
                    unsafe { *ge_ptr.cast::<*mut c_void>() },
                    io.f[1],
                )?;
                io.f[0] = eg;
            }
            Ok(if a3 != 0 {
                invoke::call!(
                    sift_agg_search_key_first,
                    bool_ptr_ptr_f64,
                    a0,
                    a1,
                    io.f[2].to_bits()
                )?
            } else {
                0
            })
        }
        _ => return custom_scan::hyb_plan_leaf_part(io),
    }
}
