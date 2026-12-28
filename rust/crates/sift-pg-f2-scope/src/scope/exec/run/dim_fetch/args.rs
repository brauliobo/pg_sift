use super::*;

pub(super) struct PrepareOneDimJoinArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) dps: *mut c_void,
    pub(super) sp: &'a0 CScopeSpec,
    pub(super) keys_out: &'a1 mut *mut i64,
    pub(super) nkeys_out: &'a2 mut i32,
    pub(super) ext: Option<&'a3 mut CSiftScopeDimExt>,
    pub(super) join_idx: usize,
    pub(super) retry_active: bool,
    pub(super) err: &'a4 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct DimPrepareCommonArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub css: *mut sift_abi::PgCustomScanState,
    pub sp: &'a0 CScopeSpec,
    pub sc: *mut sift_abi::HostScope,
    pub dx: &'a1 mut CSiftScopeDimExec,
    pub ext: Option<&'a2 mut CSiftScopeDimExt>,
    pub retry_active: bool,
    pub query_cx: *mut sift_abi::HostMemCtx,
    pub derived_cache: &'a3 mut *mut CSiftScopeDerivedDim,
    pub err: &'a4 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct ScopeColCheckArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub sc: *mut sift_abi::HostScope,
    pub sp: &'a0 CScopeSpec,
    pub w: *const ScopeMonthWindowC,
    pub grain: u32,
    pub month: i32,
    pub a: &'a1 CSiftAggCall,
    pub c: &'a2 SiftScopeCubeAccC,
    pub dset1_meas: i32,
    pub dval_out: &'a3 mut u64,
    pub is_dist: &'a4 mut bool,
    pub err: &'a5 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct WindowMonthCubeArgs<'a0, 'a1, 'a2> {
    pub sc: *mut sift_abi::HostScope,
    pub key: i64,
    pub q: CSiftScopeQueryNeeds,
    pub w: &'a0 ScopeMonthWindowC,
    pub month: i32,
    pub out: *mut SiftScopeCubeAccC,
    pub inexact: &'a1 mut bool,
    pub err: &'a2 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct ReadCubeArgs<'a0, 'a1, 'a2> {
    pub sc: *mut sift_abi::HostScope,
    pub root: *const SiftScopeL2RootC,
    pub key: i64,
    pub q: CSiftScopeQueryNeeds,
    pub w: &'a0 ScopeMonthWindowC,
    pub out: *mut SiftScopeCubeAccC,
    pub inexact: &'a1 mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
