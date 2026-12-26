//! Calls from the table code into the root layer.

#[cfg(feature = "host-pg")]
use crate::types::{
    CColPred, CGranuleDesc, CPartDesc, CShmIndexMeta, CSiftF2Loc, CSiftPartitionEntry,
    CSiftPlanSnapshot, CTidHashMatchFn, CVariantExcSummary, TidScan,
};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

use super::host;

host_table! {
root RootHost;
#[cfg(feature = "host-pg")]
rs_unsafe fn locate_checked_packed_res(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    check: *const c_void,
    arg: *mut c_void,
    packed: *mut c_void,
    loc: *mut CSiftF2Loc,
    version: *mut u64,
) -> Result<bool, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn partentry_disk_tail_blk(e: &CSiftPartitionEntry) -> u32;
#[cfg(feature = "host-pg")]
c_safe fn sift_batch_flush_rows(budget_bytes: u64, row_bytes: u64) -> u32;
#[cfg(feature = "host-pg")]
c_safe fn sift_batch_route(
    nslots: c_int,
    published: bool,
    row_triggers: bool,
) -> c_int;
#[cfg(feature = "host-pg")]
c_safe fn sift_batch_row_bytes(
    ncols: c_int,
    nstr: c_int,
    string_bytes: u32,
) -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_batch_vblocks(nrows: u64, unit: u64) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_def_hint(d: *const c_void) -> u8;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_def_kind(d: *const c_void) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_def_map_key(d: *const c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_def_top_key(
    d: *const c_void,
    key: *mut *const c_char,
    len: *mut c_int,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_hold(gb: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_track_xact(gb: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_unhold(gb: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_gbuf_untrack_xact(gb: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_locate_checked(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    check: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
    version: *mut u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_locate_order(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_manifest_meta(rel: *mut c_void) -> CShmIndexMeta;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_par_plan_stream(
    scan: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_parallel_view(
    rel: *mut c_void,
    store: *const c_void,
    mcxt: *mut c_void,
) -> *const CSiftPlanSnapshot;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_check_interrupts_try(
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pin_exc(
    rel: *mut c_void,
    pin: *mut c_void,
    nexc: *mut c_int,
) -> *const CVariantExcSummary;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pin_hold_ref(pin: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pin_unhold(pin: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_pin_zones(
    rel: *mut c_void,
    pin: *mut c_void,
    leaf: c_int,
) -> *const c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_scan_morsel(
    scan: *mut c_void,
    r: *const c_void,
    first: u32,
    n: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_scan_morsel_begin(
    scan: *mut c_void,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    staged: *const c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_slab_desc_read(
    rel: *mut c_void,
    store: *const c_void,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    d: *mut sift_pg_base::abi::sift_types::CSiftPartDesc,
    mcxt: *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_spec_key_sig(spec: *const c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_tail_relocate_ex(
    rel: *mut c_void,
    store: *const c_void,
    horizon: u64,
    a3: i64,
    skip_scope: bool,
    keep_dead: bool,
    skip_gen_from: u64,
    lock_skipped: *mut bool,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_tid_scan_view(scan: *const c_void) -> *const c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2s3_chk_mcxt_create_try(
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2s3_jrnl_check_drop_nn_try(
    heap_oid: u32,
    att: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_try_seal(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    hc: *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_plan_cache_get(
    rel: *mut c_void,
    mcxt: *mut c_void,
) -> *const CSiftPlanSnapshot;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_skip_open(
    rel: *mut c_void,
    part: *const c_void,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_skip_probe(
    rel: *mut c_void,
    part: *const c_void,
    r: *mut c_void,
    q: *const c_void,
    g: u32,
    no_nulls: bool,
) -> c_int;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_skip_query(
    r: *const c_void,
    def: *const c_void,
    p: *const CColPred,
    dict: *const c_void,
    ps: *mut c_void,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_tid_hash_probe(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    nrows: u64,
    tid: u64,
    probe: *mut c_void,
    match_fn: CTidHashMatchFn,
    arg: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn tid_scan_open_res(
    rel: *mut c_void,
    store: *mut c_void,
    cx: *mut c_void,
) -> Result<*mut TidScan, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn tid_scan_visit_res(
    sc: &TidScan,
    lo: u64,
    hi: u64,
    load: *const c_void,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn view_matching_res(
    rel: *mut c_void,
    store: *const c_void,
    match_fn: *const c_void,
    arg: *mut c_void,
    mcxt: *mut c_void,
) -> Result<*const CSiftPlanSnapshot, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn visit_granules_res(
    rel: *mut c_void,
    store: *mut c_void,
    lo: u64,
    hi: u64,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError>;
}
