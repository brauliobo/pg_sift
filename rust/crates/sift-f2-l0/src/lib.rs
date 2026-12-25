#![forbid(unsafe_code)]

//! Format 2.0–2.5 L0 Write Path, Sharded Slab Chains (`L0SD`), Hot-L0 Promotion,
//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails), Pending Deletes (`PDEL`),
//! Safe `RowBuf` & `GBuf`, Bulk Staged Builder (`LoserTree` + `P1Summary`), and
//! Unique Constraint Enforcement (`sift-f2-l0`).

pub mod batch_codec;
pub mod build_loser;
pub mod build_p1;
pub mod build_stage;
pub mod cluster;
pub mod del_route;
pub mod delvec;
pub mod delvec_algo;
pub mod delvec_codec;
pub mod delvec_io;
pub mod gbuf;
pub mod gbuf_algo;
pub mod l0_flush;
pub mod l0_hot;
pub mod l0_href;
pub mod l0_shard;
pub mod l0_stage;
pub mod l0_stage_algo;
pub mod l0_wire;
pub mod p1_observe;
pub mod pend_del;
pub mod proj_algo;
pub mod rowbuf;
pub mod rowbuf_algo;
pub mod scan_algo;
pub mod stage_slice;
pub mod uniq;
pub mod wire;

