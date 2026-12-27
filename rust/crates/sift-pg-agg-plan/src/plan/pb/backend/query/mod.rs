//! Non-throwing `PBQ_*` queries (ops 1..63) over `ap_host` (`agg_plan_pg_ast.c`).

#[cfg(feature = "host-pg")]
pub mod node_fields;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use core::ffi::c_void;
use core::ptr;

use super::{p2u, u2p};
use crate::hooks::sift_cache_used_in_xact;

use crate::plan::cost::model::SiftRsPbCostParams;
use crate::plan::host::client::SiftApArgs as SiftPbLeafArgs;
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    node_tags,
};
use crate::plan::host::fields::*;

/// Maps `ap_ast_tags`/`ap_plan_tags`/`ap_path_tags` to `plan_bridge_pg.c`'s `pb_tag_map` IDs.
pub fn map_pb_tag(p: *const c_void) -> u64 {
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

pub fn map_raw_tag(raw: u32) -> u64 {
    let mut g0 = SiftApArgs::default();
    g0.u[0] = 6;
    let _ = (raw, &mut g0);
    // All remaining tags (T_Group, T_ProjectSet, T_SelectStmt, T_ExecuteStmt) are handled via map_pb_tag once added to ap_plan_tags/ap_ast_tags.
    0
}

pub fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    let p0 = a.p[0];
    let p1 = a.p[1];
    let u0 = a.u[0];
    let i0 = a.i[0];
    match op {
        1 => map_pb_tag(p0),
        2 => list_length(p0),
        3 => {
            a.p[0] = u2p(list_ptr(p0, i0));
            0
        }
        4 => crate::plan::host::client::list_int(p0, i0),
        5 => crate::plan::host::client::list_oid(p0, i0),
        6 => {
            crate::plan::host::client::list_replace(p0, i0, p1);
            0
        }
        7 => crate::plan::host::client::contains_ptr(p0, p1),
        8 => crate::plan::host::client::contains_int(p0, i0),
        9 => crate::plan::host::client::contains_oid(p0, u0),
        10 => match u0 {
            0 => u64::from(p0.is_null()),
            1 => crate::plan::host::client::bitmap(p0).count(),
            _ => crate::plan::host::client::bitmap(p0).membership(),
        },
        11 => crate::plan::host::client::bitmap(p0).next((i0) as i32) as u64,
        12 => u64::from(crate::plan::host::client::bitmap(p0).member((i0) as i32)),
        13 => u64::from(if u0 == 0 {
            crate::plan::host::client::bitmap(p0).equals(crate::plan::host::client::bitmap(p1))
        } else {
            crate::plan::host::client::bitmap(p0).subset(crate::plan::host::client::bitmap(p1))
        }),
        14 => {
            let g0 = crate::plan::host::snapshot::planner_settings();
            let g6 = crate::plan::host::snapshot::path_settings();
            let g8 = crate::plan::host::snapshot::scan_settings();
            let wm = (g0.work_mem.max(64) as u64) * 1024;
            let hm = ((wm as f64) * g8.hash_multiplier) as u64;
            let params = SiftRsPbCostParams {
                seq_page_cost: g0.seq_cost,
                random_page_cost: g0.random_cost,
                cpu_tuple_cost: g0.tuple_cost,
                cpu_index_tuple_cost: g0.index_cost,
                cpu_operator_cost: g0.operator_cost,
                parallel_setup_cost: g0.setup_cost,
                parallel_tuple_cost: g6.parallel_cost,
                effective_cache_pages: g0.cache_pages as f64,
                shared_buffers_pages: g8.buffers as f64,
                work_mem_bytes: wm,
                hash_mem_bytes: hm,
                max_parallel_workers: g0.max_workers as i32,
                granule_rows: g6.granule_rows as u32,
            };
            // SAFETY: `p0` is valid writable `*mut SiftRsPbCostParams`.
            unsafe { *p0.cast::<SiftRsPbCostParams>() = params };
            0
        }
        15 => {
            let g0 = crate::plan::host::snapshot::planner_settings();
            let g6 = crate::plan::host::snapshot::path_settings();
            let g7 = crate::plan::host::snapshot::store_settings();
            let g8 = crate::plan::host::snapshot::scan_settings();
            let f0 = g0.flags;
            let f8 = g8.flags;
            let flags = (f0 & 1) // sift_enable_agg
                | (((f0 >> 6) & 1) << 1) // sift_planning_without_sift_agg
                | (((g6.flags >> 5) & 1) << 2) // sift_enable_scan
                | (((f0 >> 2) & 1) << 3) // sift_agg_scope
                | (((f0 >> 1) & 1) << 4) // sift_agg_force
                | (((f0 >> 3) & 1) << 5) // sift_agg_exact_float
                | ((f8 & 1) << 6) // sift_enable_col_scan
                | (((f8 >> 1) & 1) << 7) // parallel_leader_participation
                | (((f8 >> 2) & 1) << 8) // sift_explain_refusals
                | (((f0 >> 11) & 1) << 9); // enable_hashjoin
            *a = SiftPbLeafArgs::default()
                .with_u(&[flags, g7.format_version, g6.flags >> 32])
                .with_i(&[g0.max_workers, g0.work_mem]);
            0
        }
        16 => {
            let g0 = crate::plan::host::snapshot::planner_settings();
            let g6 = crate::plan::host::snapshot::path_settings();
            *a = SiftPbLeafArgs::default()
                .with_u(&[g6.granule_rows as u64])
                .with_d(&[
                    g0.operator_cost,
                    g0.tuple_cost,
                    g0.index_cost,
                    g0.random_cost,
                    g0.seq_cost,
                ]);
            0
        }
        18 => {
            use crate::plan::host::snapshot::*;
            // SAFETY: only the current backend's planner settings are changed.
            unsafe {
                match u0 {
                    0 => sift_ap_set_explain_refusals(a.u[1] != 0),
                    1 => sift_ap_set_without_agg(a.u[1] != 0),
                    _ => sift_ap_set_hashjoin(a.u[1] != 0),
                }
            }

            0
        }
        19 => {
            let g8 = crate::plan::host::snapshot::scan_settings();
            match u0 {
                0 => (g8.flags >> 8) & 0xFFFF,
                1 => (g8.flags >> 24) & 0xFFFF,
                _ => (g8.flags >> 40) & 0xFFFF,
            }
        }
        20 => {
            let g7 = crate::plan::host::snapshot::store_settings();
            let g8 = crate::plan::host::snapshot::scan_settings();
            *a = SiftPbLeafArgs::default().with_u(&[
                g8.col_am,
                g8.scope_am,
                g8.table_am,
                g8.preagg_am,
                g8.proj_am,
                g7.match_op,
                g7.match_func,
                g7.match_index,
            ]);
            0
        }
        21 => {
            let [parse, br, pgc, rm, ec, pr, glob, sras] = fd_batch(p0, PLANNER_ROOT_FIELDS);
            let [ut, ql] = fd_batch(
                p0,
                [
                    FD_PLANNERINFO_UPPER_TARGETS_UPPERREL_GROUP_AGG,
                    FD_PLANNERINFO_QUERY_LEVEL,
                ],
            );
            let ut_ex = fd_get(u2p(ut), FD_PATHTARGET_EXPRS);
            let pmok =
                u64::from(glob != 0 && fd_get(u2p(glob), FD_PLANNERGLOBAL_PARALLELMODEOK) != 0);
            *a = SiftPbLeafArgs::default()
                .with_p(&[parse, br, pgc, rm, ec, ut_ex, pr].map(u2p))
                .with_u(&[pmok])
                .with_i(&[sras as i64, ql as i64]);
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
            let [rt, lc, ct, ha, hwf, hts, hdo, hsl] = fd_batch(p0, BRIDGE_QUERY_FLAGS_FIELDS);
            let [hrs, lop] = fd_batch(p0, [FD_QUERY_HASROWSECURITY, FD_QUERY_LIMITOPTION]);
            let fl = ha | (hwf << 1) | (hts << 2) | (hdo << 3) | (hsl << 4) | (hrs << 5);
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(rt), u2p(lc)])
                .with_u(&[ct, fl, lop]);
            0
        }
        25 => {
            let [tl, gc, gs, dc, hq, cl, jt, so] = fd_batch(p0, BRIDGE_QUERY_CLAUSES_FIELDS);
            *a = SiftPbLeafArgs::default().with_p(&[tl, gc, gs, dc, hq, cl, jt, so].map(u2p));
            0
        }
        26 => {
            let [rids, rt, lr, pl, il, ctp, ps, rok] = fd_batch(p0, BRIDGE_REL_PATHS_FIELDS);
            let [rid, cp, pgs, tsp, tups, rows, avf, bcs] = fd_batch(p0, BRIDGE_REL_STATS_FIELDS);
            let bcp = fd_get(p0, FD_RELOPTINFO_BASERESTRICTCOST_PER_TUPLE);
            let rtex = fd_get(u2p(rt), FD_PATHTARGET_EXPRS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[rids, rt, lr, pl, il, ctp, ps, rtex].map(u2p))
                .with_u(&[rok, rid, cp, pgs, tsp])
                .with_d(&[
                    f64::from_bits(tups),
                    f64::from_bits(rows),
                    f64::from_bits(avf),
                    f64::from_bits(bcs),
                    f64::from_bits(bcp),
                ]);
            0
        }
        27 => {
            read_fields!(
                p0,
                bri = FD_RELOPTINFO_BASERESTRICTINFO,
                ji = FD_RELOPTINFO_JOININFO,
                sl = FD_RELOPTINFO_STATLIST,
                sr = FD_RELOPTINFO_SUBROOT,
                csp = FD_RELOPTINFO_CHEAPEST_STARTUP_PATH
            );
            *a = SiftPbLeafArgs::default().with_p(&[bri, ji, sl, sr, csp].map(u2p));
            0
        }
        28 => {
            let [ts, sq, sub, fns, vl, cn, rk, rkd] = fd_batch(p0, RTE_SOURCES_FIELDS);
            let [inh, lat, sr, fo, rid, cl] = fd_batch(p0, BRIDGE_RTE_FLAGS_FIELDS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[ts, sq, sub, fns, vl, cn].map(u2p))
                .with_u(&[
                    rk,
                    rkd & 0xFF,
                    inh | (lat << 1) | (sr << 2) | (fo << 3),
                    rid,
                    cl,
                ]);
            0
        }
        29 => {
            let [ip, ir, oid, am, pgs, hyp, pok, ic] = fd_batch(p0, INDEX_PROPERTIES_FIELDS);
            let [nc, nkc] = fd_batch(p0, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_NKEYCOLUMNS]);
            let c0 = if ic != 0 {
                arr_rw(u2p(ic), 4, 0, false, 0)
            } else {
                0
            };
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(ip), u2p(ir)])
                .with_u(&[oid, am, pgs, hyp | (pok << 1), c0])
                .with_i(&[nc as i64, nkc as i64]);
            0
        }
        30 => {
            let [cl, oc, cr, rr, pc, pd, cj, ns] = fd_batch(p0, BRIDGE_RESTRICTION_FIELDS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[cl, oc, cr, rr].map(u2p))
                .with_u(&[pc | (pd << 1) | (cj << 2)])
                .with_d(&[f64::from_bits(ns)]);
            0
        }
        31 => {
            let [vn, va, vl, vt, vc, vm, nr] = fd_batch(p0, VAR_FIELDS_FIELDS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(nr)])
                .with_u(&[vn, vt, vl, vc])
                .with_i(&[va as i64, vm as i64]);
            0
        }
        32 => {
            read_fields!(
                p0,
                ct = FD_CONST_CONSTTYPE,
                nl = FD_CONST_CONSTISNULL,
                bv = FD_CONST_CONSTBYVAL,
                clen = FD_CONST_CONSTLEN,
                cv = FD_CONST_CONSTVALUE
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
                inspect::tid(p0)
            } else if ct == 26 {
                cv & 0xFFFF_FFFF
            } else {
                0
            };
            *a = SiftPbLeafArgs::default()
                .with_u(&[ct, nl, bv, u3])
                .with_i(&[iv, clen as i64])
                .with_d(&[dv]);
            0
        }
        _ => return tail::dispatch_part(op, a),
    }
}

