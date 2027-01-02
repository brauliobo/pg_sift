use super::{Oid, PlannerInfo};
use core::ffi::c_int;

unsafe extern "C-unwind" {
    pub fn expand_planner_arrays(root: *mut PlannerInfo, add_size: c_int);
    pub fn get_sort_group_operators(
        argtype: Oid,
        needlt: bool,
        needeq: bool,
        needgt: bool,
        lt_op: *mut Oid,
        eq_op: *mut Oid,
        gt_op: *mut Oid,
        ishashable: *mut bool,
    );
}
