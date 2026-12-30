#![forbid(unsafe_code)]

//! Format 2.0–2.5 Manifest (`sift-f2-manifest`): Block 0 metapage and inline
//! summary cache (`MINL`), 4-level CoW `PartDir` (`PDIR`) / `PartList` (`PLST`)
//! with Format 2.1 append-only delta log pages, mutable `PartTail` (`PTAL` ver 1/2)
//! and tail relocation, `ScopeDir` (`SCPD`), `TierDir` (`TRDR`/`TRDI`) CoW B+tree
//! with TTL policy, `PackOwners` (`POWN`) radix tree, `ColDelta`/`ColDeltaDir`
//! (`CDLT`/`CDDR` ver 1/2) overlay and remap, `KeyJournal` (`KJRN` ver 1/2),
//! `ChainReader`/`ChainWriter`, `ExtentReadStream`, `ManifestCache`,
//! `UnitQueue`, `BlockWalk`, and `sift.check()` structural verification.

pub mod manifest_rt_inspect_records;
pub mod manifest_fsm_tree_records;
pub mod manifest_prog_vm_rt_records;
pub mod manifest_col_vac_sparse_records;
pub mod manifest_fsm_slab_sweep_wire_types;
pub mod manifest_mf_io_abi_types;
pub mod manifest_fsm_ops_abi_types;
pub mod manifest_common_abi_types;
pub mod batch;
pub mod block_walk;
pub mod block_walk_ops;
pub mod bounds;
pub mod check;
pub mod col_delta;
pub mod edit;
pub mod inspect;
pub mod io;
pub mod journal;
pub use sift_f2_wire::le;
pub mod col_delta_helpers;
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
pub mod tree_tail;
pub mod vm_page;
pub mod wire;

pub use block_walk::{dedup_sorted_blocks, mark_pool_seen};
pub use bounds::{
    BoundBytes, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_KEY_DESC,
    SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX, bound_contains, bound_overlaps,
};
pub use check::check_manifest_directory;
pub use col_delta::{
    ColDeltaPatch, ColDeltaValue, SIFT_CD_ATT_TID_REMAP, SiftColDeltaColHdr, SiftColDeltaEntryHdr,
    SiftColDeltaPageData, cd_att_bit, cd_tid_bit, read_col_delta_chain,
};
pub use io::SiftBlockReq;
pub use journal::{
    SIFT_KJ_EDIT_SIZE, SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC, SIFT_KJ_REC_SIZE, SIFT_KJ_SLOTS,
    SIFT_KJ_VERSION_LEGACY, SIFT_KJ_VERSION_V2, SiftKeyJrnlHeader, SiftKeyJrnlPageHdr,
};
pub use manifest::edit::{merge_partition_bounds, split_partition_entry};
pub use meta::MetaPage;
pub use owners::OWNER_MAGIC;
pub use part_tail::{
    PartTailView, decode_part_tail_page, l0_bounds_contains, l0_bounds_widen, read_part_tail,
    validate_part_tail_payload,
};
pub use partdir::{
    build_initial_partdir_root, dedup_sorted_leaves, int_search, leaf_search,
    validate_partdir_page_buf,
};
pub use partlist::{
    decode_partlist_anchor_from_page, fold_entry, format_partlist_checkpoint_page,
    format_partlist_delta_page, read_partlist,
};
pub use plan_cache::{CtxAction, CtxId, PlanCardLifecycle, SnapId, SnapViewState};
pub use scopedir::{
    format_scope_dir_page, merge_scope_refs, read_scope_dir, scope_dir_has_blocks_from,
};
pub use tierdir::{
    TierDirPage, TtlPlan, TtlVerdict, check_tier_refs, classify_ttl, expire_tier_ref, find_tier,
    find_tier_batch, format_tier_interior, format_tier_leaf, plan_ttl, read_tier_dir,
    read_tier_page,
};
pub use wire::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_CDLA_TID_ONLY, SIFT_FIRST_SLAB_BLKNO,
    SIFT_FIRST_SLAB_BLOCKS, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1,
    SIFT_L0B_NONEMPTY, SIFT_META_INLINE_MAGIC, SIFT_META_INLINE_MAX_PARTS,
    SIFT_META_INLINE_PARTDIR, SIFT_META_INLINE_VERSION, SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT,
    SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_ALL_VISIBLE,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PART_FLAG_TIME_HOT, SIFT_PARTDIR_MAGIC, SIFT_PARTDIR_MAX_LEVEL,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_HOT_ACTIVE, SIFT_PARTENTRY_L1_SUMMARY,
    SIFT_PARTENTRY_SIZE, SIFT_PARTENTRY_TAIL_BACKED, SIFT_PARTLIST_CAP,
    SIFT_PARTLIST_DELTA_MAX_DEPTH, SIFT_PARTLIST_MAGIC, SIFT_SCOPEDIR_CAP, SIFT_SCOPEDIR_MAGIC,
    SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_LINEAGE, SIFT_TIER_DELETE_PENDING, SIFT_TIER_OBJ_V2,
    SIFT_TIERDIR_CAP, SIFT_TIERDIR_INT_CAP, SiftColDeltaAnchor, SiftColMetaPageData, SiftL0Bounds,
    SiftManifestScopeRef, SiftMetaInlineHeader, SiftOwnerRoot, SiftPartDesc, SiftPartDirKey,
    SiftPartitionEntry, SiftTierDirKey, SiftTierPartRef, part_has_time,
};
