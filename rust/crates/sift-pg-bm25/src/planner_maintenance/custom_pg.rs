use super::exports_plan::{
    CBm25VerifyWrap, bm25_v_step_heap_entry, bm25_v_step_seg_entry, bm25_v_step_store_rs_entry,
    bm25_v_step_totals_entry, sift_is_score_expr,
};
use super::hook_callbacks::bm25_returning_lookup_rs;
use super::host::{
    AggQuery, Children, ClassInfo, ClauseCost, Correlation, GenericCost, HeapCheckCallback, IdxInfo, IndexClauseInfo,
    IndexCost, IndexKey, Inherited, InspectTarget, JoinInfo, JoinPaths, MemberInfo, QualInfo, QueryInfo, QueryLimit,
    RangeInfo, RawIdxInfo, RelPaths, RelQuery, RelStats, RelTarget, RootInfo, RootRels, ScoreOptions, ScoreSubquery,
    SimpleRel, SortKey, Statement, TableStats,
};
use super::plan::ast::PlanIndex;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{HostCallInfo, HostIndexOptInfo, HostPlannerInfo, HostRel, HostRelOptInfo, HostSnap, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{
    self, ATTSTATSSLOT_NUMBERS, AggClauseCosts, AggSplit, AggStrategy, ArrayExpr, ArrayType, AttStatsSlot,
    BitmapHeapScan, BoolExpr, BoolExprType, CTEMaterialize, CmdType, CommonTableExpr, Const, CustomPath,
    CustomPathMethods, CustomScan, CustomScanMethods, EquivalenceClass, EquivalenceMember, FmgrInfo, FuncExpr,
    IndexClause, IndexOptInfo, InvalidOid, JoinType, LimitOption, List, ListCell, ModifyTable, Node, NodeTag, Oid,
    OpExpr, Path, PathKey, PathTarget, Plan, PlannedStmt, PlannerInfo, QualCost, Query, RTEKind, RangeTblEntry,
    RelOptInfo, RelOptKind, RelabelType, STATISTIC_KIND_CORRELATION, ScalarArrayOpExpr, SpecialJoinInfo,
    SysCacheIdentifier, TEXTARRAYOID, TEXTOID,
};

unsafe extern "C" {
    static sift_scan_path_methods: CustomPathMethods;
    static sift_count_path_methods: CustomPathMethods;
    static sift_scan_plan_methods: CustomScanMethods;
    static sift_count_plan_methods: CustomScanMethods;
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_semi_cache_hits: u64;
    static mut sift_segcache_stats: [u64; 2];
    static mut sift_docdir_stats: [u64; 3];
    static mut sift_preagg_read_stats: [u64; 24];
    static mut sift_test_build_peak: c_int;
    static sift_test_fail_merge: c_int;
    static sift_test_fail_who: c_int;
    fn bm25_make_bytea(p: *const u8, n: usize) -> *mut pg::varlena;
    fn sift_build_spool_arena(shared: *mut c_void) -> *mut sift_abi::handles::SiftSpoolArena;
}

macro_rules! c_leaf {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr) => {
        pub(crate) fn $name($($arg: $ty),*) -> c_try!(@ty $($ret)?) {
            #[allow(unused_unsafe)]
            unsafe { $body }
        }
    };
}

macro_rules! c_try {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr) => {
        pub(crate) fn $name($($arg: $ty),*) -> Result<c_try!(@ty $($ret)?), SiftError> {
            unsafe { sift_pg_base::pg::pg_try_call(|| { $body }) }
        }
    };
    (@ty) => { () };
    (@ty $ret:ty) => { $ret };
}

macro_rules! c_checked {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr) => {
        pub(crate) fn $name($($arg: $ty),*) -> c_try!(@ty $($ret)?) {
            let res = unsafe { sift_pg_base::pg::pg_try_call(|| { $body }) };
            crate::host::unwrap_or_raise(res)
        }
    };
}

macro_rules! rt_fetch {
    ($rti:expr, $root:expr) => {{
        let (r, idx) = ($root as *mut PlannerInfo, $rti as usize);
        if !(*r).simple_rte_array.is_null() {
            sift_pg_base::view::slice_i32((*r).simple_rte_array, (*r).simple_rel_array_size)[idx]
        } else {
            (*pg::list_nth_cell((*(*r).parse).rtable, idx - 1)).ptr_value.cast::<RangeTblEntry>()
        }
    }};
}

#[repr(C)]
struct ScoreWalk {
    relid: u32,
    by_rel: bool,
    collect: bool,
    found: *mut List,
}

unsafe extern "C-unwind" fn score_tree_walker(node: *mut Node, ctx: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    unsafe {
        let w = &mut *ctx.cast::<ScoreWalk>();
        if !w.by_rel && (*node).type_ == NodeTag::T_Query {
            return pg::query_tree_walker_impl(node.cast(), Some(score_tree_walker), ctx, 0);
        }
        if (*node).type_ == NodeTag::T_FuncExpr {
            let cat = &*sift_pg_base::pg::externs::sift_catalog();
            let fid = (*node.cast::<FuncExpr>()).funcid;
            if fid == cat.score_func || fid == cat.max_score_func {
                if w.by_rel {
                    if sift_is_score_expr(node.cast::<sift_abi::PgNode>().as_ref(), w.relid, None) {
                        w.found = pg::list_append_unique(w.found, node.cast());
                        return false;
                    }
                } else {
                    if !w.collect {
                        return true;
                    }
                    w.found = pg::list_append_unique(w.found, node.cast());
                    return false;
                }
            }
        }
        pg::expression_tree_walker_impl(node, Some(score_tree_walker), ctx)
    }
}

