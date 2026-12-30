#[cfg(feature = "host-pg")]
pub mod node_fields;
#[cfg(feature = "host-pg")]
pub mod tail;
use crate::hooks::sift_cache_used_in_xact;
use crate::plan::cost::model::SiftRsPbCostParams;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, list_length, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, snapshot};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
const PB_AST_MAP: [u8; 67] = {
    let mut t = [0u8; 67];
    t[6] = 1;
    t[7] = 2;
    t[8] = 3;
    t[9] = 4;
    t[10] = 5;
    t[14] = 6;
    t[11] = 7;
    t[12] = 8;
    t[13] = 9;
    t[16] = 10;
    t[17] = 11;
    t[22] = 12;
    t[29] = 13;
    t[15] = 14;
    t[27] = 15;
    t[21] = 16;
    t[37] = 17;
    t[30] = 18;
    t[39] = 19;
    t[1] = 20;
    t[23] = 21;
    t[4] = 22;
    t[3] = 23;
    t[42] = 24;
    t[20] = 25;
    t[65] = 26;
    t[66] = 27;
    t
};

const PB_PATH_MAP: [u8; 37] = {
    let mut t = [0u8; 37];
    t[22] = 30;
    t[20] = 31;
    t[21] = 32;
    t[10] = 33;
    t[2] = 34;
    t[3] = 35;
    t[36] = 36;
    t[8] = 37;
    t[24] = 38;
    t[25] = 39;
    t[18] = 40;
    t[28] = 41;
    t[19] = 42;
    t[11] = 43;
    t[12] = 44;
    t[13] = 45;
    t[17] = 46;
    t
};

const PB_PLAN_MAP: [u8; 49] = {
    let mut t = [0u8; 49];
    t[20] = 50;
    t[7] = 51;
    t[21] = 52;
    t[22] = 53;
    t[23] = 54;
    t[24] = 55;
    t[18] = 56;
    t[19] = 57;
    t[33] = 58;
    t[25] = 59;
    t[9] = 60;
    t[28] = 61;
    t[3] = 62;
    t[1] = 63;
    t[2] = 64;
    t[10] = 65;
    t[47] = 66;
    t[5] = 67;
    t[6] = 68;
    t[30] = 69;
    t[8] = 70;
    t[11] = 71;
    t[48] = 72;
    t[42] = 73;
    t[12] = 74;
    t[13] = 75;
    t[14] = 76;
    t[41] = 77;
    t[4] = 78;
    t[17] = 79;
    t
};

