use super::*;
use crate::plan::consts::{LIMIT_OPTION_COUNT, LIMIT_OPTION_WITH_TIES};
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::fields;
use core::ffi::c_void;
use core::ptr;

pub(crate) fn query(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let p = a.cast_const();
    let [cmd, ha, hsl, hw, hs, hdo, hmc, hrs] = [
        read::query_command_type(a),
        read::query_has_aggs(a),
        read::query_has_sub_links(a),
        read::query_has_window_funcs(a),
        read::query_has_target_srfs(a),
        read::query_has_distinct_on(a),
        read::query_has_modifying_cte(a),
        read::query_has_row_security(a),
    ];
    let [so, gc, gs, hv, dc, sc, lc, lo] = [
        read::query_set_operations(a).cast::<c_void>(),
        read::query_group_clause(a).cast::<c_void>(),
        read::query_grouping_sets(a).cast::<c_void>(),
        read::query_having_qual(a).cast::<c_void>(),
        read::query_distinct_clause(a).cast::<c_void>(),
        read::query_sort_clause(a).cast::<c_void>(),
        read::query_limit_count(a).cast::<c_void>(),
        read::query_limit_offset(a).cast::<c_void>(),
    ];
    let [ct, rm, lopt, gd, cst, pm, hgr, rt] = [
        (read::query_cte_list(a)).cast::<c_void>(),
        (read::query_row_marks(a)).cast::<c_void>(),
        (read::query_limit_option(a) as usize as *mut sift_abi::PgNode).cast(),
        (read::query_group_distinct(a) as usize as *mut sift_abi::PgNode).cast(),
        (read::query_can_set_tag(a) as usize as *mut sift_abi::PgNode).cast(),
        (read::query_rteperminfos(a)).cast::<c_void>(),
        (fd_get(p, FD_QUERY_HASGROUPRTE) as usize as *mut sift_abi::PgNode).cast(),
        (read::query_rtable(a)).cast::<c_void>(),
    ];
    let [jt, tl] = [
        read::query_jointree(a),
        read::query_target_list(a).cast::<c_void>(),
    ];
    let f = (u64::from(cmd == 1))
        | (u64::from(ha != 0) << 1)
        | (u64::from(hsl != 0) << 2)
        | (u64::from(hw != 0) << 3)
        | (u64::from(hs != 0) << 4)
        | (u64::from(hdo != 0) << 5)
        | (u64::from(hmc != 0) << 6)
        | (u64::from(hrs != 0) << 7)
        | (u64::from(!so.is_null()) << 8)
        | (u64::from(!gc.is_null()) << 9)
        | (u64::from(!gs.is_null()) << 10)
        | (u64::from(!hv.is_null()) << 11)
        | (u64::from(!dc.is_null()) << 12)
        | (u64::from(!sc.is_null()) << 13)
        | (u64::from(!lc.is_null()) << 14)
        | (u64::from(!lo.is_null()) << 15)
        | (u64::from(!ct.is_null()) << 16)
        | (u64::from(!rm.is_null()) << 17)
        | (u64::from(lopt as usize as u64 == LIMIT_OPTION_COUNT) << 18)
        | (u64::from(lopt as usize as u64 == LIMIT_OPTION_WITH_TIES) << 19)
        | (u64::from(!gd.is_null()) << 20)
        | (u64::from(!cst.is_null()) << 21)
        | (u64::from(!pm.is_null()) << 22)
        | (u64::from(!hgr.is_null()) << 23);
    [
        f,
        rt as usize as u64,
        (jt) as usize as u64,
        (tl) as usize as u64,
    ]
}

pub(crate) fn grouping(a: *mut sift_abi::PgNode) -> [u64; 4] {
    [
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_GROUPCLAUSE),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_GROUPINGSETS),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_HAVINGQUAL),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_SETOPERATIONS),
    ]
}

pub(crate) fn ordering(a: *mut sift_abi::PgNode) -> [u64; 4] {
    [
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_DISTINCTCLAUSE),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_SORTCLAUSE),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_LIMITCOUNT),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_LIMITOFFSET),
    ]
}

pub(crate) fn dependencies(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let p = a.cast_const();
    [
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_CTELIST),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_WINDOWCLAUSE),
        crate::plan::host::client::fd_get(a, fields::FD_QUERY_RTEPERMINFOS),
        fd_get(p, FD_QUERY_QUERYID),
    ]
}

