//! Format 1 build and root host operations.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};

pub use sift_pg_base::pg::frame::pg_rs_call;

pub(crate) use crate::abi::consts::pg_sqlstate;
pub use crate::abi::consts::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INTERNAL_ERROR,
    ERRCODE_INVALID_PARAMETER_VALUE as ERRCODE_INVALID_PARAM, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
    ERRCODE_WRONG_OBJECT_TYPE,
};
pub(crate) use crate::abi::consts_shared::ERRCODE_UNDEFINED_COLUMN;
pub(crate) const ERRCODE_OBJ_NOT_IN_PREREQ: u32 = pg_sqlstate(b"55000");

/// Internal node-tag codes returned by `f1_pg_index_scan.c` `f1a1_tag_of`.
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

sift_pg_base::pg_leaf!(ParallelWorker, sift_parallel_pg_worker, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, out p0: *mut c_void, out b0: bool, out p2: *mut c_void, out p1: *mut c_void, out i32s_2: i32, out u64s_0: u64, out u64s_1: u64, in b1: bool, out p3: *mut c_void, out p4: *mut c_void, out p5: *mut c_void, out i32s_3: i32, out p6: *mut sift_abi::PgIndexInfo, out p7: *mut c_void, out f64s_0: f64, out f64s_1: f64, out u32s_0: u32, out u64s_2: u64, out u64s_3: u64, out u64s_4: u64, out u64s_5: u64, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out i32s_4: i32, in b2: bool, out b3: bool, out i32s_5: i32);

sift_pg_base::pg_leaf!(ParallelBuild, sift_parallel_pg_build, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, in p0: *mut c_void, out b0: bool, out u64s_0: u64, in i32s_2: i32, out b1: bool, out u64s_1: u64, out i32s_3: i32, out i32s_4: i32, out p1: *mut c_void, out b2: bool, out i32s_5: i32, out u32s_0: u32, out u32s_1: u32, out p2: *mut c_void, in i64s_0: i64, in i64s_1: i64, in p3: *mut c_void);

sift_pg_base::pg_leaf!(ParallelPlanner, sift_parallel_pg_planner, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, out u32s_0: u32, out b0: bool, out i32s_2: i32, in p0: *mut c_void, out p1: *mut c_void, out u32s_1: u32, in u32s_2: u32, out p2: *mut c_void, out u64s_0: u64, out p3: *mut c_void, out u64s_1: u64, out f64s_0: f64, out f64s_1: f64, out i32s_3: i32, out f64s_2: f64, out f64s_3: f64, out b1: bool, out b4: bool, out b2: bool, out b3: bool, in p4: *mut c_void, in i32s_4: i32, out p5: *mut c_void, in i64s_0: i64);

sift_pg_base::pg_leaf!(ParallelJson, sift_parallel_pg_json, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, out u64s_0: u64, in p0: *mut c_void, out i32s_2: i32, out b0: bool, out u64s_1: u64, out p1: *mut c_void, out p2: *mut c_void, out u32s_0: u32, out p3: *mut c_void, out p4: *mut c_void, out b1: bool, out b2: bool, out b3: bool, out i32s_3: i32, out u32s_1: u32, in i64s_0: i64, out p5: *mut c_void, in b4: bool, in p6: *mut c_void);

sift_pg_base::pg_leaf!(RootPredicate, sift_root_pg_predicate, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out b0: bool, in u32s_0: u32, in u32s_1: u32, in p0: *mut c_void, in p1: *mut c_void, in p2: *mut c_void, in i32s_2: i32);

sift_pg_base::pg_leaf!(RootRelation, sift_root_pg_relation, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out u32s_4: u32, out u32s_5: u32, out i32s_1: i32, out i32s_2: i32, out i32s_3: i32, out p1: *mut c_void, out p3: *mut c_void, out p4: *mut c_void, out p5: *mut c_void, out p6: *mut c_void, out b0: bool, out b1: bool, out b2: bool, out b3: bool, out b4: bool, out b5: bool, out u64s_0: u64);

sift_pg_base::pg_leaf!(RootFormat, sift_root_pg_format, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p1: *mut c_void, in u32s_0: u32, out i32s_2: i32, in b0: bool, in p0: *mut c_void, in p2: *mut c_void, out u32s_1: u32, in u32s_2: u32, in p3: *mut c_void);

sift_pg_base::pg_leaf!(RootCatalog, sift_root_pg_catalog, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in b0: bool, in u32s_0: u32, in b3: bool, out b1: bool, out i32s_2: i32, out b2: bool, out f64s_0: f64);

sift_pg_base::pg_leaf!(RootDescriptor, sift_root_pg_descriptor, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out b0: bool, out b1: bool, out i32s_2: i32, out u32s_0: u32, out u32s_1: u32, out i32s_3: i32, out b3: bool, out p1: *mut c_void, in b2: bool);

sift_pg_base::pg_leaf!(RootOptions, sift_root_pg_options, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out p1: *mut c_void, out p2: *mut c_void, out i32s_2: i32, out i32s_3: i32, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out b0: bool, out b1: bool, out b2: bool, out b3: bool, out p3: *mut c_void, out p4: *mut c_void, out p5: *mut c_void, out p6: *mut c_void, out p7: *mut c_void, out p8: *mut c_void, out p9: *mut c_void, out p10: *mut c_void, out p11: *mut c_void, out i32s_4: i32, out i32s_5: i32, out b4: bool, out b5: bool);

