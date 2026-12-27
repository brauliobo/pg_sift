use crate::two::plan_exports::opt_slice;
use sift_agg_exec::unnest::dead::{
    compute_recfn_layout, numeric_f8_needs_tiebreak, numeric_f8_tiebreak,
    test_dim_direct_key_status, test_dim_outer_header_ok, test_dim_outer_key_ok,
};
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_un_recfn_layout(
    fn_kind: u32,
    ncols: i32,
    ord_slot: i32,
    col_types: *const u32,
    col_kinds: *const bool,
    kind_slot_out: &mut i32,
    desc_natts_out: &mut i32,
    has_late_out: &mut bool,
) {
    unsafe {
        let lay = compute_recfn_layout(
            fn_kind,
            ncols,
            ord_slot,
            opt_slice(col_types, ncols),
            opt_slice(col_kinds, ncols),
        );
        *kind_slot_out = lay.kind_slot;
        *desc_natts_out = lay.desc_natts;
        *has_late_out = lay.has_late;
    }
}
pub fn sift_rs_un_numeric_f8_needs_tiebreak(fv: f64) -> bool {
    numeric_f8_needs_tiebreak(fv)
}
pub fn sift_rs_un_numeric_f8_tiebreak(fv: f64, cmp: i32) -> f64 {
    numeric_f8_tiebreak(fv, cmp)
}
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_un_test_dim_outer_hdr_ok(
    md: i32,
    nmain: i32,
    dim_rels_len: i32,
    mode: u32,
    first_row: bool,
    probed: bool,
    has_on: bool,
    nkeys: i32,
) -> bool {
    test_dim_outer_header_ok(
        md,
        nmain,
        dim_rels_len,
        mode,
        first_row,
        probed,
        has_on,
        nkeys,
    )
}
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_un_test_dim_outer_key_ok(
    kx: i32,
    kres: i32,
    fsrc: u32,
    fatt: i32,
    fatt_is_json: bool,
    ftype: u32,
    has_relid: bool,
    kvarno: u32,
    kvarno_in_drel: bool,
) -> bool {
    test_dim_outer_key_ok(
        kx,
        kres,
        fsrc,
        fatt,
        fatt_is_json,
        ftype,
        has_relid,
        kvarno,
        kvarno_in_drel,
    )
}
pub fn sift_rs_un_test_dim_direct_key_status(
    fsrc: u32,
    fatt: i32,
    fatt_is_json: bool,
    ftype: u32,
    fdim: i32,
    td_dim: i32,
    cur_dim: i32,
) -> u8 {
    test_dim_direct_key_status(fsrc, fatt, fatt_is_json, ftype, fdim, td_dim, cur_dim)
}