pub(crate) fn statement(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let [qs, loc, len] = [
        read::query_query_source(a),
        read::query_stmt_location(a),
        read::query_stmt_len(a),
    ];
    [qs, loc, len, 0]
}

pub(crate) fn rte(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let [rk_raw, rkd, inh, lat, sb, sr, ts, sq] = [
        read::rte_kind(a),
        read::rte_relkind(a),
        read::rte_inh(a),
        read::rte_lateral(a),
        read::rte_security_barrier(a),
        read::rte_self_reference(a),
        crate::plan::host::client::fd_get(a, fields::FD_RANGETBLENTRY_TABLESAMPLE),
        crate::plan::host::client::fd_get(a, fields::FD_RANGETBLENTRY_SECURITYQUALS),
    ];
    let [ifc, fo, rid, clvl, pi] = [
        read::rte_in_from_cl(a),
        read::rte_funcordinality(a),
        read::rte_relid(a),
        read::rte_ctelevelsup(a),
        read::rte_perminfoindex(a),
    ];
    let rk: u64 = if rk_raw as i32 == sift_pg_sys::pg_layout().sift_rte_group {
        7
    } else {
        match rk_raw {
            0 => 1, // RTE_RELATION
            1 => 2, // RTE_SUBQUERY
            2 => 3, // RTE_JOIN
            3 => 4, // RTE_FUNCTION
            5 => 5, // RTE_VALUES
            6 => 6, // RTE_CTE
            _ => 0,
        }
    };
    let flags = rk
        | ((rkd & 0xFF) << 8)
        | (u64::from(inh != 0) << 16)
        | (u64::from(lat != 0) << 17)
        | (u64::from(sb != 0) << 18)
        | (u64::from(sr != 0) << 19)
        | (u64::from(ts != 0) << 20)
        | (u64::from(sq != 0) << 21)
        | (u64::from(ifc != 0) << 22)
        | (u64::from(fo != 0) << 23);
    [flags, rid, clvl, pi]
}

pub(crate) fn rte_source(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let [sq, cn, al, vl] = [
        read::rte_subquery(a).cast::<c_void>(),
        read::rte_ctename(a),
        read::rte_alias(a),
        read::rte_values_lists(a).cast::<c_void>(),
    ];
    let an = if !al.is_null() {
        fd_get(al.cast_const().cast(), FD_ALIAS_ALIASNAME)
    } else {
        0
    };
    [
        (sq) as usize as u64,
        (cn) as usize as u64,
        an,
        (vl) as usize as u64,
    ]
}

pub(crate) fn rte_join(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let p = a.cast_const();
    let [jav, fns, ge, jt] = [
        crate::plan::host::client::fd_get(a, fields::FD_RANGETBLENTRY_JOINALIASVARS),
        crate::plan::host::client::fd_get(a, fields::FD_RANGETBLENTRY_FUNCTIONS),
        fd_get(p, FD_RANGETBLENTRY_GROUPEXPRS),
        read::rte_jointype(a),
    ];
    [jav, fns, ge, pl_jc(jt)]
}

pub(crate) fn rte_columns(a: *mut sift_abi::PgNode) -> [*mut sift_abi::PgNode; 4] {
    [
        read::rte_coltypes(a).cast::<c_void>().cast(),
        read::rte_coltypmods(a).cast::<c_void>().cast(),
        read::rte_colcollations(a).cast::<c_void>().cast(),
        read::rte_eref(a).cast(),
    ]
}

pub(crate) fn rte_alias(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let [jmc, al, jlc, er] = [
        read::rte_joinmergedcols(a) as usize as *mut sift_abi::PgNode,
        read::rte_alias(a).cast(),
        read::rte_joinleftcols(a).cast::<c_void>().cast(),
        read::rte_eref(a).cast(),
    ];
    let ecn = if !er.is_null() {
        fd_get(er, FD_ALIAS_COLNAMES)
    } else {
        0
    };
    let o3 = if !er.is_null() {
        fd_get(er, FD_ALIAS_ALIASNAME)
    } else {
        0
    };
    [
        ((jmc as usize as u64) & 0xFFFF_FFFF) | (u64::from(!al.is_null()) << 32),
        (jlc) as usize as u64,
        ecn,
        o3,
    ]
}

