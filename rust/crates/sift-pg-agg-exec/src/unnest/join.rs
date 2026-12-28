use crate::two::plan_exports::opt_slice;
use sift_agg_exec::unnest::dead::{
    TestDimOuterHeaderOkArgs, TestDimOuterKeyOkArgs, compute_recfn_layout,
    numeric_f8_needs_tiebreak, numeric_f8_tiebreak, test_dim_direct_key_status,
    test_dim_outer_header_ok, test_dim_outer_key_ok,
};
#[derive(Debug)]
pub struct SiftRsUnRecfnLayoutArgs<'a0, 'a1, 'a2> {
    pub fn_kind: u32,
    pub ncols: i32,
    pub ord_slot: i32,
    pub col_types: *const u32,
    pub col_kinds: *const bool,
    pub kind_slot_out: &'a0 mut i32,
    pub desc_natts_out: &'a1 mut i32,
    pub has_late_out: &'a2 mut bool,
}
pub unsafe fn sift_rs_un_recfn_layout(
    SiftRsUnRecfnLayoutArgs {
        fn_kind,
        ncols,
        ord_slot,
        col_types,
        col_kinds,
        kind_slot_out,
        desc_natts_out,
        has_late_out,
    }: SiftRsUnRecfnLayoutArgs<'_, '_, '_>,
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
#[derive(Debug)]
pub struct SiftRsUnTestDimOuterHdrOkArgs {
    pub md: i32,
    pub nmain: i32,
    pub dim_rels_len: i32,
    pub mode: u32,
    pub first_row: bool,
    pub probed: bool,
    pub has_on: bool,
    pub nkeys: i32,
}
pub fn sift_rs_un_test_dim_outer_hdr_ok(
    SiftRsUnTestDimOuterHdrOkArgs {
        md,
        nmain,
        dim_rels_len,
        mode,
        first_row,
        probed,
        has_on,
        nkeys,
    }: SiftRsUnTestDimOuterHdrOkArgs,
) -> bool {
    test_dim_outer_header_ok(TestDimOuterHeaderOkArgs {
        md,
        nmain,
        dim_rels_len,
        mode,
        first_row,
        probed,
        has_on,
        nkeys,
    })
}
#[derive(Debug)]
pub struct SiftRsUnTestDimOuterKeyOkArgs {
    pub kx: i32,
    pub kres: i32,
    pub fsrc: u32,
    pub fatt: i32,
    pub fatt_is_json: bool,
    pub ftype: u32,
    pub has_relid: bool,
    pub kvarno: u32,
    pub kvarno_in_drel: bool,
}
pub fn sift_rs_un_test_dim_outer_key_ok(
    SiftRsUnTestDimOuterKeyOkArgs {
        kx,
        kres,
        fsrc,
        fatt,
        fatt_is_json,
        ftype,
        has_relid,
        kvarno,
        kvarno_in_drel,
    }: SiftRsUnTestDimOuterKeyOkArgs,
) -> bool {
    test_dim_outer_key_ok(TestDimOuterKeyOkArgs {
        kx,
        kres,
        fsrc,
        fatt,
        fatt_is_json,
        ftype,
        has_relid,
        kvarno,
        kvarno_in_drel,
    })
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
