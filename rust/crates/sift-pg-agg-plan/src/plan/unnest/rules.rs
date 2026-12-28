use core::ffi::c_int;
use sift_abi::pg::{
    DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
pub fn sift_agg_table_elem_type(typid: u32) -> bool {
    matches!(typid, TEXTOID | INT2OID | INT4OID | INT8OID | FLOAT8OID)
}
pub unsafe fn sift_rs_two_i64_exact_f64(val: i64, out: *mut f64) -> bool {
    let v = val as f64;
    if v >= 9_223_372_036_854_775_808.0 || (v as i64) != val {
        return false;
    }
    unsafe { *out = v };
    true
}
#[derive(Debug)]
pub struct SiftRsCellsMonthKeyOkArgs {
    pub derive: c_int,
    pub src: u32,
    pub attno: c_int,
    pub scale: c_int,
    pub jleaf: c_int,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jmember: bool,
    pub jint: bool,
    pub typid: u32,
    pub has_bin: bool,
    pub bin_status_ok: bool,
    pub bin_origin: i64,
    pub stride_ok: bool,
}
pub fn sift_rs_cells_month_key_ok(
    SiftRsCellsMonthKeyOkArgs {
        derive,
        src,
        attno,
        scale,
        jleaf,
        jtype,
        jsonb_cast,
        jmember,
        jint,
        typid,
        has_bin,
        bin_status_ok,
        bin_origin,
        stride_ok,
    }: SiftRsCellsMonthKeyOkArgs,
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
pub fn sift_rs_table_elems_seed_kind(fn_kind: u32, has_key: bool, is_jsonb_var: bool) -> c_int {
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