pub(crate) fn planner(node: *const sift_pg_sys::PlannerInfo) -> [u64; 4] {
    let p = node.cast();
    fd_batch(
        p,
        [
            FD_PLANNERINFO_PARSE,
            FD_PLANNERINFO_PARENT_ROOT,
            FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
            FD_PLANNERINFO_PROCESSED_TLIST,
        ],
    )
}

pub(crate) fn planner_relations(node: *const sift_pg_sys::PlannerInfo) -> [u64; 4] {
    let p = node.cast();
    fd_batch(
        p,
        [
            FD_PLANNERINFO_EQ_CLASSES,
            FD_PLANNERINFO_ALL_BASERELS,
            FD_PLANNERINFO_ALL_QUERY_RELS,
            FD_PLANNERINFO_JOIN_INFO_LIST,
        ],
    )
}

pub(crate) fn planner_keys(node: *const sift_pg_sys::PlannerInfo) -> [u64; 4] {
    let p = node.cast();
    fd_batch(
        p,
        [
            FD_PLANNERINFO_GROUP_PATHKEYS,
            FD_PLANNERINFO_SORT_PATHKEYS,
            FD_PLANNERINFO_DISTINCT_PATHKEYS,
            FD_PLANNERINFO_WINDOW_PATHKEYS,
        ],
    )
}

pub(crate) fn planner_params(node: *const sift_pg_sys::PlannerInfo) -> [u64; 4] {
    let p = node.cast();
    fd_batch(
        p,
        [
            FD_PLANNERINFO_QUERY_PATHKEYS,
            FD_PLANNERINFO_PLACEHOLDER_LIST,
            FD_PLANNERINFO_INIT_PLANS,
            FD_PLANNERINFO_PLAN_PARAMS,
        ],
    )
}