#[inline]
pub fn map_pb_tag(p: *const sift_abi::PgNode) -> u64 {
    if p.is_null() {
        return 0;
    }
    let (_, ast, plan, path, _) = node_tags(p, false);
    if let Some(&v) = PB_AST_MAP.get(ast as usize)
        && v != 0
    {
        return u64::from(v);
    }
    if let Some(&v) = PB_PATH_MAP.get(path as usize)
        && v != 0
    {
        return u64::from(v);
    }
    PB_PLAN_MAP.get(plan as usize).copied().map_or(0, u64::from)
}
pub fn guc_snapshot(p0: *mut sift_abi::PgNode) {
    let g0 = snapshot::planner_settings();
    let g6 = snapshot::path_settings();
    let g8 = snapshot::scan_settings();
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
    let g0 = snapshot::planner_settings();
    let g6 = snapshot::path_settings();
    let g7 = snapshot::store_settings();
    let g8 = snapshot::scan_settings();
    let (f0, f8) = (g0.flags, g8.flags);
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
        flags,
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
    let g0 = snapshot::planner_settings();
    let g6 = snapshot::path_settings();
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
            unsafe { crate::plan::host::snapshot::$set(value) }
        }
    };
}
planner_setting!(explain_refusals, sift_ap_set_explain_refusals);
planner_setting!(without_agg, sift_ap_set_without_agg);
planner_setting!(hashjoin, sift_ap_set_hashjoin);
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
    let g7 = snapshot::store_settings();
    let g8 = snapshot::scan_settings();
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
    pub parse: *mut sift_abi::PgNode,
    pub base_rels: *mut sift_abi::PgBitmapset,
    pub group_clause: *mut PgList,
    pub row_marks: *mut sift_abi::PgNode,
    pub equivalences: *mut sift_abi::PgNode,
    pub target_exprs: *mut PgList,
    pub parent_root: *mut sift_abi::PgNode,
    pub parallel_ok: u64,
    pub array_size: i64,
    pub query_level: i64,
}
#[inline]
pub fn planner_info(root: *mut sift_abi::HostPlannerInfo) -> PlannerInfo {
    if root.is_null() {
        return PlannerInfo::default();
    }
    let rp = root.cast::<c_void>();
    let parse = read::planner_parse(rp).cast();
    let br = read::planner_baserels(rp);
    let pgc = read::planner_groups(rp);
    let rm = fd_ptr(rp.cast_const().cast(), FD_PLANNERINFO_ROWMARKS);
    let ec = read::planner_classes(rp).cast();
    let pr = read::planner_parent(rp);
    let glob = fd_ptr(rp.cast_const().cast(), FD_PLANNERINFO_GLOB);
    let sras = unsafe { sift_pg_sys::pg_planner_rel_count(root.cast()) } as i64;
    let ut = fd_ptr(
        rp.cast_const().cast(),
        FD_PLANNERINFO_UPPER_TARGETS_UPPERREL_GROUP_AGG,
    );
    let ql = fd_get(rp.cast_const().cast(), FD_PLANNERINFO_QUERY_LEVEL);
    let ut_ex = read::target_exprs(ut);
    let pmok = u64::from(!glob.is_null() && fd_get(glob, FD_PLANNERGLOBAL_PARALLELMODEOK) != 0);
    PlannerInfo {
        parse,
        base_rels: br.cast(),
        group_clause: pgc.cast(),
        row_marks: rm,
        equivalences: ec,
        target_exprs: ut_ex,
        parent_root: pr.cast(),
        parallel_ok: pmok,
        array_size: sras,
        query_level: ql as i64,
    }
}
#[inline]
pub fn planner_rt(root: *mut sift_abi::HostPlannerInfo, u0: u64) -> *mut sift_abi::PgNode {
    if root.is_null() || u0 == 0 {
        return ptr::null_mut();
    }
    // SAFETY: `root` is a live `PlannerInfo`; bounds-checked against `simple_rel_array_size`.
    unsafe {
        let rtes = sift_pg_sys::pg_planner_rtes(root.cast());
        let sz = sift_pg_sys::pg_planner_rel_count(root.cast()).max(0) as u64;
        if !rtes.is_null() && u0 < sz {
            (*rtes.add(u0 as usize)).cast()
        } else {
            ptr::null_mut()
        }
    }
}
#[inline]
pub fn planner_rel(root: *mut sift_abi::HostPlannerInfo, i0: i64) -> *mut sift_abi::HostRelOptInfo {
    if root.is_null() || i0 <= 0 {
        return ptr::null_mut();
    }
    // SAFETY: `root` is a live `PlannerInfo`; bounds-checked against `simple_rel_array_size`.
    unsafe {
        let rels = sift_pg_sys::pg_planner_rels(root.cast());
        let sz = i64::from(sift_pg_sys::pg_planner_rel_count(root.cast()).max(0));
        if !rels.is_null() && i0 < sz {
            (*rels.add(i0 as usize)).cast()
        } else {
            ptr::null_mut()
        }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryInfo {
    pub rtable: *mut PgList,
    pub limit_count: *mut sift_abi::PgNode,
    pub command: u64,
    pub flags: u64,
    pub limit_option: u64,
}
#[inline]
pub fn query_info(p0: *mut sift_abi::PgNode) -> QueryInfo {
    let rt = read::query_rtable(p0);
    let lc = read::query_limit_count(p0).cast();
    let ct = read::query_command_type(p0);
    let ha = read::query_has_aggs(p0);
    let hwf = read::query_has_window_funcs(p0);
    let hts = read::query_has_target_srfs(p0);
    let hdo = read::query_has_distinct_on(p0);
    let hsl = read::query_has_sub_links(p0);
    let hrs = read::query_has_row_security(p0);
    let lop = read::query_limit_option(p0);
    let fl = ha | (hwf << 1) | (hts << 2) | (hdo << 3) | (hsl << 4) | (hrs << 5);
    QueryInfo {
        rtable: rt,
        limit_count: lc,
        command: ct,
        flags: fl,
        limit_option: lop,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryLists {
    pub targets: *mut PgList,
    pub groups: *mut sift_abi::PgNode,
    pub grouping_sets: *mut PgList,
    pub distinct: *mut sift_abi::PgNode,
    pub having: *mut sift_abi::PgNode,
    pub ctes: *mut sift_abi::PgNode,
    pub jointree: *mut sift_abi::PgNode,
    pub set_operations: *mut sift_abi::PgNode,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RelInfo {
    pub relids: *mut sift_abi::PgBitmapset,
    pub target: *mut sift_abi::PgNode,
    pub lateral_relids: *mut sift_abi::PgBitmapset,
    pub paths: *mut PgList,
    pub indexes: *mut sift_abi::PgNode,
    pub cheapest: *mut sift_abi::PgNode,
    pub partitions: *mut sift_abi::PgNode,
    pub target_exprs: *mut PgList,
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
#[inline]
pub fn rel_info(p0: *const sift_abi::PgNode) -> RelInfo {
    let a = p0.cast_mut();
    let rt = read::relopt_reltarget(a);
    RelInfo {
        relids: read::relopt_relids(a).cast(),
        target: rt.cast(),
        lateral_relids: read::relopt_lateral_relids(a).cast(),
        paths: read::relopt_pathlist(a).cast(),
        indexes: read::relopt_indexlist(a).cast(),
        cheapest: read::relopt_cheapest_total_path(a).cast(),
        partitions: read::relopt_scheme(a).cast(),
        target_exprs: read::target_exprs(rt).cast(),
        kind: read::relopt_reloptkind(a),
        relid: read::relopt_relid(a),
        parallel: read::relopt_parallel(a),
        pages: read::relopt_pages(a),
        tablespace: read::relopt_reltablespace(a),
        tuples: f64::from_bits(read::relopt_tuples(a)),
        rows: f64::from_bits(read::relopt_rows(a)),
        all_visible: f64::from_bits(read::relopt_visible(a)),
        startup_cost: f64::from_bits(read::relopt_startup(a)),
        tuple_cost: f64::from_bits(read::relopt_per_tuple(a)),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RelLists {
    pub restrictions: *mut PgList,
    pub joins: *mut sift_abi::PgNode,
    pub stats: *mut sift_abi::PgNode,
    pub subroot: *mut sift_abi::PgNode,
    pub cheapest_startup: *mut sift_abi::PgNode,
}
#[inline]
pub fn rel_lists(p0: *const sift_abi::PgNode) -> RelLists {
    let bri = fd_ptr(p0, FD_RELOPTINFO_BASERESTRICTINFO);
    let ji = fd_ptr(p0, FD_RELOPTINFO_JOININFO);
    let sl = fd_ptr(p0, FD_RELOPTINFO_STATLIST);
    let sr = fd_ptr(p0, FD_RELOPTINFO_SUBROOT);
    let csp = fd_ptr(p0, FD_RELOPTINFO_CHEAPEST_STARTUP_PATH);
    RelLists {
        restrictions: bri.cast(),
        joins: ji,
        stats: sl,
        subroot: sr,
        cheapest_startup: csp,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RteInfo {
    pub sample: *mut sift_abi::PgNode,
    pub security_quals: *mut sift_abi::PgNode,
    pub subquery: *mut sift_abi::PgNode,
    pub functions: *mut sift_abi::PgNode,
    pub values: *mut PgList,
    pub cte_name: *mut sift_abi::PgNode,
    pub kind: u64,
    pub relkind: u64,
    pub flags: u64,
    pub relid: u64,
    pub levelsup: u64,
}
#[inline]
pub fn rte_info(p0: *mut sift_abi::PgNode) -> RteInfo {
    let ts = read::rte_tablesample(p0);
    let sq = read::rte_security_quals(p0).cast();
    let sub = read::rte_subquery(p0).cast();
    let fns = read::rte_functions(p0).cast();
    let vl = read::rte_values_lists(p0);
    let cn = read::rte_ctename(p0);
    let rk = read::rte_kind(p0);
    let rkd = read::rte_relkind(p0);
    let inh = read::rte_inh(p0);
    let lat = read::rte_lateral(p0);
    let sr = read::rte_self_reference(p0);
    let fo = read::rte_funcordinality(p0);
    let rid = read::rte_relid(p0);
    let cl = read::rte_ctelevelsup(p0);
    RteInfo {
        sample: ts.cast(),
        security_quals: sq,
        subquery: sub,
        functions: fns,
        values: vl,
        cte_name: cn.cast(),
        kind: rk,
        relkind: rkd & 0xFF,
        flags: inh | (lat << 1) | (sr << 2) | (fo << 3),
        relid: rid,
        levelsup: cl,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct IndexInfo {
    pub predicate: *mut sift_abi::PgNode,
    pub restrictions: *mut PgList,
    pub oid: u64,
    pub am: u64,
    pub pages: u64,
    pub flags: u64,
    pub collation: u64,
    pub columns: i64,
    pub keys: i64,
}
#[inline]
pub fn index_info(p0: *const sift_abi::PgNode) -> IndexInfo {
    let ip = fd_ptr(p0, FD_INDEXOPTINFO_INDPRED);
    let ir = fd_ptr(p0, FD_INDEXOPTINFO_INDRESTRICTINFO);
    let oid = fd_get(p0, FD_INDEXOPTINFO_INDEXOID);
    let am = fd_get(p0, FD_INDEXOPTINFO_RELAM);
    let pgs = fd_get(p0, FD_INDEXOPTINFO_PAGES);
    let hyp = fd_get(p0, FD_INDEXOPTINFO_HYPOTHETICAL);
    let pok = fd_get(p0, FD_INDEXOPTINFO_PREDOK);
    let ic = fd_ptr(p0, FD_INDEXOPTINFO_INDEXCOLLATIONS);
    let nc = fd_get(p0, FD_INDEXOPTINFO_NCOLUMNS);
    let nkc = fd_get(p0, FD_INDEXOPTINFO_NKEYCOLUMNS);
    let c0 = if !ic.is_null() {
        arr_rw(ic, 4, 0, false, 0)
    } else {
        0
    };
    IndexInfo {
        predicate: ip,
        restrictions: ir.cast(),
        oid,
        am,
        pages: pgs,
        flags: hyp | (pok << 1),
        collation: c0,
        columns: nc as i64,
        keys: nkc as i64,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct RestrictInfo {
    pub clause: *mut sift_abi::PgNode,
    pub or_clause: *mut sift_abi::PgNode,
    pub clause_relids: *mut sift_abi::PgBitmapset,
    pub required_relids: *mut sift_abi::PgBitmapset,
    pub flags: u64,
    pub selectivity: f64,
}
#[inline]
pub fn restrict_info(p0: *const sift_abi::PgNode) -> RestrictInfo {
    let cl = fd_ptr(p0, FD_RESTRICTINFO_CLAUSE);
    let oc = fd_ptr(p0, FD_RESTRICTINFO_ORCLAUSE);
    let cr = fd_ptr(p0, FD_RESTRICTINFO_CLAUSE_RELIDS);
    let rr = fd_ptr(p0, FD_RESTRICTINFO_REQUIRED_RELIDS);
    let pc = fd_get(p0, FD_RESTRICTINFO_PSEUDOCONSTANT);
    let pd = fd_get(p0, FD_RESTRICTINFO_IS_PUSHED_DOWN);
    let cj = fd_get(p0, FD_RESTRICTINFO_CAN_JOIN);
    let ns = fd_get(p0, FD_RESTRICTINFO_NORM_SELEC);
    RestrictInfo {
        clause: cl,
        or_clause: oc,
        clause_relids: cr.cast(),
        required_relids: rr.cast(),
        flags: pc | (pd << 1) | (cj << 2),
        selectivity: f64::from_bits(ns),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct VarInfo {
    pub nulling_rels: *mut sift_abi::PgNode,
    pub varno: u64,
    pub typid: u64,
    pub levelsup: u64,
    pub collation: u64,
    pub attno: i64,
    pub typmod: i64,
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
pub fn const_info(p0: *const sift_abi::PgNode) -> ConstInfo {
    let ct = fd_get(p0, FD_CONST_CONSTTYPE);
    let nl = fd_get(p0, FD_CONST_CONSTISNULL);
    let bv = fd_get(p0, FD_CONST_CONSTBYVAL);
    let clen = fd_get(p0, FD_CONST_CONSTLEN);
    let cv = fd_get(p0, FD_CONST_CONSTVALUE);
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
        inspect::tid(p0.cast_mut())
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
pub fn pivot_filters() -> u64 {
    (snapshot::scan_settings().flags >> 8) & 0xffff
}
pub fn text_arms() -> u64 {
    (snapshot::scan_settings().flags >> 24) & 0xffff
}
pub fn window_offset() -> u64 {
    (snapshot::scan_settings().flags >> 40) & 0xffff
}
pub fn query_lists(p0: *const sift_abi::PgNode) -> QueryLists {
    let p0 = p0.cast_mut();
    QueryLists {
        targets: read::query_target_list(p0),
        groups: read::query_group_clause(p0).cast(),
        grouping_sets: read::query_grouping_sets(p0),
        distinct: read::query_distinct_clause(p0).cast(),
        having: read::query_having_qual(p0).cast(),
        ctes: read::query_cte_list(p0).cast(),
        jointree: read::query_jointree(p0).cast(),
        set_operations: read::query_set_operations(p0).cast(),
    }
}
pub fn var_info(p0: *const sift_abi::PgNode) -> VarInfo {
    let p0 = p0.cast_mut();
    VarInfo {
        nulling_rels: read::var_nulling(p0).cast(),
        varno: read::var_no(p0),
        typid: read::var_type(p0),
        levelsup: read::var_levelsup(p0),
        collation: read::var_collid(p0),
        attno: read::var_attno(p0) as i64,
        typmod: read::var_typmod(p0) as i64,
    }
}