pub use batch_codec::{
    batch_tid_bounds, batch_tids, decode_batch, decode_batch_cols, encode_batches,
};
pub use build_loser::{LoserTree, MergeCursor, RowBufCursor, SIFT_STAGE_FANIN_CAP};
pub use build_p1::{
    BuildSharedCodecs, P1ColSummary, P1WorkerSummary, SIFT_P1_F8_SAMPLES, SIFT_P1_GLOBAL_BYTES_CAP,
    SIFT_P1_GLOBAL_DICT_CAP, SIFT_P1_INT_CARD_CAP, SIFT_P1_STR_SAMPLE_BYTES, SIFT_P1_STR_SAMPLES,
    merge_p1_summaries,
};
pub use build_stage::{
    BuildStageDel, BuildStageRun, BulkStageBuilder, EmittedPart, validate_emitted_part,
};
pub use cluster::{ClusterGate, cluster_rows, cluster_rows_gated, hilbert2d, morton2d, morton3d};
pub use del_route::{
    DelRouteDecision, SIFT_BULK_DEL_MIN, SIFT_L0_GRACE_PAGES, SlabDueState, decide_del_route,
    del_slab_hits, evaluate_slab_due, is_row_visible_dead, l0_grace_due,
};
pub use delvec::{
    DelVec, DvCoverage, DvCursor, DvGran, DvGranuleEntry, DvHeader, DvKind, DvMark, DvXmaxEntry,
    SIFT_DV_ARRAY_MAX, SIFT_DV_BITMAP_BYTES, SIFT_DV_COV_SIZE, SIFT_DV_DELTA_HDR_SIZE,
    SIFT_DV_DELTA_HDR32_SIZE, SIFT_DV_DELTA_MAGIC, SIFT_DV_DELTA_MAGIC32, SIFT_DV_DELTA_MAX_MARKS,
    SIFT_DV_DELTA_SETTLED, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_ALL_SETTLED, SIFT_DV_FLAG_DELTA_TAIL,
    SIFT_DV_FLAG_HAS_COV, SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_FLAG_RLE_XMAX, SIFT_DV_FLAG_SINGLE_XMAX,
    SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC, SIFT_DV_MASK_WORDS, SIFT_DV_VERSION_BASE, SIFT_DV_VERSION_V2,
    SIFT_DV_XMAX_SIZE, SIFT_DVG_KIND_MASK, SIFT_DVG_RLE_MAX_UNIQ, SIFT_DVG_RLE_XMAX,
    SIFT_DVG_SINGLE_XMAX,
};
pub use delvec_codec::{
    append_delta_tail, check_stream, check_v2_coverage, dv_base_crc, fold_delta_tail,
    v2_coverage_granule_dirty,
};
pub use delvec_io::{
    DvExtentRef, read_delvec, read_dv_stream, retire_dv_extent, try_append_dv_delta_in_place,
    write_dv_stream,
};
pub use gbuf::{GranuleBuf, PartPin, PinCache, SIFT_F2_POINT_READS};
pub use l0_flush::{L0FlushState, L0ScanOutput, dir_totals, l0_scan};
pub use l0_hot::{
    HotPromotionPolicy, HotSlotPin, L0HotTable, L0Route, SIFT_L0_HOT_PROBES, SIFT_L0_HOT_SLOTS,
    settle_hot_partition,
};
pub use l0_href::{
    href_add_to_page, href_chain_append, href_chain_read, href_format_page, href_page_room,
    href_seal_page, href_verify_and_read,
};
pub use l0_shard::{
    FsmL0Store, L0GcReq, L0GcResult, L0GroupCommit, L0ShardShm, SIFT_L0_GC_MAX_BATCH,
    SIFT_L0_GC_MAX_BYTES, SIFT_L0_GC_MAX_DELS, SIFT_L0_GC_SHARD_HEAPREF, SIFT_L0_GC_SHARD_MASK,
    dir_create, dir_promote, dir_read, shard_apply_batch,
};
pub use l0_stage::{StageBy, StageDel, StagePart, StagePartitionRange, StagedFlushUnit, TxnStage};
pub use l0_wire::{
    L0AppendOutcome, L0BatchHeader, L0HeapRef, L0ShardDirData, L0SlabPageHeader, L0Totals,
    SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_BATCH_ROW_COMPACT, SIFT_L0_COMPACT_HDR_SIZE,
    SIFT_L0_COMPACT_ROWS, SIFT_L0_DIR_HEAPREF, SIFT_L0_DIR_PD_PAGES, SIFT_L0_FLUSH_ASYNC,
    SIFT_L0_FLUSH_NONE, SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_QUEUED, SIFT_L0_FLUSH_RUNNING,
    SIFT_L0_FUSE_ROWS, SIFT_L0_HEAPREF_BATCH_MAX, SIFT_L0_HEAPREF_CAP, SIFT_L0_HEAPREF_HARD_PAGES,
    SIFT_L0_HEAPREF_HARD_ROWS, SIFT_L0_HEAPREF_MAX_PAGES, SIFT_L0_HREF_MIDTXN,
    SIFT_L0_HREF_UPDATE_NEW, SIFT_L0_HREF_WIRE_SIZE, SIFT_L0_MICRO_MIN, SIFT_L0_SHARD_ABS_MAX,
    SIFT_L0_SHARD_DIR_MAGIC, SIFT_L0_SHARD_DIR_SIZE, SIFT_L0_SLAB_ADAPT_MAX_PAGES,
    SIFT_L0_SLAB_FLUSH_ROWS, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC,
    SIFT_L0_SLAB_MAX_PAGES, SIFT_L0_SLAB_NOCRC_OPEN, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_ROOM,
    SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR, SIFT_L0_SLAB_WATCHDOG_PAGES,
    SIFT_XL_L0_APPEND_SIZE, append_batch_to_slab_page, format_batch_slab_page, format_dir_page,
    l0_slab_sum_ok, read_dir_from_page, seal_slab_page,
};
pub use pend_del::{
    PendDelIndex, PendDelPageHeader, PendDelRec, SIFT_PD_TID_MASK, SIFT_PD_TID_RUN,
    SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_FOLD_PAGES,
    SIFT_PEND_DEL_HDR_SIZE, SIFT_PEND_DEL_MAGIC, SIFT_PEND_DEL_PAGES_MASK,
    SIFT_PEND_DEL_PAGES_SHIFT, SIFT_PEND_DEL_PLAIN, SIFT_PEND_DEL_REC_SIZE, SIFT_PEND_DEL_REV,
    SIFT_PEND_DEL_SEALED, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_SHARD_DIR, SIFT_PEND_DEL_WAIT_INDEX,
    SIFT_PEND_DEL_WAIT_MASK, SIFT_PEND_DEL_WAIT_SLAB, SIFT_PEND_DEL_WAITING,
    SIFT_XL_PD_APPEND_SIZE, XlPdAppend, pd_apply_page, pd_chain_pages, pd_decode, pd_encode,
    pd_range_meta, pd_read_chain, pd_read_page, pd_set_chain_pages, pd_unpair, pd_write_chain,
    visible_pending_tids,
};
pub use rowbuf::{
    COLTAG_WIDE_BLOB, Cell, ColValues, ColumnBuf, ElementGroup, GranuleKeyRange, PartSpec, RowBuf,
    cmp_f8,
};
pub use uniq::{
    ConflictSource, SIFT_UNIQ_BLOOM_BLOCK_BITS, SIFT_UNIQ_BLOOM_BLOCK_BYTES,
    SIFT_UNIQ_BLOOM_BLOCK_WORDS, SIFT_UNIQ_BLOOM_BPK, SIFT_UNIQ_BLOOM_MAX_BYTES,
    SIFT_UNIQ_BLOOM_PROBES, SIFT_UNIQ_FILTER_HDR_SIZE, SIFT_UNIQ_FILTER_MAGIC,
    SIFT_UNIQ_FILTER_VERSION, SIFT_UNIQ_INLINE_MAX, SIFT_UNIQ_LEN_EXTERNAL, SIFT_UNIQ_SHM_STRIPES,
    SbbfUniqPrefilter, ShmUniqEntry, UniqChecker, UniqFilter, UniqFilterHdr, UniqKey,
    UniqPartProbe, UniqShmRegistry, UniqSlabFilter, UniqSlabProbe, UniqVerdict,
    build_slab_uniq_filter, uniq_bloom_nblocks, uniq_bloom_tag,
};
pub use wire::{
    BOOTSTRAP_XID, FIRST_NORMAL_XID, FROZEN_XID, INVALID_BLOCK_NO, INVALID_FULL_XID,
    INVALID_SUBXID, INVALID_XID, KeyBound, MvccSnapshot, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS,
    SIFT_BOUND_PAYLOAD, SIFT_BOUND_TID_MAX, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST,
    SIFT_KEY_ORDER_MAX, SIFT_L0_BOUNDS_HAS_KEYS, SIFT_L0_BOUNDS_VALID, SIFT_L0_BOUNDS_WIRE_SIZE,
    SiftL0Bounds, StaticXidOracle, XidOracle, XidStatus, fmix64, fxid_is_valid, get_varint,
    pack_tid, put_varint, tid_block, tid_block_bit, tid_offset, unzigzag, xid_is_normal,
    xid_is_valid, zigzag,
};
