#[cfg(feature = "host-pg")]
pub mod node_fields;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use core::ffi::c_void;

use super::{p2u, u2p};
use crate::hooks::sift_cache_used_in_xact;

use crate::plan::cost::model::SiftRsPbCostParams;

use crate::plan::host::client::{
    arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr, node_tags,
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

pub fn guc_snapshot(p0: *mut c_void) {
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
}
#[derive(Clone, Copy, Debug, Default)]
pub struct GucFlags {
    pub flags: u64,
    pub format_version: u64,
    pub path_flags: u64,
    pub max_workers: i64,
    pub work_mem: i64,
}
pub fn guc_flags() -> GucFlags {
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
    GucFlags {
        flags: flags,
        format_version: g7.format_version,
        path_flags: g6.flags >> 32,
        max_workers: g0.max_workers,
        work_mem: g0.work_mem,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct GucCosts {
    pub granule_rows: u64,
    pub operator_cost: f64,
    pub tuple_cost: f64,
    pub index_cost: f64,
    pub random_cost: f64,
    pub seq_cost: f64,
}
pub fn guc_costs() -> GucCosts {
    let g0 = crate::plan::host::snapshot::planner_settings();
    let g6 = crate::plan::host::snapshot::path_settings();
    GucCosts {
        granule_rows: g6.granule_rows as u64,
        operator_cost: g0.operator_cost,
        tuple_cost: g0.tuple_cost,
        index_cost: g0.index_cost,
        random_cost: g0.random_cost,
        seq_cost: g0.seq_cost,
    }
}

macro_rules! planner_setting {
    ($name:ident, $set:ident) => {
        pub fn $name(value: bool) {
            // SAFETY: these settings are local to the current backend.
            unsafe { crate::plan::host::snapshot::$set(value) }
        }
    };
}
planner_setting!(explain_refusals, sift_ap_set_explain_refusals);
planner_setting!(without_agg, sift_ap_set_without_agg);
planner_setting!(hashjoin, sift_ap_set_hashjoin);
pub fn pivot_filters() -> u64 {
    (crate::plan::host::snapshot::scan_settings().flags >> 8) & 0xffff
}
pub fn text_arms() -> u64 {
    (crate::plan::host::snapshot::scan_settings().flags >> 24) & 0xffff
}
pub fn window_offset() -> u64 {
    (crate::plan::host::snapshot::scan_settings().flags >> 40) & 0xffff
}
#[derive(Clone, Copy, Debug, Default)]
pub struct CatalogOids {
    pub col_am: u64,
    pub scope_am: u64,
    pub table_am: u64,
    pub preagg_am: u64,
    pub proj_am: u64,
    pub match_op: u64,
    pub match_func: u64,
    pub match_index: u64,
}
pub fn catalog_oids() -> CatalogOids {
    let g7 = crate::plan::host::snapshot::store_settings();
    let g8 = crate::plan::host::snapshot::scan_settings();
    CatalogOids {
        col_am: g8.col_am,
        scope_am: g8.scope_am,
        table_am: g8.table_am,
        preagg_am: g8.preagg_am,
        proj_am: g8.proj_am,
        match_op: g7.match_op,
        match_func: g7.match_func,
        match_index: g7.match_index,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PlannerInfo {
    pub parse: *mut c_void,
    pub base_rels: *mut c_void,
    pub group_clause: *mut c_void,
    pub row_marks: *mut c_void,
    pub equivalences: *mut c_void,
    pub target_exprs: *mut c_void,
    pub parent_root: *mut c_void,
    pub parallel_ok: u64,
    pub array_size: i64,
    pub query_level: i64,
}
pub fn planner_info(root: *mut sift_abi::HostPlannerInfo) -> PlannerInfo {
    let [parse, br, pgc, rm, ec, pr, glob, sras] = fd_batch(root.cast(), PLANNER_ROOT_FIELDS);
    let [ut, ql] = fd_batch(
        root.cast(),
        [
            FD_PLANNERINFO_UPPER_TARGETS_UPPERREL_GROUP_AGG,
            FD_PLANNERINFO_QUERY_LEVEL,
        ],
    );
    let ut_ex = fd_get(u2p(ut), FD_PATHTARGET_EXPRS);
    let pmok = u64::from(glob != 0 && fd_get(u2p(glob), FD_PLANNERGLOBAL_PARALLELMODEOK) != 0);
    PlannerInfo {
        parse: u2p(parse),
        base_rels: u2p(br),
        group_clause: u2p(pgc),
        row_marks: u2p(rm),
        equivalences: u2p(ec),
        target_exprs: u2p(ut_ex),
        parent_root: u2p(pr),
        parallel_ok: pmok,
        array_size: sras as i64,
        query_level: ql as i64,
    }
}
pub fn planner_rt(root: *mut sift_abi::HostPlannerInfo, u0: u64) -> *mut c_void {
    let rtes = fd_get(root.cast(), FD_PLANNERINFO_SIMPLE_RTE_ARRAY);
    u2p(if rtes != 0 {
        arr_rw(u2p(rtes), 8, u0, false, 0)
    } else {
        0
    })
}
pub fn planner_rel(root: *mut sift_abi::HostPlannerInfo, i0: i64) -> *mut c_void {
    let rels = fd_get(root.cast(), FD_PLANNERINFO_SIMPLE_REL_ARRAY);
    u2p(if rels != 0 {
        arr_rw(u2p(rels), 8, i0 as u64, false, 0)
    } else {
        0
    })
}
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryInfo {
    pub rtable: *mut c_void,
    pub limit_count: *mut c_void,
    pub command: u64,
    pub flags: u64,
    pub limit_option: u64,
}
pub fn query_info(p0: *mut c_void) -> QueryInfo {
    let [rt, lc, ct, ha, hwf, hts, hdo, hsl] = fd_batch(p0, BRIDGE_QUERY_FLAGS_FIELDS);
    let [hrs, lop] = fd_batch(p0, [FD_QUERY_HASROWSECURITY, FD_QUERY_LIMITOPTION]);
    let fl = ha | (hwf << 1) | (hts << 2) | (hdo << 3) | (hsl << 4) | (hrs << 5);
    QueryInfo {
        rtable: u2p(rt),
        limit_count: u2p(lc),
        command: ct,
        flags: fl,
        limit_option: lop,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryLists {
    pub targets: *mut c_void,
    pub groups: *mut c_void,
    pub grouping_sets: *mut c_void,
    pub distinct: *mut c_void,
    pub having: *mut c_void,
    pub ctes: *mut c_void,
    pub jointree: *mut c_void,
    pub set_operations: *mut c_void,
}
pub fn query_lists(p0: *mut c_void) -> QueryLists {
    let [tl, gc, gs, dc, hq, cl, jt, so] = fd_batch(p0, BRIDGE_QUERY_CLAUSES_FIELDS);
    QueryLists {
        targets: u2p(tl),
        groups: u2p(gc),
        grouping_sets: u2p(gs),
        distinct: u2p(dc),
        having: u2p(hq),
        ctes: u2p(cl),
        jointree: u2p(jt),
        set_operations: u2p(so),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RelInfo {
    pub relids: *mut c_void,
    pub target: *mut c_void,
    pub lateral_relids: *mut c_void,
    pub paths: *mut c_void,
    pub indexes: *mut c_void,
    pub cheapest: *mut c_void,
    pub partitions: *mut c_void,
    pub target_exprs: *mut c_void,
    pub kind: u64,
    pub relid: u64,
    pub parallel: u64,
    pub pages: u64,
    pub tablespace: u64,
    pub tuples: f64,
    pub rows: f64,
    pub all_visible: f64,
    pub startup_cost: f64,
    pub tuple_cost: f64,
}
pub fn rel_info(p0: *mut c_void) -> RelInfo {
    let [rids, rt, lr, pl, il, ctp, ps, rok] = fd_batch(p0, BRIDGE_REL_PATHS_FIELDS);
    let [rid, cp, pgs, tsp, tups, rows, avf, bcs] = fd_batch(p0, BRIDGE_REL_STATS_FIELDS);
    let bcp = fd_get(p0, FD_RELOPTINFO_BASERESTRICTCOST_PER_TUPLE);
    let rtex = fd_get(u2p(rt), FD_PATHTARGET_EXPRS);
    RelInfo {
        relids: u2p(rids),
        target: u2p(rt),
        lateral_relids: u2p(lr),
        paths: u2p(pl),
        indexes: u2p(il),
        cheapest: u2p(ctp),
        partitions: u2p(ps),
        target_exprs: u2p(rtex),
        kind: rok,
        relid: rid,
        parallel: cp,
        pages: pgs,
        tablespace: tsp,
        tuples: f64::from_bits(tups),
        rows: f64::from_bits(rows),
        all_visible: f64::from_bits(avf),
        startup_cost: f64::from_bits(bcs),
        tuple_cost: f64::from_bits(bcp),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RelLists {
    pub restrictions: *mut c_void,
    pub joins: *mut c_void,
    pub stats: *mut c_void,
    pub subroot: *mut c_void,
    pub cheapest_startup: *mut c_void,
}
pub fn rel_lists(p0: *mut c_void) -> RelLists {
    read_fields!(
        p0,
        bri = FD_RELOPTINFO_BASERESTRICTINFO,
        ji = FD_RELOPTINFO_JOININFO,
        sl = FD_RELOPTINFO_STATLIST,
        sr = FD_RELOPTINFO_SUBROOT,
        csp = FD_RELOPTINFO_CHEAPEST_STARTUP_PATH
    );
    RelLists {
        restrictions: u2p(bri),
        joins: u2p(ji),
        stats: u2p(sl),
        subroot: u2p(sr),
        cheapest_startup: u2p(csp),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RteInfo {
    pub sample: *mut c_void,
    pub security_quals: *mut c_void,
    pub subquery: *mut c_void,
    pub functions: *mut c_void,
    pub values: *mut c_void,
    pub cte_name: *mut c_void,
    pub kind: u64,
    pub relkind: u64,
    pub flags: u64,
    pub relid: u64,
    pub levelsup: u64,
}
pub fn rte_info(p0: *mut c_void) -> RteInfo {
    let [ts, sq, sub, fns, vl, cn, rk, rkd] = fd_batch(p0, RTE_SOURCES_FIELDS);
    let [inh, lat, sr, fo, rid, cl] = fd_batch(p0, BRIDGE_RTE_FLAGS_FIELDS);
    RteInfo {
        sample: u2p(ts),
        security_quals: u2p(sq),
        subquery: u2p(sub),
        functions: u2p(fns),
        values: u2p(vl),
        cte_name: u2p(cn),
        kind: rk,
        relkind: rkd & 0xFF,
        flags: inh | (lat << 1) | (sr << 2) | (fo << 3),
        relid: rid,
        levelsup: cl,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct IndexInfo {
    pub predicate: *mut c_void,
    pub restrictions: *mut c_void,
    pub oid: u64,
    pub am: u64,
    pub pages: u64,
    pub flags: u64,
    pub collation: u64,
    pub columns: i64,
    pub keys: i64,
}
pub fn index_info(p0: *mut c_void) -> IndexInfo {
    let [ip, ir, oid, am, pgs, hyp, pok, ic] = fd_batch(p0, INDEX_PROPERTIES_FIELDS);
    let [nc, nkc] = fd_batch(p0, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_NKEYCOLUMNS]);
    let c0 = if ic != 0 {
        arr_rw(u2p(ic), 4, 0, false, 0)
    } else {
        0
    };
    IndexInfo {
        predicate: u2p(ip),
        restrictions: u2p(ir),
        oid: oid,
        am: am,
        pages: pgs,
        flags: hyp | (pok << 1),
        collation: c0,
        columns: nc as i64,
        keys: nkc as i64,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RestrictInfo {
    pub clause: *mut c_void,
    pub or_clause: *mut c_void,
    pub clause_relids: *mut c_void,
    pub required_relids: *mut c_void,
    pub flags: u64,
    pub selectivity: f64,
}
pub fn restrict_info(p0: *mut c_void) -> RestrictInfo {
    let [cl, oc, cr, rr, pc, pd, cj, ns] = fd_batch(p0, BRIDGE_RESTRICTION_FIELDS);
    RestrictInfo {
        clause: u2p(cl),
        or_clause: u2p(oc),
        clause_relids: u2p(cr),
        required_relids: u2p(rr),
        flags: pc | (pd << 1) | (cj << 2),
        selectivity: f64::from_bits(ns),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct VarInfo {
    pub nulling_rels: *mut c_void,
    pub varno: u64,
    pub typid: u64,
    pub levelsup: u64,
    pub collation: u64,
    pub attno: i64,
    pub typmod: i64,
}
pub fn var_info(p0: *mut c_void) -> VarInfo {
    let [vn, va, vl, vt, vc, vm, nr] = fd_batch(p0, VAR_FIELDS_FIELDS);
    VarInfo {
        nulling_rels: u2p(nr),
        varno: vn,
        typid: vt,
        levelsup: vl,
        collation: vc,
        attno: va as i64,
        typmod: vm as i64,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct ConstInfo {
    pub typid: u64,
    pub is_null: u64,
    pub by_value: u64,
    pub item: u64,
    pub integer: i64,
    pub len: i64,
    pub float: f64,
}
pub fn const_info(p0: *mut c_void) -> ConstInfo {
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
    ConstInfo {
        typid: ct,
        is_null: nl,
        by_value: bv,
        item: u3,
        integer: iv,
        len: clen as i64,
        float: dv,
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