const PLANNER_ROOT_FIELDS: [u16; 8] = [
    FD_PLANNERINFO_PARSE,
    FD_PLANNERINFO_ALL_BASERELS,
    FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
    FD_PLANNERINFO_ROWMARKS,
    FD_PLANNERINFO_EQ_CLASSES,
    FD_PLANNERINFO_PARENT_ROOT,
    FD_PLANNERINFO_GLOB,
    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
];
const BRIDGE_QUERY_FLAGS_FIELDS: [u16; 8] = [
    FD_QUERY_RTABLE,
    FD_QUERY_LIMITCOUNT,
    FD_QUERY_COMMANDTYPE,
    FD_QUERY_HASAGGS,
    FD_QUERY_HASWINDOWFUNCS,
    FD_QUERY_HASTARGETSRFS,
    FD_QUERY_HASDISTINCTON,
    FD_QUERY_HASSUBLINKS,
];
const BRIDGE_QUERY_CLAUSES_FIELDS: [u16; 8] = [
    FD_QUERY_TARGETLIST,
    FD_QUERY_GROUPCLAUSE,
    FD_QUERY_GROUPINGSETS,
    FD_QUERY_DISTINCTCLAUSE,
    FD_QUERY_HAVINGQUAL,
    FD_QUERY_CTELIST,
    FD_QUERY_JOINTREE,
    FD_QUERY_SETOPERATIONS,
];
const BRIDGE_REL_PATHS_FIELDS: [u16; 8] = [
    FD_RELOPTINFO_RELIDS,
    FD_RELOPTINFO_RELTARGET,
    FD_RELOPTINFO_LATERAL_RELIDS,
    FD_RELOPTINFO_PATHLIST,
    FD_RELOPTINFO_INDEXLIST,
    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
    FD_RELOPTINFO_PART_SCHEME,
    FD_RELOPTINFO_RELOPTKIND,
];
const BRIDGE_REL_STATS_FIELDS: [u16; 8] = [
    FD_RELOPTINFO_RELID,
    FD_RELOPTINFO_CONSIDER_PARALLEL,
    FD_RELOPTINFO_PAGES,
    FD_RELOPTINFO_RELTABLESPACE,
    FD_RELOPTINFO_TUPLES,
    FD_RELOPTINFO_ROWS,
    FD_RELOPTINFO_ALLVISFRAC,
    FD_RELOPTINFO_BASERESTRICTCOST_STARTUP,
];
const RTE_SOURCES_FIELDS: [u16; 8] = [
    FD_RANGETBLENTRY_TABLESAMPLE,
    FD_RANGETBLENTRY_SECURITYQUALS,
    FD_RANGETBLENTRY_SUBQUERY,
    FD_RANGETBLENTRY_FUNCTIONS,
    FD_RANGETBLENTRY_VALUES_LISTS,
    FD_RANGETBLENTRY_CTENAME,
    FD_RANGETBLENTRY_RTEKIND,
    FD_RANGETBLENTRY_RELKIND,
];
const BRIDGE_RTE_FLAGS_FIELDS: [u16; 6] = [
    FD_RANGETBLENTRY_INH,
    FD_RANGETBLENTRY_LATERAL,
    FD_RANGETBLENTRY_SELF_REFERENCE,
    FD_RANGETBLENTRY_FUNCORDINALITY,
    FD_RANGETBLENTRY_RELID,
    FD_RANGETBLENTRY_CTELEVELSUP,
];
const INDEX_PROPERTIES_FIELDS: [u16; 8] = [
    FD_INDEXOPTINFO_INDPRED,
    FD_INDEXOPTINFO_INDRESTRICTINFO,
    FD_INDEXOPTINFO_INDEXOID,
    FD_INDEXOPTINFO_RELAM,
    FD_INDEXOPTINFO_PAGES,
    FD_INDEXOPTINFO_HYPOTHETICAL,
    FD_INDEXOPTINFO_PREDOK,
    FD_INDEXOPTINFO_INDEXCOLLATIONS,
];
const BRIDGE_RESTRICTION_FIELDS: [u16; 8] = [
    FD_RESTRICTINFO_CLAUSE,
    FD_RESTRICTINFO_ORCLAUSE,
    FD_RESTRICTINFO_CLAUSE_RELIDS,
    FD_RESTRICTINFO_REQUIRED_RELIDS,
    FD_RESTRICTINFO_PSEUDOCONSTANT,
    FD_RESTRICTINFO_IS_PUSHED_DOWN,
    FD_RESTRICTINFO_CAN_JOIN,
    FD_RESTRICTINFO_NORM_SELEC,
];
const VAR_FIELDS_FIELDS: [u16; 7] = [
    FD_VAR_VARNO,
    FD_VAR_VARATTNO,
    FD_VAR_VARLEVELSUP,
    FD_VAR_VARTYPE,
    FD_VAR_VARCOLLID,
    FD_VAR_VARTYPMOD,
    FD_VAR_VARNULLINGRELS,
];
