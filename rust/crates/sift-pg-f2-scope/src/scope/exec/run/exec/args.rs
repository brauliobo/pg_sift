use super::*;

pub(super) struct EmitDimBucketRowArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(super) st_ptr: *mut sift_abi::PgCustomScanState,
    pub(super) sp: &'a0 CScopeSpec,
    pub(super) sc: *const sift_abi::HostScope,
    pub(super) ext: Option<&'a1 CSiftScopeDimExt>,
    pub(super) shape: SiftScopeShapeC,
    pub(super) key: Datum,
    pub(super) bucket: i32,
    pub(super) grain: u32,
    pub(super) gkey: i64,
    pub(super) grp_rep: Option<i32>,
    pub(super) ov: &'a2 [Datum],
    pub(super) on: &'a3 [bool],
    pub(super) has_rows: bool,
    pub(super) aggs: &'a4 [ScopeAggAccC],
    pub(super) err: &'a5 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct EmitRowExtArgs<'a2, 'a3, 'a4, 'a5> {
    pub bucket: i32,
    pub grain: u32,
    pub gkey: i64,
    pub ov: &'a2 [Datum],
    pub on: &'a3 [bool],
    pub has_rows: bool,
    pub aggs: &'a4 [ScopeAggAccC],
    pub err: &'a5 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct EmitMapDimBucketArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub st_ptr: *mut sift_abi::PgCustomScanState,
    pub sp: &'a0 CScopeSpec,
    pub ext: Option<&'a1 CSiftScopeDimExt>,
    pub shape: SiftScopeShapeC,
    pub key: Datum,
    pub bucket: i32,
    pub grain: u32,
    pub grp_rep: i32,
    pub ov: &'a2 [Datum],
    pub on: &'a3 [bool],
    pub aggs: &'a4 [ScopeAggAccC],
    pub err: &'a5 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct EmitLookupBucketArgs<'a2, 'a3, 'a4, 'a5, 'a6> {
    pub grp_rep: i32,
    pub bucket: i32,
    pub member_id: i64,
    pub dv: &'a2 [Datum],
    pub dn: &'a3 [bool],
    pub lv: &'a4 [Datum],
    pub ln: &'a5 [bool],
    pub aggs: &'a6 [ScopeAggAccC],
    pub err: *mut SiftErrBuf,
}

pub(super) struct FillCommonColArgs<'a0, 'a1, 'a2> {
    pub(super) sp: &'a0 CScopeSpec,
    pub(super) grain: u32,
    pub(super) key: Datum,
    pub(super) month: i32,
    pub(super) member_key_datum: Datum,
    pub(super) ci: i32,
    pub(super) v: &'a1 mut Datum,
    pub(super) err: &'a2 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct BinBandEmitLeafArgs<'a0, 'a1, 'a2> {
    pub st_ptr: *mut sift_abi::PgCustomScanState,
    pub sp: &'a0 CScopeSpec,
    pub grain: u32,
    pub key: Datum,
    pub month: i32,
    pub l: &'a1 SiftScopeLeafAggC,
    pub map_slot_rep: i32,
    pub kr_vals: *const Datum,
    pub kr_nulls: *const bool,
    pub member_key_datum: Datum,
    pub err: &'a2 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct EmitMapEachGroupArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub st_ptr: *mut sift_abi::PgCustomScanState,
    pub sc: *mut sift_abi::HostScope,
    pub sp: &'a0 CScopeSpec,
    pub w: *const ScopeMonthWindowC,
    pub grain: u32,
    pub d1m: i32,
    pub key: Datum,
    pub month: i32,
    pub c: &'a1 SiftScopeCubeAccC,
    pub use_c: &'a2 SiftScopeCubeAccC,
    pub ngroups: i32,
    pub grp_rep_g: i32,
    pub use_attno: i32,
    pub nslots_in_g: i32,
    pub grp_dist_g: u64,
    pub kr_vals: *const Datum,
    pub kr_nulls: *const bool,
    pub merged_keys: i64,
    pub member_key_datum: Datum,
    pub inexact: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}
