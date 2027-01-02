pub use crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE as ERRCODE_INVALID_PARAM;
pub(crate) use crate::abi::consts::pg_sqlstate;
pub use crate::abi::consts::{ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INTERNAL_ERROR};
pub use crate::abi::consts::{ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_WRONG_OBJECT_TYPE};
use core::ffi::c_void;
use sift_abi::handles::{SiftCcPolicy, SiftColParGate, SiftLeafClust};
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_pg_base::pg::frame::pg_rs_call;
pub(crate) use sift_pg_base::sys::pg::ERRCODE_UNDEFINED_COLUMN;
use sift_pg_sys::pg::{IndexFetchTableData, Plan, PlannedStmt, ResourceOwnerData, Tuplesortstate};
pub(crate) const ERRCODE_OBJ_NOT_IN_PREREQ: u32 = pg_sqlstate(b"55000");
pub const F1A_TAG_OPER_EXPR: i32 = 1;
pub const F1A_TAG_SAO_EXPR: i32 = 2;
pub const F1A_TAG_NULL_TEST: i32 = 3;
pub const F1A_TAG_CONST: i32 = 4;
pub const F1A_TAG_VAR: i32 = 5;
pub const F1A_TAG_RELABEL: i32 = 6;
pub const F1A_TAG_BOOL_EXPR: i32 = 7;
pub(crate) const F1A_TAG_LIST: i32 = 8;
pub(crate) const F1A_TAG_INDEX_PATH: i32 = 9;
pub const F1A_TAG_RESTRICT_INFO: i32 = 10;
pub const F1A_TAG_PARAM: i32 = 11;
pub const F1A_FIRST_LOW_INVALID_ATTNO: i32 = -7;
pub(crate) const F1A_ANYELEMENTOID: u32 = 2283;
sift_pg_base::pg_leaf!(ParallelWorker, sift_parallel_pg_worker, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, out p0: *mut c_void, out b0: bool, out p2: *mut c_void, out p1: *mut c_void, out i32s_2: i32, out u64s_0: u64, out u64s_1: u64, in b1: bool, out p3: *mut SiftColParGate, out p4: *mut c_void, out p5: *mut c_void, out i32s_3: i32, out p6: *mut sift_abi::PgIndexInfo, out p7: *mut sift_abi::HostSnap, out f64s_0: f64, out f64s_1: f64, out u32s_0: u32, out u64s_2: u64, out u64s_3: u64, out u64s_4: u64, out u64s_5: u64, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out i32s_4: i32, in b2: bool, out b3: bool, out i32s_5: i32);
sift_pg_base::pg_leaf!(ParallelBuild, sift_parallel_pg_build, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, in p0: *mut c_void, out b0: bool, out u64s_0: u64, in i32s_2: i32, out b1: bool, out u64s_1: u64, out i32s_3: i32, out i32s_4: i32, out p1: *mut c_void, out b2: bool, out i32s_5: i32, out u32s_0: u32, out u32s_1: u32, out p2: *mut i16, in i64s_0: i64, in i64s_1: i64, in p3: *mut c_void);
sift_pg_base::pg_leaf!(ParallelPlanner, sift_parallel_pg_planner, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, out u32s_0: u32, out b0: bool, out i32s_2: i32, in p0: *mut c_void, out p1: *mut c_void, out u32s_1: u32, in u32s_2: u32, out p2: *mut c_void, out u64s_0: u64, out p3: *mut c_void, out u64s_1: u64, out f64s_0: f64, out f64s_1: f64, out i32s_3: i32, out f64s_2: f64, out f64s_3: f64, out b1: bool, out b4: bool, out b2: bool, out b3: bool, in p4: *mut c_void, in i32s_4: i32, out p5: *mut sift_abi::PgBitmapset, in i64s_0: i64);
sift_pg_base::pg_leaf!(ParallelJson, sift_parallel_pg_json, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, out u64s_0: u64, in p0: *mut c_void, out i32s_2: i32, out b0: bool, out u64s_1: u64, out p1: *mut c_void, out p2: *mut c_void, out u32s_0: u32, out p3: *mut c_void, out p4: *mut c_void, out b1: bool, out b2: bool, out b3: bool, out i32s_3: i32, out u32s_1: u32, in i64s_0: i64);
sift_pg_base::pg_leaf!(RootRelation, sift_root_pg_relation, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out u32s_4: u32, out u32s_5: u32, out i32s_1: i32, out i32s_2: i32, out i32s_3: i32, out p1: *mut core::ffi::c_char, out p3: *mut i16, out p4: *mut u32, out p5: *mut u32, out p6: *mut sift_abi::PgList, out b0: bool, out b1: bool, out b2: bool, out b3: bool, out b4: bool, out b5: bool, out u64s_0: u64);
sift_pg_base::pg_leaf!(RootFormat, sift_root_pg_format, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p1: *mut c_void, in u32s_0: u32, out i32s_2: i32, in b0: bool, in p0: *mut c_void, in p2: *mut c_void, out u32s_1: u32, in u32s_2: u32, in p3: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(RootCatalog, sift_root_pg_catalog, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in b0: bool, in u32s_0: u32, in b3: bool, out b1: bool, out i32s_2: i32, out b2: bool, out f64s_0: f64);
sift_pg_base::pg_leaf!(RootDescriptor, sift_root_pg_descriptor, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut sift_abi::HostRel, out b0: bool, out b1: bool, out i32s_2: i32, out u32s_0: u32, out u32s_1: u32, out i32s_3: i32, out b3: bool, out p1: *mut core::ffi::c_char, in b2: bool);
sift_pg_base::pg_leaf!(RootOptions, sift_root_pg_options, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut sift_abi::HostRel, out p1: *mut c_void, out p2: *mut c_void, out i32s_2: i32, out i32s_3: i32, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out b0: bool, out b1: bool, out b2: bool, out b3: bool, out p3: *mut c_void, out p4: *mut c_void, out p5: *mut c_void, out p6: *mut i32, out p7: *mut i32, out p8: *mut bool, out p9: *mut i32, out p10: *mut c_void, out p11: *mut SiftCcPolicy, out i32s_4: i32, out i32s_5: i32, out b4: bool, out b5: bool);
sift_pg_base::pg_leaf!(RootStats, sift_root_pg_stats, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out i64s_0: i64, in p0: *mut c_void, out b0: bool, out u32s_0: u32, out u32s_1: u32, in b1: bool, out p1: *mut c_void, out i32s_2: i32, out u64s_0: u64);
sift_pg_base::pg_leaf!(RootCallbacks, sift_root_pg_callbacks, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut sift_abi::PgExecutorState, in u64s_0: u64, in u32s_0: u32);
sift_pg_base::pg_leaf!(RootArgument, sift_root_pg_argument, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out b0: bool, out u32s_0: u32, in b1: bool, out i64s_0: i64, in b2: bool, out f64s_0: f64, in b3: bool, out b4: bool, in b5: bool, out p1: *mut c_void, in p2: *mut c_void, in i32s_2: i32, in p3: *mut SiftLeafClust);
sift_pg_base::pg_leaf!(RootLimit, sift_root_pg_limit, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out i64s_1: i64, in i64s_0: i64, in p0: *mut c_void, in b0: bool, in i32s_2: i32, in p1: *mut core::ffi::c_char, in p2: *mut core::ffi::c_char, out u32s_0: u32);
sift_pg_base::pg_leaf!(RootWriteBuffer, sift_root_pg_write_buffer, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out b0: bool, out u32s_0: u32, in p0: *mut c_void, in i32s_2: i32, in p1: *mut c_void, out b1: bool, in p2: *mut c_void, in p3: *mut c_void, out p4: *mut sift_abi::HostMemCtx, in p5: *mut sift_abi::HostRel, out b2: bool);
sift_pg_base::pg_leaf!(RootCache, sift_root_pg_cache, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p0: *mut c_void, out p1: *mut c_void, out p2: *mut c_void, out u64s_0: u64, out b0: bool, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out u32s_4: u32, in b1: bool, in i32s_2: i32, out i32s_3: i32, out i32s_4: i32, out i32s_5: i32, out b2: bool, out p3: *mut c_void, in p4: *mut c_void);
sift_pg_base::pg_leaf!(RootVerify, sift_root_pg_verify, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p2: *mut c_void, in p0: *mut c_void, out p1: *mut c_void, out b0: bool, out p3: *mut c_void, out p4: *mut c_void, out p5: *mut c_void, out p6: *mut c_void, in i32s_2: i32, in u64s_0: u64, in i64s_0: i64, in i64s_1: i64, in i64s_2: i64);
sift_pg_base::pg_leaf!(RootPage, sift_root_pg_page, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p0: *mut c_void, out u32s_0: u32, out u32s_1: u32, out b0: bool, in b4: bool, out i32s_2: i32, out u64s_0: u64, in u64s_1: u64, out b1: bool, in b2: bool, out p1: *mut c_void, in b3: bool, in p2: *mut sift_abi::HostSlot, out p3: *mut sift_abi::HostIndexScan, out p4: *mut IndexFetchTableData, in i32s_3: i32, out u32s_2: u32, out u32s_3: u32);

macro_rules! rs_root_leaf {
    ($name:ident, $runner:path, { $($field:ident: $ty:ty = $init:expr),+ $(,)? }) => {
        #[derive(Debug)]
        pub struct $name {
            $(pub $field: $ty),+
        }
        impl Default for $name {
            fn default() -> Self {
                Self { $($field: $init),+ }
            }
        }
        impl $name {
            #[inline]
            pub unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
                unsafe { $runner(self, err) }
            }
            #[inline]
            pub fn try_call(&mut self) -> Result<(), sift_host::SiftError> {
                unsafe { sift_pg_base::host_result!(self.call()) }
            }
            #[inline]
            pub fn try_run(mut self) -> Result<Self, sift_host::SiftError> {
                self.try_call()?;
                Ok(self)
            }
            #[inline]
            pub unsafe fn with_status(mut self, err: *mut SiftErrBuf) -> (SiftStatus, Self) {
                (unsafe { self.call(err) }, self)
            }
        }
    };
}

