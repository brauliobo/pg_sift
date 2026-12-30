use crate::types::{
    CColPred, CGranuleDesc, CPartDesc, CShmIndexMeta, CSiftF2Loc, CSiftPartitionEntry, CSiftPlanSnapshot,
    CTidHashMatchFn, CVariantExcSummary, TidScan,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{
    SiftDictPredCache, SiftF2GranuleBuf, SiftF2PartPin, SiftParPartRef, SiftPendDelIndex, SiftPredSet, SiftSkipQuery,
    SiftSkipReader, SiftXidHorizonCache, SiftZone,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
host_table! {
root RootHost;
rs_unsafe fn locate_checked_packed_res(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    tid: u64,
    check: *const c_void,
    arg: *mut c_void,
    packed: *mut c_void,
    loc: *mut CSiftF2Loc,
    version: *mut u64,
) -> Result<bool, sift_host::SiftError>;
rs_unsafe fn sift_f2_locate_published_if(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    tid: u64,
    live_only: bool,
    range: *const c_void,
    accept: *const c_void,
    remap: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
) -> bool;
rs_safe fn partentry_disk_tail_blk(e: &CSiftPartitionEntry) -> u32;
rs_safe fn sift_batch_flush_rows(budget_bytes: u64, row_bytes: u64) -> u32;
rs_safe fn sift_batch_route(nslots: c_int, published: bool, row_triggers: bool) -> c_int;
rs_safe fn sift_batch_row_bytes(ncols: c_int, nstr: c_int, string_bytes: u32) -> u64;
rs_safe fn sift_batch_vblocks(nrows: u64, unit: u64) -> u64;
rs_unsafe fn sift_f2_def_hint(d: *const c_void) -> u8;
rs_unsafe fn sift_f2_def_kind(d: *const c_void) -> i32;
rs_unsafe fn sift_f2_def_map_key(d: *const c_void) -> bool;
c_unsafe fn sift_f2_def_top_key(
    d: *const sift_abi::ffi::CSiftColDef,
    key: *mut *const c_char,
    len: *mut c_int,
) -> bool;
c_unsafe fn sift_f2_gbuf_hold(gb: *mut SiftF2GranuleBuf) -> *mut SiftF2GranuleBuf;
rs_unsafe fn sift_f2_gbuf_track_xact(gb: *mut c_void);
rs_unsafe fn sift_f2_gbuf_unhold(gb: *mut SiftF2GranuleBuf);
rs_unsafe fn sift_f2_gbuf_untrack_xact(gb: *mut c_void);
rs_unsafe fn sift_f2_locate_checked(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    tid: u64,
    check: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
    version: *mut u64,
) -> bool;
rs_unsafe fn sift_f2_locate_order(rel: *mut HostRel, store: *mut crate::types::CSiftF2Store, tid: u64) -> u64;
rs_unsafe fn sift_f2_manifest_meta(rel: *mut HostRel) -> CShmIndexMeta;
c_unsafe fn sift_f2_par_plan_stream(
    scan: *mut sift_abi::HostIndexScan,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize;
rs_unsafe fn sift_f2_parallel_view(
    rel: *mut HostRel,
    store: *const crate::types::CSiftF2Store,
    mcxt: *mut HostMemCtx,
) -> *const CSiftPlanSnapshot;
rs_unsafe fn sift_f2_pg_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_f2_pin_exc(
    rel: *mut HostRel,
    pin: *mut SiftF2PartPin,
    nexc: *mut c_int,
) -> *const CVariantExcSummary;
rs_unsafe fn sift_f2_pin_hold_ref(pin: *mut sift_abi::handles::SiftF2PartPin) -> *mut core::ffi::c_void;
c_unsafe fn sift_f2_pin_unhold(pin: *mut SiftF2PartPin);
rs_unsafe fn sift_f2_pin_zones(rel: *mut HostRel, pin: *mut SiftF2PartPin, leaf: c_int) -> *const SiftZone;
rs_unsafe fn sift_f2_scan_morsel(scan: *mut sift_abi::HostIndexScan, r: *const SiftParPartRef, first: u32, n: u32);
rs_unsafe fn sift_f2_scan_morsel_begin(
    scan: *mut sift_abi::HostIndexScan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    staged: *const SiftPendDelIndex,
);
rs_unsafe fn sift_f2_slab_desc_read(
    rel: *mut HostRel,
    store: *const crate::types::CSiftF2Store,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    d: *mut sift_pg_base::abi::sift_types::CSiftPartDesc,
    mcxt: *mut HostMemCtx,
) -> bool;
c_unsafe fn sift_f2_spec_key_sig(spec: *const sift_pg_base::abi::CSiftPartSpec) -> u32;
rs_unsafe fn sift_f2_tail_relocate_ex(
    rel: *mut HostRel,
    store: *const crate::types::CSiftF2Store,
    horizon: u64,
    a3: i64,
    skip_scope: bool,
    keep_dead: bool,
    skip_gen_from: u64,
    lock_skipped: *mut bool,
) -> bool;
rs_unsafe fn sift_f2_tid_scan_view(scan: *const sift_abi::handles::SiftAggScan) -> *const core::ffi::c_void;
c_unsafe fn sift_f2s3_chk_mcxt_create_try(
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2s3_jrnl_check_drop_nn_try(
    heap_oid: u32,
    att: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_part_try_seal(
    rel: *mut HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    hc: *mut SiftXidHorizonCache,
) -> bool;
c_unsafe fn sift_plan_cache_get(rel: *mut HostRel, mcxt: *mut HostMemCtx) -> *const CSiftPlanSnapshot;
rs_unsafe fn sift_skip_open(rel: *mut HostRel, part: *const sift_pg_col::host::types::CSiftPart) -> *mut SiftSkipReader;
rs_unsafe fn sift_skip_probe(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    r: *mut SiftSkipReader,
    q: *const SiftSkipQuery,
    g: u32,
    no_nulls: bool,
) -> c_int;
rs_unsafe fn sift_skip_query(
    r: *const SiftSkipReader,
    def: *const sift_abi::ffi::CSiftColDef,
    p: *const CColPred,
    dict: *const SiftDictPredCache,
    ps: *mut SiftPredSet,
) -> *mut SiftSkipQuery;
rs_unsafe fn sift_tid_hash_probe(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    nrows: u64,
    tid: u64,
    probe: *mut c_void,
    match_fn: CTidHashMatchFn,
    arg: *mut c_void,
);
rs_unsafe fn tid_scan_open_res(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    cx: *mut HostMemCtx,
) -> Result<*mut TidScan, sift_host::SiftError>;
rs_unsafe fn tid_scan_visit_res(
    sc: &TidScan,
    lo: u64,
    hi: u64,
    load: *const c_void,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError>;
rs_unsafe fn view_matching_res(
    rel: *mut HostRel,
    store: *const crate::types::CSiftF2Store,
    match_fn: *const c_void,
    arg: *mut c_void,
    mcxt: *mut HostMemCtx,
) -> Result<*const CSiftPlanSnapshot, sift_host::SiftError>;
rs_unsafe fn visit_granules_res(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    lo: u64,
    hi: u64,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError>;
}
