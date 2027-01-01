use core::ffi::CStr;
use sift_scope_plan::marker_join_reason;
pub fn sift_rs_f6_marker_join_reason(scope_enabled: bool, is_pushed_down: bool) -> &'static CStr {
    match marker_join_reason(scope_enabled, is_pushed_down) {
        "disabled" => c"disabled",
        "scope qual under an outer join that can null it" => c"scope qual under an outer join that can null it",
        _ => c"scope qual in the ON clause of a join that keeps the scanned rows",
    }
}
pub fn sift_rs_f6_scope_shape_reason(code: u8) -> &'static CStr {
    match code {
        0 => c"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units",
        1 => c"the table of keys is a sub-select, a function or a CTE",
        2 => c"the table of keys is a materialized view or a foreign table",
        3 => c"the table of keys is sampled, or an inheritance parent whose rows depend on its children",
        4 => c"the table of keys is read through a view",
        5 => c"a condition of the table of keys is volatile, reads a sub-select or an executor parameter, or may raise an error",
        6 => c"the table of keys is joined to another table",
        7 => c"the scope relation is a table inside a join in the sub-select of a semi join: only a semi join to the scope relation itself is read from the units",
        8 => c"a scan reads one scope relation: another join to a scope relation stays a join",
        _ => c"the table of keys may hold a key more than once, and the join counts a row for each of them",
    }
}