sift_pg_base::pg_leaf!(RootDirectory, sift_root_pg_directory, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, in b0: bool, in b1: bool, out u32s_0: u32, out p1: *mut c_void, out p2: *mut c_void, out p5: *mut c_void, out i32s_2: i32, out i32s_3: i32, out u32s_1: u32, out u32s_2: u32, out u64s_0: u64, out u64s_1: u64, out p3: *mut c_void, out p4: *mut c_void, out i32s_4: i32);

sift_pg_base::pg_leaf!(RootStats, sift_root_pg_stats, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out i64s_0: i64, in p0: *mut c_void, out b0: bool, out u32s_0: u32, out u32s_1: u32, in b1: bool, out p1: *mut c_void, out i32s_2: i32, out u64s_0: u64);

sift_pg_base::pg_leaf!(RootOpen, sift_root_pg_open, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p0: *mut c_void, in u32s_0: u32, in b0: bool, in i32s_2: i32, in b1: bool);

sift_pg_base::pg_leaf!(RootCallbacks, sift_root_pg_callbacks, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, in u64s_0: u64, in u32s_0: u32);

sift_pg_base::pg_leaf!(RootMemory, sift_root_pg_memory, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p2: *mut c_void, in b1: bool, in p0: *mut c_void, in p1: *mut c_void, in b0: bool, in u64s_0: u64, out i64s_0: i64);

sift_pg_base::pg_leaf!(RootArgument, sift_root_pg_argument, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out b0: bool, out u32s_0: u32, in b1: bool, out i64s_0: i64, in b2: bool, out f64s_0: f64, in b3: bool, out b4: bool, in b5: bool, out p1: *mut c_void, in p2: *mut c_void, in i32s_2: i32, in p3: *mut c_void);

sift_pg_base::pg_leaf!(RootLimit, sift_root_pg_limit, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out i64s_1: i64, in i64s_0: i64, in p0: *mut c_void, in b0: bool, in i32s_2: i32, in p1: *mut c_void, in p2: *mut c_void, out u32s_0: u32);

sift_pg_base::pg_leaf!(RootColumn, sift_root_pg_column, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p1: *mut c_void, out i32s_2: i32, out p0: *mut c_void, out p2: *mut c_void, in i32s_3: i32, in i32s_4: i32, out p4: *mut c_void, in p3: *mut c_void, out u32s_0: u32, out u64s_0: u64, out u64s_1: u64);

sift_pg_base::pg_leaf!(RootCommand, sift_root_pg_command, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out u32s_0: u32, out b0: bool);

sift_pg_base::pg_leaf!(RootWriteBuffer, sift_root_pg_write_buffer, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out b0: bool, out u32s_0: u32, in p0: *mut c_void, in i32s_2: i32, in p1: *mut c_void, out b1: bool, in p2: *mut c_void, in p3: *mut c_void, out p4: *mut c_void, in p5: *mut c_void, out b2: bool);

sift_pg_base::pg_leaf!(RootQuery, sift_root_pg_query, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out p1: *mut c_void, out p2: *mut c_void, out p3: *mut c_void, out p4: *mut c_void, out b0: bool, out b1: bool, out u32s_0: u32, out i32s_2: i32);

sift_pg_base::pg_leaf!(RootCache, sift_root_pg_cache, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p0: *mut c_void, out p1: *mut c_void, out p2: *mut c_void, out u64s_0: u64, out b0: bool, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out u32s_4: u32, in b1: bool, in i32s_2: i32, out i32s_3: i32, out i32s_4: i32, out i32s_5: i32, out b2: bool, out p3: *mut c_void, in p4: *mut c_void);

sift_pg_base::pg_leaf!(RootOwner, sift_root_pg_owner, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out p1: *mut c_void, out i64s_0: i64, out b0: bool, in b1: bool, in u64s_0: u64, out p2: *mut c_void, out p3: *mut c_void, out p4: *mut c_void, in i32s_2: i32, in i64s_1: i64);

sift_pg_base::pg_leaf!(RootVerify, sift_root_pg_verify, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p2: *mut c_void, in p0: *mut c_void, out p1: *mut c_void, out b0: bool, out p3: *mut c_void, out p4: *mut c_void, out p5: *mut c_void, out p6: *mut c_void, in i32s_2: i32, in u64s_0: u64, in i64s_0: i64, in i64s_1: i64, in i64s_2: i64);

sift_pg_base::pg_leaf!(RootPage, sift_root_pg_page, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p0: *mut c_void, out u32s_0: u32, out u32s_1: u32, out b0: bool, in b4: bool, out i32s_2: i32, out u64s_0: u64, in u64s_1: u64, out b1: bool, in b2: bool, out p1: *mut c_void, in b3: bool, in p2: *mut c_void, out p3: *mut c_void, out p4: *mut c_void, in i32s_3: i32, out u32s_2: u32, out u32s_3: u32);