unsafe extern "C-unwind" fn returning_mut_cb(node: *mut Node, ctx: *mut c_void) -> *mut Node {
    if node.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        if (*node).type_ == NodeTag::T_FuncExpr {
            let cat = &*sift_pg_base::pg::externs::sift_catalog();
            let fid = (*node.cast::<FuncExpr>()).funcid;
            if fid == cat.score_func || fid == cat.max_score_func {
                let rs = ctx.cast::<*mut c_void>();
                let mt = (*rs).cast::<ModifyTable>();
                let tlist = (*(*mt).plan.lefttree).targetlist;
                let mut seen = PgRef::from_raw((*rs.add(1)).cast());
                let found = PgRef::from_raw(node.cast())
                    .and_then(|n| bm25_returning_lookup_rs(n, &mut seen, PgRef::from_raw(tlist.cast())));
                *rs.add(1) = seen.map_or(ptr::null_mut(), |p| p.as_ptr().cast());
                if let Some(r) = found {
                    return r.as_ptr().cast();
                }
            }
        }
        pg::expression_tree_mutator_impl(node, Some(returning_mut_cb), ctx)
    }
}

c_leaf!(rel_stats(rel: *mut HostRelOptInfo) -> RelStats => {
    let r = &*rel.cast::<RelOptInfo>();
    RelStats {
        parent: r.top_parent.cast(),
        kind: i64::from(r.reloptkind.0),
        workers: i64::from(r.rel_parallel_workers),
        pages: u64::from(r.pages),
        tuples: r.tuples,
        visible: f64::from(r.allvisfrac),
        rows: r.rows,
        parallel: r.consider_parallel,
    }
});

c_leaf!(rel_paths(rel: *mut HostRelOptInfo) -> RelPaths => {
    let r = &*rel.cast::<RelOptInfo>();
    RelPaths { paths: r.pathlist.cast(), partial: r.partial_pathlist.cast() }
});

c_leaf!(root_info(root: *mut HostPlannerInfo) -> RootInfo => {
    let r = &*root.cast::<PlannerInfo>();
    RootInfo {
        baserels: r.all_baserels.cast(),
        joins: r.join_info_list.cast(),
        classes: r.eq_classes.cast(),
        targets: r.processed_tlist.cast(),
        having: (*r.parse).havingQual.cast(),
        pathkeys: r.query_pathkeys.cast(),
        security: u64::from(r.qual_security_level),
        limit: r.limit_tuples,
        fraction: r.tuple_fraction,
    }
});

c_leaf!(idx_info(index: PlanIndex<'_>) -> IdxInfo => {
    let ii = &*index.as_ptr().cast::<IndexOptInfo>();
    let raw = RawIdxInfo {
        keys: ii.indexkeys,
        expressions: ii.indexprs.cast(),
        rel: ii.rel.cast(),
        predicate: ii.indpred.cast(),
        nkeys: i64::from(ii.nkeycolumns),
        columns: i64::from(ii.ncolumns),
        height: i64::from(ii.tree_height),
        oid: u64::from(ii.indexoid),
        relid: u64::from((*ii.rel).relid),
        am: u64::from(ii.relam),
        pages: u64::from(ii.pages),
        tablespace: u64::from(ii.reltablespace),
        tuples: ii.tuples,
        hypothetical: ii.hypothetical,
        bitmap: ii.amhasgetbitmap,
        pred_ok: ii.predOK,
    };
    let mut keys = [0i32; crate::consts::INDEX_MAX_KEYS];
    let ncols = (raw.columns.max(0) as usize).min(crate::consts::INDEX_MAX_KEYS);
    let src = sift_pg_base::guard::opt_slice(raw.keys, ncols);
    keys[..src.len()].copy_from_slice(src);
    IdxInfo::from_raw(raw, keys)
});

c_leaf!(range_info(root: *mut HostPlannerInfo, rti: u64) -> RangeInfo => {
    let rt = root.cast::<PlannerInfo>();
    let x = rti as usize;
    let valid = !rt.is_null() && x >= 1 && (x as c_int) < (*rt).simple_rel_array_size;
    let d = if valid && !(*rt).simple_rel_array.is_null() {
        sift_pg_base::view::slice_i32((*rt).simple_rel_array, (*rt).simple_rel_array_size)[x]
    } else { ptr::null_mut() };
    let rte = if valid && !(*rt).simple_rte_array.is_null() {
        sift_pg_base::view::slice_i32((*rt).simple_rte_array, (*rt).simple_rel_array_size)[x]
    } else { ptr::null_mut() };
    RangeInfo {
        rel: d.cast(),
        restricts: if d.is_null() { ptr::null_mut() } else { (*d).baserestrictinfo.cast() },
        kind: if d.is_null() { 0 } else { i64::from((*d).reloptkind.0) },
        rtekind: if rte.is_null() { 0 } else { i64::from((*rte).rtekind.0) },
        relkind: if rte.is_null() { 0 } else { i64::from((*rte).relkind) },
        max_set: crate::c::sift_host_limit_get(c"semi_set".as_ptr(), 4096),
        oid: if rte.is_null() { u64::from(InvalidOid) } else { u64::from((*rte).relid) },
        pages: if d.is_null() { 0 } else { u64::from((*d).pages) },
        tuples: if d.is_null() { 0.0 } else { (*d).tuples },
        rows: if d.is_null() { 0.0 } else { (*d).rows },
        inherit: !rte.is_null() && (*rte).inh,
    }
});

