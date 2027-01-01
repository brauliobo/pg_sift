use super::TableTrace;
use crate::types::{
    CSiftColDeltaBatch, CSiftColDeltaCollector, CSiftColDeltaPartMap, CSiftColDeltaStage, CSiftF2Counts, CSiftFsmStats,
    CSiftManifestEdit, CSiftManifestWalk, CSiftPartTailView, CSiftSourceCursor, CSiftSourcePage, CSiftStructRead,
    CSiftTailShrinkResult, CSiftXlPartTailSet, CSiftXlog, SiftF2PartitionFn,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::handles::SiftManifestBatch;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
host_table! {
manifest_b ManifestBHost;
rs_unsafe fn sift_col_delta_stage_part_bytes(st: *const CSiftColDeltaStage, part_id: u64) -> u64;
rs_unsafe fn sift_col_delta_stage_promote_sub(st: &mut CSiftColDeltaStage, sub: u32, parent: u32);
rs_unsafe fn sift_col_delta_stage_release(st: *mut CSiftColDeltaStage, i: c_int);
rs_unsafe fn sift_f2_cddir_handle_error(
    rel: &HostRel,
    cd: *const sift_f2_manifest::wire::SiftColDeltaAnchor,
    part_id: u32,
    snap_ver: u64,
    dir_blks: *mut u32,
    why: *const c_char,
);
rs_unsafe fn sift_f2_inspect_partitions(
    rel: &HostRel,
    read_lists: bool,
    visit: Option<SiftF2PartitionFn>,
    arg: *mut c_void,
) -> CSiftF2Counts;
rs_try fn sift_f2_pg_blk_read_try(
    rel: &HostRel,
    blk: u32,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8);
rs_unsafe fn sift_f2_pg_buf_blkno(buf: i32) -> u32;
rs_unsafe fn sift_f2_pg_buf_page(buf: i32) -> *mut u8;
rs_unsafe fn sift_f2_pg_buf_unlock_release(buf: i32);
rs_try fn sift_f2_pg_col_meta_lock_try(
    rel: &HostRel,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8);
rs_unsafe fn sift_f2_pg_col_meta_read_try(
    rel: &HostRel,
    out_meta: *mut sift_f2_manifest::wire::SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_f2_pg_page_expect_try(
    rel: &HostRel,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32) -> Result<(), sift_host::SiftError>;
rs_safe fn sift_f2_pg_rel_needs_wal(rel: &HostRel) -> bool;
rs_try fn sift_f2_pg_xlog_finish_try(x: *mut CSiftXlog);
rs_unsafe fn sift_f2_pg_xlog_register_try(
    x: *mut CSiftXlog,
    buf: i32,
    flags: c_int,
    out_page: *mut *mut u8) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_f2_pg_xlog_start_try(rel: Option<&HostRel>,
    x: *mut CSiftXlog) -> Result<(), sift_host::SiftError>;
rs_safe fn sift_f2_say_table_vacuum(
    trace: &TableTrace,
    rel: &HostRel,
    removed: u64,
    batches: u32,
    live: u64,
    dead_not_removable: u64,
) -> Result<(), sift_host::SiftError>;
rs_safe fn sift_f2_table_trace_begin(rel: &HostRel) -> Result<TableTrace, sift_host::SiftError>;
rs_unsafe fn sift_fsm_alloc(rel: &HostRel, nblocks: u32) -> CSiftExtent;
c_unsafe fn sift_fsm_alloc_meta_page(rel: &HostRel) -> u32;
c_unsafe fn sift_fsm_alloc_stream(
    rel: *mut HostRel,
    nblocks: u64,
    out: *mut CSiftExtent,
    max: c_int,
) -> c_int;
rs_safe fn sift_fsm_cache_discard_rel(rel: &HostRel);
rs_safe fn sift_fsm_meta_has_spare(rel: &HostRel) -> bool;
c_safe fn sift_fsm_note_orphans(loc: &CRelFileLocator);
rs_unsafe fn sift_fsm_reclaim(rel: &HostRel) -> u64;
rs_unsafe fn sift_fsm_reclaim_exclusive(rel: &HostRel, keep_empty: bool) -> u64;
rs_unsafe fn sift_fsm_release_quiet(
    rel: Option<&HostRel>,
    ext: *const CSiftExtent,
    n: c_int,
    safexid: u64,
);
rs_unsafe fn sift_fsm_stats_fast(rel: &HostRel) -> CSiftFsmStats;
rs_unsafe fn sift_fsm_tail_shrink(rel: &HostRel, relocated: bool) -> CSiftTailShrinkResult;
rs_unsafe fn sift_manifest_batch_expect(
    batch: *mut SiftManifestBatch,
    input: *const sift_f2_manifest::wire::SiftPartDesc,
    dv_len: u32,
);
rs_unsafe fn sift_manifest_batch_put(b: *mut sift_abi::handles::SiftManifestBatch, part: *const sift_f2_manifest::wire::SiftPartDesc);
rs_unsafe fn sift_manifest_batch_retire(batch: *mut SiftManifestBatch, ext: *const CSiftExtent, n: i32);
c_unsafe fn sift_manifest_commit(rel: *mut HostRel, edit: *const CSiftManifestEdit) -> u64;
rs_unsafe fn sift_manifest_read_col_delta(
    rel: &HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
) -> sift_f2_manifest::wire::SiftColDeltaAnchor;
c_unsafe fn sift_manifest_walk_close(walk: *mut CSiftManifestWalk);
c_unsafe fn sift_manifest_walk_open(read: *const CSiftStructRead) -> CSiftManifestWalk;
c_unsafe fn sift_manifest_walk_partitions(
    walk: *const CSiftManifestWalk,
    visit_cb: crate::types::ManifestPartVisit,
    arg: *mut c_void,
) -> bool;
rs_try fn sift_mf_pg_page_expect_snap_try(
    rel: *mut HostRel,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    snap_ver: u64);
rs_unsafe fn sift_part_tail_apply(page: *mut u8, rec: *const CSiftXlPartTailSet);
rs_unsafe fn sift_part_tail_commit_heads(
    rel: &HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: *const CSiftManifestEdit,
);
rs_unsafe fn sift_part_tail_page_check(
    rel: &HostRel,
    page: *const c_char,
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
) -> *const c_char;
rs_unsafe fn sift_part_tail_read_chain(
    rel: &HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: *mut CSiftPartTailView,
) -> bool;
rs_unsafe fn sift_part_tail_read_chain_at(
    read: *const CSiftStructRead,
    entry: *mut sift_f2_manifest::wire::SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: *mut CSiftPartTailView,
) -> bool;
rs_unsafe fn sift_part_tail_read_current(
    read: *const CSiftStructRead,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    out: *mut CSiftPartTailView,
) -> bool;
rs_unsafe fn sift_r3_lru_hold(owner: *mut c_void);
rs_unsafe fn sift_rs_col_delta_batch_add(b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_col_delta_collect_page(
    c: *mut CSiftColDeltaCollector,
    page: *const u8,
    from_used: u32,
    to_used: u32,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    ops: *const c_void,
    why: *mut *const c_char,
    out_ok: *mut bool) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_col_delta_collect_page_by_gen(
    page: *const u8,
    from_used: u32,
    to_used: u32,
    ops: *const c_void,
    with_collector: &mut dyn FnMut(
        u64,
        u32,
        &mut dyn FnMut(&mut CSiftColDeltaCollector) -> Result<(), sift_host::SiftError>,
    ) -> Result<(), sift_host::SiftError>) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_col_delta_collector_new(
    out: *mut *mut CSiftColDeltaCollector) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_col_delta_page_cut(
    page: *const u8,
    from_used: u32,
    part_gen: u64,
    keep: &mut dyn FnMut(u32) -> Result<bool, sift_host::SiftError>,
    out_cut: *mut u32) -> Result<(), sift_host::SiftError>;
c_unsafe fn sift_rs_col_delta_page_summary(
    page: *const u8,
    seen: *mut CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_rs_col_delta_part_map_free(
    m: *mut crate::types::CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_rs_col_delta_part_map_unref(
    map: *mut crate::types::CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_col_delta_part_map_take(
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
    out: *mut *mut CSiftColDeltaPartMap) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_col_delta_stage_by_part(stage: &CSiftColDeltaStage,pressure:bool)->Result<Vec<c_int>,sift_host::SiftError>;
rs_unsafe fn sift_rs_col_delta_stage_release(st: *mut CSiftColDeltaStage,
    i: c_int) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_source_begin(
    cursor: *mut CSiftSourceCursor,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
);
rs_unsafe fn sift_source_close(cursor: *mut CSiftSourceCursor);
c_unsafe fn sift_source_next(
    rel: *mut HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> bool;
rs_unsafe fn sift_standby_recycled(
    rel: &HostRel,
    blk: u32,
    stamp: u64,
    snap_manifest_ver: u64,
) -> bool;
c_unsafe fn sift_vis_f2_manifest_now(index: *mut HostRel) -> u64;
c_unsafe fn sift_xlog_catch_release(x: *mut CSiftXlog, holdoff: u32, extra: i32);
rs_safe fn struct_read_end_inner(read: &CSiftStructRead);
rs_safe fn struct_read_push_inner(
    rel: &HostRel,
    read: &mut CSiftStructRead,
    hold_meta: bool,
) -> Result<(), sift_host::SiftError>;
rs_safe fn xlog_done_inner(x: &mut CSiftXlog) -> Result<(), sift_host::SiftError>;
}
