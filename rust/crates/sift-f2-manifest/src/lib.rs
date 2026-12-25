#![forbid(unsafe_code)]

//! Format 2.0–2.5 Manifest (`sift-f2-manifest`): Block 0 metapage and inline
//! summary cache (`MINL`), 4-level CoW `PartDir` (`PDIR`) / `PartList` (`PLST`)
//! with Format 2.1 append-only delta log pages, mutable `PartTail` (`PTAL` ver 1/2)
//! and tail relocation, `ScopeDir` (`SCPD`), `TierDir` (`TRDR`/`TRDI`) CoW B+tree
//! with TTL policy, `PackOwners` (`POWN`) radix tree, `ColDelta`/`ColDeltaDir`
//! (`CDLT`/`CDDR` ver 1/2) overlay and remap, `KeyJournal` (`KJRN` ver 1/2),
//! `ChainReader`/`ChainWriter`, `ExtentReadStream`, `ManifestCache`,
//! `UnitQueue`, `BlockWalk`, and `sift.check()` structural verification.

pub mod batch_ops;
pub mod block_walk;
pub mod block_walk_ops;
pub mod bounds;
pub mod cache;
pub mod check;
pub mod col_delta;
pub mod edit_ops;
pub mod inspect_ops;
pub mod io;
pub mod journal;
pub mod le;
pub mod manifest;
pub mod meta;
pub mod owners;
pub mod owners_ops;
pub mod part_tail;
pub mod partdir;
pub mod partlist;
pub mod partlist_stream;
pub mod plan_cache;
pub mod scopedir;
pub mod tierdir;
pub mod tree_tail_ops;
pub mod vm_page;
pub mod wire;