c_leaf!(join_info(join: *mut PgNode) -> JoinInfo => {
    let j = &*join.cast::<SpecialJoinInfo>();
    JoinInfo {
        min_left: j.min_lefthand.cast(),
        left: j.syn_lefthand.cast(),
        min_right: j.min_righthand.cast(),
        right: j.syn_righthand.cast(),
        kind: i64::from(j.jointype.0),
    }
});

c_leaf!(class_info(class: *mut PgNode) -> ClassInfo => {
    let c = &*class.cast::<EquivalenceClass>();
    ClassInfo { members: c.ec_members.cast(), families: c.ec_opfamilies.cast(), has_const: c.ec_has_const, broken: c.ec_broken }
});

c_leaf!(member_info(member: *mut PgNode) -> MemberInfo => {
    let m = &*member.cast::<EquivalenceMember>();
    MemberInfo { expr: m.em_expr.cast(), datatype: u64::from(m.em_datatype), child: m.em_is_child }
});

c_leaf!(index_clause_info(clause: *mut PgNode) -> IndexClauseInfo => {
    let c = &*clause.cast::<IndexClause>();
    IndexClauseInfo { quals: c.indexquals.cast(), column: i64::from(c.indexcol) }
});

c_leaf!(index_key(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, index: *mut HostIndexOptInfo) -> IndexKey => {
    let r = &*rel.cast::<RelOptInfo>();
    let ii = &*index.cast::<IndexOptInfo>();
    IndexKey {
        key: i64::from(*ii.indexkeys),
        relid: u64::from(r.relid),
        oid: u64::from((*rt_fetch!(r.relid, root)).relid),
        family: u64::from(*ii.opfamily),
    }
});

c_checked!(qual_info(index: *mut HostIndexOptInfo, qual: *mut PgNode) -> QualInfo => {
    let ii = &*index.cast::<IndexOptInfo>();
    let q = qual.cast::<Node>();
    let is_op = !q.is_null() && (*q).type_ == NodeTag::T_OpExpr && !(*q.cast::<OpExpr>()).args.is_null() && (*(*q.cast::<OpExpr>()).args).length == 2;
    let is_sa = !is_op && !q.is_null() && (*q).type_ == NodeTag::T_ScalarArrayOpExpr && (*q.cast::<ScalarArrayOpExpr>()).useOr;
    let mut arg: *mut Node = if is_op {
        (*pg::list_nth_cell((*q.cast::<OpExpr>()).args, 1)).ptr_value.cast()
    } else if is_sa {
        (*pg::list_nth_cell((*q.cast::<ScalarArrayOpExpr>()).args, 1)).ptr_value.cast()
    } else { ptr::null_mut() };
    while !arg.is_null() && (*arg).type_ == NodeTag::T_RelabelType {
        arg = (*arg.cast::<RelabelType>()).arg.cast();
    }
    if !arg.is_null() && (*arg).type_ == NodeTag::T_Const && !(*arg.cast::<Const>()).constisnull {
        let c = &*arg.cast::<Const>();
        let arr = if is_sa { pg::pg_detoast_datum(pg::DatumGetPointer(c.constvalue)).cast::<ArrayType>() } else { ptr::null_mut() };
        QualInfo {
            array: arr.cast(),
            operator: u64::from(if is_op { (*q.cast::<OpExpr>()).opno } else { (*q.cast::<ScalarArrayOpExpr>()).opno }),
            family: u64::from(*ii.opfamily),
            collation: u64::from(*ii.indexcollations),
            datatype: u64::from(if is_sa { (*arr).elemtype } else { c.consttype }),
            value: c.constvalue as u64,
            valid: true,
            scalar_array: is_sa,
        }
    } else {
        QualInfo::default()
    }
});

c_checked!(compare_values(func: *mut c_void, collation: u64, lhs: u64, rhs: u64) -> i64 => {
    i64::from(pg::FunctionCall2Coll(func.cast::<FmgrInfo>(), collation as Oid, lhs as usize, rhs as usize) as i32)
});

c_checked!(correlation(tuple: *mut c_void) -> Correlation => {
    if tuple.is_null() {
        Correlation { cache: i64::from(SysCacheIdentifier::STATRELATTINH.0), value: 0.0 }
    } else {
        let mut s = MaybeUninit::<AttStatsSlot>::uninit();
        let mut val = 0.0;
        if pg::get_attstatsslot(s.as_mut_ptr(), tuple.cast(), STATISTIC_KIND_CORRELATION as c_int, InvalidOid, ATTSTATSSLOT_NUMBERS) {
            let sp = s.as_mut_ptr();
            val = f64::from(*(*sp).numbers);
            pg::free_attstatsslot(sp);
        }
        Correlation { cache: 0, value: val }
    }
});

c_try!(index_paths(root: *mut HostPlannerInfo, relation: *mut HostRelOptInfo, indexes: *mut PgList) -> *mut PgList => {
    let rel = relation.cast::<RelOptInfo>();
    let (paths, partial, idxlist, jinfo, ej) = ((*rel).pathlist, (*rel).partial_pathlist, (*rel).indexlist, (*rel).joininfo, (*rel).has_eclass_joins);
    let saved = sift_pg_sys::version::plain_index_scans_off(rel);
    ((*rel).pathlist, (*rel).partial_pathlist, (*rel).joininfo, (*rel).indexlist, (*rel).has_eclass_joins) =
        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), indexes.cast(), false);
    let res = sift_pg_base::pg::pg_try_call(|| {
        pg::create_index_paths(root.cast(), rel);
        (*rel).pathlist
    });
    sift_pg_sys::version::plain_index_scans_restore(rel, saved);
    ((*rel).pathlist, (*rel).partial_pathlist, (*rel).indexlist, (*rel).joininfo, (*rel).has_eclass_joins) =
        (paths, partial, idxlist, jinfo, ej);
    match res {
        Ok(out) => out.cast(),
        Err(_) => pg::raise(|| { let _ = pg::errmsg_internal(c"create_index_paths failed".as_ptr()); }),
    }
});

