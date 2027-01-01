use crate::types::{
    CColDef, CColPred, CCompactCut, CDefaultVal, CF2KeySet, CF2TimeWin, CGranuleView, CPartDesc, CSchemaDefaults,
    CSecDirEntry, CSiftColDeltaGranMap, CSiftColDeltaStage, CSiftF2Loc, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store,
    CSiftPartTailView, CSiftStoreScanOpts, CSiftTtlPolicy, CVariantExcSummary,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{SiftF2Rel, SiftF2Store, SiftKeyPlan, SiftParPartRef, SiftStoreScan, SiftTierPrefetch};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
host_table! {
storage StorageHost;
rs_unsafe fn pg_free(p: *mut c_void);
rs_unsafe fn pg_mcxt_delete(cx: *mut HostMemCtx);
rs_unsafe fn pg_mcxt_reset(cx: *mut HostMemCtx);
rs_unsafe fn sift_cd_pg_delta_changes(map: Option<&crate::types::CSiftColDeltaPartMap>, g: u32) -> Option<&CSiftColDeltaGranMap>;
rs_unsafe fn sift_cdi_fallback(
    index: &HostRel,
    st: Option<&mut crate::types::CTxnStage>,
    cd: &CSiftColDeltaStage,
    run: &[c_int],
) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_cdi_locate_published(
    index: &HostRel,
    store: *mut CSiftF2Store,
    a2: *mut c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
    tail: *mut CSiftPartTailView,
    range: *const c_void,
) -> bool;
rs_unsafe fn sift_defaults_add(d: *mut CSchemaDefaults, v: *const CDefaultVal) -> c_int;
rs_unsafe fn sift_defaults_add_dropped(d: *mut CSchemaDefaults, attnum: i16) -> c_int;
rs_unsafe fn sift_defaults_check(
    part: *const CSchemaDefaults,
    catalog: *const CSchemaDefaults,
    bad_attnum: *mut i16,
) -> c_int;
c_unsafe fn sift_defaults_decode(
    buf: *const u8,
    len: u64,
    out: *mut *mut CSchemaDefaults,
) -> c_int;
rs_unsafe fn sift_defaults_encode(
    d: *mut CSchemaDefaults,
    out: *mut *mut u8,
    len: *mut u64,
) -> c_int;
c_unsafe fn sift_defaults_free(d: *mut CSchemaDefaults);
rs_safe fn sift_defaults_new() -> *mut CSchemaDefaults;
c_safe fn sift_defaults_status_text(st: c_int) -> *const c_char;
rs_unsafe fn sift_f2_exc_blocks_pred(rel: *mut HostRel, pin: *mut sift_abi::handles::SiftF2PartPin, part: *const sift_pg_col::host::types::CSiftPart, def: *const CColDef, pred: *const CColPred, ex: *const CVariantExcSummary, nex: c_int, g: u32, col: c_int) -> bool;
rs_unsafe fn sift_f2_forget_file(p_0: *mut HostRel);
rs_unsafe fn sift_f2_granule_spans(
    p_0: *mut HostRel,
    p_1: *const sift_pg_col::host::types::CSiftPart,
    p_2: *const SiftF2Rel,
    p_3: *const CF2KeySet,
    p_4: *const SiftKeyPlan,
    p_5: *mut sift_pg_base::abi::CSiftF2Spans,
    p_6: *mut HostMemCtx,
) -> c_int;
c_unsafe fn sift_f2_key_plan(f: *const SiftF2Rel, cols: *const u8, preds: *const CColPred, npreds: c_int, keys: *mut CF2KeySet, plan: *mut crate::types::CSiftKeyPlan);
c_unsafe fn sift_f2_key_set(p_0: *mut HostRel, p_1: *const sift_abi::handles::SiftF2Rel, p_2: *const CColPred, p_3: c_int, p_4: *mut CF2KeySet) -> bool;
c_unsafe fn sift_f2_l0_bounds_wanted(tv: *const sift_abi::handles::SiftPartTailView, keys: *const CF2KeySet, win: *const CF2TimeWin, key_sig: u32) -> bool;
c_unsafe fn sift_f2_part_overlaps(d: *const sift_pg_base::abi::CSiftPartDesc, ks: *const CF2KeySet) -> bool;
c_unsafe fn sift_f2_rel_invalidate(relid: u32);
rs_unsafe fn sift_f2_store_cached(relid: u32) -> *mut CSiftF2Store;
c_unsafe fn sift_f2_store_cut(s: *const SiftF2Store) -> CCompactCut;
rs_unsafe fn sift_f2_store_morsel_stream(s: *mut SiftStoreScan, lookup: *mut c_void, arg: *mut c_void);
rs_unsafe fn sift_f2_store_pack_row(
    rel: *mut HostRel,
    store: *mut CSiftF2Store,
    row_cx: *mut HostMemCtx,
    tid: *const c_void,
    values: *const u64,
    isnull: *const bool,
    spill_wide_blobs: bool,
    cells: *mut sift_pg_base::abi::sift_types::CSiftCell,
    elem: *mut *mut sift_pg_base::abi::sift_types::CSiftCell,
    key: *mut u8,
);
c_unsafe fn sift_f2_store_rel(s: *const u8) -> CSiftF2Rel;
rs_unsafe fn sift_f2_store_scan_close(s: *mut SiftStoreScan);
rs_unsafe fn sift_f2_store_scan_morsel(
    s: *mut SiftStoreScan,
    refp: *const SiftParPartRef,
    first: u32,
    n: u32,
    sink: *mut c_void,
    arg: *mut c_void,
);
rs_unsafe fn sift_f2_store_scan_open(o: *const CSiftStoreScanOpts) -> *mut SiftStoreScan;
rs_unsafe fn sift_f2_store_zones_exclude(
    rel: *mut HostRel,
    store: *const CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    preds: *const CColPred,
    npreds: c_int,
    g: u32,
    psets: *mut c_void,
) -> bool;
rs_unsafe fn sift_f2_tier_maintain(
    rel: *mut HostRel,
    store: *mut CSiftF2Store,
    horizon: u64,
    keep_dead: bool,
);
c_unsafe fn sift_f2_time_window(
    f: *const SiftF2Rel,
    preds: *const CColPred,
    npreds: c_int,
    w: *mut CF2TimeWin,
) -> bool;
rs_unsafe fn sift_f2_validation_heap_blocks(heap: *mut HostRel) -> Result<u64, sift_host::SiftError>;
rs_unsafe fn sift_f2d_pdel_idx_has(px: *const c_void, tid: u64) -> bool;
rs_safe fn sift_f2d_read_next_fxid() -> u64;
rs_unsafe fn sift_granule_state_digest_col_patch(
    cols: *mut *mut sift_f2_part::granule_state::GranuleColDigest,
    ncols: *mut u32,
    cap: *mut u32,
    p: *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
);
rs_unsafe fn sift_granule_state_digest_finish(any: bool, h0: *mut u64, h1: *mut u64);
c_unsafe fn sift_part_open(p_0: *mut HostRel, p_1: u32, p_2: u64, p_3: u32) -> *mut sift_pg_col::host::types::CSiftPart;
c_unsafe fn sift_part_read_section(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    len: *mut u64,
) -> *mut c_void;
c_unsafe fn sift_part_section(part: *const sift_pg_col::host::types::CSiftPart, tag: u16) -> *const CSecDirEntry;
rs_unsafe fn sift_r3_f2_validate_concurrent(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    snapshot: *mut HostSnap,
    state: *mut c_void,
    build: *mut c_void,
    out_blocks: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_f2_validation_capture(
    scan: *mut c_void,
    ctx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_r3_mcxt_current() -> *mut HostMemCtx;
rs_unsafe fn sift_r3_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx;
rs_unsafe fn sift_r3_part_open(
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
    a3: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_try fn sift_r3_part_open_desc(
    rel: *mut HostRel,
    d: *const CPartDesc,
    a2: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart);
rs_try fn sift_r3_part_read_section(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void);
rs_unsafe fn sift_r3_part_read_section_bytes(rel: *mut HostRel, part: *const sift_pg_col::host::types::CSiftPart, sec: *const CSecDirEntry, off: u64, len: u64, dst: *mut u8, err: *mut SiftErrBuf) -> SiftStatus;
rs_safe fn exc_payload_one(
    v: &CGranuleView,
    col: c_int,
    row: c_int,
) -> Result<(*const c_char, u32), sift_host::SiftError>;
rs_unsafe fn sift_rs_granule_frame_f8(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    out: *mut f64) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_granule_frame_ref(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    ref_out: *mut c_void,
    framed_out: *mut bool) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_granule_frame_str(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    n_out: *mut c_int) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_tier_pf_close(pf: *mut SiftTierPrefetch);
rs_unsafe fn sift_tier_pf_table_step(
    rel: *mut HostRel,
    pin: *mut c_void,
    g: u32,
    owner_cx: *mut HostMemCtx,
    pf_slot: *mut *mut c_void,
    next_g: *mut u32,
    cb_armed: *mut bool,
    wanted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    wanted_arg: *mut c_void,
);
rs_unsafe fn sift_ttl_policy_of(rel: &HostRel, out: *mut CSiftTtlPolicy) -> bool;
rs_unsafe fn sift_ttl_rearm_rocompat(rel: *mut HostRel) -> bool;
c_unsafe fn sift_vis_deleted(xmax: u32, cmax: u32, snap: *const HostSnap) -> bool;
c_unsafe fn sift_vis_part_inserts_settled(d: *const CPartDesc, snap_xmin: u64) -> bool;
c_unsafe fn sift_vis_snap_xmin(snap: *const HostSnap) -> u64;
rs_safe fn store_open_impl(rel: *mut HostRel) -> Result<*mut CSiftF2Store, sift_host::SiftError>;
}
