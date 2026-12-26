//! Non-throwing `PBQ_*` queries (ops 1..63) over `ap_host` (`agg_plan_pg_a.c`).

mod tail;
mod tail2;
use core::ffi::c_void;
use core::ptr;

use super::{p2u, tfn, u2p};
use crate::sys::crt::cachebudget_evict::sift_cache_used_in_xact;

unsafe extern "C" {}
use crate::agg_core::plan::pb::SiftPbLeafArgs;
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_q, arr_rw, bms_q, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_q,
    node_tags,
};
use crate::agg_plan_ffi::cost::SiftRsPbCostParams;

/// Maps `ap_ast_tags`/`ap_plan_tags`/`ap_path_tags` to `plan_bridge_pg.c`'s `pb_tag_map` IDs.
pub(super) fn map_pb_tag(p: *const c_void) -> u64 {
    if p.is_null() {
        return 0;
    }
    let (_, ast, plan, path, _) = node_tags(p, false);
    match ast {
        6 => return 1,   // Var
        7 => return 2,   // Const
        8 => return 3,   // Param
        9 => return 4,   // OpExpr
        10 => return 5,  // FuncExpr
        14 => return 6,  // ScalarArrayOpExpr
        11 => return 7,  // NullTest
        12 => return 8,  // BoolExpr
        13 => return 9,  // BooleanTest
        16 => return 10, // RelabelType
        17 => return 11, // Aggref
        22 => return 12, // GroupingFunc
        29 => return 13, // WindowFunc
        15 => return 14, // SubLink
        27 => return 15, // SubPlan
        21 => return 16, // PlaceHolderVar
        37 => return 17, // SubscriptingRef
        30 => return 18, // CaseExpr
        39 => return 19, // NullIfExpr
        1 => return 20,  // Query
        23 => return 21, // RangeTblEntry
        4 => return 22,  // JoinExpr
        3 => return 23,  // FromExpr
        42 => return 24, // RestrictInfo
        20 => return 25, // List
        65 => return 26, // SelectStmt
        66 => return 27, // ExecuteStmt
        _ => {}
    }
    match path {
        22 => return 30, // ProjectionPath
        20 => return 31, // GatherPath
        21 => return 32, // GatherMergePath
        10 => return 33, // CustomPath
        2 => return 34,  // IndexPath
        3 => return 35,  // BitmapHeapPath
        36 => return 36, // LimitPath
        8 => return 37,  // SubqueryScanPath
        24 => return 38, // SortPath
        25 => return 39, // IncrementalSortPath
        18 => return 40, // MemoizePath
        28 => return 41, // AggPath
        19 => return 42, // UniquePath
        11 => return 43, // NestPath
        12 => return 44, // MergePath
        13 => return 45, // HashPath
        17 => return 46, // MaterialPath
        _ => {}
    }
    match plan {
        20 => 50, // CustomScan
        7 => 51,  // SubqueryScan
        21 => 52, // Append
        22 => 53, // MergeAppend
        23 => 54, // BitmapAnd
        24 => 55, // BitmapOr
        18 => 56, // IndexScan
        19 => 57, // IndexOnlyScan
        33 => 58, // BitmapIndexScan
        25 => 59, // BitmapHeapScan
        9 => 60,  // CteScan
        28 => 61, // FunctionScan
        3 => 62,  // NestLoop
        1 => 63,  // HashJoin
        2 => 64,  // MergeJoin
        10 => 65, // Agg
        5 => 67,  // Sort
        6 => 68,  // IncrementalSort
        30 => 69, // Limit
        8 => 70,  // Result
        11 => 71, // WindowAgg
        42 => 73, // Unique
        12 => 74, // Material
        13 => 75, // Gather
        14 => 76, // GatherMerge
        41 => 77, // Memoize
        4 => 78,  // Hash
        17 => 79, // SeqScan
        47 => 66, // Group
        48 => 72, // ProjectSet
        _ => 0,
    }
}

pub(super) fn map_raw_tag(raw: u32) -> u64 {
    let mut g0 = SiftApArgs::default();
    g0.u[0] = 6;
    let _ = (raw, &mut g0);
    // All remaining tags (T_Group, T_ProjectSet, T_SelectStmt, T_ExecuteStmt) are handled via map_pb_tag once added to ap_plan_tags/ap_ast_tags.
    0
}

