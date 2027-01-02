//! Calls of the server that take other arguments in another PostgreSQL major.

pub use crate::table_compat::*;

use crate::pg::{
    self, Cardinality, IndexScanDesc, JoinCostWorkspace, JoinPathExtraData, JoinType, NestPath, Path, PlannerInfo,
    Query, RelOptInfo, Relation, Snapshot,
};
use core::ffi::{CStr, c_int};
use core::ptr::null_mut;

pub const JSON_NULL_CAST_RAISES: bool = cfg!(feature = "pg17");

/// Major PostgreSQL version number (`PG_VERSION_NUM` base for the selected feature).
#[cfg(feature = "pg17")]
pub const PG_VERSION_NUM: u32 = 170_000;
#[cfg(feature = "pg18")]
pub const PG_VERSION_NUM: u32 = 180_000;
#[cfg(feature = "pg19")]
pub const PG_VERSION_NUM: u32 = 190_000;

/// `(sizeof(AggState), T_AggState)` for the selected PostgreSQL major.
#[cfg(feature = "pg17")]
pub const AGG_STATE_SIZE_TAG: (usize, u32) = (592, 425);
#[cfg(feature = "pg18")]
pub const AGG_STATE_SIZE_TAG: (usize, u32) = (600, 429);
#[cfg(feature = "pg19")]
pub const AGG_STATE_SIZE_TAG: (usize, u32) = (600, 435);

/// RowCompareExpr comparison kind across PG 17 (`rctype`) and PG 18+ (`cmptype`).
pub unsafe fn row_compare_kind(p: *const pg::RowCompareExpr) -> u64 {
    #[cfg(feature = "pg17")]
    unsafe {
        u64::from((*p).rctype.0)
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        u64::from((*p).cmptype.0)
    }
}

/// Non-child `EquivalenceClass` members across PG 17 and PG 18+.
pub unsafe fn ec_parent_members(ec: *const pg::EquivalenceClass) -> *mut pg::List {
    #[cfg(feature = "pg17")]
    unsafe {
        let mut res: *mut pg::List = null_mut();
        let list = (*ec).ec_members;
        if !list.is_null() {
            let len = (*list).length as usize;
            let cells = (*list).elements;
            for i in 0..len {
                let em = (*cells.add(i)).ptr_value.cast::<pg::EquivalenceMember>();
                if !(*em).em_is_child {
                    res = pg::lappend(res, em.cast());
                }
            }
        }
        res
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*ec).ec_members
    }
}

/// Expands a `RangeTblEntry` including dropped columns across PG 17 and PG 18+.
pub unsafe fn expand_rte_dropped(
    rte: *mut pg::RangeTblEntry,
    rti: c_int,
    names: *mut *mut pg::List,
    vars: *mut *mut pg::List,
) {
    #[cfg(feature = "pg17")]
    unsafe {
        pg::expandRTE(rte, rti, 0, -1, true, names, vars);
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        pg::expandRTE(rte, rti, 0, pg::VarReturningType(0), -1, true, names, vars);
    }
}

/// # Safety
/// The relations must be open and the snapshot live for the scan. Can raise an error.
pub unsafe fn begin_index_scan(heap: Relation, index: Relation, snapshot: Snapshot, keys: c_int) -> IndexScanDesc {
    // SAFETY: the caller keeps the relations and the snapshot.
    unsafe {
        #[cfg(feature = "pg17")]
        return pg::index_beginscan(heap, index, snapshot, keys, 0);
        #[cfg(feature = "pg19")]
        return pg::index_beginscan(heap, index, snapshot, null_mut(), keys, 0, 0);
        #[cfg(not(any(feature = "pg17", feature = "pg19")))]
        pg::index_beginscan(heap, index, snapshot, null_mut(), keys, 0)
    }
}

/// # Safety
/// Only the backend that owns the settings may call it. Can raise an error.
pub unsafe fn bitmap_entries_in_work_mem() -> f64 {
    // SAFETY: the caller owns `work_mem`.
    unsafe {
        let bytes = pg::work_mem as usize * 1024;
        #[cfg(feature = "pg17")]
        return pg::tbm_calculate_entries(bytes as f64) as f64;
        #[cfg(not(feature = "pg17"))]
        f64::from(pg::tbm_calculate_entries(bytes))
    }
}

of_live! {
    nestloop_allowed(join: *const RelOptInfo) -> bool => {
        #[cfg(feature = "pg19")]
        let allowed = (*join).pgs_mask & pg::PGS_NESTLOOP_PLAIN as u64 != 0;
        #[cfg(not(feature = "pg19"))]
        let allowed = { _ = join; pg::enable_nestloop };
        allowed
    };
    create_sorted_unique_path(root: *mut PlannerInfo, rel: *mut RelOptInfo, path: *mut Path, columns: c_int, groups: Cardinality) -> *mut Path => {
        #[cfg(not(feature = "pg19"))]
        let unique = pg::create_upper_unique_path(root, rel, path, columns, groups);
        #[cfg(feature = "pg19")]
        let unique = pg::create_unique_path(root, rel, path, columns, groups);
        unique.cast()
    };
    plan_subquery(parent: *mut PlannerInfo, query: *mut Query, name: &CStr) -> *mut PlannerInfo => {
        let global = (*parent).glob;
        #[cfg(feature = "pg19")]
        let root = pg::subquery_planner(
            global, query, pg::choose_plan_name(global, name.as_ptr(), false), parent, null_mut(), false, 0.0, null_mut(),
        );
        #[cfg(not(feature = "pg19"))]
        let root = { _ = name; pg::subquery_planner(global, query, parent, false, 0.0, null_mut()) };
        root
    };
    create_inner_nestloop_path(root: *mut PlannerInfo, join: *mut RelOptInfo, outer: *mut Path, inner: *mut Path, extra: *mut JoinPathExtraData) -> *mut NestPath => {
        let mut costs = core::mem::MaybeUninit::<JoinCostWorkspace>::zeroed();
        let kind = JoinType::JOIN_INNER;
        #[cfg(feature = "pg19")]
        {
            (*extra).pgs_mask = (*join).pgs_mask;
            let methods = (pg::PGS_NESTLOOP_PLAIN | pg::PGS_CONSIDER_NONPARTIAL) as u64;
            pg::initial_cost_nestloop(root, costs.as_mut_ptr(), kind, methods, outer, inner, extra);
        }
        #[cfg(not(feature = "pg19"))]
        pg::initial_cost_nestloop(root, costs.as_mut_ptr(), kind, outer, inner, extra);
        pg::create_nestloop_path(
            root, join, kind, costs.as_mut_ptr(), extra, outer, inner, (*extra).restrictlist, null_mut(), null_mut(),
        )
    };
}

/// Whether a disabled path is one that costs more (17), not one that is counted.
pub const DISABLED_PATHS_COST_MORE: bool = cfg!(feature = "pg17");

#[cfg(not(feature = "pg17"))]
of_live! {
    group_expressions(entry: *const pg::RangeTblEntry) -> *mut pg::List => (*entry).groupexprs;
    has_group_rte(query: *const Query) -> bool => (*query).hasGroupRTE;
    set_group_expressions(entry: *mut pg::RangeTblEntry, exprs: *mut pg::List) -> () => { (*entry).groupexprs = exprs; };
    set_has_group_rte(query: *mut Query, value: bool) -> () => { (*query).hasGroupRTE = value; };
}

