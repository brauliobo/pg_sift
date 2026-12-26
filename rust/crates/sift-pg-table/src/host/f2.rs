//! Calls from the table code into the f2 layer.

#[cfg(feature = "host-pg")]
use crate::types::{CColView, CSiftPredSet, SiftColPred, SiftPreaggDecl};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::host;

host_table! {
f2 F2Host;
#[cfg(feature = "host-pg")]
#[allow(non_snake_case)]
rs_unsafe fn MemoryContextGetParent(cx: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_am_oid_is_derived(am: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_derived_restore_bases(
    heap: *mut c_void,
    base: *mut c_void,
    changed: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_attr_lossless_str(
    store: *const c_void,
    att: *const c_void,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pred_nleaves(
    defs: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const SiftColPred,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pred_refuse(
    d: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pred_sets_new(
    cx: *mut HostMemCtx,
    n: c_int,
) -> *mut CSiftPredSet;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_undecided(
    d: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const SiftColPred,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2s_kept(
    store: *const c_void,
    sp: *const c_void,
    leaf: i32,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2s_lineage_has_consumers(base: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2s_pair_types(member: u32, key: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_preagg_decl_any(decl: *const SiftPreaggDecl) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_preagg_decl_parse(
    opt: *const c_char,
    schema: *const crate::col::api::SiftColSchema,
    strict: bool,
    decl: *mut SiftPreaggDecl,
    off: *mut bool,
) -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_rs_num64_datum(
    key: i64,
    scale: u8,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_rs_num64_exc_datum_inner(
    p: *const c_char,
    len: u32,
    cx: *mut c_void,
    out: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_rs_store_hydrate_inner(
    rel: *mut c_void,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_rs_store_scopes_inner(
    rel: *mut c_void,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus;
}