pub(super) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    let p0 = a.p[0];
    let p1 = a.p[1];
    let u0 = a.u[0];
    let i0 = a.i[0];
    let mut ap = SiftApArgs::default();
    match op {
        1 => map_pb_tag(p0),
        2 => list_q(0, p0, 0, ptr::null_mut(), 0),
        3 => {
            a.p[0] = u2p(list_q(1, p0, i0, ptr::null_mut(), 0));
            0
        }
        4 => list_q(2, p0, i0, ptr::null_mut(), 0),
        5 => list_q(3, p0, i0, ptr::null_mut(), 0),
        6 => {
            list_q(4, p0, i0, p1, 0);
            0
        }
        7 => list_q(6, p0, 0, p1, 0),
        8 => list_q(7, p0, i0, ptr::null_mut(), 0),
        9 => list_q(8, p0, 0, ptr::null_mut(), u0),
        10 => bms_q(
            if u0 == 0 {
                0
            } else if u0 == 1 {
                1
            } else {
                9
            },
            p0,
            ptr::null(),
            0,
        ),
        11 => bms_q(3, p0, ptr::null(), i0),
        12 => bms_q(2, p0, ptr::null(), i0),
        13 => bms_q(if u0 == 0 { 6 } else { 7 }, p0, p1, 0),
        14 => {
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            let mut g6 = SiftApArgs::default();
            g6.u[0] = 6;
            ap_q(10, &mut g6);
            let mut g8 = SiftApArgs::default();
            g8.u[0] = 8;
            ap_q(10, &mut g8);
            let wm = (g0.i[0].max(64) as u64) * 1024;
            let hm = ((wm as f64) * g8.d[0]) as u64;
            let params = SiftRsPbCostParams {
                seq_page_cost: g0.d[3],
                random_page_cost: g0.d[4],
                cpu_tuple_cost: g0.d[1],
                cpu_index_tuple_cost: g0.d[2],
                cpu_operator_cost: g0.d[0],
                parallel_setup_cost: g0.d[5],
                parallel_tuple_cost: g6.d[1],
                effective_cache_pages: g0.i[2] as f64,
                shared_buffers_pages: g8.i[0] as f64,
                work_mem_bytes: wm,
                hash_mem_bytes: hm,
                max_parallel_workers: g0.i[1] as i32,
                granule_rows: g6.d[2] as u32,
            };
            // SAFETY: `p0` is valid writable `*mut SiftRsPbCostParams`.
            unsafe { *p0.cast::<SiftRsPbCostParams>() = params };
            0
        }
        15 => {
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            let mut g6 = SiftApArgs::default();
            g6.u[0] = 6;
            ap_q(10, &mut g6);
            let mut g7 = SiftApArgs::default();
            g7.u[0] = 7;
            ap_q(10, &mut g7);
            let mut g8 = SiftApArgs::default();
            g8.u[0] = 8;
            ap_q(10, &mut g8);
            let f0 = g0.u[0];
            let f8 = g8.u[7];
            let flags = (f0 & 1) // sift_enable_agg
                | (((f0 >> 6) & 1) << 1) // sift_planning_without_sift_agg
                | (((g6.u[6] >> 5) & 1) << 2) // sift_enable_scan
                | (((f0 >> 2) & 1) << 3) // sift_agg_scope
                | (((f0 >> 1) & 1) << 4) // sift_agg_force
                | (((f0 >> 3) & 1) << 5) // sift_agg_exact_float
                | ((f8 & 1) << 6) // sift_enable_col_scan
                | (((f8 >> 1) & 1) << 7) // parallel_leader_participation
                | (((f8 >> 2) & 1) << 8) // sift_explain_refusals
                | (((f0 >> 11) & 1) << 9); // enable_hashjoin
            *a = SiftPbLeafArgs {
                u: [flags, g7.u[5], g6.u[6] >> 32, 0, 0, 0, 0, 0],
                i: [g0.i[1], g0.i[0], 0, 0],
                ..Default::default()
            };
            0
        }
        16 => {
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            let mut g6 = SiftApArgs::default();
            g6.u[0] = 6;
            ap_q(10, &mut g6);
            *a = SiftPbLeafArgs {
                u: [g6.d[2] as u64, 0, 0, 0, 0, 0, 0, 0],
                d: [g0.d[0], g0.d[1], g0.d[2], g0.d[4], g0.d[3], 0.0],
                ..Default::default()
            };
            0
        }
        18 => {
            ap.u[0] = 4;
            ap.u[1] = if u0 == 0 {
                2
            } else if u0 == 1 {
                0
            } else {
                3
            };
            ap.u[2] = a.u[1];
            ap_q(10, &mut ap);
            0
        }
        19 => {
            let mut g8 = SiftApArgs::default();
            g8.u[0] = 8;
            ap_q(10, &mut g8);
            match u0 {
                0 => (g8.u[7] >> 8) & 0xFFFF,
                1 => (g8.u[7] >> 24) & 0xFFFF,
                _ => (g8.u[7] >> 40) & 0xFFFF,
            }
        }
        20 => {
            let mut g7 = SiftApArgs::default();
            g7.u[0] = 7;
            ap_q(10, &mut g7);
            let mut g8 = SiftApArgs::default();
            g8.u[0] = 8;
            ap_q(10, &mut g8);
            *a = SiftPbLeafArgs {
                u: [
                    g8.u[0], g8.u[1], g8.u[2], g8.u[3], g8.u[4], g7.u[2], g7.u[3], g7.u[4],
                ],
                ..Default::default()
            };
            0
        }
        21 => {
            let [parse, br, pgc, rm, ec, pr, glob, sras] = fd_batch(
                p0,
                [
                    FD_PLANNERINFO_PARSE,
                    FD_PLANNERINFO_ALL_BASERELS,
                    FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
                    FD_PLANNERINFO_ROWMARKS,
                    FD_PLANNERINFO_EQ_CLASSES,
                    FD_PLANNERINFO_PARENT_ROOT,
                    FD_PLANNERINFO_GLOB,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                ],
            );
            let [ut, ql] = fd_batch(
                p0,
                [
                    FD_PLANNERINFO_UPPER_TARGETS_UPPERREL_GROUP_AGG,
                    FD_PLANNERINFO_QUERY_LEVEL,
                ],
            );
            let ut_ex = if ut != 0 {
                fd_get(u2p(ut), FD_PATHTARGET_EXPRS)
            } else {
                0
            };
            let pmok =
                u64::from(glob != 0 && fd_get(u2p(glob), FD_PLANNERGLOBAL_PARALLELMODEOK) != 0);
            *a = SiftPbLeafArgs {
                p: [
                    u2p(parse),
                    u2p(br),
                    u2p(pgc),
                    u2p(rm),
                    u2p(ec),
                    u2p(ut_ex),
                    u2p(pr),
                    ptr::null_mut(),
                ],
                u: [pmok, 0, 0, 0, 0, 0, 0, 0],
                i: [sras as i64, ql as i64, 0, 0],
                ..Default::default()
            };
            0
        }
        22 => {
            let rtes = fd_get(p0, FD_PLANNERINFO_SIMPLE_RTE_ARRAY);
            a.p[0] = u2p(if rtes != 0 {
                arr_rw(u2p(rtes), 8, u0, false, 0)
            } else {
                0
            });
            0
        }
        23 => {
            let rels = fd_get(p0, FD_PLANNERINFO_SIMPLE_REL_ARRAY);
            a.p[0] = u2p(if rels != 0 {
                arr_rw(u2p(rels), 8, i0 as u64, false, 0)
            } else {
                0
            });
            0
        }
        24 => {
            let [rt, lc, ct, ha, hwf, hts, hdo, hsl] = fd_batch(
                p0,
                [
                    FD_QUERY_RTABLE,
                    FD_QUERY_LIMITCOUNT,
                    FD_QUERY_COMMANDTYPE,
                    FD_QUERY_HASAGGS,
                    FD_QUERY_HASWINDOWFUNCS,
                    FD_QUERY_HASTARGETSRFS,
                    FD_QUERY_HASDISTINCTON,
                    FD_QUERY_HASSUBLINKS,
                ],
            );
            let [hrs, lop] = fd_batch(p0, [FD_QUERY_HASROWSECURITY, FD_QUERY_LIMITOPTION]);
            let fl = ha | (hwf << 1) | (hts << 2) | (hdo << 3) | (hsl << 4) | (hrs << 5);
            *a = SiftPbLeafArgs {
                p: [
                    u2p(rt),
                    u2p(lc),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [ct, fl, lop, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        25 => {
            let [tl, gc, gs, dc, hq, cl, jt, so] = fd_batch(
                p0,
                [
                    FD_QUERY_TARGETLIST,
                    FD_QUERY_GROUPCLAUSE,
                    FD_QUERY_GROUPINGSETS,
                    FD_QUERY_DISTINCTCLAUSE,
                    FD_QUERY_HAVINGQUAL,
                    FD_QUERY_CTELIST,
                    FD_QUERY_JOINTREE,
                    FD_QUERY_SETOPERATIONS,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(tl),
                    u2p(gc),
                    u2p(gs),
                    u2p(dc),
                    u2p(hq),
                    u2p(cl),
                    u2p(jt),
                    u2p(so),
                ],
                ..Default::default()
            };
            0
        }
        26 => {
            let [rids, rt, lr, pl, il, ctp, ps, rok] = fd_batch(
                p0,
                [
                    FD_RELOPTINFO_RELIDS,
                    FD_RELOPTINFO_RELTARGET,
                    FD_RELOPTINFO_LATERAL_RELIDS,
                    FD_RELOPTINFO_PATHLIST,
                    FD_RELOPTINFO_INDEXLIST,
                    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
                    FD_RELOPTINFO_PART_SCHEME,
                    FD_RELOPTINFO_RELOPTKIND,
                ],
            );
            let [rid, cp, pgs, tsp, tups, rows, avf, bcs] = fd_batch(
                p0,
                [
                    FD_RELOPTINFO_RELID,
                    FD_RELOPTINFO_CONSIDER_PARALLEL,
                    FD_RELOPTINFO_PAGES,
                    FD_RELOPTINFO_RELTABLESPACE,
                    FD_RELOPTINFO_TUPLES,
                    FD_RELOPTINFO_ROWS,
                    FD_RELOPTINFO_ALLVISFRAC,
                    FD_RELOPTINFO_BASERESTRICTCOST_STARTUP,
                ],
            );
            let bcp = fd_get(p0, FD_RELOPTINFO_BASERESTRICTCOST_PER_TUPLE);
            let rtex = if rt != 0 {
                fd_get(u2p(rt), FD_PATHTARGET_EXPRS)
            } else {
                0
            };
            *a = SiftPbLeafArgs {
                p: [
                    u2p(rids),
                    u2p(rt),
                    u2p(lr),
                    u2p(pl),
                    u2p(il),
                    u2p(ctp),
                    u2p(ps),
                    u2p(rtex),
                ],
                u: [rok, rid, cp, pgs, tsp, 0, 0, 0],
                d: [
                    f64::from_bits(tups),
                    f64::from_bits(rows),
                    f64::from_bits(avf),
                    f64::from_bits(bcs),
                    f64::from_bits(bcp),
                    0.0,
                ],
                ..Default::default()
            };
            0
        }
        27 => {
            let [bri, ji, sl, sr, csp] = fd_batch(
                p0,
                [
                    FD_RELOPTINFO_BASERESTRICTINFO,
                    FD_RELOPTINFO_JOININFO,
                    FD_RELOPTINFO_STATLIST,
                    FD_RELOPTINFO_SUBROOT,
                    FD_RELOPTINFO_CHEAPEST_STARTUP_PATH,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(bri),
                    u2p(ji),
                    u2p(sl),
                    u2p(sr),
                    u2p(csp),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
            0
        }
        28 => {
            let [ts, sq, sub, fns, vl, cn, rk, rkd] = fd_batch(
                p0,
                [
                    FD_RANGETBLENTRY_TABLESAMPLE,
                    FD_RANGETBLENTRY_SECURITYQUALS,
                    FD_RANGETBLENTRY_SUBQUERY,
                    FD_RANGETBLENTRY_FUNCTIONS,
                    FD_RANGETBLENTRY_VALUES_LISTS,
                    FD_RANGETBLENTRY_CTENAME,
                    FD_RANGETBLENTRY_RTEKIND,
                    FD_RANGETBLENTRY_RELKIND,
                ],
            );
            let [inh, lat, sr, fo, rid, cl] = fd_batch(
                p0,
                [
                    FD_RANGETBLENTRY_INH,
                    FD_RANGETBLENTRY_LATERAL,
                    FD_RANGETBLENTRY_SELF_REFERENCE,
                    FD_RANGETBLENTRY_FUNCORDINALITY,
                    FD_RANGETBLENTRY_RELID,
                    FD_RANGETBLENTRY_CTELEVELSUP,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(ts),
                    u2p(sq),
                    u2p(sub),
                    u2p(fns),
                    u2p(vl),
                    u2p(cn),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [
                    rk,
                    rkd & 0xFF,
                    inh | (lat << 1) | (sr << 2) | (fo << 3),
                    rid,
                    cl,
                    0,
                    0,
                    0,
                ],
                ..Default::default()
            };
            0
        }
        29 => {
            let [ip, ir, oid, am, pgs, hyp, pok, ic] = fd_batch(
                p0,
                [
                    FD_INDEXOPTINFO_INDPRED,
                    FD_INDEXOPTINFO_INDRESTRICTINFO,
                    FD_INDEXOPTINFO_INDEXOID,
                    FD_INDEXOPTINFO_RELAM,
                    FD_INDEXOPTINFO_PAGES,
                    FD_INDEXOPTINFO_HYPOTHETICAL,
                    FD_INDEXOPTINFO_PREDOK,
                    FD_INDEXOPTINFO_INDEXCOLLATIONS,
                ],
            );
            let [nc, nkc] = fd_batch(p0, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_NKEYCOLUMNS]);
            let c0 = if ic != 0 {
                arr_rw(u2p(ic), 4, 0, false, 0)
            } else {
                0
            };
            *a = SiftPbLeafArgs {
                p: [
                    u2p(ip),
                    u2p(ir),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [oid, am, pgs, hyp | (pok << 1), c0, 0, 0, 0],
                i: [nc as i64, nkc as i64, 0, 0],
                ..Default::default()
            };
            0
        }
        30 => {
            let [cl, oc, cr, rr, pc, pd, cj, ns] = fd_batch(
                p0,
                [
                    FD_RESTRICTINFO_CLAUSE,
                    FD_RESTRICTINFO_ORCLAUSE,
                    FD_RESTRICTINFO_CLAUSE_RELIDS,
                    FD_RESTRICTINFO_REQUIRED_RELIDS,
                    FD_RESTRICTINFO_PSEUDOCONSTANT,
                    FD_RESTRICTINFO_IS_PUSHED_DOWN,
                    FD_RESTRICTINFO_CAN_JOIN,
                    FD_RESTRICTINFO_NORM_SELEC,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(cl),
                    u2p(oc),
                    u2p(cr),
                    u2p(rr),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [pc | (pd << 1) | (cj << 2), 0, 0, 0, 0, 0, 0, 0],
                d: [f64::from_bits(ns), 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
            0
        }
        31 => {
            let [vn, va, vl, vt, vc, vm, nr] = fd_batch(
                p0,
                [
                    FD_VAR_VARNO,
                    FD_VAR_VARATTNO,
                    FD_VAR_VARLEVELSUP,
                    FD_VAR_VARTYPE,
                    FD_VAR_VARCOLLID,
                    FD_VAR_VARTYPMOD,
                    FD_VAR_VARNULLINGRELS,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(nr),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [vn, vt, vl, vc, 0, 0, 0, 0],
                i: [va as i64, vm as i64, 0, 0],
                ..Default::default()
            };
            0
        }
        32 => {
            let [ct, nl, bv, clen, cv] = fd_batch(
                p0,
                [
                    FD_CONST_CONSTTYPE,
                    FD_CONST_CONSTISNULL,
                    FD_CONST_CONSTBYVAL,
                    FD_CONST_CONSTLEN,
                    FD_CONST_CONSTVALUE,
                ],
            );
            let iv: i64 = if nl != 0 {
                0
            } else if ct == 21 {
                cv as i16 as i64
            } else if ct == 23 || ct == 1082 {
                cv as i32 as i64
            } else if ct == 20 || ct == 1114 || ct == 1184 {
                cv as i64
            } else {
                0
            };
            let dv: f64 = if nl != 0 {
                0.0
            } else if ct == 700 {
                f32::from_bits(cv as u32) as f64
            } else if ct == 701 {
                f64::from_bits(cv)
            } else {
                0.0
            };
            let u3 = if nl != 0 {
                0
            } else if ct == 27 {
                ap.u[0] = 17;
                ap.p[0] = p0;
                ap_q(11, &mut ap)
            } else if ct == 26 {
                cv & 0xFFFF_FFFF
            } else {
                0
            };
            *a = SiftPbLeafArgs {
                u: [ct, nl, bv, u3, 0, 0, 0, 0],
                i: [iv, clen as i64, 0, 0],
                d: [dv, 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
            0
        }
        _ => return tail::dispatch_part(op, a),
    }
}