pub(crate) fn planner_global(node: *const sift_pg_sys::PlannerInfo) -> [u64; 4] {
    let p = node.cast();
    let sz = fd_get(p, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
    let noa = fd_get(p, FD_PLANNERINFO_NUMORDEREDAGGS);
    let hpc = fd_get(p, FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS);
    let ql = fd_get(p, FD_PLANNERINFO_QUERY_LEVEL);
    let glob = fd_ptr(p, FD_PLANNERINFO_GLOB);
    let [sp, ro] = if !glob.is_null() {
        fd_batch(
            glob,
            [FD_PLANNERGLOBAL_SUBPLANS, FD_PLANNERGLOBAL_RELATIONOIDS],
        )
    } else {
        [0, 0]
    };
    [
        (sz & 0xFFFF_FFFF) | ((noa & 0xFFFF_FFFF) << 32),
        (hpc & 1) | (ql << 8),
        sp,
        ro,
    ]
}

pub(crate) fn planner_limits(node: *const sift_pg_sys::PlannerInfo) -> [u64; 4] {
    let p = node.cast();
    let lt = fd_get(p, FD_PLANNERINFO_LIMIT_TUPLES);
    let tf = fd_get(p, FD_PLANNERINFO_TUPLE_FRACTION);
    let arl = fd_get(p, FD_PLANNERINFO_APPEND_REL_LIST);
    [lt, tf, arl, 0]
}

pub(crate) fn relation(node: *const sift_pg_sys::RelOptInfo) -> [u64; 4] {
    if node.is_null() {
        return [0; 4];
    }
    let [rid, rok, rk, ma, rids, nn, bri] = unsafe {
        [
            u64::from(sift_pg_sys::pg_relopt_relid(node)),
            sift_pg_sys::pg_relopt_reloptkind(node) as u64,
            sift_pg_sys::pg_relopt_rtekind(node) as u64,
            sift_pg_sys::pg_relopt_max_attr(node) as u64,
            (sift_pg_sys::pg_relopt_relids(node)) as usize as u64,
            (sift_pg_sys::pg_relopt_notnullattnums(node)) as usize as u64,
            (sift_pg_sys::pg_relopt_baserestrictinfo(node).cast::<c_void>()) as usize as u64,
        ]
    };
    let ds = inspect::rel_flags(node.cast_mut().cast());
    [
        rid | (rok << 16)
            | (rk << 24)
            | ((ma & 0xFFFF) << 32)
            | ((ds & 1) << 48)
            | (((ds >> 1) & 1) << 49),
        rids,
        nn,
        bri,
    ]
}

pub(crate) fn relation_paths(a: *mut sift_abi::PgNode) -> [*mut sift_abi::PgNode; 4] {
    [
        (read::relopt_indexlist(a)).cast::<c_void>().cast(),
        (read::relopt_joininfo(a)).cast::<c_void>().cast(),
        (read::relopt_pathlist(a)).cast::<c_void>().cast(),
        read::relopt_cheapest_total_path(a).cast(),
    ]
}

pub(crate) fn relation_target(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let [rt, ts, pg] = [
        crate::plan::host::client::fd_get(a, fields::FD_RELOPTINFO_RELTARGET),
        read::relopt_reltablespace(a),
        read::relopt_pages(a),
    ];
    let [ex, w] = if rt != 0 {
        fd_batch(u2p(rt), [FD_PATHTARGET_EXPRS, FD_PATHTARGET_WIDTH])
    } else {
        [0, 0]
    };
    [rt, ex, (w & 0xFFFF_FFFF) | (ts << 32), pg]
}

pub(crate) fn relation_cost(a: *mut sift_abi::PgNode) -> [u64; 4] {
    let [rw, tp, rt] = [
        read::relopt_rows(a),
        read::relopt_tuples(a),
        crate::plan::host::client::fd_get(a, fields::FD_RELOPTINFO_RELTARGET),
    ];
    let [cs, cp] = if rt != 0 {
        fd_batch(
            u2p(rt),
            [FD_PATHTARGET_COST_STARTUP, FD_PATHTARGET_COST_PER_TUPLE],
        )
    } else {
        [0, 0]
    };
    [rw, tp, cs, cp]
}

pub(crate) fn partitions(node: *const sift_pg_sys::RelOptInfo) -> [u64; 4] {
    let p = node.cast();
    fd_batch(
        p,
        [
            FD_RELOPTINFO_PART_RELS,
            FD_RELOPTINFO_LIVE_PARTS,
            FD_RELOPTINFO_PART_SCHEME,
            FD_RELOPTINFO_SUBROOT,
        ],
    )
}

pub(crate) fn lateral_relations(a: *mut sift_abi::PgNode) -> [*mut sift_abi::PgNode; 4] {
    let p = a.cast_const();
    let [lr, tpr] = [
        read::relopt_lateral_relids(a),
        read::relopt_top_parent_relids(a),
    ];
    [
        lr.cast(),
        tpr.cast(),
        inspect::part_count(p.cast_mut()),
        ptr::null_mut::<sift_abi::PgNode>().cast(),
    ]
}

pub(crate) fn path(node: *const sift_pg_sys::Path) -> [u64; 4] {
    let p = node.cast();
    let pt = fd_get(p, FD_PATH_PATHTYPE);
    let pa = fd_get(p, FD_PATH_PARALLEL_AWARE);
    let ps = fd_get(p, FD_PATH_PARALLEL_SAFE);
    let pi = fd_ptr(p, FD_PATH_PARAM_INFO);
    let par = fd_get(p, FD_PATH_PARENT);
    let ptg = fd_get(p, FD_PATH_PATHTARGET);
    let pk = fd_get(p, FD_PATH_PATHKEYS);
    [
        pt | (u64::from(pa != 0) << 16)
            | (u64::from(ps != 0) << 17)
            | (u64::from(pi.is_null()) << 18),
        par,
        ptg,
        pk,
    ]
}

pub(crate) fn path_cost(node: *const sift_pg_sys::Path) -> [u64; 4] {
    let p = node.cast();
    let rw = fd_get(p, FD_PATH_ROWS);
    let sc = fd_get(p, FD_PATH_STARTUP_COST);
    let tc = fd_get(p, FD_PATH_TOTAL_COST);
    [
        rw,
        sc,
        tc,
        (inspect::path_outer(p.cast_mut())) as usize as u64,
    ]
}

pub(crate) fn path_children(node: *const sift_pg_sys::Path) -> [u64; 4] {
    let p = node.cast();
    let (_, _, _, path_tag, _) = node_tags(p, false);
    match path_tag {
        10 => fd_batch(
            p,
            [
                FD_CUSTOMPATH_CUSTOM_PATHS,
                FD_CUSTOMPATH_METHODS,
                FD_CUSTOMPATH_CUSTOM_PRIVATE,
                FD_CUSTOMPATH_FLAGS,
            ],
        ),
        11..=13 => {
            let o = fd_get(p, FD_JOINPATH_OUTERJOINPATH);
            let i = fd_get(p, FD_JOINPATH_INNERJOINPATH);
            [o, i, 0, 0]
        }
        14 => [fd_get(p, FD_APPENDPATH_SUBPATHS), 0, 0, 0],
        15 => [fd_get(p, FD_MERGEAPPENDPATH_SUBPATHS), 0, 0, 0],
        24 | 25 => [fd_get(p, FD_SORTPATH_SUBPATH), 0, 0, 0],
        22 => [fd_get(p, FD_PROJECTIONPATH_SUBPATH), 0, 0, 0],
        17 => [fd_get(p, FD_MATERIALPATH_SUBPATH), 0, 0, 0],
        18 => [fd_get(p, FD_MEMOIZEPATH_SUBPATH), 0, 0, 0],
        19 => [fd_get(p, FD_UNIQUEPATH_SUBPATH), 0, 0, 0],
        8 => [fd_get(p, FD_SUBQUERYSCANPATH_SUBPATH), 0, 0, 0],
        36 => [fd_get(p, FD_LIMITPATH_SUBPATH), 0, 0, 0],
        34 => [fd_get(p, FD_LOCKROWSPATH_SUBPATH), 0, 0, 0],
        28 => {
            let sp = fd_get(p, FD_AGGPATH_SUBPATH);
            let ng = fd_get(p, FD_AGGPATH_NUMGROUPS);
            [sp, ng, 0, 0]
        }
        26 => [fd_get(p, FD_GROUPPATH_SUBPATH), 0, 0, 0],
        29 => {
            let sp = fd_get(p, FD_GROUPINGSETSPATH_SUBPATH);
            let st = fd_get(p, FD_GROUPINGSETSPATH_AGGSTRATEGY);
            let rl = fd_get(p, FD_GROUPINGSETSPATH_ROLLUPS);
            [sp, st, rl, 0]
        }
        31 => {
            let sp = fd_get(p, FD_WINDOWAGGPATH_SUBPATH);
            let wc = fd_get(p, FD_WINDOWAGGPATH_WINCLAUSE);
            [sp, wc, 0, 0]
        }
        21 => [fd_get(p, FD_GATHERMERGEPATH_SUBPATH), 0, 0, 0],
        _ => [0; 4],
    }
}

pub(crate) fn path_target(node: *const sift_pg_sys::PathTarget) -> [u64; 4] {
    let p = node.cast();
    let ex = fd_get(p, FD_PATHTARGET_EXPRS);
    let w = fd_get(p, FD_PATHTARGET_WIDTH);
    [ex, w & 0xFFFF_FFFF, 0, 0]
}

pub(crate) fn simple_rel(root: *mut sift_abi::PgNode, index: u64) -> *mut sift_abi::PgNode {
    inspect::simple_rel(root, index as i64)
}

pub(crate) fn append_rel(root: *mut sift_abi::PgNode, index: u64) -> *mut sift_abi::PgNode {
    inspect::append_rel(root, index)
}

pub(crate) fn upper_target(root: *mut sift_abi::PgNode, index: u64) -> u64 {
    inspect::upper_target(root, index)
}

pub(crate) fn partition_rel(root: *mut sift_abi::PgNode, index: u64) -> *mut sift_abi::PgNode {
    inspect::partition_rel(root, index)
}

pub(crate) fn source_at(root: *mut sift_abi::PgNode, index: u64) -> *mut sift_abi::PgNode {
    inspect::source(root, index as i64)
}

pub(crate) fn partition_key(root: *mut sift_abi::PgNode, index: u64) -> [u64; 4] {
    let key = inspect::part_key(root, index as i64);
    [key.exprs, key.family, key.collation, 0]
}

pub(crate) fn attribute(root: *mut sift_abi::PgNode, index: u64) -> u64 {
    let attr = inspect::relation_attr(root, index as i64);
    attr.ty | ((attr.typmod & 0xFFFF_FFFF) << 32)
}