#[cfg(feature = "pg17")]
pub unsafe fn group_expressions(_: *const pg::RangeTblEntry) -> *mut pg::List {
    null_mut()
}

#[cfg(feature = "pg17")]
pub unsafe fn has_group_rte(_: *const Query) -> bool {
    false
}

#[cfg(feature = "pg17")]
pub unsafe fn set_group_expressions(_: *mut pg::RangeTblEntry, _: *mut pg::List) {}

#[cfg(feature = "pg17")]
pub unsafe fn set_has_group_rte(_: *mut Query, _: bool) {}

#[cfg(feature = "pg19")]
#[repr(C)]
struct NodeInstrumentationLayout {
    instr: pg::Instrumentation,
    async_mode: bool,
    running: bool,
    counter: pg::instr_time,
    firsttuple: pg::instr_time,
    tuplecount: f64,
    startup: pg::instr_time,
    ntuples: f64,
    ntuples2: f64,
    nloops: f64,
    nfiltered1: f64,
    nfiltered2: f64,
}

#[cfg(not(feature = "pg19"))]
of_live! {
    instr_bump_loops(ins: *mut pg::Instrumentation) -> () => { (*ins).nloops += 1.0; };
    instr_stats(ins: *const pg::Instrumentation) -> [f64; 4] => [(*ins).ntuples, (*ins).nfiltered1, (*ins).nfiltered2, (*ins).nloops];
}

#[cfg(feature = "pg19")]
of_live! {
    instr_bump_loops(ins: *mut pg::NodeInstrumentation) -> () => {
        (*ins.cast::<NodeInstrumentationLayout>()).nloops += 1.0;
    };
    instr_stats(ins: *const pg::NodeInstrumentation) -> [f64; 4] => {
        let s = &*ins.cast::<NodeInstrumentationLayout>();
        [s.ntuples, s.nfiltered1, s.nfiltered2, s.nloops]
    };
}

#[repr(C)]
struct AttrMapLayout {
    attnums: *mut pg::AttrNumber,
    maplen: c_int,
}

#[repr(C)]
struct JsonBehaviorLayout {
    r#type: pg::NodeTag,
    btype: u32,
    expr: *mut pg::Node,
}

const _: () = {
    assert!(core::mem::offset_of!(AttrMapLayout, attnums) == 0);
    assert!(core::mem::offset_of!(JsonBehaviorLayout, expr) == 8);
};

of_live! {
    attr_map_attnums(map: *const pg::AttrMap) -> *mut pg::AttrNumber => (*map.cast::<AttrMapLayout>()).attnums;
    json_behavior_expr(behavior: *const pg::JsonBehavior) -> *mut pg::Node => (*behavior.cast::<JsonBehaviorLayout>()).expr;
    set_json_behavior_expr(behavior: *mut pg::JsonBehavior, expr: *mut pg::Node) -> () => {
        (*behavior.cast::<JsonBehaviorLayout>()).expr = expr;
    };
}

/// Whether `path` is disabled in the current PostgreSQL version.
pub unsafe fn path_disabled(path: *const pg::Path) -> bool {
    #[cfg(feature = "pg17")]
    unsafe {
        (*path).startup_cost >= pg::disable_cost
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*path).disabled_nodes > 0
    }
}

/// Removes `disable_cost` multiples from `cost` on PG 17; identity on PG 18+.
pub unsafe fn strip_disable_cost(cost: f64) -> f64 {
    #[cfg(feature = "pg17")]
    unsafe {
        let dc = pg::disable_cost;
        if cost >= dc { cost - ((cost / dc) as i64 as f64) * dc } else { cost }
    }
    #[cfg(not(feature = "pg17"))]
    {
        cost
    }
}

/// Whether `ix` has `NULLS NOT DISTINCT` (always `false` on PG 17).
pub unsafe fn index_nulls_not_distinct(ix: *const pg::IndexOptInfo) -> bool {
    #[cfg(feature = "pg17")]
    {
        let _ = ix;
        false
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*ix).nullsnotdistinct
    }
}

/// Builds a `PartitionPruneInfo` for `parentrel` across PG 17 (direct pointer) and PG 18+ (`root.partPruneInfos` index).
pub unsafe fn make_partition_pruneinfo(
    root: *mut pg::PlannerInfo,
    parentrel: *mut pg::RelOptInfo,
    subpaths: *mut pg::List,
    prunequal: *mut pg::List,
) -> *mut pg::PartitionPruneInfo {
    #[cfg(feature = "pg17")]
    unsafe {
        pg::make_partition_pruneinfo(root, parentrel, subpaths, prunequal)
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        let at = pg::make_partition_pruneinfo(root, parentrel, subpaths, prunequal);
        if at < 0 {
            return null_mut();
        }
        let list = (*root).partPruneInfos;
        if list.is_null() || at >= (*list).length {
            return null_mut();
        }
        (*(*list).elements.add(at as usize)).ptr_value.cast()
    }
}

/// Converts date/timestamp values (`0`=date->tz, `1`=date->ts, `2`=ts->tz), returning `(value, overflow)` across PG 17/18/19.
pub unsafe fn time_to_tz(op: core::ffi::c_int, v: i64) -> (i64, core::ffi::c_int) {
    #[cfg(feature = "pg19")]
    unsafe {
        let mut esc = pg::ErrorSaveContext {
            type_: pg::NodeTag::T_ErrorSaveContext,
            error_occurred: false,
            details_wanted: false,
            error_data: null_mut(),
        };
        let esc_p = (&raw mut esc).cast();
        let t = match op {
            0 => pg::date2timestamptz_safe(v as pg::DateADT, esc_p),
            1 => pg::date2timestamp_safe(v as pg::DateADT, esc_p),
            _ => pg::timestamp2timestamptz_safe(v, esc_p),
        };
        (t, if esc.error_occurred { if v < 0 { -1 } else { 1 } } else { 0 })
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        let mut ovf = 0;
        let t = match op {
            0 => pg::date2timestamptz_opt_overflow(v as pg::DateADT, &raw mut ovf),
            1 => pg::date2timestamp_opt_overflow(v as pg::DateADT, &raw mut ovf),
            _ => pg::timestamp2timestamptz_opt_overflow(v, &raw mut ovf),
        };
        (t, ovf)
    }
}

/// Whether PostgreSQL supports RowCompareExpr index quals (PG 18+).
pub const ROWCOMPARE_INDEX_QUALS: bool = cfg!(not(feature = "pg17"));

/// Relation-info hook function pointer type (`get_relation_info_hook` on PG 17/18, `build_simple_rel_hook` on PG 19).
#[cfg(not(feature = "pg19"))]
pub type RelInfoHookFn = pg::get_relation_info_hook_type;
#[cfg(feature = "pg19")]
pub type RelInfoHookFn = pg::build_simple_rel_hook_type;

/// Callback trait for installing a relation-info hook across PG 17/18 and PG 19 without `static mut` or `transmute`.
pub trait RelInfoCallback {
    fn prev() -> RelInfoHookFn;
    fn on_rel(root: Option<&pg::PlannerInfo>, rel: Option<&pg::RelOptInfo>);
}