c_try!(index_cost(root: *mut HostPlannerInfo, path: *mut PgNode) -> IndexCost => {
    let (mut st, mut tot, mut sel, mut cor, mut pages) = (0.0, 0.0, 0.0, 0.0, 0.0);
    sift_pg_sys::version::index_amcostestimate(
        root.cast(), path.cast(), 1.0, &raw mut st, &raw mut tot, &raw mut sel, &raw mut cor, &raw mut pages,
    );
    IndexCost { total: tot, pages }
});

c_try!(depend_on(root: *mut HostPlannerInfo, oid: u64) => {
    let glob = (*root.cast::<PlannerInfo>()).glob;
    (*glob).relationOids = pg::lappend_oid((*glob).relationOids, oid as Oid);
});

c_leaf!(or_args(node: *mut PgNode) -> *mut PgList => {
    let n = node.cast::<Node>();
    if !n.is_null() && (*n).type_ == NodeTag::T_BoolExpr && (*n.cast::<BoolExpr>()).boolop == BoolExprType::OR_EXPR {
        (*n.cast::<BoolExpr>()).args.cast()
    } else {
        ptr::null_mut()
    }
});

c_try!(score_refs(node: *mut PgNode, found: *mut PgList, relid: u64) -> *mut PgList => {
    let mut w = ScoreWalk { relid: relid as u32, by_rel: true, collect: true, found: found.cast() };
    score_tree_walker(node.cast(), (&raw mut w).cast());
    w.found.cast()
});

c_try!(path_members(key: *mut PgNode, rel: *mut HostRelOptInfo) -> *mut PgList => {
    sift_pg_sys::version::eclass_members_for((*key.cast::<PathKey>()).pk_eclass, (*rel.cast::<RelOptInfo>()).relids).cast()
});

c_leaf!(descending(key: *mut PgNode) -> bool => sift_pg_sys::version::pathkey_descending(key.cast()));

c_leaf!(query_limit(root: *mut HostPlannerInfo) -> QueryLimit => {
    let q = &*(*root.cast::<PlannerInfo>()).parse;
    QueryLimit {
        count: q.limitCount.cast(),
        offset: q.limitOffset.cast(),
        simple: !q.limitCount.is_null()
            && q.limitOption == LimitOption::LIMIT_OPTION_COUNT
            && q.groupClause.is_null()
            && q.groupingSets.is_null()
            && q.distinctClause.is_null()
            && !q.hasAggs
            && !q.hasWindowFuncs
            && q.havingQual.is_null()
            && !q.hasTargetSRFs,
    }
});

c_try!(sort_key(key: *mut PgNode, datatype: u64) -> SortKey => {
    let pk = key.cast::<PathKey>();
    SortKey {
        operator: u64::from(sift_pg_sys::version::pathkey_sortop(pk, datatype as Oid)),
        family: u64::from((*pk).pk_opfamily),
        collation: u64::from((*(*pk).pk_eclass).ec_collation),
        nulls_first: (*pk).pk_nulls_first,
    }
});

c_try!(add_param(stmt: *mut c_void, datatype: u64) -> i64 => {
    let s = stmt.cast::<PlannedStmt>();
    (*s).paramExecTypes = pg::lappend_oid((*s).paramExecTypes, datatype as Oid);
    i64::from((*(*s).paramExecTypes).length)
});

c_leaf!(limit_hint() -> i64 => crate::c::sift_host_limit_get(c"cscan_limit_hint".as_ptr(), 1_048_576));

c_try!(array_expr(elements: *mut PgList, collation: u64) -> *mut PgNode => {
    let ae = pg::palloc0(size_of::<ArrayExpr>()).cast::<ArrayExpr>();
    (*ae).xpr.type_ = NodeTag::T_ArrayExpr;
    (*ae).array_typeid = TEXTARRAYOID;
    (*ae).array_collid = collation as Oid;
    (*ae).element_typeid = TEXTOID;
    (*ae).elements = elements.cast();
    (*ae).location = -1;
    ae.cast()
});

c_try!(clause_cost(root: *mut HostPlannerInfo, relation: *mut c_void, clauses: *mut PgList) -> ClauseCost => {
    let mut q = MaybeUninit::<QualCost>::uninit();
    let rel = &*relation.cast::<RelOptInfo>();
    pg::cost_qual_eval(q.as_mut_ptr(), clauses.cast(), root.cast());
    let per_tuple = (*q.as_ptr()).per_tuple;
    let selectivity = pg::clauselist_selectivity(root.cast(), clauses.cast(), rel.relid as c_int, JoinType::JOIN_INNER, ptr::null_mut());
    ClauseCost { per_tuple, tuples: rel.tuples, rows: rel.rows, selectivity }
});

c_leaf!(any_rows() -> i64 => crate::c::sift_host_limit_get(c"any_list_rows".as_ptr(), 100_000));

