//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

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