rs_root_leaf!(RootColumn, crate::leaf::root_store::run_root_column, {
    i32s_0: i32 = 0, p1: *mut c_void = core::ptr::null_mut(), i32s_2: i32 = 0,
    p0: *mut c_void = core::ptr::null_mut(), p2: *mut c_void = core::ptr::null_mut(),
    i32s_3: i32 = 0, i32s_4: i32 = 0, u32s_0: u32 = 0, u64s_0: u64 = 0, u64s_1: u64 = 0,
});
rs_root_leaf!(RootQuery, crate::leaf::root_store::run_root_query, {
    i32s_0: i32 = 0, p0: *mut c_void = core::ptr::null_mut(), p1: *mut c_void = core::ptr::null_mut(),
    p2: *mut Plan = core::ptr::null_mut(), p3: *mut sift_abi::PgList = core::ptr::null_mut(),
    p4: *mut PlannedStmt = core::ptr::null_mut(), b0: bool = false, b1: bool = false,
    u32s_0: u32 = 0, i32s_2: i32 = 0,
});
rs_root_leaf!(RootOwner, crate::leaf::root_store::run_root_owner, {
    i32s_0: i32 = 0, p0: *mut ResourceOwnerData = core::ptr::null_mut(),
    p1: *mut Tuplesortstate = core::ptr::null_mut(), i64s_0: i64 = 0, b0: bool = false,
    b1: bool = false, u64s_0: u64 = 0, p2: *mut sift_abi::HostSlot = core::ptr::null_mut(),
    p3: *mut c_void = core::ptr::null_mut(), p4: *mut c_void = core::ptr::null_mut(),
    i32s_2: i32 = 0, i64s_1: i64 = 0,
});