/// Installs `C` on PostgreSQL's relation-info hook and returns the previous hook.
pub unsafe fn install_rel_info_hook<C: RelInfoCallback>() -> RelInfoHookFn {
    #[cfg(not(feature = "pg19"))]
    {
        unsafe extern "C-unwind" fn hook<C: RelInfoCallback>(
            root: *mut pg::PlannerInfo,
            relid: pg::Oid,
            inhparent: bool,
            rel: *mut pg::RelOptInfo,
        ) {
            if let Some(f) = C::prev() {
                unsafe { f(root, relid, inhparent, rel) };
            }
            C::on_rel(unsafe { root.as_ref() }, unsafe { rel.as_ref() });
        }
        unsafe { core::mem::replace(&mut *(&raw mut pg::get_relation_info_hook), Some(hook::<C>)) }
    }
    #[cfg(feature = "pg19")]
    {
        unsafe extern "C-unwind" fn hook<C: RelInfoCallback>(
            root: *mut pg::PlannerInfo,
            rel: *mut pg::RelOptInfo,
            rte: *mut pg::RangeTblEntry,
        ) {
            if let Some(f) = C::prev() {
                unsafe { f(root, rel, rte) };
            }
            if unsafe { (*rte).rtekind } == pg::RTEKind::RTE_RELATION {
                C::on_rel(unsafe { root.as_ref() }, unsafe { rel.as_ref() });
            }
        }
        unsafe { core::mem::replace(&mut *(&raw mut pg::build_simple_rel_hook), Some(hook::<C>)) }
    }
}

/// Whether `rc` is an equality `RowCompareExpr` across PG 17 (`rctype`) and PG 18+ (`cmptype`).
pub unsafe fn row_compare_is_eq(rc: *const pg::RowCompareExpr) -> bool {
    #[cfg(feature = "pg17")]
    unsafe {
        (*rc).rctype.0 == pg::BTEqualStrategyNumber as u32
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*rc).cmptype == pg::CompareType::COMPARE_EQ
    }
}

/// Invokes `(*(*path).indexinfo).amcostestimate` across PG 17 (untyped `void (*)()`) and PG 18+ (typed 8-arg fn).
#[allow(clippy::too_many_arguments)]
pub unsafe fn index_amcostestimate(
    root: *mut pg::PlannerInfo,
    path: *mut pg::IndexPath,
    loop_count: f64,
    startup: *mut pg::Cost,
    total: *mut pg::Cost,
    selectivity: *mut pg::Selectivity,
    correlation: *mut f64,
    pages: *mut f64,
) {
    #[cfg(feature = "pg17")]
    unsafe {
        #[repr(C)]
        union AmCostFn {
            raw: Option<unsafe extern "C-unwind" fn()>,
            full: pg::amcostestimate_function,
        }
        if let Some(f) = (AmCostFn { raw: (*(*path).indexinfo).amcostestimate }).full {
            f(root, path, loop_count, startup, total, selectivity, correlation, pages);
        }
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        if let Some(f) = (*(*path).indexinfo).amcostestimate {
            f(root, path, loop_count, startup, total, selectivity, correlation, pages);
        }
    }
}

/// Assigns `(*info).amcostestimate` across PG 17 (untyped `void (*)()`) and PG 18+ (typed 8-arg fn).
#[inline]
pub unsafe fn set_index_amcostestimate(info: *mut pg::IndexOptInfo, f: pg::amcostestimate_function) {
    #[cfg(feature = "pg17")]
    unsafe {
        #[repr(C)]
        union AmCostFn {
            raw: Option<unsafe extern "C-unwind" fn()>,
            full: pg::amcostestimate_function,
        }
        (*info).amcostestimate = (AmCostFn { full: f }).raw;
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*info).amcostestimate = f;
    }
}

/// Calls `XLogRegisterBufData` across PG 17 (`*mut c_char`) and PG 18+ (`*const c_void`).
#[inline]
pub unsafe fn xlog_register_buf_data(block_id: u8, data: *const core::ffi::c_void, len: u32) {
    #[cfg(feature = "pg17")]
    unsafe {
        pg::XLogRegisterBufData(block_id, data.cast_mut().cast(), len);
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        pg::XLogRegisterBufData(block_id, data, len);
    }
}

/// Sets `PageHeaderData::pd_lsn` across PG 17/18 (`xlogid`/`xrecoff`) and PG 19 (`lsn`).
#[inline]
pub unsafe fn page_set_lsn(page: *mut u8, lsn: u64) {
    let hdr = unsafe { &mut *page.cast::<pg::PageHeaderData>() };
    #[cfg(feature = "pg19")]
    {
        hdr.pd_lsn.lsn = lsn;
    }
    #[cfg(not(feature = "pg19"))]
    {
        hdr.pd_lsn.xlogid = (lsn >> 32) as u32;
        hdr.pd_lsn.xrecoff = lsn as u32;
    }
}

/// Mutable relation-info hook callback across PG 17/18 (`get_relation_info_hook`) and PG 19 (`build_simple_rel_hook`).
pub trait RelInfoMutCallback {
    fn prev() -> RelInfoHookFn;
    fn on_rel(root: *mut pg::PlannerInfo, relid: pg::Oid, rel: *mut pg::RelOptInfo);
}

/// Installs `C` on PostgreSQL's relation-info hook and returns the previous hook.
pub unsafe fn install_rel_info_mut_hook<C: RelInfoMutCallback>() -> RelInfoHookFn {
    #[cfg(not(feature = "pg19"))]
    {
        unsafe extern "C-unwind" fn hook<C: RelInfoMutCallback>(
            root: *mut pg::PlannerInfo,
            relid: pg::Oid,
            inhparent: bool,
            rel: *mut pg::RelOptInfo,
        ) {
            if let Some(f) = C::prev() {
                unsafe { f(root, relid, inhparent, rel) };
            }
            C::on_rel(root, relid, rel);
        }
        unsafe { core::mem::replace(&mut *(&raw mut pg::get_relation_info_hook), Some(hook::<C>)) }
    }
    #[cfg(feature = "pg19")]
    {
        unsafe extern "C-unwind" fn hook<C: RelInfoMutCallback>(
            root: *mut pg::PlannerInfo,
            rel: *mut pg::RelOptInfo,
            rte: *mut pg::RangeTblEntry,
        ) {
            if let Some(f) = C::prev() {
                unsafe { f(root, rel, rte) };
            }
            if unsafe { (*rte).rtekind } == pg::RTEKind::RTE_RELATION {
                C::on_rel(root, unsafe { (*rte).relid }, rel);
            }
        }
        unsafe { core::mem::replace(&mut *(&raw mut pg::build_simple_rel_hook), Some(hook::<C>)) }
    }
}

/// Calls `genericcostestimate` across PG 17/18 and PG 19 (`numNonLeafPages`).
pub unsafe fn generic_cost_estimate(
    root: *mut pg::PlannerInfo,
    path: *mut pg::IndexPath,
    loops: f64,
) -> (f64, f64, f64, f64) {
    let mut gc = pg::GenericCosts {
        numIndexTuples: 0.0,
        indexStartupCost: 0.0,
        indexTotalCost: 0.0,
        indexSelectivity: 0.0,
        indexCorrelation: 0.0,
        numIndexPages: 0.0,
        #[cfg(feature = "pg19")]
        numNonLeafPages: 0,
        spc_random_page_cost: 0.0,
        num_sa_scans: 0.0,
    };
    unsafe { pg::genericcostestimate(root, path, loops, &raw mut gc) };
    (gc.indexStartupCost, gc.indexTotalCost, gc.indexSelectivity, gc.numIndexPages)
}