c_try!(custom_path(rel: *mut HostRelOptInfo, private_data: *mut PgList, flags: u64, count: bool) -> *mut PgNode => {
    let cp = pg::palloc0(size_of::<CustomPath>()).cast::<CustomPath>();
    let r = rel.cast::<RelOptInfo>();
    (*cp).path.type_ = NodeTag::T_CustomPath;
    (*cp).path.pathtype = NodeTag::T_CustomScan;
    (*cp).path.parent = r;
    (*cp).path.pathtarget = (*r).reltarget;
    (*cp).flags = flags as u32;
    (*cp).methods = if count { &raw const sift_count_path_methods } else { &raw const sift_scan_path_methods };
    (*cp).custom_private = private_data.cast();
    cp.cast()
});

c_leaf!(set_path_cost(path: *mut PgNode, keys: *mut PgList, children: *mut PgList, workers: i64, rows: f64, startup: f64, total: f64, safe: bool, aware: bool) => {
    let cp = &mut *path.cast::<CustomPath>();
    cp.path.pathkeys = keys.cast();
    cp.custom_paths = children.cast();
    cp.path.rows = rows;
    cp.path.startup_cost = startup;
    cp.path.total_cost = total;
    cp.path.parallel_safe = safe;
    cp.path.parallel_aware = aware;
    cp.path.parallel_workers = workers as c_int;
});

c_leaf!(set_private_cost(path: *mut PgNode, private_data: *mut PgList, workers: i64, rows: f64, startup: f64, total: f64, safe: bool, aware: bool) => {
    let cp = &mut *path.cast::<CustomPath>();
    cp.custom_private = private_data.cast();
    cp.path.rows = rows;
    cp.path.startup_cost = startup;
    cp.path.total_cost = total;
    cp.path.parallel_safe = safe;
    cp.path.parallel_aware = aware;
    cp.path.parallel_workers = workers as c_int;
});

c_leaf!(relation_oid(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> u64 => {
    u64::from((*rt_fetch!((*rel.cast::<RelOptInfo>()).relid, root)).relid)
});

c_try!(attach_child(path: *mut PgNode, child: *mut PgNode, first: *mut PgNode, second: *mut PgNode, startup: f64, total: f64) => {
    (*path.cast::<CustomPath>()).custom_paths = pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: child.cast() });
    (*first.cast::<Const>()).constvalue = startup.to_bits() as usize;
    (*second.cast::<Const>()).constvalue = total.to_bits() as usize;
});

c_checked!(generic_cost(root: *mut HostPlannerInfo, path: *mut PgNode, loops: f64) -> GenericCost => {
    let (startup, total, selectivity, pages) = sift_pg_sys::version::generic_cost_estimate(root.cast(), path.cast(), loops);
    GenericCost { startup, total, selectivity, pages }
});

c_leaf!(table_stats(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, index: *mut HostIndexOptInfo) -> TableStats => {
    let r = &*rel.cast::<RelOptInfo>();
    TableStats {
        pages: u64::from(r.pages),
        oid: u64::from((*rt_fetch!(r.relid, root)).relid),
        tablespace: u64::from(r.reltablespace),
        index_pages: u64::from((*index.cast::<IndexOptInfo>()).pages),
        rows: r.rows,
        tuples: r.tuples,
        total_pages: (*root.cast::<PlannerInfo>()).total_table_pages,
    }
});

c_checked!(add_agg(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, path: *mut PgNode, target: *mut c_void, estimate: f64) => {
    let mut fc = AggClauseCosts {
        transCost: QualCost { startup: 0.0, per_tuple: 0.0 },
        finalCost: QualCost { startup: 0.0, per_tuple: 0.0 },
        transitionSpace: 0,
    };
    let mut rows = estimate;
    let cp = path.cast::<CustomPath>();
    (*cp).path.pathtarget = target.cast::<PathTarget>();
    pg::get_agg_clause_costs(root.cast(), AggSplit::AGGSPLIT_FINAL_DESERIAL, &raw mut fc);
    let gather = pg::create_gather_path(root.cast(), rel.cast(), &raw mut (*cp).path, target.cast(), ptr::null_mut(), &raw mut rows);
    let agg = pg::create_agg_path(
        root.cast(), rel.cast(), gather.cast(), (*rel.cast::<RelOptInfo>()).reltarget,
        AggStrategy::AGG_PLAIN, AggSplit::AGGSPLIT_FINAL_DESERIAL, ptr::null_mut(), ptr::null_mut(), &raw mut fc, 1.0,
    );
    sift_pg_base::pg::externs::sift_add_path(rel.cast(), agg.cast());
});

c_try!(custom_scan(root: *mut HostPlannerInfo, targets: *mut PgList, scan_targets: *mut PgList, private_data: *mut PgList, exprs: *mut PgList, plans: *mut c_void, rti: u64, oid: u64, flags: u64, count: bool) -> *mut PgNode => {
    let cs = pg::palloc0(size_of::<CustomScan>()).cast::<CustomScan>();
    (*cs).scan.plan.type_ = NodeTag::T_CustomScan;
    (*cs).scan.plan.targetlist = targets.cast();
    (*cs).scan.scanrelid = rti as u32;
    (*cs).flags = flags as u32;
    (*cs).custom_scan_tlist = scan_targets.cast();
    (*cs).custom_private = private_data.cast();
    (*cs).custom_exprs = exprs.cast();
    (*cs).methods = if count { &raw const sift_count_plan_methods } else { &raw const sift_scan_plan_methods };
    let pl = plans.cast::<List>();
    if !count && !pl.is_null() {
        let first = (*(*pl).elements).ptr_value.cast::<Plan>();
        (*cs).custom_plans = pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: (*first).lefttree.cast() });
    }
    let glob = (*root.cast::<PlannerInfo>()).glob;
    (*glob).relationOids = pg::lappend_oid((*glob).relationOids, oid as Oid);
    cs.cast()
});

