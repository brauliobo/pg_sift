use core::ffi::{c_char, c_int};

use super::{AttrMap, AttrNumber, Cost, List, Node, Oid, Path, PlannerInfo, RangeTblEntry, VariableStatData};

#[repr(C)]
pub struct AttrMapRaw {
    pub attnums: *mut AttrNumber,
    pub maplen: c_int,
}

unsafe extern "C-unwind" {
    pub fn make_attrmap(maplen: c_int) -> *mut AttrMap;
    pub fn map_variable_attnos(
        node: *mut Node,
        target_varno: c_int,
        sublevels_up: c_int,
        attno_map: *const AttrMap,
        to_rowtype: Oid,
        found_whole_row: *mut bool,
    ) -> *mut Node;
    pub fn get_rte_attribute_name(rte: *mut RangeTblEntry, attnum: AttrNumber) -> *mut c_char;

    #[cfg(feature = "pg17")]
    pub fn cost_sort(
        path: *mut Path,
        root: *mut PlannerInfo,
        pathkeys: *mut List,
        input_cost: Cost,
        tuples: f64,
        width: c_int,
        comparison_cost: Cost,
        sort_mem: c_int,
        limit_tuples: f64,
    );
    #[cfg(not(feature = "pg17"))]
    pub fn cost_sort(
        path: *mut Path,
        root: *mut PlannerInfo,
        pathkeys: *mut List,
        input_disabled_nodes: c_int,
        input_cost: Cost,
        tuples: f64,
        width: c_int,
        comparison_cost: Cost,
        sort_mem: c_int,
        limit_tuples: f64,
    );
}

/// Cross-version `cost_sort` wrapper matching `sift_cost_internal_sort`.
///
/// # Safety
/// `path` and `root` must be valid PostgreSQL planner pointers.
#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn cost_sort_compat(
    path: *mut Path,
    root: *mut PlannerInfo,
    cost: Cost,
    rows: f64,
    width: c_int,
    cmp: Cost,
    mem: c_int,
    limit: f64,
) {
    #[cfg(feature = "pg17")]
    // SAFETY: caller guarantees `path` and `root` are valid.
    unsafe {
        cost_sort(path, root, core::ptr::null_mut(), cost, rows, width, cmp, mem, limit);
    }
    #[cfg(not(feature = "pg17"))]
    // SAFETY: caller guarantees `path` and `root` are valid.
    unsafe {
        cost_sort(path, root, core::ptr::null_mut(), 0, cost, rows, width, cmp, mem, limit);
    }
}

/// Releases a `VariableStatData` (`ReleaseVariableStats`).
///
/// # Safety
/// `vd` must have been populated by `examine_variable`.
#[inline]
pub unsafe fn release_variable_stats(vd: &VariableStatData) {
    if !vd.statsTuple.is_null() {
        if let Some(free) = vd.freefunc {
            // SAFETY: PostgreSQL populated `freefunc` for this `statsTuple`.
            unsafe { free(vd.statsTuple) };
        }
    }
}