/// Estimates TIDBitmap entries for `maxbytes` across PG 17 (`f64`) and PG 18+ (`usize`).
pub unsafe fn tbm_calculate_entries(maxbytes: usize) -> u64 {
    #[cfg(feature = "pg17")]
    unsafe {
        pg::tbm_calculate_entries(maxbytes as f64) as u64
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        pg::tbm_calculate_entries(maxbytes) as u64
    }
}

/// Whether `pk` sorts descending across PG 17 (`pk_strategy`) and PG 18+ (`pk_cmptype`).
pub unsafe fn pathkey_descending(pk: *const pg::PathKey) -> bool {
    #[cfg(feature = "pg17")]
    unsafe {
        (*pk).pk_strategy == pg::BTGreaterStrategyNumber
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*pk).pk_cmptype == pg::CompareType::COMPARE_GT
    }
}

/// Sort operator OID for `pk` on `typ` across PG 17 and PG 18+.
pub unsafe fn pathkey_sortop(pk: *const pg::PathKey, typ: pg::Oid) -> pg::Oid {
    #[cfg(feature = "pg17")]
    unsafe {
        pg::get_opfamily_member((*pk).pk_opfamily, typ, typ, (*pk).pk_strategy as i16)
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        pg::get_opfamily_member_for_cmptype((*pk).pk_opfamily, typ, typ, (*pk).pk_cmptype)
    }
}

/// Temporarily disables plain index scans on `rel` (PG 19 `pgs_mask`; PG 17/18 GUC nest level).
pub unsafe fn plain_index_scans_off(rel: *mut pg::RelOptInfo) -> u64 {
    #[cfg(feature = "pg19")]
    unsafe {
        let saved = (*rel).pgs_mask;
        (*rel).pgs_mask &= !(pg::PGS_INDEXSCAN as u64 | pg::PGS_INDEXONLYSCAN as u64);
        saved
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        let _ = rel;
        let nest = pg::NewGUCNestLevel();
        set_local_guc_saved(c"enable_indexscan", c"off");
        set_local_guc_saved(c"enable_indexonlyscan", c"off");
        nest as u64
    }
}

/// Saves a session-scoped GUC option inside an active `NewGUCNestLevel()` scope.
///
/// # Safety
/// Must be called inside a live PostgreSQL backend with an active GUC nest level.
pub unsafe fn set_local_guc_saved(name: &core::ffi::CStr, value: &core::ffi::CStr) {
    unsafe {
        pg::set_config_option(
            name.as_ptr(),
            value.as_ptr(),
            pg::GucContext::PGC_USERSET,
            pg::GucSource::PGC_S_SESSION,
            pg::GucAction::GUC_ACTION_SAVE,
            true,
            0,
            false,
        );
    }
}

/// Restores plain index scans disabled by [`plain_index_scans_off`].
pub unsafe fn plain_index_scans_restore(rel: *mut pg::RelOptInfo, saved: u64) {
    #[cfg(feature = "pg19")]
    unsafe {
        (*rel).pgs_mask = saved;
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        let _ = rel;
        pg::AtEOXact_GUC(true, saved as core::ffi::c_int);
    }
}

/// Collects members of `ec` matching `relids` across PG 17 (`ec_members` scan) and PG 18+ (`EquivalenceMemberIterator`).
pub unsafe fn eclass_members_for(ec: *mut pg::EquivalenceClass, relids: pg::Relids) -> *mut pg::List {
    #[cfg(feature = "pg17")]
    unsafe {
        let mut out = null_mut();
        let list = (*ec).ec_members;
        if !list.is_null() {
            for i in 0..(*list).length {
                let em = (*(*list).elements.add(i as usize)).ptr_value.cast::<pg::EquivalenceMember>();
                if !(*em).em_is_child || pg::bms_overlap((*em).em_relids, relids) {
                    out = pg::lappend(out, em.cast());
                }
            }
        }
        out
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        let mut it = core::mem::MaybeUninit::<pg::EquivalenceMemberIterator>::uninit();
        pg::setup_eclass_member_iterator(it.as_mut_ptr(), ec, relids);
        let mut out = null_mut();
        loop {
            let em = pg::eclass_member_iterator_next(it.as_mut_ptr());
            if em.is_null() {
                break;
            }
            out = pg::lappend(out, em.cast());
        }
        out
    }
}

/// Returns `(tuple_xmin, snap_xmin)` when `attnum` of `rel` has a validated NOT NULL constraint.
pub unsafe fn att_notnull_xmin(rel: pg::Relation, snap: pg::Snapshot, attnum: pg::AttrNumber) -> Option<(u32, u32)> {
    unsafe {
        if !(*pg::TupleDescAttr((*rel).rd_att, (attnum - 1) as usize)).attnotnull {
            return None;
        }
        let hoid = (*(*rel).rd_rel).oid;
        #[cfg(not(feature = "pg17"))]
        {
            let tup = pg::findNotNullConstraintAttnum(hoid, attnum);
            if tup.is_null() {
                return None;
            }
            let con = &*pg::GETSTRUCT::<pg::FormData_pg_constraint>(tup);
            let out = con.convalidated.then(|| (pg::HeapTupleHeaderGetXmin((*tup).t_data), (*snap).xmin));
            pg::heap_freetuple(tup);
            out
        }
        #[cfg(feature = "pg17")]
        {
            let tup = pg::SearchSysCache2(
                pg::SysCacheIdentifier::ATTNUM,
                pg::ObjectIdGetDatum(hoid),
                pg::Int16GetDatum(attnum),
            );
            let out = Some((pg::HeapTupleHeaderGetXmin((*tup).t_data), (*snap).xmin));
            pg::ReleaseSysCache(tup);
            out
        }
    }
}
/// Begins a parallel table scan across PG 17/18 (2 args) and PG 19 (3 args with `SO_NONE = 0`).
pub unsafe fn begin_parallel_table_scan(rel: pg::Relation, pscan: pg::ParallelTableScanDesc) -> pg::TableScanDesc {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::table_beginscan_parallel(rel, pscan, 0)
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::table_beginscan_parallel(rel, pscan)
    }
}