pub use block_walk::{
    BlockKind, BlockWalk, BlockWalkOptions, WalkedExtent, dedup_sorted_blocks, mark_pool_seen,
};
pub use bounds::{
    BoundBytes, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_BOUND_TID_MAX,
    SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX, SiftBound, SiftComp, ZERO_BOUND,
    bound_cmp, bound_contains, bound_inf, bound_overlaps, time_meets,
};
pub use cache::{CachedPartList, ManifestCache, ManifestCacheStats, ManifestSnapshot};
pub use check::{
    CheckOptions, CheckReport, InspectReport, check_manifest, check_manifest_directory,
    inspect_manifest,
};
pub use col_delta::{
    ColDeltaChain, ColDeltaGranMap, ColDeltaPartMap, ColDeltaPatch, ColDeltaPrune, ColDeltaRecord,
    ColDeltaValue, DecodedColDeltaDirPage, DecodedColDeltaPage, SIFT_CD_ATT_TID_REMAP,
    SIFT_CDD_FLAG_HAS_BATCH, SIFT_CDD_FLAG_HAS_BLOB, SIFT_CDD_FLAG_TID_ONLY, SIFT_CDDIR_CHAIN_MASK,
    SIFT_CDDIR_ENTRY_SIZE, SIFT_CDDIR_FLAT_PAGES, SIFT_CDDIR_HDR_SIZE, SIFT_CDDIR_MAGIC,
    SIFT_CDDIR_MAX_ENTRIES, SIFT_CDDIR_VER_BASE, SIFT_CDDIR_VER_V2, SIFT_COL_DELTA_HDR_SIZE,
    SIFT_COL_DELTA_MAGIC, SIFT_COL_DELTA_VERSION, SiftColDeltaColHdr, SiftColDeltaDirEntry,
    SiftColDeltaDirHdr, SiftColDeltaEntryHdr, SiftColDeltaPageData, append_col_delta_page,
    cd_att_bit, cd_chain_mask, cd_part_bit, cd_tid_bit, decode_col_delta_dir_page,
    decode_col_delta_page, format_col_delta_dir_page, format_col_delta_page, read_col_delta_chain,
    remap_col_delta_records,
};
pub use io::{
    ChainReadSpec, ChainReader, ChainWriter, ExtentReadStream, SIFT_UNIT_QUEUE_BYTES, SiftBlockReq,
    SiftCopySlice, SiftIoBufMeta, SiftIoMode, UnitQueue, read_checked_page,
};
pub use journal::{
    DecodedKeyJrnlSlot, KeyJrnlSlotEntries, SIFT_KJ_CAP, SIFT_KJ_DOM_ENTITY, SIFT_KJ_EDIT_SIZE,
    SIFT_KJ_FL_AFTER, SIFT_KJ_FL_BEFORE, SIFT_KJ_HDR_EMPTY, SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC,
    SIFT_KJ_OP_UPDATE, SIFT_KJ_REC_SIZE, SIFT_KJ_SLOTS, SIFT_KJ_V2_CAP, SIFT_KJ_VERSION_LEGACY,
    SIFT_KJ_VERSION_V2, SiftKeyJrnlEdit, SiftKeyJrnlHeader, SiftKeyJrnlPageHdr, SiftKeyJrnlRec,
    SiftKeyJrnlSummary, append_journal_edits, check_key_journal, create_key_journal,
    query_journal_dirty_keys, read_journal_header, read_journal_slot, trim_key_journal,
};
pub use manifest::edit::{
    AppliedPartUpdate, DropPartsOutcome, apply_part_updates_in_place, check_expected_part,
    check_part_in_partition, drop_parts_from_slice, merge_partition_bounds,
    merge_preserved_part_flags, split_partition_entry,
};
pub use manifest::{CommitResult, ManifestEdit, ManifestEngine, PartEditBatch};
pub use meta::{MetaPage, WriteFormatPolicy};
pub use owners::{
    OWNER_FANOUT, OWNER_LEAVES, OWNER_MAGIC, OWNER_NODE_HDR_SIZE, OWNER_NODE_SIZE,
    OWNER_ROOT_FANOUT, OwnerEdit, OwnerNode, OwnerRef, OwnerUpdateResult, apply_owner_edits,
    format_owner_node, owner_child_index, owner_entry_size, owner_node_size, owner_prefix_of,
    read_owner_node, trimmed_owner_node_used, validate_owner_node_buf, walk_owner_tree,
};
pub use part_tail::{
    PartTailView, alloc_and_write_part_tail, decode_part_tail_page, format_part_tail_page,
    l0_bounds_contains, l0_bounds_widen, read_part_tail, relocate_part_tail,
    update_part_tail_in_place, validate_part_tail_payload, widen_part_tail_l0_bounds,
};
pub use partdir::{
    ManifestRead, ManifestRoute, PartDirCaps, PartDirPage, PartDirWriteResult,
    build_initial_partdir_root, build_partdir_tree, collect_all_partdir_blocks,
    cow_update_single_entry, dedup_sorted_leaves, dir_pack_count_from_page, find_key_at,
    format_partdir_interior, format_partdir_leaf, int_search, leaf_search, read_partdir_page,
    read_range, validate_partdir_page_buf,
};
pub use partlist::{
    PartListRead, decode_checkpoint_parts_from_page, decode_partlist_anchor,
    decode_partlist_anchor_from_page, delta_body_bytes, delta_fits, fold_add, fold_entry,
    format_partlist_checkpoint_page, format_partlist_delta_page, peek_partlist_head, read_partlist,
    write_partlist_checkpoint, write_partlist_delta,
};
pub use plan_cache::{
    CtxAction, CtxId, PlanCardLifecycle, RetireResult, SnapId, SnapViewState, UnpinResult,
};
pub use scopedir::{
    ScopeDirRead, ScopeDirWriteResult, format_scope_dir_page, merge_scope_refs, read_scope_dir,
    scope_dir_has_blocks_from, write_scope_dir,
};
pub use tierdir::{
    TierDirCaps, TierDirPage, TierDirRead, TierDirWriteResult, TierOp, TtlPlan, TtlVerdict,
    apply_tier_ops, check_tier_refs, classify_ttl, expire_tier_ref, find_tier, find_tier_batch,
    format_tier_interior, format_tier_leaf, part_is_settled, plan_ttl, read_tier_dir,
    read_tier_page, ttl_cut_gens, ttl_due_deletes,
};
pub use wire::{
    SIFT_CDLA_DIRTY_SCOPE, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_CDLA_INDEXED_DIR,
    SIFT_CDLA_KNOWN, SIFT_CDLA_TID_ONLY, SIFT_COL_DELTA_ANCHOR_MAGIC, SIFT_COL_DELTA_ANCHOR_SIZE,
    SIFT_COL_DELTA_ANCHOR_VER, SIFT_COL_META_SIZE, SIFT_FIRST_SLAB_BLKNO, SIFT_FIRST_SLAB_BLOCKS,
    SIFT_L0_BOUNDS_SIZE, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1,
    SIFT_L0B_NONEMPTY, SIFT_MANIFEST_TIME_COLS, SIFT_META_INLINE_HDR_SIZE, SIFT_META_INLINE_MAGIC,
    SIFT_META_INLINE_MAX_PARTS, SIFT_META_INLINE_PARTDIR, SIFT_META_INLINE_VERSION,
    SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT, SIFT_OWNER_ROOT_SIZE, SIFT_PACKED_MAX_SLOTS,
    SIFT_PACKED_MIN_BATCH, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_ALL_VISIBLE,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PART_FLAG_TIME_HOT, SIFT_PART_TAIL_LEGACY_SIZE, SIFT_PART_TAIL_MAGIC, SIFT_PART_TAIL_SIZE,
    SIFT_PART_TAIL_VER, SIFT_PART_TAIL_VER_LEGACY, SIFT_PARTDESC_SIZE, SIFT_PARTDIR_HDR_SIZE,
    SIFT_PARTDIR_INT_CAP, SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP, SIFT_PARTDIR_MAGIC,
    SIFT_PARTDIR_MAX_LEVEL, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_HAS_TIME0,
    SIFT_PARTENTRY_HAS_TIME1, SIFT_PARTENTRY_HOT_ACTIVE, SIFT_PARTENTRY_L1_SUMMARY,
    SIFT_PARTENTRY_SIZE, SIFT_PARTENTRY_TAIL_BACKED, SIFT_PARTLIST_CAP,
    SIFT_PARTLIST_DELTA_HDR_SIZE, SIFT_PARTLIST_DELTA_MAX_DEPTH, SIFT_PARTLIST_FLAG_COL_DELTA,
    SIFT_PARTLIST_FLAG_DELTA, SIFT_PARTLIST_FLAG_GRANULES, SIFT_PARTLIST_HDR_SIZE,
    SIFT_PARTLIST_MAGIC, SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPE_ORD_MAX, SIFT_SCOPEDIR_CAP,
    SIFT_SCOPEDIR_HDR_SIZE, SIFT_SCOPEDIR_MAGIC, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_LINEAGE,
    SIFT_SCOPEREF_PREBUILT, SIFT_SCOPEREF_SIZE, SIFT_TIER_DELETE_GRACE_US,
    SIFT_TIER_DELETE_PENDING, SIFT_TIER_LOCAL_CACHE, SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY,
    SIFT_TIERDIR_CAP, SIFT_TIERDIR_HDR_SIZE, SIFT_TIERDIR_INT_CAP, SIFT_TIERDIR_INT_MAGIC,
    SIFT_TIERDIR_KEY_SIZE, SIFT_TIERDIR_MAGIC, SIFT_TIERDIR_VERSION, SIFT_TIERREF_SIZE,
    SIFT_TIERREF_V2_SIZE, SiftColDeltaAnchor, SiftColMetaPageData, SiftL0Bounds,
    SiftManifestScopeRef, SiftMetaInlineHeader, SiftOwnerRoot, SiftPartDesc, SiftPartDirKey,
    SiftPartDirPageData, SiftPartListDeltaHdr, SiftPartListPageData, SiftPartTailPageData,
    SiftPartitionEntry, SiftScopeDirPageData, SiftTierDirIntPageData, SiftTierDirKey,
    SiftTierDirPageData, SiftTierPartRef, SiftTierRefV2, part_has_time, part_pack_flags,
    part_pack_slot,
};
