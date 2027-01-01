//! Calls of the server that take other arguments in another PostgreSQL major.

use crate::pg::{
    self, Cardinality, IndexScanDesc, JoinCostWorkspace, JoinPathExtraData, JoinType, NestPath, Path, PlannerInfo,
    Query, RelOptInfo, Relation, Snapshot,
};
use core::ffi::{CStr, c_int};
use core::ptr::null_mut;

#[cfg(feature = "pg19")]
pub use pg::TupleDescFinalize as finalize_tuple_desc;
#[cfg(not(feature = "pg19"))]
pub fn finalize_tuple_desc(_: pg::TupleDesc) {}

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
}

#[cfg(feature = "pg17")]
pub unsafe fn group_expressions(_: *const pg::RangeTblEntry) -> *mut pg::List {
    null_mut()
}

#[cfg(feature = "pg17")]
pub unsafe fn has_group_rte(_: *const Query) -> bool {
    false
}