c_leaf!(rel_target(rel: *mut HostRelOptInfo) -> RelTarget => {
    let r = &*rel.cast::<RelOptInfo>();
    RelTarget { exprs: (*r.reltarget).exprs.cast(), relid: u64::from(r.relid) }
});

c_try!(replace_paths(relation: *mut HostRelOptInfo, best: *mut PgNode, keyed: *mut PgNode, partial: *mut PgNode) => {
    let rel = relation.cast::<RelOptInfo>();
    (*rel).pathlist = if !keyed.is_null() {
        pg::lappend(pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: best.cast() }), keyed.cast())
    } else {
        pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: best.cast() })
    };
    (*rel).partial_pathlist = if !partial.is_null() {
        pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: partial.cast() })
    } else {
        ptr::null_mut()
    };
});

c_leaf!(set_paths(rel: *mut HostRelOptInfo, paths: *mut PgList) => {
    (*rel.cast::<RelOptInfo>()).pathlist = paths.cast();
});

c_try!(move_bitmap_qual(scan: *mut PgNode, qual: *mut PgNode) => {
    let s = scan.cast::<BitmapHeapScan>();
    (*s).scan.plan.qual = pg::list_delete_ptr((*s).scan.plan.qual, qual.cast());
    (*s).bitmapqualorig = pg::lappend((*s).bitmapqualorig, qual.cast());
});

c_leaf!(modify_targets(plan: *mut PgNode) -> *mut PgList => {
    (*(*plan.cast::<ModifyTable>()).plan.lefttree).targetlist.cast()
});

c_try!(mutate_returning(plan: *mut PgNode, expr: *mut PgNode) -> *mut c_void => {
    let mut rs: [*mut c_void; 2] = [plan.cast(), ptr::null_mut()];
    pg::expression_tree_mutator_impl(expr.cast(), Some(returning_mut_cb), rs.as_mut_ptr().cast()).cast()
});

c_leaf!(set_returning(plan: *mut PgNode, lists: *mut c_void) => {
    (*plan.cast::<ModifyTable>()).returningLists = lists.cast();
});

c_try!(statement(stmt: *mut c_void) -> Statement => {
    let s = &*stmt.cast::<PlannedStmt>();
    Statement { tree: s.planTree.cast(), subplans: s.subplans.cast(), installed: crate::bm25::sift_db_has_extension() }
});

c_leaf!(children(plan: *mut PgNode) -> Children => {
    let p = &*plan.cast::<Plan>();
    Children { left: p.lefttree.cast(), right: p.righttree.cast() }
});

c_leaf!(join_paths(join: *mut c_void, outer: *mut HostRelOptInfo, inner: *mut HostRelOptInfo) -> JoinPaths => {
    let (o, i) = (&*outer.cast::<RelOptInfo>(), &*inner.cast::<RelOptInfo>());
    JoinPaths {
        relids: (*join.cast::<RelOptInfo>()).relids.cast(),
        outer_lateral: o.lateral_relids.cast(),
        inner_lateral: i.lateral_relids.cast(),
        outer_path: o.cheapest_total_path.cast(),
        inner_path: i.cheapest_total_path.cast(),
        kind: i64::from(i.reloptkind.0),
    }
});

c_leaf!(rel_query(root: *mut HostPlannerInfo, relation: *mut HostRelOptInfo, entry: *mut PgNode) -> RelQuery => {
    let rt = &*root.cast::<PlannerInfo>();
    let rel = &*relation.cast::<RelOptInfo>();
    let rte = &*entry.cast::<RangeTblEntry>();
    let dummy = !rel.pathlist.is_null()
        && (*rel.pathlist).length == 1
        && (*(*(*rel.pathlist).elements).ptr_value.cast::<Path>()).pathtype == NodeTag::T_Result
        && (*(*(*rel.pathlist).elements).ptr_value.cast::<Path>()).type_ == NodeTag::T_AppendPath
        && (*(*(*rel.pathlist).elements).ptr_value.cast::<pg::AppendPath>()).subpaths.is_null();
    let parse = &*rt.parse;
    RelQuery {
        returning: parse.returningList.cast(),
        relids: rel.relids.cast(),
        rtekind: i64::from(rte.rtekind.0),
        relkind: i64::from(rte.relkind),
        kind: i64::from(rel.reloptkind.0),
        command: i64::from(parse.commandType.0),
        sample: u64::from(!rte.tablesample.is_null()),
        oid: u64::from(rte.relid),
        lateral: u64::from(rte.lateral),
        inherit: rte.inh,
        dummy,
        has_returning: !parse.returningList.is_null(),
        rowmarks: !rt.rowMarks.is_null(),
    }
});

c_leaf!(root_rels(root: *mut HostPlannerInfo) -> RootRels => {
    let r = &*root.cast::<PlannerInfo>();
    RootRels { context: r.planner_cxt.cast(), baserels: r.all_baserels.cast(), size: i64::from(r.simple_rel_array_size) }
});

