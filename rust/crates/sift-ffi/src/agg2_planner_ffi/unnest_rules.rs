//! Live C-ABI exports for unnest planner rules, replacing `src/agg/unnest/table_elems.c` (79 LOC),
//! `src/agg/unnest/cells_two_num.c` (45 LOC), and `src/agg/unnest/cells_vqual.c` (68 LOC).

use core::ffi::c_int;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

/// True for element types supported by table-unnest vectors (`sift_agg_table_elem_type`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_table_elem_type(typid: u32) -> bool {
    matches!(typid, TEXTOID | INT2OID | INT4OID | INT8OID | FLOAT8OID)
}

/// Checks whether `i64` converts losslessly to `f64` for two-level re-aggregation constants.
///
/// # Safety
/// `out` must be writable when returning true.
pub unsafe fn sift_rs_two_i64_exact_f64(val: i64, out: *mut f64) -> bool {
    let v = val as f64;
    if v >= 9_223_372_036_854_775_808.0 || (v as i64) != val {
        return false;
    }
    // SAFETY: `out` is writable.
    unsafe {
        *out = v;
    }
    true
}

/// Checks whether an unnest cell group key satisfies the calendar-month key shape predicate.
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_cells_month_key_ok(
    derive: c_int,
    src: u32,
    attno: c_int,
    scale: c_int,
    jleaf: c_int,
    jtype: bool,
    jsonb_cast: bool,
    jmember: bool,
    jint: bool,
    typid: u32,
    has_bin: bool,
    bin_status_ok: bool,
    bin_origin: i64,
    stride_ok: bool,
) -> bool {
    derive == 0
        && src == 0
        && attno > 0
        && scale == 0
        && jleaf == 0
        && !jtype
        && !jsonb_cast
        && !jmember
        && !jint
        && matches!(typid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
        && has_bin
        && bin_status_ok
        && bin_origin == 0
        && stride_ok
}

/// Classifies `SiftAggElemFn` seeding strategy for `sift_agg_table_elems_seed`:
/// 0 = invalid, 1 = unnest, 2 = declared recordset, 3 = text value/object_keys,
/// 4 = members/path/elems_int, 5 = each/each_text.
pub fn sift_rs_table_elems_seed_kind(fn_kind: u32, has_key: bool, is_jsonb_var: bool) -> c_int {
    // SAGG_E_UNNEST=0, RECORDSET=1, PATH=2, ELEMS_TEXT=3, OBJECT_KEYS=4, ELEMS_INT=5, MEMBERS=6, EACH=7, EACH_TEXT=8
    if fn_kind != 0 && !is_jsonb_var {
        return 0;
    }
    match fn_kind {
        0 => i32::from(!has_key),
        1 => 2,
        3 | 4 => 3,
        2 | 5 | 6 => 4,
        7 | 8 => 5,
        _ => 0,
    }
}