/// Calls `vacuum_delay_point` across PG 17 (0 args) and PG 18/19 (`is_analyze = false`).
pub unsafe fn vacuum_delay_point() {
    #[cfg(feature = "pg17")]
    unsafe {
        pg::vacuum_delay_point();
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        pg::vacuum_delay_point(false);
    }
}
#[cfg(feature = "pg19")]
unsafe extern "C" {
    #[link_name = "LWLockNewTrancheId"]
    fn lwlock_new_tranche_id_pg19(name: *const core::ffi::c_char) -> c_int;
}
#[cfg(not(feature = "pg19"))]
unsafe extern "C" {
    fn LWLockNewTrancheId() -> c_int;
    fn LWLockRegisterTranche(tranche_id: c_int, tranche_name: *const core::ffi::c_char);
}
#[cfg(feature = "pg19")]
unsafe extern "C-unwind" {
    #[link_name = "DefineIndex"]
    fn define_index_pg19(
        pstate: *mut core::ffi::c_void,
        table_id: pg::Oid,
        stmt: *mut pg::IndexStmt,
        index_relation_id: pg::Oid,
        parent_index_id: pg::Oid,
        parent_constraint_id: pg::Oid,
        total_parts: c_int,
        is_alter_table: bool,
        check_rights: bool,
        check_not_in_use: bool,
        skip_build: bool,
        quiet: bool,
    ) -> pg::ObjectAddress;
}
#[cfg(not(feature = "pg19"))]
unsafe extern "C-unwind" {
    fn DefineIndex(
        table_id: pg::Oid,
        stmt: *mut pg::IndexStmt,
        index_relation_id: pg::Oid,
        parent_index_id: pg::Oid,
        parent_constraint_id: pg::Oid,
        total_parts: c_int,
        is_alter_table: bool,
        check_rights: bool,
        check_not_in_use: bool,
        skip_build: bool,
        quiet: bool,
    ) -> pg::ObjectAddress;
}
/// # Safety
/// Must be called from a PostgreSQL backend during a valid catalog write.
#[inline]
pub unsafe fn define_index(relid: pg::Oid, stmt: *mut pg::IndexStmt) -> pg::ObjectAddress {
    #[cfg(feature = "pg19")]
    return unsafe {
        define_index_pg19(
            pg::make_parsestate(null_mut()).cast(),
            relid,
            stmt,
            0,
            0,
            0,
            -1,
            false,
            true,
            false,
            false,
            true,
        )
    };
    #[cfg(not(feature = "pg19"))]
    unsafe {
        DefineIndex(relid, stmt, 0, 0, 0, -1, false, true, false, false, true)
    }
}
/// # Safety
/// Must be called from a PostgreSQL backend with a static NUL-terminated `name`.
#[inline]
pub unsafe fn tranche_new(name: *const core::ffi::c_char) -> c_int {
    #[cfg(feature = "pg19")]
    return unsafe { lwlock_new_tranche_id_pg19(name) };
    #[cfg(not(feature = "pg19"))]
    {
        let _ = name;
        unsafe { LWLockNewTrancheId() }
    }
}
/// # Safety
/// Must be called from a PostgreSQL backend with a static NUL-terminated `name`.
#[inline]
pub unsafe fn tranche_register(tranche: c_int, name: *const core::ffi::c_char) {
    #[cfg(feature = "pg19")]
    let _ = (tranche, name);
    #[cfg(not(feature = "pg19"))]
    unsafe {
        LWLockRegisterTranche(tranche, name);
    }
}

of_live! {
    append_has_part_prune(node: *const pg::Append) -> bool => {
        #[cfg(feature = "pg17")]
        { !(*node).part_prune_info.is_null() }
        #[cfg(not(feature = "pg17"))]
        { (*node).part_prune_index >= 0 }
    };
    merge_append_has_part_prune(node: *const pg::MergeAppend) -> bool => {
        #[cfg(feature = "pg17")]
        { !(*node).part_prune_info.is_null() }
        #[cfg(not(feature = "pg17"))]
        { (*node).part_prune_index >= 0 }
    };
    setop_col_idx(so: *const pg::SetOp) -> *mut pg::AttrNumber => {
        #[cfg(feature = "pg17")]
        { (*so).dupColIdx }
        #[cfg(not(feature = "pg17"))]
        { (*so).cmpColIdx }
    };
    setop_operators(so: *const pg::SetOp) -> *mut pg::Oid => {
        #[cfg(feature = "pg17")]
        { (*so).dupOperators }
        #[cfg(not(feature = "pg17"))]
        { (*so).cmpOperators }
    };
    constraint_enforced(con: *const pg::FormData_pg_constraint) -> bool => {
        #[cfg(feature = "pg17")]
        { let _ = con; true }
        #[cfg(not(feature = "pg17"))]
        { (*con).conenforced }
    };
}

/// True when compiled against PostgreSQL 19.
pub const IS_PG19: bool = cfg!(feature = "pg19");

/// Calls `standard_planner` across PG 17/18 (4 args) and PG 19 (5 args with `es = NULL`).
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner arguments.
pub unsafe fn standard_planner_call(
    parse: *mut pg::Query,
    query_string: *const core::ffi::c_char,
    cursor_options: c_int,
    bound_params: pg::ParamListInfo,
) -> *mut pg::PlannedStmt {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::standard_planner(parse, query_string, cursor_options, bound_params, null_mut())
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::standard_planner(parse, query_string, cursor_options, bound_params)
    }
}

/// Calls `sift_hybrid_plan_base` across PG 17/18 (4 args) and PG 19 (5 args).
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner arguments.
pub unsafe fn hybrid_plan_base_call(
    parse: *mut pg::Query,
    query_string: *const core::ffi::c_char,
    cursor_options: c_int,
    bound_params: pg::ParamListInfo,
    es: *mut core::ffi::c_void,
) -> *mut pg::PlannedStmt {
    #[cfg(feature = "pg19")]
    {
        unsafe extern "C-unwind" {
            fn sift_hybrid_plan_base(
                parse: *mut pg::Query,
                query_string: *const core::ffi::c_char,
                cursor_options: c_int,
                bound_params: pg::ParamListInfo,
                es: *mut core::ffi::c_void,
            ) -> *mut pg::PlannedStmt;
        }
        unsafe { sift_hybrid_plan_base(parse, query_string, cursor_options, bound_params, es) }
    }
    #[cfg(not(feature = "pg19"))]
    {
        let _ = es;
        unsafe extern "C-unwind" {
            fn sift_hybrid_plan_base(
                parse: *mut pg::Query,
                query_string: *const core::ffi::c_char,
                cursor_options: c_int,
                bound_params: pg::ParamListInfo,
            ) -> *mut pg::PlannedStmt;
        }
        unsafe { sift_hybrid_plan_base(parse, query_string, cursor_options, bound_params) }
    }
}

/// Calls `sift_agg_try_adaptive_key_plan` across PG 17/18 and PG 19.
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner arguments.
#[allow(clippy::too_many_arguments)]
pub unsafe fn adaptive_key_plan_call(
    parse: *mut pg::Query,
    query_string: *const core::ffi::c_char,
    cursor_options: c_int,
    bound_params: pg::ParamListInfo,
    alt: *const core::ffi::c_void,
    cx: *mut core::ffi::c_void,
    cal: *mut core::ffi::c_void,
    pl: *const core::ffi::c_void,
    rw: *const core::ffi::c_void,
    ra: *const core::ffi::c_void,
) -> *mut pg::PlannedStmt {
    #[cfg(feature = "pg19")]
    {
        unsafe extern "C-unwind" {
            fn sift_agg_try_adaptive_key_plan(
                parse: *mut pg::Query,
                query_string: *const core::ffi::c_char,
                cursor_options: c_int,
                bound_params: pg::ParamListInfo,
                es: *mut core::ffi::c_void,
                alt: *const core::ffi::c_void,
                cx: *mut core::ffi::c_void,
                cal: *mut core::ffi::c_void,
                pl: *const core::ffi::c_void,
                rw: *const core::ffi::c_void,
                ra: *const core::ffi::c_void,
            ) -> *mut pg::PlannedStmt;
        }
        unsafe {
            sift_agg_try_adaptive_key_plan(
                parse,
                query_string,
                cursor_options,
                bound_params,
                null_mut(),
                alt,
                cx,
                cal,
                pl,
                rw,
                ra,
            )
        }
    }
    #[cfg(not(feature = "pg19"))]
    {
        unsafe extern "C-unwind" {
            fn sift_agg_try_adaptive_key_plan(
                parse: *mut pg::Query,
                query_string: *const core::ffi::c_char,
                cursor_options: c_int,
                bound_params: pg::ParamListInfo,
                alt: *const core::ffi::c_void,
                cx: *mut core::ffi::c_void,
                cal: *mut core::ffi::c_void,
                pl: *const core::ffi::c_void,
                rw: *const core::ffi::c_void,
                ra: *const core::ffi::c_void,
            ) -> *mut pg::PlannedStmt;
        }
        unsafe {
            sift_agg_try_adaptive_key_plan(parse, query_string, cursor_options, bound_params, alt, cx, cal, pl, rw, ra)
        }
    }
}

