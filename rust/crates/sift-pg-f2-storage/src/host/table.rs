use super::*;
fn host() -> &'static TableHost {
    &super::host().table
}
sift_pg_base::host_table! {
TableHost;
rs_unsafe fn sift_rs_col_sketch_validate(
    n: u32,
    kll_flags: *const bool,
    k_vals: *const u16,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_tbl_vm_clear_ranges(
    rel: *mut c_void,
    ranges: *mut sift_table_f2::vm::state::VmClearRange,
    n: c_int,
);
rs_unsafe fn sift_tbl_vm_note_orphans(rel: *mut c_void);
c_unsafe fn sift_tbl_check_publication(rel: *mut c_void) -> bool;
rs_unsafe fn sift_tbl_decoded(rel: *mut c_void) -> bool;
rs_unsafe fn sift_par_cdview_attach(base: *const c_void, off: u32, tv: *mut c_void);
rs_unsafe fn sift_col_delta_walk_reverse(
    anchor: *const CSiftColDeltaAnchor,
    reader: *const CSiftColDeltaPageReader,
    visit: *mut c_void,
    arg: *mut c_void,
) -> *const c_char;
c_unsafe fn sift_col_delta_fold_gens(
    r: *mut c_void,
    e: *const c_void,
    p: *const c_void,
    np: c_int,
    hz: sift_pg_core::sys::common::CFullTransactionId,
    fs: bool,
    g: *mut u64,
    ng: c_int,
) -> c_int;
rs_unsafe fn sift_col_delta_gc(
    r: *mut c_void,
    p: u64,
    k: *const u8,
    fx: sift_pg_core::sys::common::CFullTransactionId,
) -> CSiftColDeltaGc;
rs_unsafe fn sift_col_delta_load_chain(
    r: *mut c_void,
    e: *const c_void,
    smv: u64,
    c: *mut crate::f2::manifest::col_delta_core::CSiftColDeltaChain,
) -> bool;
c_unsafe fn sift_col_delta_point(
    r: *mut c_void,
    p: u32,
    tv: *const c_void,
    v: u64,
    t: *mut crate::f2::manifest::col_delta_types::CSiftColDeltaTarget,
    o: *const c_void,
    c: *mut c_void,
);
rs_unsafe fn sift_col_delta_scan_attach(ds: *mut SiftColDeltaScanRs, e: *const c_void, gb: *mut c_void);
rs_unsafe fn sift_col_delta_scan_begin(
    r: *mut c_void,
    v: *mut c_void,
    cx: *mut c_void,
    pl: bool,
) -> *mut SiftColDeltaScanRs;
rs_unsafe fn sift_col_delta_scan_granule(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    p: *const c_void,
    g: u32,
) -> *const c_void;
c_unsafe fn sift_col_delta_stage_event(r: *mut c_void, st: *mut c_void, ev: c_int, sub: u32, par: u32);
rs_unsafe fn sift_col_delta_scan_set_attnums(ds: *mut SiftColDeltaScanRs, attnum_bloom: u64);
rs_unsafe fn sift_col_delta_scan_set_tail(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    tv: *const c_void,
    manifest_ver: u64,
);
c_unsafe fn sift_col_delta_scan_set_view(ds: *mut SiftColDeltaScanRs, view: *const c_void) -> *const c_void;
c_unsafe fn sift_f2_gcache_get(rel: *mut c_void, store: *mut c_void, pin: *mut c_void, g: u32) -> *mut c_void;
c_unsafe fn sift_tbl_f2_pending_index_head(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    snap: *mut c_void,
) -> *mut c_void;
c_unsafe fn sift_tbl_f2_predicate_scan(rel: *mut c_void, snap: *mut c_void);
c_unsafe fn sift_tbl_f2_vis_begin(v: *mut c_void, rel: *mut c_void, snap: *mut c_void);
c_unsafe fn sift_tbl_f2_vis_granule(v: *mut c_void, gb: *mut c_void, pdel: *const c_void, sel: *mut u64) -> u16;
c_unsafe fn sift_tbl_f2_vis_row(v: *mut c_void, gb: *mut c_void, row: u16, pdel: *const c_void) -> bool;
rs_unsafe fn sift_rs_tbl_blob_read(
    rel: *mut c_void,
    ref_bytes: *const c_char,
    ref_len: u32,
    dst_cx: *mut c_void,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_tbl_f2_schema_identities(
    schema: *const c_char,
    len: u64,
    n_out: *mut c_int,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_f2_gcache_get(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
    gb_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_f2_gcache_has(rel: *mut c_void, store: *mut c_void, pin: *mut c_void, g: u32) -> bool;
rs_unsafe fn sift_col_delta_load_chain_view(
    rel: *mut c_void,
    e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    tv_p: *const crate::f2::manifest::common::CSiftPartTailView,
    r: *const CSiftColDeltaPageReader,
    pr: *const CSiftColDeltaPrune,
    smv: u64,
    c: *mut crate::f2::manifest::col_delta_core::CSiftColDeltaChain,
    wo: *mut *const c_char,
    ro: *mut bool,
) -> bool;
rs_unsafe fn sift_col_delta_view_tail(
    v_p: *const crate::f2::storage::root::cache::CSiftPlanSnapshot,
    e_p: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
) -> *const crate::f2::manifest::common::CSiftPartTailView;
c_unsafe fn sift_col_delta_disk_reader(d: *mut CSiftColDeltaDiskReader) -> CSiftColDeltaPageReader;
c_unsafe fn sift_col_delta_ops_make(
    o: *mut CSiftColDeltaOps,
    c: *mut c_void,
    v: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
);
rs_unsafe fn sift_col_delta_patch_widened(
    gb_p: *const crate::f2::storage::store::types_scan::CSiftF2GranuleBuf,
    attnum: i16,
    scale: u8,
    isnull: *mut bool,
    s: *mut *const c_char,
    slen: *mut u32,
);
c_unsafe fn sift_vac_settle(
    r: *mut c_void,
    s: *mut c_void,
    c: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    o: sift_pg_core::sys::common::CFullTransactionId,
    rw: sift_pg_core::sys::common::CFullTransactionId,
    t: sift_pg_core::sys::common::CFullTransactionId,
    ag: bool,
    kd: bool,
    l: *mut u64,
) -> bool;
rs_unsafe fn row_pack_check_rs(
    rel: *mut c_void,
    part: *const c_void,
    nrows: u64,
) -> core::result::Result<(),SiftError>;
rs_unsafe fn sift_row_pack_cell(r: *const SiftRowPackRowC, col: c_int, cell: *mut SiftF2CellC) -> SiftRowPackCellC;
rs_unsafe fn sift_rs_row_pack_row(
    b: *const SiftRowPackBlkC,
    row: u32,
    row_out: *mut *mut SiftRowPackRowC,
    err: *mut SiftErrBuf,
) -> SiftStatus;
}
