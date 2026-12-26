//! Calls from the table code into the manifest layer.

#[cfg(feature = "host-pg")]
use crate::types::{
    CSiftColDeltaBatch, CSiftColDeltaCollector, CSiftColDeltaPartMap, CSiftColDeltaStage,
    CSiftF2Counts, CSiftFsmStats, CSiftManifestEdit, CSiftManifestWalk, CSiftPartTailView,
    CSiftSourceCursor, CSiftSourcePage, CSiftStructRead, CSiftTailShrinkResult, CSiftXlPartTailSet,
    CSiftXlog, SiftF2PartitionFn,
};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

use super::host;

host_table! {
manifest_b ManifestBHost;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_delta_stage_part_bytes(
    st: *const CSiftColDeltaStage,
    part_id: u64,
) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_delta_stage_promote_sub(
    st: *mut CSiftColDeltaStage,
    sub: u32,
    parent: u32,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_delta_stage_release(
    st: *mut CSiftColDeltaStage,
    i: c_int,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_cddir_handle_error(
    rel: *mut c_void,
    cd: *const sift_f2_manifest::wire::SiftColDeltaAnchor,
    part_id: u32,
    snap_ver: u64,
    dir_blks: *mut u32,
    why: *const c_char,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_inspect_partitions(
    rel: *mut c_void,
    read_lists: bool,
    visit: Option<SiftF2PartitionFn>,
    arg: *mut c_void,
) -> CSiftF2Counts;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_blk_read_try(
    rel: *mut c_void,
    blk: u32,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_buf_blkno(buf: i32) -> u32;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_buf_page(buf: i32) -> *mut u8;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_buf_unlock_release(buf: i32);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_col_meta_lock_try(
    rel: *mut c_void,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_col_meta_read_try(
    rel: *mut c_void,
    out_meta: *mut sift_f2_manifest::wire::SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_page_expect_try(
    rel: *mut c_void,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_rel_needs_wal(rel: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_xlog_finish_try(
    x: *mut CSiftXlog,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_xlog_register_try(
    x: *mut CSiftXlog,
    buf: i32,
    flags: c_int,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_f2_pg_xlog_start_try(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_f2_vacuum_progress_begin(rel: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_vacuum_progress_dead(ids: u64, bytes: u64, max_bytes: u64, cycles: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_vacuum_progress_end();
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_vacuum_progress_indexes(nindexes: c_int, processed: c_int);
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_vacuum_progress_phase(phase: c_int);
#[cfg(feature = "host-pg")]
c_safe fn sift_f2_vacuum_progress_scanned(done: c_int, nunits: c_int);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_alloc(rel: *mut c_void, nblocks: u32) -> CSiftExtent;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_alloc_meta_page(rel: *mut c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_alloc_stream(
    rel: *mut c_void,
    nblocks: u64,
    out: *mut CSiftExtent,
    max: c_int,
) -> c_int;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_fsm_cache_discard_rel(rel: *mut c_void);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_fsm_meta_has_spare(rel: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_note_orphans(loc: *const CRelFileLocator);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_reclaim(rel: *mut c_void) -> u64;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_fsm_reclaim_exclusive(rel: *mut c_void, keep_empty: bool) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_release_quiet(
    rel: *mut c_void,
    ext: *const CSiftExtent,
    n: c_int,
    safexid: u64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_fsm_stats_fast(rel: *mut c_void) -> CSiftFsmStats;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_fsm_tail_shrink(
    rel: *mut c_void,
    relocated: bool,
) -> CSiftTailShrinkResult;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_batch_expect(
    batch: *mut c_void,
    input: *const sift_f2_manifest::wire::SiftPartDesc,
    dv_len: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_batch_put(
    b: *mut c_void,
    part: *const sift_f2_manifest::wire::SiftPartDesc,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_batch_retire(
    batch: *mut c_void,
    ext: *const CSiftExtent,
    n: i32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_commit(
    rel: *mut c_void,
    edit: *const CSiftManifestEdit,
) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_read_col_delta(
    rel: *mut c_void,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
) -> sift_f2_manifest::wire::SiftColDeltaAnchor;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_walk_close(walk: *mut CSiftManifestWalk);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_walk_open(
    read: *const CSiftStructRead,
) -> CSiftManifestWalk;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_manifest_walk_partitions(
    walk: *const CSiftManifestWalk,
    visit_cb: *const c_void,
    arg: *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_mf_pg_page_expect_snap_try(
    rel: *mut c_void,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    snap_ver: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_page_init_part(page: *mut u8, ptype: u32, generation: u64, part_id: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_page_seal(page: *mut u8);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_page_sum_ok(page: *const u8) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_tail_apply(page: *mut u8, rec: *const CSiftXlPartTailSet);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_part_tail_commit_heads(
    rel: *mut c_void,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    edit: *const CSiftManifestEdit,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_part_tail_page_check(
    rel: *mut c_void,
    page: *const c_char,
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
) -> *const c_char;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_part_tail_read_chain(
    rel: *mut c_void,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: *mut CSiftPartTailView,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_part_tail_read_chain_at(
    read: *const CSiftStructRead,
    entry: *mut sift_f2_manifest::wire::SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: *mut CSiftPartTailView,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_part_tail_read_current(
    read: *const CSiftStructRead,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    out: *mut CSiftPartTailView,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_r3_lru_hold(owner: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_batch_add(
    b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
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
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_collect_page_by_gen(
    page: *const u8,
    from_used: u32,
    to_used: u32,
    ops: *const c_void,
    for_gen: *const c_void,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_collector_new(
    out: *mut *mut CSiftColDeltaCollector,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_page_cut(
    page: *const u8,
    from_used: u32,
    part_gen: u64,
    keep: *const c_void,
    ctx: *mut c_void,
    out_cut: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_page_summary(
    page: *const u8,
    seen: *mut CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_part_map_take(
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
    out: *mut *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_stage_by_part(
    st: *const CSiftColDeltaStage,
    pressure: bool,
    nlive: *mut c_int,
    out_ord: *mut *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_rs_col_delta_stage_release(
    st: *mut CSiftColDeltaStage,
    i: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_source_begin(
    cursor: *mut CSiftSourceCursor,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_source_close(cursor: *mut CSiftSourceCursor);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_source_next(
    rel: *mut c_void,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    cursor: *mut CSiftSourceCursor,
    page: *mut CSiftSourcePage,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_standby_recycled(
    rel: *mut c_void,
    blk: u32,
    stamp: u64,
    snap_manifest_ver: u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_f2_manifest_now(index: *mut c_void) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_xlog_catch_release(x: *mut CSiftXlog, holdoff: u32, extra: i32);
#[cfg(feature = "host-pg")]
rs_safe fn struct_read_end_inner(read: &CSiftStructRead);
#[cfg(feature = "host-pg")]
rs_safe fn struct_read_push_inner(
    rel: *mut c_void,
    read: &mut CSiftStructRead,
    hold_meta: bool,
) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn xlog_done_inner(x: &mut CSiftXlog) -> Result<(), sift_host::SiftError>;
}
