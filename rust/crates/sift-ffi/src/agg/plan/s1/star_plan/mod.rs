//! `s1_ast` op 40 (`s1_star_plan_leaf_op`) over `ap_host`.

#[cfg(feature = "host-pg")]
pub(crate) mod tail;

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_d, p2u, tfn, u2p};
use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, list_q, mem_op, struct_size,
};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::s1::host::S1Io;

use crate::agg::plan::bridge::ast_helpers::sift_agg_plain_var;
use crate::agg::plan::cte::exports::sift_agg_gen_raises;
use crate::agg::plan::cte::exports::sift_agg_plan_read_column;
use crate::agg::plan::join::lookup_found::sift_agg_found_planned;
use crate::agg::plan::node::datum::sift_agg_type_generic;
use crate::agg::plan::node::datum::sift_agg_type_native;
use crate::agg::plan::pb::core_bridge::sift_freg_count;
use crate::agg::plan::pb::core_bridge::sift_freg_truncate;
use crate::agg::plan::pb::exports::part2::sift_agg_dim_cost;
use crate::agg::plan::pb::exports::part2::sift_agg_join_dim_quals_raise;
use crate::agg::plan::pb::exports::part2::sift_agg_lookups_guess;
use crate::agg::plan::pb::exports::part2::sift_agg_series_column;
use crate::agg::plan::pb::exports::sift_agg_arm_refused_by;
use crate::agg::plan::pb::exports::sift_agg_plan_base_relids;
use crate::agg::plan::pb::exports::sift_agg_plan_query_ok;
use crate::agg::plan::pb::refuse::sift_agg_arms_noted;
use crate::agg::plan::pb::rules::sift_agg_path_is_agg;
use crate::agg::plan::rewrites::partition::sift_agg_join_fact_ok;
use crate::agg::plan::rewrites::plan_core::sift_agg_compile_on;
use crate::agg::plan::s1::exports::sift_agg_pgexpr_plan_ok;
use crate::agg::plan::scope::route_plan::plan::sift_agg_scope_route_attach;
use crate::agg::plan::scope::route_plan::plan::sift_agg_scope_route_price;
use crate::agg::plan::spill::ht_pg::sift_genkey_supported;
use crate::agg::plan::tail::rows_out::sift_agg_placeholder_above_join;
use crate::agg::plan::tail::topn_rows::sift_agg_rows_compile;
use crate::agg::plan::unnest::exists::plan::sift_agg_unnest_exists_compile;
use crate::agg::plan::unnest::exists::plan::sift_agg_unnest_exists_cost;
use crate::agg::plan::unnest::exists::plan::sift_agg_unnest_exists_seed;
use crate::agg::plan::unnest::plan::sift_agg_unnest_ready;
use crate::ile::dim_keys::sift_agg_dim_path;
use crate::ile::host_spec::sift_agg_ext_new;
use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
use crate::ile::safety::agg_planned_qual_may_raise;
use crate::ile::safety_pred::agg_node_may_raise;
use crate::ile::safety_pred::agg_planned_expr_may_raise;
use crate::ile::safety_pred::agg_planned_virtual_expr_may_raise;
use crate::ile::unique_key::sift_agg_rel_unique_on;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::shm::agg_join::exports::sift_agg_dim_dense_bytes;
use crate::sys::shm::agg_join::exports::sift_agg_dim_rel_readable_lim;
use crate::sys::shm::agg_join::exports::sift_agg_ec_equates;
use crate::sys::shm::agg_join::exports::sift_agg_in_target;
use crate::sys::shm::agg_join::exports::sift_agg_join_add_result;
use crate::sys::shm::agg_join::exports::sift_agg_join_charge_and_lift;
use crate::sys::shm::agg_join::exports::sift_agg_join_dim_guards;
use crate::sys::shm::agg_join::exports::sift_agg_join_fact_empty_reads;
use crate::sys::shm::agg_join::exports::sift_agg_join_first_quals;
use crate::sys::shm::agg_join::exports::sift_agg_join_key_op;
use crate::sys::shm::agg_join::exports::sift_agg_join_key_prune_one;
use crate::sys::shm::agg_join::exports::sift_agg_key_type_ok;
use crate::sys::shm::agg_join::exports::sift_agg_key_types_agree;
use crate::sys::shm::agg_join::exports::sift_agg_pair_expr;
use crate::sys::shm::agg_join::exports::sift_agg_std_ec_ops;