/// Returns the `PartitionPruneInfo` node for an `Append` or `MergeAppend` plan across PG 17/18/19.
///
/// # Safety
/// `stmt` and `plan` must be null or point to live PostgreSQL nodes.
pub unsafe fn append_part_prune(stmt: *const pg::PlannedStmt, plan: *const pg::Plan) -> *mut pg::Node {
    if plan.is_null() {
        return null_mut();
    }
    // SAFETY: caller passes live PostgreSQL nodes.
    unsafe {
        let tag = (*plan).type_;
        #[cfg(feature = "pg17")]
        {
            let _ = stmt;
            match tag {
                pg::NodeTag::T_Append => (*plan.cast::<pg::Append>()).part_prune_info.cast(),
                pg::NodeTag::T_MergeAppend => (*plan.cast::<pg::MergeAppend>()).part_prune_info.cast(),
                _ => null_mut(),
            }
        }
        #[cfg(not(feature = "pg17"))]
        {
            if stmt.is_null() {
                return null_mut();
            }
            let idx = match tag {
                pg::NodeTag::T_Append => (*plan.cast::<pg::Append>()).part_prune_index,
                pg::NodeTag::T_MergeAppend => (*plan.cast::<pg::MergeAppend>()).part_prune_index,
                _ => return null_mut(),
            };
            let list = (*stmt).partPruneInfos;
            if idx < 0 || list.is_null() || idx >= (*list).length {
                return null_mut();
            }
            (*(*list).elements.add(idx as usize)).ptr_value.cast()
        }
    }
}

/// Whether `att` on `relid` has a validated NOT NULL constraint (`true` on PG 17).
pub unsafe fn att_notnull_validated(relid: pg::Oid, att: pg::AttrNumber) -> bool {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        let tup = pg::findNotNullConstraintAttnum(relid, att);
        if tup.is_null() {
            return false;
        }
        let valid = (*pg::GETSTRUCT::<pg::FormData_pg_constraint>(tup)).convalidated;
        pg::heap_freetuple(tup);
        valid
    }
    #[cfg(feature = "pg17")]
    {
        let _ = (relid, att);
        true
    }
}

/// Number of presorted outer keys on a `MergePath` (`0` on PG 17).
pub unsafe fn merge_outer_presorted(m: *const pg::MergePath) -> u64 {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*m).outer_presorted_keys as u64
    }
    #[cfg(feature = "pg17")]
    {
        let _ = m;
        0
    }
}

/// Size of the PostgreSQL `Jsonb` builder state (`JsonbInState` on PG 19, `JsonbParseState *` on PG 17/18).
pub const fn jsonb_build_size() -> usize {
    #[cfg(feature = "pg19")]
    {
        core::mem::size_of::<pg::JsonbInState>()
    }
    #[cfg(not(feature = "pg19"))]
    {
        core::mem::size_of::<*mut pg::JsonbParseState>()
    }
}

/// Pushes a token/value onto a `Jsonb` builder across PG 17/18 and PG 19.
pub unsafe fn jsonb_push(
    build: *mut core::ffi::c_void,
    token: pg::JsonbIteratorToken,
    value: *mut pg::JsonbValue,
) -> *mut pg::JsonbValue {
    #[cfg(feature = "pg19")]
    unsafe {
        let st = build.cast::<pg::JsonbInState>();
        pg::pushJsonbValue(st, token, value);
        (*st).result
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::pushJsonbValue(build.cast::<*mut pg::JsonbParseState>(), token, value)
    }
}

/// Calls `relation_has_unique_index_for` with empty restrict/expr lists across PG 17/18 and PG 19.
pub unsafe fn rel_unique_bound(root: *mut pg::PlannerInfo, rel: *mut pg::RelOptInfo) -> bool {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::relation_has_unique_index_for(root, rel, null_mut(), null_mut())
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::relation_has_unique_index_for(root, rel, null_mut(), null_mut(), null_mut())
    }
}

/// Attaches `PlanState` index instrumentation to `iscan` (PG 18/19; no-op on PG 17).
pub unsafe fn index_scan_set_instrument(iscan: pg::IndexScanDesc, ps: *mut pg::PlanState) {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        if ps.is_null() || (*ps).instrument.is_null() {
            return;
        }
        let tag = (*ps).type_;
        #[cfg(feature = "pg19")]
        if tag == pg::NodeTag::T_IndexScanState {
            (*iscan).instrument = (*ps.cast::<pg::IndexScanState>()).iss_Instrument;
        } else if tag == pg::NodeTag::T_IndexOnlyScanState {
            (*iscan).instrument = (*ps.cast::<pg::IndexOnlyScanState>()).ioss_Instrument;
        }
        #[cfg(not(feature = "pg19"))]
        if tag == pg::NodeTag::T_IndexScanState {
            (*iscan).instrument = &raw mut (*ps.cast::<pg::IndexScanState>()).iss_Instrument;
        } else if tag == pg::NodeTag::T_IndexOnlyScanState {
            (*iscan).instrument = &raw mut (*ps.cast::<pg::IndexOnlyScanState>()).ioss_Instrument;
        }
    }
    #[cfg(feature = "pg17")]
    {
        let _ = (iscan, ps);
    }
}

/// Increments `iscan->instrument->nsearches` when present (PG 18/19; no-op on PG 17).
pub unsafe fn index_scan_count_search(iscan: pg::IndexScanDesc) {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        if !iscan.is_null() && !(*iscan).instrument.is_null() {
            (*(*iscan).instrument).nsearches += 1;
        }
    }
    #[cfg(feature = "pg17")]
    {
        let _ = iscan;
    }
}

/// Converts a PostgreSQL `Numeric` to `i64` without throwing, returning `(value, failed)`.
pub unsafe fn numeric_int8(num: pg::Numeric) -> (i64, bool) {
    #[cfg(feature = "pg19")]
    unsafe {
        let mut esc = pg::ErrorSaveContext {
            type_: pg::NodeTag::T_ErrorSaveContext,
            error_occurred: false,
            details_wanted: false,
            error_data: null_mut(),
        };
        let v = pg::numeric_int8_safe(num, (&raw mut esc).cast());
        (v, esc.error_occurred)
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        let mut err = false;
        let v = pg::numeric_int8_opt_error(num, &raw mut err);
        (v, err)
    }
}