c_leaf!(simple_rel(root: *mut HostPlannerInfo, pos: i64) -> SimpleRel => {
    let rt = root.cast::<PlannerInfo>();
    let r = if !rt.is_null() && !(*rt).simple_rel_array.is_null() && pos >= 1 && (pos as c_int) < (*rt).simple_rel_array_size {
        sift_pg_base::view::slice_i32((*rt).simple_rel_array, (*rt).simple_rel_array_size)[pos as usize]
    } else { ptr::null_mut() };
    SimpleRel {
        rel: r.cast(),
        paths: if r.is_null() { ptr::null_mut() } else { (*r).pathlist.cast() },
        cheapest: if r.is_null() { ptr::null_mut() } else { (*r).cheapest_total_path.cast() },
        kind: if r.is_null() { -1 } else { i64::from((*r).reloptkind.0) },
    }
});

c_checked!(semi_paths(root: *mut HostPlannerInfo, join: *mut c_void, outer: *mut HostRelOptInfo, inner: *mut HostRelOptInfo, extra: *mut c_void, kind: i64) => {
    crate::bm25::sift_agg_union_semi_probe_paths(
        PgRef::from_raw(root),
        PgRef::from_raw(join.cast()),
        PgRef::from_raw(outer),
        PgRef::from_raw(inner),
        kind as c_int,
        PgRef::from_raw(extra.cast()),
    );
});

c_leaf!(agg_query(root: *mut HostPlannerInfo, input: *mut c_void, output: *mut c_void) -> AggQuery => {
    let rt = &*root.cast::<PlannerInfo>();
    let p = &*rt.parse;
    let inp = &*input.cast::<RelOptInfo>();
    let out = &*output.cast::<RelOptInfo>();
    let rte = if inp.reloptkind == RelOptKind::RELOPT_BASEREL { rt_fetch!(inp.relid, root) } else { ptr::null_mut() };
    let ok = p.hasAggs
        && p.groupingSets.is_null()
        && !p.hasWindowFuncs
        && !p.hasTargetSRFs
        && p.havingQual.is_null()
        && p.commandType == CmdType::CMD_SELECT
        && rt.rowMarks.is_null()
        && inp.reloptkind == RelOptKind::RELOPT_BASEREL
        && !(!p.groupClause.is_null() && !p.distinctClause.is_null())
        && !rte.is_null()
        && (*rte).rtekind == RTEKind::RTE_RELATION
        && ((*rte).relkind == b'r' as c_char || (*rte).relkind == b'm' as c_char)
        && (*rte).tablesample.is_null()
        && !(*rte).inh;
    AggQuery {
        group: p.groupClause.cast(),
        targets: p.targetList.cast(),
        exprs: (*out.reltarget).exprs.cast(),
        relids: inp.relids.cast(),
        oid: if rte.is_null() { u64::from(InvalidOid) } else { u64::from((*rte).relid) },
        eligible: ok,
    }
});

