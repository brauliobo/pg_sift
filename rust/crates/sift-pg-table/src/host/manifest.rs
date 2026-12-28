use crate::types::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCol, CSiftColDeltaCollector,
    CSiftColDeltaGranMap, CSiftColDeltaLast, CSiftColDeltaMove, CSiftColDeltaPartMap,
    CSiftColDeltaPatchIter, CSiftColDeltaPolicyIn, CSiftColDeltaRecs, CSiftColDeltaRun,
    CSiftColDeltaStage, CSiftColDeltaTarget, CSiftColDeltaVerdict, CSiftNewPageLog,
    CSiftPartTailView, CSiftStageColDelta, SiftCdGroupCellFn,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CSiftExtent;
use sift_abi::handles::{SiftBulkRun, SiftPartBulkWriter};
use sift_abi::{HostMemCtx, HostRel};
host_table! {
manifest ManifestHost;
rs_safe fn blk_new_inner(rel: *mut HostRel, blk: u32) -> Result<i32, sift_host::SiftError>;
rs_safe fn collect_range_inner(
    rel: *mut HostRel,
    root_blk: u32,
    root_level: u16,
    lo: Option<&sift_f2_manifest::bounds::BoundBytes>,
    hi: Option<&sift_f2_manifest::bounds::BoundBytes>,
    pack_only: bool,
) -> Result<(Vec<sift_f2_manifest::wire::SiftPartitionEntry>, i32), sift_host::SiftError>;
rs_safe fn entry_current_inner(
    rel: *mut HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    version: u64,
    ver_out: *mut u64,
) -> Result<bool, sift_host::SiftError>;
rs_safe fn find_key_ver_inner(
    rel: *mut HostRel,
    key: Option<&sift_f2_manifest::bounds::BoundBytes>,
    record_route_stats: bool,
) -> Result<(u64, sift_f2_manifest::wire::SiftPartitionEntry), sift_host::SiftError>;
rs_safe fn new_gen_inner(rel: *mut HostRel, n: u32) -> Result<u64, sift_host::SiftError>;
rs_safe fn newlog_end_inner(nl: &mut CSiftNewPageLog) -> Result<(), sift_host::SiftError>;
rs_safe fn newlog_page_inner(
    nl: &mut CSiftNewPageLog,
    blk: u32,
) -> Result<*mut u8, sift_host::SiftError>;
rs_safe fn part_tail_read_captured_inner(
    rel: *mut HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
    ver: u64,
    out: &mut CSiftPartTailView,
) -> Result<(), sift_host::SiftError>;
rs_safe fn part_tail_read_chain_inner(
    rel: *mut HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: &mut CSiftPartTailView,
) -> Result<bool, sift_host::SiftError>;
rs_safe fn part_tail_read_inner(
    rel: *mut HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
    out: &mut CSiftPartTailView,
) -> Result<(), sift_host::SiftError>;
rs_unsafe fn patch_next(
    it: &mut CSiftColDeltaPatchIter,
) -> *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
rs_safe fn read_col_delta_inner(
    rel: *mut HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
) -> Result<sift_f2_manifest::wire::SiftColDeltaAnchor, sift_host::SiftError>;
rs_safe fn read_dir_buf(rel: *mut HostRel, blk: u32, level: u16) -> Result<[u8; sift_f2_wire::page::BLCKSZ], sift_host::SiftError>;
rs_safe fn read_parts_vec(
    rel: *mut HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
    left: Option<&mut i32>,
    out_blocks: Option<&mut Vec<u32>>,
    out_pages: Option<&mut i32>,
    out_anchor: Option<&mut sift_f2_manifest::wire::SiftColDeltaAnchor>,
) -> Result<Option<Vec<sift_f2_manifest::wire::SiftPartDesc>>, sift_host::SiftError>;
rs_unsafe fn sift_bulk_abort(w: *mut SiftPartBulkWriter, holdoff: u32);
rs_unsafe fn sift_bulk_begin(w: *mut SiftPartBulkWriter, rel: *mut HostRel);
rs_unsafe fn sift_bulk_end(w: *mut SiftPartBulkWriter) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_bulk_extend(rel: *mut HostRel, ext: *const CSiftExtent, next: c_int) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_bulk_page(w: *mut SiftPartBulkWriter, blk: u32) -> Result<*mut u8, sift_host::SiftError>;
rs_unsafe fn sift_bulk_run_abort(run: *mut SiftBulkRun);
rs_unsafe fn sift_bulk_run_begin(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> Result<*mut c_void, sift_host::SiftError>;
rs_unsafe fn sift_bulk_run_end(run: *mut SiftBulkRun) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_bulk_run_fresh(run: *const SiftBulkRun, blk: u32) -> bool;
rs_unsafe fn sift_bulk_run_page(run: *mut SiftBulkRun) -> Result<*mut u8, sift_host::SiftError>;
rs_unsafe fn sift_bulk_run_write(run: *mut SiftBulkRun, blk: u32, page: *mut u8) -> Result<(), sift_host::SiftError>;
c_unsafe fn sift_cdi_walk_group(
    p: *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
    fn_ptr: SiftCdGroupCellFn,
    ctx: *mut c_void,
);
rs_unsafe fn sift_col_delta_admit(in_: *const CSiftColDeltaPolicyIn) -> c_int;
rs_unsafe fn sift_col_delta_apply_cells(
    cells: *mut c_void,
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
);
c_unsafe fn sift_col_delta_batch_add(b: *mut CSiftColDeltaBatch, next: u64, rec: *const u8);
c_unsafe fn sift_col_delta_batch_free(b: *mut CSiftColDeltaBatch);
rs_unsafe fn sift_col_delta_batch_split(
    b: *mut CSiftColDeltaBatch,
    room: u32,
    next: u64,
    head: *mut CSiftColDeltaBatch,
);
c_unsafe fn sift_col_delta_build_part_map(chain: *mut CSiftColDeltaChain, part_gen: u64, ngranules: u32, ops: *const sift_abi::handles::SiftColDeltaOps, why: *mut *const core::ffi::c_char, observer: *const sift_abi::handles::SiftColDeltaMapObserver) -> *mut CSiftColDeltaPartMap;
c_unsafe fn sift_col_delta_chain_append(w: *const sift_abi::handles::SiftColDeltaWriter, a: *mut sift_f2_manifest::wire::SiftColDeltaAnchor, b: *mut CSiftColDeltaBatch, next: u64, max_pages: u32) -> u32;
c_unsafe fn sift_col_delta_chain_free(c: *mut CSiftColDeltaChain);
rs_unsafe fn sift_col_delta_chain_read_pruned(
    anchor: *const sift_f2_manifest::wire::SiftColDeltaAnchor,
    reader: *const c_void,
    prune: *const c_void,
    out: *mut CSiftColDeltaChain,
) -> *const c_char;
rs_unsafe fn sift_col_delta_check_link(page: *const u8, depth: c_int, prev: u32) -> *const c_char;
rs_unsafe fn sift_col_delta_collect_record(
    c: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
);
rs_unsafe fn sift_col_delta_collected(c: *const CSiftColDeltaCollector) -> u64;
rs_unsafe fn sift_col_delta_collector_free(c: *mut CSiftColDeltaCollector);
rs_safe fn sift_col_delta_collector_new() -> *mut CSiftColDeltaCollector;
rs_unsafe fn sift_col_delta_collector_page(c: *mut CSiftColDeltaCollector, depth: u16);
rs_unsafe fn sift_col_delta_collector_set_cut(c: *mut CSiftColDeltaCollector, cut: u64);
c_unsafe fn sift_col_delta_decode_col(
    p: *const u8,
    end: *const u8,
    out: *mut sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
) -> *const u8;
c_unsafe fn sift_col_delta_decode_move(
    it: *const CSiftColDeltaRecs,
    rec: *const u8,
    h: *const sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
    out: *mut CSiftColDeltaMove,
) -> bool;
c_unsafe fn sift_col_delta_encode(
    dst: *mut u8,
    cap: u32,
    t: *const CSiftColDeltaTarget,
    xmin: u32,
    cid: u32,
    flags: u8,
    cols: *const CSiftColDeltaCol,
    ncols: c_int,
) -> u32;
rs_unsafe fn sift_col_delta_find_row(
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
    row: u16,
) -> *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
c_unsafe fn sift_col_delta_gran_map(
    m: *const CSiftColDeltaPartMap,
    granule_id: u32,
) -> *const CSiftColDeltaGranMap;
rs_unsafe fn sift_col_delta_judge(
    loc: *const c_void,
    tid: u64,
    cid: u32,
    last: *const CSiftColDeltaLast,
    ops: *const c_void,
) -> CSiftColDeltaVerdict;
rs_unsafe fn sift_col_delta_page_append(page: *mut u8, b: *const CSiftColDeltaBatch) -> bool;
c_unsafe fn sift_col_delta_page_check(page: *const u8) -> *const c_char;
rs_unsafe fn sift_col_delta_page_init(
    page: *mut u8,
    pgen: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
);
rs_unsafe fn sift_col_delta_part_map_context(cx: *mut HostMemCtx) -> *mut HostMemCtx;
rs_unsafe fn sift_col_delta_part_map_hold_in(cx: *mut HostMemCtx, map: *mut CSiftColDeltaPartMap);
rs_unsafe fn sift_col_delta_part_map_merge(
    old: *mut CSiftColDeltaPartMap,
    old_goes: bool,
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> *mut CSiftColDeltaPartMap;
rs_unsafe fn sift_col_delta_part_map_share(
    map_cx: *mut HostMemCtx,
    map: *mut CSiftColDeltaPartMap,
) -> *mut CSiftColDeltaPartMap;
c_unsafe fn sift_col_delta_patches_all(
    it: *mut CSiftColDeltaPatchIter,
    gm: *const CSiftColDeltaGranMap,
);
c_unsafe fn sift_col_delta_patches_of(
    it: *mut CSiftColDeltaPatchIter,
    gm: *const CSiftColDeltaGranMap,
    attnum: i16,
);
rs_unsafe fn sift_col_delta_payload_bytes(cols: *const CSiftColDeltaCol, ncols: c_int) -> u32;
c_unsafe fn sift_col_delta_rec_check(rec: *const u8, avail: u32) -> *const c_char;
c_unsafe fn sift_col_delta_rec_rows(rec: *const u8) -> u32;
c_unsafe fn sift_col_delta_recs_init(it: *mut CSiftColDeltaRecs, p: *const u8, end: *const u8);
c_unsafe fn sift_col_delta_recs_init_hdrs(
    it: *mut CSiftColDeltaRecs,
    p: *const u8,
    end: *const u8,
);
c_unsafe fn sift_col_delta_recs_next(
    it: *mut CSiftColDeltaRecs,
    rec: *mut *const u8,
    h: *mut sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
) -> bool;
c_unsafe fn sift_col_delta_run_feed(
    r: *mut CSiftColDeltaRun,
    rec: *const u8,
    out: *mut u8,
) -> u32;
c_unsafe fn sift_col_delta_run_init(r: *mut CSiftColDeltaRun);
rs_unsafe fn sift_col_delta_stage_add(
    st: *mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
) -> *mut CSiftStageColDelta;
rs_unsafe fn sift_col_delta_stage_book(
    st: *mut CSiftColDeltaStage,
    it: *const CSiftStageColDelta,
    bytes: i64,
    items: c_int,
);
rs_unsafe fn sift_col_delta_stage_coalesce(st: *mut CSiftColDeltaStage) -> i32;
rs_unsafe fn sift_col_delta_stage_compact(st: *mut CSiftColDeltaStage);
rs_unsafe fn sift_col_delta_stage_drop_sub(st: *mut CSiftColDeltaStage, sub: u32);
rs_unsafe fn sift_col_delta_stage_free(st: *mut CSiftColDeltaStage);
c_unsafe fn sift_col_delta_stage_holds_in(stage: *const c_void, lo: u64, hi: u64) -> bool;
rs_unsafe fn sift_col_delta_stage_normalize_top(st: *mut CSiftColDeltaStage, top_xid: u32);
}
