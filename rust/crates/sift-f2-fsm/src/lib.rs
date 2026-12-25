#![forbid(unsafe_code)]

//! Format 2.0–2.5 Free Space Map (`sift-f2-fsm`): power-of-two extent allocator
//! (`1..=1024` blocks), checked metadata slab allocator & `FSLB` slab chain,
//! MVCC quarantine with skew-binary directory, bit-51 structural reclaim queue
//! (`SIFT_F24_FSM_STRUCT_HEAD`), standby-aware tail shrink (`rc18`), and orphan
//! sweep.

pub mod alloc_ops;
pub mod coalesce;
pub mod engine;
pub mod engine_check;
pub mod engine_maint;
pub mod engine_shrink;
pub mod lifecycle;
pub mod ops_helpers;
pub mod pages;
pub mod quarantine;
pub mod repack;
pub mod slab;
pub mod slab_ops;
pub mod slab_reclaim;
pub mod struct_queue;
pub mod sweep;
pub mod wire;

pub use coalesce::{
    BulkRunTracker, MergeSplitPlan, coalesce_extents, cut_into_classes, extents_contain_block,
    release_guard_check_batch, release_guard_check_unheld, sort_extents_and_max_end,
};
pub use engine::FsmEngine;
pub use engine_shrink::{SweepResult, TailShrinkResult};
pub use lifecycle::{BlockLifecycleHooks, FsmStats, NoopLifecycle, ShadowDiskLifecycle};
pub use pages::{FsmChainPage, FsmListPage, FsmMetaBlock0, FsmRootPage};
pub use quarantine::{
    FsmHorizons, QuarantinePeek, QueueForest, QueueTree, TailCoarse, eval_shrink_block,
    preview_horizon, quarantine_backpressure_eval, quarantine_lag, quarantine_note,
    quarantine_note_count, reclaim_blocker, standby_feedback_pinned, tail_enough,
    tail_shrink_horizons, xid_follows, xid_is_valid, xid_matured, xid_precedes,
};
pub use slab::{
    SlabDirectory, SlabRef, bitmap_set_lowest, meta_below_grow_reserve, meta_below_reserve,
    meta_below_reserve_raw, meta_reserve, next_slab_blocks, root_may_recycle, slab_all_free,
    slab_contains, slab_dir_choose_take, slab_ending_at, slab_first_free, slab_flip_checked,
    slab_free_class, slab_free_count, slab_has_free, slab_init, slab_is_free, slab_is_partial,
    slab_mark_allocated, slab_mark_free, slab_table_find, slab_table_insert, slab_take_window,
    slab_used_count, slab_used_prefix, slabs_ok, table_first_free,
};
pub use slab_reclaim::{
    EmptySlabVictim, HostMovePlan, SlabSplit, SuffixTrimVictim, build_relocated_chain_page,
    effective_high_water, meta_move_short_below, meta_short_below, plan_empty_slabs,
    plan_host_move, plan_sparse_repack_floor, plan_suffix_trims, plan_tail_slab_move, rehome_cut,
    slab_rehome_start, slabs_drop, slabs_drop_in_table, slabs_idle, slabs_idle_from_table,
    spills_into_empty_tail_slab, split_slabs,
};
pub use struct_queue::{
    StructQueueDrainDecision, StructReuseRecord, append_entries_to_page_buf, append_struct_entries,
    evaluate_struct_head_drain, record_replay_fence, validate_struct_queue_entries,
    walk_struct_queue,
};
pub use sweep::{
    ORPHAN_HINTS_SLOTS, OrphanHintSnapshot, OrphanHints, RelLocator, SIFT_FSM_SWEEP_MAX_PCT,
    SweepAbortReason, SweepPlan, check_orphans_safe, compute_orphan_runs, split_orphan_gap,
};
pub use wire::{
    INVALID_FULL_XID, SIFT_COL_META_WIRE_SIZE, SIFT_FSM_CHAIN_HDR_SIZE, SIFT_FSM_CHAIN_MAGIC,
    SIFT_FSM_CHAIN_SLAB_ARRAY_OFF, SIFT_FSM_CHAIN_SLABS, SIFT_FSM_CLASS_QUEUE,
    SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_EXTENT_SIZE, SIFT_FSM_KEEP_SLABS, SIFT_FSM_LAG_MIN_BLOCKS,
    SIFT_FSM_LAG_PRESSURE_DIV, SIFT_FSM_MAGIC, SIFT_FSM_MAX_EXTENT, SIFT_FSM_META_GROW_RESERVE,
    SIFT_FSM_META_RESERVE, SIFT_FSM_META_SIZE, SIFT_FSM_META_SLAB, SIFT_FSM_NCLASSES,
    SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_PAGE_HDR_SIZE,
    SIFT_FSM_PAGE_STRUCT_BATCH, SIFT_FSM_PIN_BACKPRESSURE_PCT, SIFT_FSM_PIN_MIN_BLOCKS,
    SIFT_FSM_POOL_SPAN, SIFT_FSM_QUEUE_CAP, SIFT_FSM_REHOME_SLACK, SIFT_FSM_REUSE_PIECES,
    SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3, SIFT_FSM_ROOT_V2_OFF, SIFT_FSM_ROOT_V2_SIZE,
    SIFT_FSM_SLAB_ARRAY_OFF, SIFT_FSM_SLAB_FIRST, SIFT_FSM_SLAB_GROWTH, SIFT_FSM_SLAB_SIZE,
    SIFT_FSM_SLAB_TABLE_HDR_SIZE, SIFT_FSM_SLABS_OFF, SIFT_FSM_SMALL_CLASS,
    SIFT_FSM_SMALL_META_RESERVE, SIFT_FSM_SMALL_PIECES, SIFT_FSM_SMALL_SLAB_LIMIT,
    SIFT_FSM_SPARSE_SCAN_MAX, SIFT_FSM_STAMP_OFF, SIFT_FSM_STRUCT_FENCE_BYTES,
    SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF, SIFT_FSM_STRUCT_QUEUE_SIZE,
    SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES, SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS, SIFT_FSM_VERSION,
    SIFT_FSM_WINDOW_CLASSES, SIFT_QUEUE_DIRECTORY_SIZE, SIFT_TAIL_SHRINK_BACKGROUND_TRIES,
    SIFT_TAIL_SHRINK_FOREGROUND_TRIES, SIFT_TAIL_SHRINK_FREE_PCT, SIFT_TAIL_SHRINK_MIN_BLOCKS,
    SIFT_TAIL_SHRINK_WAIT_MS, SiftFsmChainHeader, SiftFsmExtent, SiftFsmMetaPageData,
    SiftFsmPageHeader, SiftFsmRootV2, SiftFsmSlab, SiftFsmStructFence, SiftFsmStructQueue,
    SiftQueueDirectory, SiftShrinkBlock, class_blocks, class_ceil, class_floor, high_water_check,
};