c_leaf!(inherited(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> Inherited => {
    let r = &*rel.cast::<RelOptInfo>();
    Inherited {
        kind: i64::from(r.reloptkind.0),
        inherit: r.reloptkind == RelOptKind::RELOPT_BASEREL && (*rt_fetch!(r.relid, root)).inh,
    }
});

c_leaf!(query_info(query: *mut c_void) -> QueryInfo => {
    let q = &*query.cast::<Query>();
    QueryInfo {
        rtable: q.rtable.cast(),
        ctes: q.cteList.cast(),
        actions: q.mergeActionList.cast(),
        targets: q.targetList.cast(),
        returning: q.returningList.cast(),
        command: i64::from(q.commandType.0),
        rowmarks: !q.rowMarks.is_null(),
    }
});

c_checked!(score_subquery(entry: *mut PgNode) -> ScoreSubquery => {
    let rte = &*entry.cast::<RangeTblEntry>();
    let found = rte.rtekind == RTEKind::RTE_SUBQUERY
        && (*rte.subquery).limitOffset.is_null()
        && (*rte.subquery).limitCount.is_null()
        && { let mut w = ScoreWalk { relid: 0, by_rel: false, collect: false, found: ptr::null_mut() }; score_tree_walker(rte.subquery.cast(), (&raw mut w).cast()) };
    ScoreSubquery { found, query: if found { rte.subquery.cast() } else { ptr::null_mut() } }
});

c_leaf!(set_offset(query: *mut c_void, offset: *mut PgNode) => {
    (*query.cast::<Query>()).limitOffset = offset.cast();
});

c_try!(materialize_score(cte: *mut PgNode) => {
    let c = &mut *cte.cast::<CommonTableExpr>();
    if c.ctematerialized == CTEMaterialize(0) && { let mut w = ScoreWalk { relid: 0, by_rel: false, collect: false, found: ptr::null_mut() }; score_tree_walker(c.ctequery, (&raw mut w).cast()) } {
        c.ctematerialized = CTEMaterialize::CTEMaterializeAlways;
    }
});

c_try!(find_scores(node: *mut c_void) -> *mut PgList => {
    let mut w = ScoreWalk { relid: 0, by_rel: false, collect: true, found: ptr::null_mut() };
    score_tree_walker(node.cast(), (&raw mut w).cast());
    w.found.cast()
});

c_leaf!(set_targets(query: *mut c_void, targets: *mut PgList) => {
    (*query.cast::<Query>()).targetList = targets.cast();
});

c_leaf!(cte_query(cte: *mut PgNode) -> *mut c_void => {
    let q = (*cte.cast::<CommonTableExpr>()).ctequery;
    if !q.is_null() && (*q).type_ == NodeTag::T_Query { q.cast() } else { ptr::null_mut() }
});

c_checked!(inspect_target(path: *mut PgNode, copy: bool) -> InspectTarget => {
    let p = path.cast::<Path>();
    if copy {
        (*p).pathtarget = pg::copy_pathtarget((*p).pathtarget);
    }
    InspectTarget { target: (*p).pathtarget.cast(), exprs: (*(*p).pathtarget).exprs.cast(), shared: (*p).pathtarget == (*(*p).parent).reltarget }
});

c_leaf!(arg(call: &HostCallInfo, position: u32) -> u64 => {
    let f = ptr::from_ref(call).cast::<pg::FunctionCallInfoBaseData>();
    if position < (*f).nargs as u32 { pg::PG_GETARG_DATUM(f.cast_mut(), position as usize) as u64 } else { 0 }
});

#[repr(C)]
struct VerifyOpsC {
    tracker_name: *const c_char,
    cxt_name: *const c_char,
    step_store: *const (),
    after_store: *const (),
    step_segment: *const (),
    step_totals: *const (),
    step_extra: *const (),
    step_heap: *const (),
    cleanup: *const (),
    seg_test_gate: c_int,
}

#[repr(C)]
struct VerifyWrapFull {
    wrap: CBm25VerifyWrap,
    errctx: [u8; 256],
}

c_try!(verify(check: *mut c_void, index: &HostRel, seen: *mut c_void, heap: bool) => {
    let bv = pg::palloc0(size_of::<VerifyWrapFull>()).cast::<VerifyWrapFull>();
    (*bv).wrap.index = index.as_ptr();
    (*bv).wrap.seen = seen.cast();
    let ops = VerifyOpsC {
        tracker_name: c"bm25_verify".as_ptr(),
        cxt_name: c"sift verify".as_ptr(),
        step_store: bm25_v_step_store_rs_entry as *const (),
        after_store: ptr::null(),
        step_segment: bm25_v_step_seg_entry as *const (),
        step_totals: bm25_v_step_totals_entry as *const (),
        step_extra: ptr::null(),
        step_heap: bm25_v_step_heap_entry as *const (),
        cleanup: ptr::null(),
        seg_test_gate: 0,
    };
    let mut call = sift_pg_base::abi::engine::CF1VerifyCall {
        ck: check.cast(),
        index: index.as_ptr(),
        heapallindexed: heap,
        ops: (&raw const ops).cast(),
        ctx: bv.cast(),
        snap_p: (&raw mut (*bv).wrap.snap).cast(),
        seg_p: (&raw mut (*bv).wrap.seg).cast(),
        cxt_out: &raw mut (*bv).wrap.cxt,
        snap_out: &raw mut (*bv).wrap.snapshot,
        errctx: (&raw mut (*bv).errctx).cast(),
    };
    crate::bm25::sift_f1_verify_run(&mut call);
});

c_try!(heap_check(index: &HostRel, heap: &HostRel, snapshot: &HostSnap, callback: HeapCheckCallback, state: *mut c_void) => {
    let info = pg::BuildIndexInfo(index.as_ptr().cast());
    (*info).ii_Concurrent = true;
    let scan = pg::table_beginscan_strat(heap.as_ptr().cast(), snapshot.as_ptr().cast(), 0, ptr::null_mut(), true, false);
    pg::table_index_build_scan(heap.as_ptr().cast(), index.as_ptr().cast(), info, true, callback, state, scan);
});

c_leaf!(check_options(index: &HostRel, snapshot: *const CSiftDirSnapshot, config: *const c_char, layout: u64) -> Result<(), SiftError> => {
    let (k1, b) = crate::bm25::index_k1_b(index);
        let snap = &*snapshot;
        let meta = &*snap.meta.as_ptr().cast::<sift_f1_store::store_abi_types::CSiftF1MetaPage>();
        let segs =
            sift_pg_base::guard::opt_slice(snapshot.add(1).cast::<crate::SiftSegEntry>(), snap.nsegs.max(0) as usize);
        let has_layout = segs.iter().any(|s| s.kind == 1 || (s.kind == 2 && s.ndocs > 0));
        let differs = meta.analyzer_hash != layout as u32 && has_layout;
        if meta.k1 != k1 || meta.b != b || differs {
            let name = core::str::from_utf8(sift_pg_base::cstr::cstr_bytes(
                (*(*index.as_ptr().cast::<pg::RelationData>()).rd_rel).relname.data.as_ptr(),
            ))
            .unwrap_or("");
            let old_cfg = core::str::from_utf8(sift_pg_base::cstr::cstr_bytes(meta.analyzer_config.as_ptr().cast()))
                .unwrap_or("");
            let new_cfg = core::str::from_utf8(sift_pg_base::cstr::cstr_bytes(config)).unwrap_or("");
            let detail = if !old_cfg.is_empty() || !new_cfg.is_empty() {
                let a = if old_cfg.is_empty() { "(none)" } else { old_cfg };
                let b_s = if new_cfg.is_empty() { "(none)" } else { new_cfg };
                Some(format!(
                    "The index was built with text search configuration \"{a}\", the stemmer option names \"{b_s}\"."
                ))
            } else {
                None
            };
            let msg = format!("sift index \"{name}\" was built with other options");
            return Err(SiftError::new(sift_host::SiftErrorKind::Prereq { msg })
                .with_detail(detail.unwrap_or_default())
                .with_hint("REINDEX the index after changing k1, b or analyzer options."));
        }
    Ok(())
});

c_leaf!(score_options(index: &HostRel) -> ScoreOptions => {
    let (k1, b) = crate::bm25::index_k1_b(index);
    ScoreOptions { k1, b }
});

#[cfg(feature = "testing")]
#[path = "custom_pg_test.rs"]
pub(super) mod testing_pg;