unsafe extern "C" {}

pub(crate) fn star_plan_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let i1 = io.i[1];
    let mut ap = SiftApArgs::default();
    match sub {
        1 => tfn(134, sift_agg_key_types_agree as *mut c_void, &[a0, a1, a2]),
        2 => Ok(fd_get(u2p(a0), FD_PLANNERINFO_EQ_CLASSES)),
        3 => {
            let [hc, hv, br, ms, co] = fd_batch(
                u2p(a0),
                [
                    FD_EQUIVALENCECLASS_EC_HAS_CONST,
                    FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                    FD_EQUIVALENCECLASS_EC_BROKEN,
                    FD_EQUIVALENCECLASS_EC_MEMBERS,
                    FD_EQUIVALENCECLASS_EC_COLLATION,
                ],
            );
            if hc != 0
                || hv != 0
                || br != 0
                || tfn(0, sift_agg_ec_equates as *mut c_void, &[a0])? == 0
            {
                return Ok(0);
            }
            io.out[1] = ms;
            io.out[2] = co;
            io.out[3] = tfn(0, sift_agg_std_ec_ops as *mut c_void, &[a0])?;
            Ok(1)
        }
        4 => {
            let [ex, ic] = fd_batch(
                u2p(a0),
                [
                    FD_EQUIVALENCEMEMBER_EM_EXPR,
                    FD_EQUIVALENCEMEMBER_EM_IS_CHILD,
                ],
            );
            let v = tfn(21, sift_agg_plain_var as *mut c_void, &[ex])?;
            let eq = if v != 0 {
                let mut tc = SiftApArgs::default();
                tc.u[0] = 1;
                tc.u[1] = fd_get(u2p(v), FD_VAR_VARTYPE);
                tc.i[0] = 1; // TYPECACHE_EQ_OPR
                ap_op(103, &mut tc)?;
                tc.u[0]
            } else {
                0
            };
            io.out[1] = ic;
            io.out[2] = eq;
            io.out[3] = ex;
            Ok(v)
        }
        5 => {
            let mut xs = fd_get(u2p(a0), FD_AGGPLAN_XSEED);
            if xs == 0 {
                xs = tfn(69, sift_agg_ext_new as *mut c_void, &[])?;
                fd_set(u2p(a0), FD_AGGPLAN_XSEED, xs);
            }
            fd_set(u2p(a0), FD_AGGPLAN_EXT_NO_FANOUT, 1);
            Ok(xs)
        }
        6 => {
            let mut col = [0u64; 16];
            if tfn(
                4,
                sift_agg_plan_read_column as *mut c_void,
                &[a0, a1, 0, p2u(col.as_mut_ptr().cast())],
            )? == 0
            {
                return Ok(0);
            }
            let [att, ty] = fd_batch(
                col.as_ptr().cast(),
                [FD_SIFTAGGCOL_ATTNO, FD_SIFTAGGCOL_TYPID],
            );
            if tfn(5, sift_agg_key_type_ok as *mut c_void, &[ty])? == 0
                || tfn(1, sift_agg_in_target as *mut c_void, &[a2, a3])? == 0
            {
                return Ok(0);
            }
            io.out[1] = (att as u32 as u64) | (ty << 32);
            Ok(1)
        }
        7 => {
            let [rid, rids] = fd_batch(u2p(a1), [FD_RELOPTINFO_RELID, FD_RELOPTINFO_RELIDS]);
            let cur = fd_get(u2p(a0), FD_AGGPLAN_EXT_NO_FANOUT) != 0;
            let keep = cur
                && rid != 0
                && bms_q(9, u2p(rids), ptr::null(), 0) == 1
                && tfn(15, sift_agg_rel_unique_on as *mut c_void, &[a1, a3, a2])? != 0;
            fd_set(u2p(a0), FD_AGGPLAN_EXT_NO_FANOUT, u64::from(keep));
            let dr = u2p(fd_get(u2p(a0), FD_AGGPLAN_DIM_RELS));
            let nw = list_op(0, dr, u2p(a1), 0, 0)?.p[0];
            fd_set(u2p(a0), FD_AGGPLAN_DIM_RELS, p2u(nw));
            Ok(0)
        }
        8 => {
            let [rid, rids, tups, rows] = fd_batch(
                u2p(a0),
                [
                    FD_RELOPTINFO_RELID,
                    FD_RELOPTINFO_RELIDS,
                    FD_RELOPTINFO_TUPLES,
                    FD_RELOPTINFO_ROWS,
                ],
            );
            io.out[1] = rid;
            io.out[2] = rids;
            io.out[3] = tups;
            Ok(rows)
        }
        9 => {
            let [it, ops] = fd_batch(u2p(a0), [FD_AGGPLAN_IS_TABLE, FD_AGGPLAN_OPS]);
            ap.u[0] = 11;
            ap.p[0] = u2p(ops);
            ap_q(11, &mut ap);
            let morsels = u64::from((ap.u[1] & 1) != 0);
            let urr = u64::from((ap.u[2] & 8) != 0);
            Ok(u64::from(it != 0) | (morsels << 1) | (urr << 2))
        }
        10 => match i1 {
            0 => {
                let [ext, dr, root] = fd_batch(
                    u2p(a0),
                    [FD_AGGPLAN_SPEC_EXT, FD_AGGPLAN_DIM_RELS, FD_AGGPLAN_ROOT],
                );
                io.out[1] = ext;
                io.out[2] = dr;
                Ok(root)
            }
            1 => {
                let root = fd_get(u2p(a0), FD_AGGPLAN_ROOT);
                let ok_t = tfn(5, sift_agg_type_native as *mut c_void, &[a1])? != 0
                    || (a2 != 0
                        && tfn(5, sift_agg_type_generic as *mut c_void, &[a1])? != 0
                        && tfn(5, sift_genkey_supported as *mut c_void, &[a1])? != 0);
                let raises = tfn(1, agg_planned_expr_may_raise as *mut c_void, &[root, a3])?;
                Ok(u64::from(ok_t) | (raises << 1))
            }
            2 => {
                let v = ast_op(20, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let nr = fd_get(v, FD_VAR_VARNULLINGRELS);
                let rr = fd_get(u2p(a2), FD_RELOPTINFO_RELIDS);
                let inter = bms_op(6, u2p(nr), u2p(rr), 0, 0)?;
                fd_set(v, FD_VAR_VARNULLINGRELS, p2u(inter));
                Ok(p2u(v))
            }
            3 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.i[0] = 6;
                Ok(p2u(op_d(10, ap)?.p[0]))
            }
            _ => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a3);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.i[0] = 7;
                let _ = op_d(10, ap)?;
                Ok(0)
            }
        },
        11 => tfn(21, sift_agg_placeholder_above_join as *mut c_void, &[a0]),
        12 => {
            ap.u[0] = 5;
            ap.u[1] = a0;
            ap_op(102, &mut ap)?;
            Ok(ap.u[2])
        }
        13 => Ok(fd_get(u2p(a0), FD_ALTERNATIVESUBPLAN_SUBPLANS)),
        14 => {
            let [root, ext, dr, jo, jlo, ju] = fd_batch(
                u2p(a0),
                [
                    FD_AGGPLAN_ROOT,
                    FD_AGGPLAN_SPEC_EXT,
                    FD_AGGPLAN_DERIVE_RAISES,
                    FD_AGGPLAN_JEXPR_ORDER,
                    FD_AGGPLAN_JEXPR_LAST_ORDER,
                    FD_AGGPLAN_JEXPR_UNORDERED,
                ],
            );
            let sp = ap_host::fd_addr(u2p(a0), FD_AGGPLAN_SPEC);
            let gw = fd_get(sp, FD_SIFTAGGSPEC_GEN_WRITTEN);
            let mut ta = SiftApArgs::default();
            ta.p[0] = u2p(a1);
            ap_op(100, &mut ta)?;
            let mut bt = SiftApArgs::default();
            bt.u[0] = 1;
            bt.u[1] = ta.u[0];
            ap_op(101, &mut bt)?;
            let rt = bt.u[0];
            let raises = if root != 0 {
                tfn(
                    1,
                    agg_planned_virtual_expr_may_raise as *mut c_void,
                    &[root, a1],
                )? != 0
            } else {
                tfn(0, agg_node_may_raise as *mut c_void, &[a1])? != 0
            };
            let [jrow, jx] = if ext != 0 {
                fd_batch(u2p(ext), [FD_SIFTAGGEXT_JEXPR_ROW, FD_SIFTAGGEXT_JEXPR])
            } else {
                [0, 0]
            };
            let piped = u64::from(crate::agg::plan::host::inlines::sift_agg_ext_piped(u2p(
                ext,
            )));
            let gr = tfn(0, sift_agg_gen_raises as *mut c_void, &[gw])?;
            let abj = tfn(21, sift_agg_placeholder_above_join as *mut c_void, &[a1])?;
            let pgok = tfn(1, sift_agg_pgexpr_plan_ok as *mut c_void, &[root, abj])?;
            let cvc = ast_op(4, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0];
            let nat = tfn(5, sift_agg_type_native as *mut c_void, &[rt])?;
            let gen_ok = u64::from(
                a2 != 0
                    && tfn(5, sift_agg_type_generic as *mut c_void, &[rt])? != 0
                    && tfn(5, sift_genkey_supported as *mut c_void, &[rt])? != 0,
            );
            let jx_raises = u64::from(
                raises
                    && jx != 0
                    && if root != 0 {
                        tfn(
                            1,
                            agg_planned_virtual_expr_may_raise as *mut c_void,
                            &[root, jx],
                        )? != 0
                    } else {
                        tfn(0, agg_node_may_raise as *mut c_void, &[jx])? != 0
                    },
            );
            io.out[1] = (jo as u32 as u64) | ((jlo as u32 as u64) << 32);
            let bits = piped
                | (u64::from(dr != 0) << 1)
                | (gr << 2)
                | (u64::from(raises) << 3)
                | (pgok << 4)
                | (cvc << 5)
                | (nat << 6)
                | (gen_ok << 7)
                | (u64::from(ju != 0) << 8)
                | (u64::from(jrow != 0) << 9)
                | (u64::from(jx != 0) << 10)
                | (jx_raises << 11);
            Ok(bits | (rt << 32))
        }
        15 => {
            let je = tfn(22, sift_agg_pair_expr as *mut c_void, &[a0, a1])?;
            if je == 0 {
                return Ok(0);
            }
            fd_set_batch(
                u2p(a0),
                [
                    (FD_AGGPLAN_JEXPR_UNORDERED, u64::from((a2 & 1) != 0)),
                    (FD_AGGPLAN_JEXPR_LAST_ORDER, a3 as i32 as i64 as u64),
                ],
            );
            let ext = u2p(fd_get(u2p(a0), FD_AGGPLAN_SPEC_EXT));
            fd_set(ext, FD_SIFTAGGEXT_JEXPR_ROW, u64::from((a2 & 2) != 0));
            let cur = u2p(fd_get(ext, FD_SIFTAGGEXT_JEXPR));
            let nw = list_op(0, cur, u2p(je), 0, 0)?.p[0];
            fd_set(ext, FD_SIFTAGGEXT_JEXPR, p2u(nw));
            io.out[1] = list_q(0, nw, 0, ptr::null_mut(), 0) - 1;
            Ok(1)
        }
        16 => tfn(3, sift_agg_series_column as *mut c_void, &[a0, a1, a2]),
        17 => tfn(1, sift_agg_in_target as *mut c_void, &[a0, a1]),
        18 => tfn(1, sift_agg_unnest_exists_seed as *mut c_void, &[a0, a1]),
        19 => {
            fd_set(u2p(a0), FD_AGGPLAN_PG_INPUT, a1);
            let ops = u2p(fd_get(u2p(a0), FD_AGGPLAN_OPS));
            let zn = fd_get(ops, FD_SIFTSTOREOPS_ZONE);
            ap.u[0] = 11;
            ap.p[0] = ops;
            ap_q(11, &mut ap);
            fd_set(
                u2p(a0),
                FD_AGGPLAN_CHECK_PATH_AVG,
                u64::from(zn != 0 && (ap.u[2] & (1 << 13)) != 0),
            );
            Ok(0)
        }
        20 => {
            let tests = (a4 & 1) != 0;
            let cut_eq = (a4 & 2) != 0;
            let topk = a3 as u32;
            let ok = if tests && topk == 0 {
                tfn(
                    3,
                    sift_agg_unnest_exists_compile as *mut c_void,
                    &[a0, a1, a2],
                )? != 0
            } else {
                let c = if topk > 0 {
                    tfn(
                        9,
                        sift_agg_rows_compile as *mut c_void,
                        &[a0, u64::from(topk)],
                    )? != 0
                } else {
                    tfn(3, sift_agg_compile_on as *mut c_void, &[a0, a1, a2])? != 0
                };
                c && (!tests || tfn(0, sift_agg_unnest_ready as *mut c_void, &[a0])? != 0)
            };
            if !ok {
                return Ok(0);
            }
            let [root, rel, xs] =
                fd_batch(u2p(a0), [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL, FD_AGGPLAN_XSEED]);
            let sp = ap_host::fd_addr(u2p(a0), FD_AGGPLAN_SPEC);
            let iq = fd_get(sp, FD_SIFTAGGSPEC_INDEXQUAL);
            if cut_eq && iq != 0 {
                let stripped = tfn(22, sift_agg_strip_safe_json_casts as *mut c_void, &[a0, iq])?;
                if tfn(
                    1,
                    agg_planned_qual_may_raise as *mut c_void,
                    &[root, stripped],
                )? != 0
                {
                    return Ok(0);
                }
            }
            fd_set(u2p(xs), FD_SIFTAGGEXT_CUT_EQUI_ONLY, u64::from(cut_eq));
            if cut_eq {
                fd_set(u2p(xs), FD_SIFTAGGEXT_QUALS_FIRST, 0);
            }
            let er = a5 & 0xFFFF_FFFF;
            fd_set_batch(
                u2p(xs),
                [
                    (FD_SIFTAGGEXT_EMPTY_READS, er),
                    (FD_SIFTAGGEXT_DIM_EMPTY_NONE, a5 >> 32),
                ],
            );
            // SAGG_EMPTY_FIRST == 1
            let fq = if er == 1 {
                tfn(22, sift_agg_join_first_quals as *mut c_void, &[root, rel])?
            } else {
                0
            };
            fd_set(u2p(xs), FD_SIFTAGGEXT_FIRST_QUALS, fq);
            Ok(1)
        }
        21 => {
            fd_set_batch(
                u2p(a0),
                [
                    (FD_AGGPLAN_SPEC_KEY_SHARE, 1.0f64.to_bits()),
                    (FD_AGGPLAN_SPEC_KEY_RUNS, 0),
                ],
            );
            Ok(0)
        }
        22 => {
            let [it, root, ops, relid, ext, rel] = fd_batch(
                u2p(a0),
                [
                    FD_AGGPLAN_IS_TABLE,
                    FD_AGGPLAN_ROOT,
                    FD_AGGPLAN_OPS,
                    FD_AGGPLAN_RELID,
                    FD_AGGPLAN_SPEC_EXT,
                    FD_AGGPLAN_REL,
                ],
            );
            let f = it == 0
                && tfn(
                    155,
                    sift_agg_found_planned as *mut c_void,
                    &[root, ops, relid, ext, i1 as u64, a1],
                )? != 0;
            if a3 != 0 {
                tfn(
                    34,
                    sift_agg_join_key_prune_one as *mut c_void,
                    &[a0, a3, a2, a4],
                )?;
            }
            io.out[1] = if f {
                0.0f64.to_bits()
            } else {
                tfn(141, sift_agg_dim_cost as *mut c_void, &[root, a1, rel])?
            };
            io.out[2] = fd_get(u2p(a1), FD_PATH_ROWS);
            Ok(u64::from(f))
        }
        23 => {
            fd_set(u2p(a0), FD_AGGPLAN_LIFT_ROWS, a1);
            if a3 == 0 {
                tfn(136, sift_agg_scope_route_price as *mut c_void, &[a0, a2])?;
            } else {
                tfn(31, sift_agg_scope_route_attach as *mut c_void, &[a0])?;
            }
            let xs = u2p(fd_get(u2p(a0), FD_AGGPLAN_XSEED));
            let rt = fd_get(xs, FD_SIFTAGGEXT_ROW_TESTS);
            io.out[1] = rt;
            io.out[2] = if rt != 0 {
                tfn(41, sift_agg_unnest_exists_cost as *mut c_void, &[a0])?
            } else {
                0.0f64.to_bits()
            };
            io.out[3] = fd_get(u2p(a0), FD_AGGPLAN_SPEC_KEY_SHARE);
            ap_q(10, &mut ap);
            Ok(ap.d[0].to_bits())
        }
        24 => {
            tfn(
                156,
                sift_agg_join_add_result as *mut c_void,
                &[a0, i1 as u32 as u64, a1, a2, a3, a4, a5, io.f[0].to_bits()],
            )?;
            Ok(0)
        }
        25 => {
            let oid = fd_get(u2p(a0), FD_INDEXOPTINFO_INDEXOID);
            let ops = tfn(27, sift_store_ops_for_oid as *mut c_void, &[oid, 0])?;
            Ok(u64::from(
                ops != 0 && fd_get(u2p(ops), FD_SIFTSTOREOPS_CONN) != 0,
            ))
        }
        26 => {
            ap_q(10, &mut ap);
            let force = (ap.u[0] & (1 << 4)) != 0;
            let [il, ps] = fd_batch(
                u2p(a0),
                [FD_RELOPTINFO_INDEXLIST, FD_RELOPTINFO_PART_SCHEME],
            );
            io.out[1] = il;
            io.out[2] = fd_get(u2p(a1), FD_RELOPTINFO_PATHLIST);
            Ok(u64::from(force || ps != 0))
        }
        27 => tfn(141, sift_agg_dim_cost as *mut c_void, &[a0, a1, a2]),
        28 => {
            io.out[1] = fd_get(u2p(a1), FD_PATH_TOTAL_COST);
            ap.u[0] = 5;
            ap.p[0] = u2p(a1);
            let dis = ap_q(11, &mut ap);
            let noted = tfn(68, sift_agg_arms_noted as *mut c_void, &[])? != 0
                && tfn(0, sift_agg_path_is_agg as *mut c_void, &[a1])? != 0;
            let mut pk = SiftApArgs::default();
            pk.u[0] = 5;
            pk.p[0] = u2p(fd_get(u2p(a0), FD_PLANNERINFO_QUERY_PATHKEYS));
            pk.p[1] = u2p(fd_get(u2p(a1), FD_PATH_PATHKEYS));
            ap_op(201, &mut pk)?;
            Ok(dis | (u64::from(noted) << 1) | (pk.u[0] << 2))
        }
        29 => tfn(1, sift_agg_join_fact_ok as *mut c_void, &[a0, a1]),
        30 => {
            let mut ok = false;
            io.out[1] = tfn(
                157,
                sift_agg_dim_rel_readable_lim as *mut c_void,
                &[a0, a1, p2u((&mut ok as *mut bool).cast())],
            )?;
            io.out[2] = u64::from(ok);
            Ok(u64::from(ok))
        }
        31 => Ok(fd_get(u2p(a0), FD_PLANNERINFO_JOIN_INFO_LIST)),
        32 => {
            let [jt, sl, sr] = fd_batch(
                u2p(a0),
                [
                    FD_SPECIALJOININFO_JOINTYPE,
                    FD_SPECIALJOININFO_SYN_LEFTHAND,
                    FD_SPECIALJOININFO_SYN_RIGHTHAND,
                ],
            );
            let sing = bms_q(9, u2p(sr), ptr::null(), 0) == 1;
            io.out[1] = if sing {
                bms_q(4, u2p(sr), ptr::null(), 0)
            } else {
                0
            };
            io.out[2] = sr;
            io.out[3] = sl;
            Ok(jt | (u64::from(sing) << 8))
        }
        33 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.i[0] = 8;
            Ok(op_d(10, ap)?.u[0])
        }
        _ => return tail::star_plan_leaf_part(io),
    }
}
