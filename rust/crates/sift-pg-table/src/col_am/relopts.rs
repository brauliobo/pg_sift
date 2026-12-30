use core::ffi::CStr;
use core::ptr;

pub use sift_col_am::relopts::{COL_RELOPTS, ReloptSpec};
pub use sift_pg_col::host::types::CReloptDesc;

pub fn relopt_to_c(spec: ReloptSpec) -> CReloptDesc {
    CReloptDesc {
        kind: spec.kind,
        name: spec.name.as_ptr(),
        desc: spec.desc.as_ptr(),
        default_int: spec.default_int,
        min_int: spec.min_int,
        max_int: spec.max_int,
        default_real: spec.default_real,
        min_real: spec.min_real,
        max_real: spec.max_real,
        default_bool: spec.default_bool,
        default_str: spec.default_str.map_or(ptr::null(), CStr::as_ptr),
        validator_id: spec.validator_id,
        lockmode: spec.lockmode,
    }
}
