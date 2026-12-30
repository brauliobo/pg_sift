use core::ffi::c_char;
use sift_scope_plan::{marker_join_reason, scope_shape_reason};
pub fn sift_rs_f6_marker_join_reason(scope_enabled: bool, is_pushed_down: bool) -> *const c_char {
    match marker_join_reason(scope_enabled, is_pushed_down) {
        "disabled" => c"disabled".as_ptr(),
        "scope qual under an outer join that can null it" => {
            c"scope qual under an outer join that can null it".as_ptr()
        }
        _ => c"scope qual in the ON clause of a join that keeps the scanned rows".as_ptr(),
    }
}
pub fn sift_rs_f6_scope_shape_reason(code: u8) -> *const c_char {
    let _ = scope_shape_reason(code);
    match code {
        0 => c"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units".as_ptr(),
        1 => c"the table of keys is a sub-select, a function or a CTE".as_ptr(),
        2 => c"the table of keys is a materialized view or a foreign table".as_ptr(),
        3 => c"the table of keys is sampled, or an inheritance parent whose rows depend on its children".as_ptr(),
        4 => c"the table of keys is read through a view".as_ptr(),
        5 => c"a condition of the table of keys is volatile, reads a sub-select or an executor parameter, or may raise an error".as_ptr(),
        6 => c"the table of keys is joined to another table".as_ptr(),
        7 => c"the scope relation is a table inside a join in the sub-select of a semi join: only a semi join to the scope relation itself is read from the units".as_ptr(),
        8 => c"a scan reads one scope relation: another join to a scope relation stays a join".as_ptr(),
        _ => c"the table of keys may hold a key more than once, and the join counts a row for each of them".as_ptr(),
    }
}