/// Returns a `List *` of btree strategy integers for `opno` across PG 17 and PG 18+.
pub unsafe fn op_strategies(opno: pg::Oid) -> *mut pg::List {
    unsafe {
        let mut res = null_mut();
        #[cfg(not(feature = "pg17"))]
        let list = pg::get_op_index_interpretation(opno);
        #[cfg(feature = "pg17")]
        let list = pg::get_op_btree_interpretation(opno);
        if !list.is_null() {
            for i in 0..(*list).length {
                let p = (*(*list).elements.add(i as usize)).ptr_value;
                #[cfg(not(feature = "pg17"))]
                let strat = (*p.cast::<pg::OpIndexInterpretation>()).cmptype.0 as c_int;
                #[cfg(feature = "pg17")]
                let strat = (*p.cast::<pg::OpBtreeInterpretation>()).strategy as c_int;
                res = pg::lappend_int(res, strat);
            }
        }
        res
    }
}

/// Whether `collid` has C collation order across PG 17 and PG 18+.
pub unsafe fn collate_is_c(collid: pg::Oid) -> bool {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*pg::pg_newlocale_from_collation(collid)).collate_is_c
    }
    #[cfg(feature = "pg17")]
    unsafe {
        pg::lc_collate_is_c(collid)
    }
}

/// Whether `collid` has C ctype across PG 17 and PG 18+.
pub unsafe fn ctype_is_c(collid: pg::Oid) -> bool {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*pg::pg_newlocale_from_collation(collid)).ctype_is_c
    }
    #[cfg(feature = "pg17")]
    unsafe {
        pg::lc_ctype_is_c(collid)
    }
}

/// Opens and pins `rel->rd_smgr` on demand, matching PostgreSQL's `RelationGetSmgr`.
pub unsafe fn relation_get_smgr(rel: pg::Relation) -> pg::SMgrRelation {
    unsafe {
        if (*rel).rd_smgr.is_null() {
            let smgr = pg::smgropen((*rel).rd_locator, (*rel).rd_backend);
            pg::smgrpin(smgr);
            (*rel).rd_smgr = smgr;
        }
        (*rel).rd_smgr
    }
}

/// Counts the result relations on a `PlannedStmt` across PG 17/18 (`List`) and PG 19 (`Bitmapset`).
pub unsafe fn planned_stmt_result_rel_count(ps: *const pg::PlannedStmt) -> usize {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::bms_num_members((*ps).resultRelationRelids).max(0) as usize
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::list_length((*ps).resultRelations).max(0) as usize
    }
}

/// Options parameter type for `TableAmRoutine` insert callbacks (`u32` on PG 19+, `c_int` on PG 17/18).
#[cfg(feature = "pg19")]
pub type TamOptions = u32;
/// Options parameter type for `TableAmRoutine` insert callbacks (`u32` on PG 19+, `c_int` on PG 17/18).
#[cfg(not(feature = "pg19"))]
pub type TamOptions = c_int;

/// Collects the result-relation OIDs of a `PlannedStmt` into `out` and returns the count written.
pub unsafe fn planned_stmt_result_rel_collect(ps: *const pg::PlannedStmt, out: &mut [pg::Oid]) -> usize {
    let mut n = 0usize;
    #[cfg(feature = "pg19")]
    unsafe {
        let mut rti = -1i32;
        loop {
            rti = pg::bms_next_member((*ps).resultRelationRelids, rti);
            if rti < 0 || n >= out.len() {
                break;
            }
            let rte = (*(*(*ps).rtable).elements.add((rti - 1) as usize)).ptr_value.cast::<pg::RangeTblEntry>();
            out[n] = (*rte).relid;
            n += 1;
        }
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        let list = (*ps).resultRelations;
        let len = pg::list_length(list).max(0) as usize;
        for i in 0..len.min(out.len()) {
            let rti = (*(*list).elements.add(i)).int_value;
            let rte = (*(*(*ps).rtable).elements.add((rti - 1) as usize)).ptr_value.cast::<pg::RangeTblEntry>();
            out[n] = (*rte).relid;
            n += 1;
        }
    }
    n
}

/// Constructs a `relopt_parse_elt` across PG 17/19 (no `isset_offset`) and PG 18 (`isset_offset`).
pub const fn relopt_parse_elt(
    optname: *const core::ffi::c_char,
    opttype: pg::relopt_type,
    offset: c_int,
) -> pg::relopt_parse_elt {
    pg::relopt_parse_elt {
        optname,
        opttype,
        offset,
        #[cfg(not(any(feature = "pg17", feature = "pg19")))]
        isset_offset: 0,
    }
}

/// Sets `amcanorder` and (on PG 18+) `amconsistentordering` / strategy translation callbacks.
pub unsafe fn set_am_ordering(
    am: *mut pg::IndexAmRoutine,
    offers: bool,
    translate_strategy: Option<unsafe extern "C-unwind" fn(pg::StrategyNumber, pg::Oid) -> c_int>,
    translate_cmptype: Option<unsafe extern "C-unwind" fn(c_int, pg::Oid) -> pg::StrategyNumber>,
) {
    unsafe {
        (*am).amcanorder = offers;
        #[cfg(not(feature = "pg17"))]
        {
            (*am).amconsistentordering = offers;
            (*am).amtranslatestrategy = *(&raw const translate_strategy).cast();
            (*am).amtranslatecmptype = *(&raw const translate_cmptype).cast();
        }
        #[cfg(feature = "pg17")]
        let _ = (translate_strategy, translate_cmptype);
    }
}

/// Calls `cost_sort` (internal sort) across PG 17 (9 args) and PG 18/19 (10 args).
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner arguments.
#[allow(clippy::too_many_arguments)]
pub unsafe fn cost_internal_sort_call(
    path: *mut pg::Path,
    root: *mut pg::PlannerInfo,
    input_cost: f64,
    tuples: f64,
    width: c_int,
    comparison_cost: f64,
    sort_mem: c_int,
    limit_tuples: f64,
) {
    #[cfg(feature = "pg17")]
    {
        unsafe extern "C-unwind" {
            fn cost_sort(
                path: *mut pg::Path,
                root: *mut pg::PlannerInfo,
                pathkeys: *mut pg::List,
                input_cost: f64,
                tuples: f64,
                width: c_int,
                comparison_cost: f64,
                sort_mem: c_int,
                limit_tuples: f64,
            );
        }
        unsafe {
            cost_sort(path, root, null_mut(), input_cost, tuples, width, comparison_cost, sort_mem, limit_tuples);
            let dis = sort_disabled_cost();
            (*path).startup_cost -= dis;
            (*path).total_cost -= dis;
        }
    }
    #[cfg(not(feature = "pg17"))]
    {
        unsafe extern "C-unwind" {
            fn cost_sort(
                path: *mut pg::Path,
                root: *mut pg::PlannerInfo,
                pathkeys: *mut pg::List,
                disabled_nodes: c_int,
                input_cost: f64,
                tuples: f64,
                width: c_int,
                comparison_cost: f64,
                sort_mem: c_int,
                limit_tuples: f64,
            );
        }
        unsafe {
            cost_sort(path, root, null_mut(), 0, input_cost, tuples, width, comparison_cost, sort_mem, limit_tuples);
        }
    }
}

/// Returns `sift_sort_disabled_cost()` (0.0 on PG 18+, `enable_sort ? 0.0 : disable_cost` on PG 17).
///
/// # Safety
/// Must be called from a PostgreSQL backend.
#[inline]
pub unsafe fn sort_disabled_cost() -> f64 {
    #[cfg(feature = "pg17")]
    {
        unsafe { if pg::enable_sort { 0.0 } else { pg::disable_cost } }
    }
    #[cfg(not(feature = "pg17"))]
    {
        0.0
    }
}

