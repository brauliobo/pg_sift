//! Calls from the table code into the storage layer.

#[cfg(feature = "host-pg")]
use crate::types::{
    CColDef, CColPred, CCompactCut, CDefaultVal, CF2KeySet, CF2TimeWin, CGranuleView, CPartDesc,
    CSchemaDefaults, CSecDirEntry, CSiftColDeltaGranMap, CSiftColDeltaStage, CSiftF2Loc,
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftPartTailView, CSiftStoreScanOpts,
    CSiftTtlPolicy, CVariantExcSummary,
};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::host;

host_table! {
storage StorageHost;
#[cfg(feature = "host-pg")]
rs_unsafe fn pg_free(p: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn pg_mcxt_delete(cx: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn pg_mcxt_reset(cx: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cd_pg_delta_changes(
    map: *const c_void,
    g: u32,
) -> *const CSiftColDeltaGranMap;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cdi_fallback(
    index: *mut c_void,
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_cdi_locate_published(
    index: *mut c_void,
    store: *mut CSiftF2Store,
    a2: *mut c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
    tail: *mut CSiftPartTailView,
    range: *const c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_defaults_add(
    d: *mut CSchemaDefaults,
    v: *const CDefaultVal,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_defaults_add_dropped(
    d: *mut CSchemaDefaults,
    attnum: i16,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_defaults_check(
    part: *const CSchemaDefaults,
    catalog: *const CSchemaDefaults,
    bad_attnum: *mut i16,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_defaults_decode(
    buf: *const u8,
    len: u64,
    out: *mut *mut CSchemaDefaults,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_defaults_encode(
    d: *mut CSchemaDefaults,
    out: *mut *mut u8,
    len: *mut u64,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_defaults_free(d: *mut CSchemaDefaults);
#[cfg(feature = "host-pg")]
c_safe fn sift_defaults_new() -> *mut CSchemaDefaults;
#[cfg(feature = "host-pg")]
c_safe fn sift_defaults_status_text(st: c_int) -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_exc_blocks_pred(
    rel: *mut c_void,
    pin: *mut c_void,
    part: *const c_void,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    g: u32,
    col: c_int,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_forget_file(p_0: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_granule_spans(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
    p_3: *const CF2KeySet,
    p_4: *const c_void,
    p_5: *mut c_void,
    p_6: *mut HostMemCtx,
) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_key_plan(
    f: *const c_void,
    cols: *const u8,
    preds: *const CColPred,
    npreds: c_int,
    keys: *mut CF2KeySet,
    plan: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_key_set(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const CColPred,
    p_3: c_int,
    p_4: *mut CF2KeySet,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_l0_bounds_wanted(
    tv: *const c_void,
    keys: *const CF2KeySet,
    win: *const CF2TimeWin,
    key_sig: u32,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_part_overlaps(
    d: *const c_void,
    ks: *const CF2KeySet,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_rel_invalidate(relid: u32);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_cached(relid: u32) -> *mut CSiftF2Store;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_store_cut(s: *const c_void) -> CCompactCut;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_morsel_stream(
    s: *mut c_void,
    lookup: *mut c_void,
    arg: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_pack_row(
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    row_cx: *mut c_void,
    tid: *const c_void,
    values: *const u64,
    isnull: *const bool,
    spill_wide_blobs: bool,
    cells: *mut sift_pg_base::abi::sift_types::CSiftCell,
    elem: *mut *mut sift_pg_base::abi::sift_types::CSiftCell,
    key: *mut u8,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_store_rel(s: *const u8) -> CSiftF2Rel;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_scan_close(s: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_scan_morsel(
    s: *mut c_void,
    refp: *const c_void,
    first: u32,
    n: u32,
    sink: *mut c_void,
    arg: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_scan_open(
    o: *const CSiftStoreScanOpts,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_store_zones_exclude(
    rel: *mut c_void,
    store: *const CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    preds: *const CColPred,
    npreds: c_int,
    g: u32,
    psets: *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_tier_maintain(
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    horizon: u64,
    keep_dead: bool,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_time_window(
    f: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    w: *mut CF2TimeWin,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_validation_heap_blocks(heap: *mut c_void) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2d_pdel_idx_has(px: *const c_void, tid: u64) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2d_read_next_fxid() -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_granule_state_digest_col_patch(
    cols: *mut *mut sift_f2_part::granule_state::GranuleColDigest,
    ncols: *mut u32,
    cap: *mut u32,
    p: *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_granule_state_digest_finish(any: bool, h0: *mut u64, h1: *mut u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_open(
    p_0: *mut c_void,
    p_1: u32,
    p_2: u64,
    p_3: u32,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_read_section(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len: *mut u64,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_section(
    part: *const c_void,
    tag: u16,
) -> *const CSecDirEntry;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_f2_validate_concurrent(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    snapshot: *mut c_void,
    state: *mut c_void,
    build: *mut c_void,
    out_blocks: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_f2_validation_capture(
    scan: *mut c_void,
    ctx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_mcxt_current() -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_mcxt_switch(cx: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_part_open(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    a3: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_part_open_desc(
    rel: *mut c_void,
    d: *const CPartDesc,
    a2: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_part_read_section(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_r3_part_read_section_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_granule_exc_payload_in(
    v: *const CGranuleView,
    col: c_int,
    row: c_int,
    er: *mut c_void,
    len_out: *mut u32,
    pay_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_granule_frame_f8(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_granule_frame_ref(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    ref_out: *mut c_void,
    framed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_rs_granule_frame_str(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_tier_pf_close(pf: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_tier_pf_table_step(
    rel: *mut c_void,
    pin: *mut c_void,
    g: u32,
    owner_cx: *mut c_void,
    pf_slot: *mut *mut c_void,
    next_g: *mut u32,
    cb_armed: *mut bool,
    wanted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    wanted_arg: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_ttl_policy_of(
    rel: *mut c_void,
    out: *mut CSiftTtlPolicy,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_ttl_rearm_rocompat(rel: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_deleted(xmax: u32, cmax: u32, snap: *const c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_part_inserts_settled(
    d: *const CPartDesc,
    snap_xmin: u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_snap_xmin(snap: *const c_void) -> u64;
#[cfg(feature = "host-pg")]
rs_safe fn store_open_impl(
    rel: *mut c_void,
) -> Result<*mut CSiftF2Store, sift_host::SiftError>;
}
