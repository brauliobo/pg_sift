//! Calls of the server that take other arguments in another PostgreSQL major.

use crate::pg::{
    self, Cardinality, IndexScanDesc, JoinCostWorkspace, JoinPathExtraData, JoinType, NestPath, Path, PlannerInfo,
    Query, RelOptInfo, Relation, Snapshot,
};
use core::ffi::{CStr, c_int};
use core::ptr::null_mut;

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

/// Whether `attnum` of `rel` has a validated NOT NULL constraint visible to `snap`.
pub unsafe fn att_notnull_visible(rel: pg::Relation, snap: pg::Snapshot, attnum: pg::AttrNumber) -> bool {
    let precedes = |a: u32, b: u32| if a < 3 || b < 3 { a < b } else { (a.wrapping_sub(b) as i32) < 0 };
    unsafe {
        if !(*pg::TupleDescAttr((*rel).rd_att, (attnum - 1) as usize)).attnotnull {
            return false;
        }
        let hoid = (*(*rel).rd_rel).oid;
        #[cfg(not(feature = "pg17"))]
        {
            let tup = pg::findNotNullConstraintAttnum(hoid, attnum);
            if tup.is_null() {
                return false;
            }
            let con = &*pg::GETSTRUCT::<pg::FormData_pg_constraint>(tup);
            let ok = con.convalidated && precedes(pg::HeapTupleHeaderGetXmin((*tup).t_data), (*snap).xmin);
            pg::heap_freetuple(tup);
            ok
        }
        #[cfg(feature = "pg17")]
        {
            let tup = pg::SearchSysCache2(
                pg::SysCacheIdentifier::ATTNUM,
                pg::ObjectIdGetDatum(hoid),
                pg::Int16GetDatum(attnum),
            );
            let ok = precedes(pg::HeapTupleHeaderGetXmin((*tup).t_data), (*snap).xmin);
            pg::ReleaseSysCache(tup);
            ok
        }
    }
}