/// Calls `create_unique_path` on PG 17/18, returns `path` unchanged on PG 19.
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner pointers.
pub unsafe fn create_unique_path_call(
    root: *mut pg::PlannerInfo,
    rel: *mut pg::RelOptInfo,
    path: *mut pg::Path,
    sjinfo: *mut pg::SpecialJoinInfo,
) -> *mut pg::Path {
    #[cfg(feature = "pg19")]
    {
        let _ = (root, rel, sjinfo);
        path
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::create_unique_path(root, rel, path, sjinfo).cast()
    }
}

/// Calls `create_material_path` across PG 17/18 (2 args) and PG 19 (3 args).
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner pointers.
pub unsafe fn create_material_path_call(rel: *mut pg::RelOptInfo, subpath: *mut pg::Path) -> *mut pg::MaterialPath {
    #[cfg(feature = "pg19")]
    {
        unsafe extern "C-unwind" {
            fn create_material_path(
                rel: *mut pg::RelOptInfo,
                subpath: *mut pg::Path,
                materialize_all: bool,
            ) -> *mut pg::MaterialPath;
        }
        unsafe { create_material_path(rel, subpath, true) }
    }
    #[cfg(not(feature = "pg19"))]
    {
        unsafe extern "C-unwind" {
            fn create_material_path(rel: *mut pg::RelOptInfo, subpath: *mut pg::Path) -> *mut pg::MaterialPath;
        }
        unsafe { create_material_path(rel, subpath) }
    }
}

/// Calls `initial_cost_nestloop` for a materialized inner path across PG 17/18/19.
///
/// # Safety
/// Must be called from a PostgreSQL backend with valid planner pointers.
pub unsafe fn initial_cost_materialized_nestloop_call(
    root: *mut pg::PlannerInfo,
    ws: *mut pg::JoinCostWorkspace,
    jointype: pg::JoinType,
    outer: *mut pg::Path,
    inner: *mut pg::Path,
    extra: *mut pg::JoinPathExtraData,
) {
    unsafe extern "C-unwind" {
        fn initial_cost_nestloop(
            root: *mut pg::PlannerInfo,
            workspace: *mut pg::JoinCostWorkspace,
            jointype: pg::JoinType,
            outer_path: *mut pg::Path,
            inner_path: *mut pg::Path,
            extra: *mut pg::JoinPathExtraData,
        );
    }
    unsafe { initial_cost_nestloop(root, ws, jointype, outer, inner, extra) }
}

/// Returns whether materialized nestloop is allowed across PG 17/18/19.
///
/// # Safety
/// `extra` must be a valid `JoinPathExtraData` pointer.
#[inline]
pub unsafe fn nestloop_materialize_allowed(extra: *const pg::JoinPathExtraData) -> bool {
    #[cfg(feature = "pg19")]
    {
        const MASK: u32 = (1 << 5) | (1 << 6);
        unsafe { ((*extra).pgs_mask & MASK) == MASK }
    }
    #[cfg(not(feature = "pg19"))]
    {
        let _ = extra;
        unsafe { pg::enable_material }
    }
}

/// Returns the sort operator OID for `pk` and `ty` across PG 17/18 (`pk_strategy`) and PG 19 (`pk_cmptype`).
///
/// # Safety
/// `pk` must be a valid `PathKey` pointer.
pub unsafe fn pathkey_sortop_call(pk: *const pg::PathKey, typ: pg::Oid) -> pg::Oid {
    #[cfg(not(feature = "pg17"))]
    {
        unsafe extern "C-unwind" {
            fn get_opfamily_member_for_cmptype(
                opfamily: pg::Oid,
                lefttype: pg::Oid,
                righttype: pg::Oid,
                cmptype: pg::CompareType,
            ) -> pg::Oid;
        }
        unsafe { get_opfamily_member_for_cmptype((*pk).pk_opfamily, typ, typ, (*pk).pk_cmptype) }
    }
    #[cfg(feature = "pg17")]
    {
        unsafe extern "C-unwind" {
            fn get_opfamily_member(opfamily: pg::Oid, lefttype: pg::Oid, righttype: pg::Oid, strategy: i16) -> pg::Oid;
        }
        unsafe { get_opfamily_member((*pk).pk_opfamily, typ, typ, (*pk).pk_strategy as i16) }
    }
}

/// Adjusts `disabled_nodes` on `dst` by `add - sub` (PG 18+, no-op on PG 17).
///
/// # Safety
/// Pointers must be valid `Path` pointers.
#[inline]
pub unsafe fn path_adjust_disabled(dst: *mut pg::Path, add: *const pg::Path, sub: *const pg::Path) {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*dst).disabled_nodes += (*add).disabled_nodes - (*sub).disabled_nodes;
    }
    #[cfg(feature = "pg17")]
    let _ = (dst, add, sub);
}

/// Returns `phv->phnullingrels` with `root->group_rtindex` removed on PG 18+ (or unchanged on PG 17).
///
/// # Safety
/// `root` and `phv` must be valid pointers.
#[inline]
pub unsafe fn phv_outer_nulling(root: *mut pg::PlannerInfo, phv: *const pg::PlaceHolderVar) -> *mut pg::Bitmapset {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        pg::bms_del_member(pg::bms_copy((*phv).phnullingrels), (*root).group_rtindex as c_int)
    }
    #[cfg(feature = "pg17")]
    {
        let _ = root;
        unsafe { (*phv).phnullingrels }
    }
}

/// Returns `disabled_nodes` count on PG 18+ (or disable_cost count on PG 17).
///
/// # Safety
/// `p` must be null or a valid `Path` pointer.
#[inline]
pub unsafe fn path_disabled_nodes(p: *const pg::Path) -> i32 {
    if p.is_null() {
        return 0;
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*p).disabled_nodes
    }
    #[cfg(feature = "pg17")]
    {
        unsafe {
            if (*p).total_cost >= pg::disable_cost { ((*p).total_cost / pg::disable_cost).floor() as i32 } else { 0 }
        }
    }
}

/// Sets `disabled_nodes` on PG 18+ (no-op on PG 17).
///
/// # Safety
/// `p` must be null or a valid `Path` pointer.
#[inline]
pub unsafe fn path_set_disabled_nodes(p: *mut pg::Path, n: i32) {
    if p.is_null() {
        return;
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*p).disabled_nodes = n;
    }
    #[cfg(feature = "pg17")]
    let _ = n;
}

/// Returns the inner subpath if `path` is a sorted unique path (`UniquePath` on PG 17/18, `UpperUniquePath` on PG 19).
///
/// # Safety
/// `path` must be null or a valid `Path` pointer.
#[inline]
pub unsafe fn unique_subpath(path: *const pg::Path) -> *mut pg::Path {
    if path.is_null() {
        return null_mut();
    }
    #[cfg(feature = "pg19")]
    unsafe {
        if (*path).type_ == pg::NodeTag::T_UpperUniquePath {
            (*path.cast::<pg::UpperUniquePath>()).subpath
        } else {
            null_mut()
        }
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        if (*path).type_ == pg::NodeTag::T_UniquePath { (*path.cast::<pg::UniquePath>()).subpath } else { null_mut() }
    }
}
