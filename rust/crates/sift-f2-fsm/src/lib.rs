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
    coalesce_extents, cut_into_classes, extents_contain_block, release_guard_check_batch,
    release_guard_check_unheld, sort_extents_and_max_end,
};
pub use engine::FsmEngine;
pub use engine_shrink::TailShrinkResult;
pub use lifecycle::{BlockLifecycleHooks, FsmStats, NoopLifecycle, ShadowDiskLifecycle};
pub use pages::{FsmChainPage, FsmListPage, FsmRootPage};
pub use quarantine::{
    FsmHorizons, QuarantinePeek, TailCoarse, eval_shrink_block, preview_horizon,
    quarantine_backpressure_eval, quarantine_lag, quarantine_note, reclaim_blocker,
    standby_feedback_pinned, tail_enough, xid_is_valid, xid_precedes,
};
pub use slab::{
    SlabDirectory, meta_below_reserve_raw, meta_reserve, slab_dir_choose_take, slab_ending_at,
    slab_first_free, slab_free_class, slab_init, slab_is_free, slab_table_find, slab_take_window,
    slab_used_count, slab_used_prefix,
};
pub use slab_reclaim::{
    EmptySlabVictim, HostMovePlan, SuffixTrimVictim, effective_high_water, meta_move_short_below,
    meta_short_below, plan_empty_slabs, plan_host_move, plan_sparse_repack_floor,
    plan_suffix_trims, rehome_cut, slab_rehome_start, slabs_idle, split_slabs,
};
pub use struct_queue::{
    StructQueueDrainDecision, append_entries_to_page_buf, evaluate_struct_head_drain,
    record_replay_fence, validate_struct_queue_entries, walk_struct_queue,
};
pub use sweep::{
    OrphanHintSnapshot, OrphanHints, RelLocator, SweepAbortReason, SweepPlan, check_orphans_safe,
};
pub use wire::{
    INVALID_FULL_XID, SIFT_FSM_CHAIN_SLABS, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q,
    SIFT_FSM_KEEP_SLABS, SIFT_FSM_MAGIC, SIFT_FSM_MAX_EXTENT, SIFT_FSM_META_SLAB,
    SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_DIRECTORY,
    SIFT_FSM_PAGE_STRUCT_BATCH, SIFT_FSM_POOL_SPAN, SIFT_FSM_QUEUE_CAP, SIFT_FSM_ROOT_SLABS,
    SIFT_FSM_ROOT_SLABS_V3, SIFT_FSM_ROOT_V2_OFF, SIFT_FSM_SLAB_FIRST, SIFT_FSM_SLABS_OFF,
    SIFT_FSM_STAMP_OFF, SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF,
    SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES, SIFT_FSM_VERSION, SIFT_FSM_WINDOW_CLASSES,
    SIFT_TAIL_SHRINK_FREE_PCT, SIFT_TAIL_SHRINK_MIN_BLOCKS, SiftFsmExtent, SiftFsmMetaPageData,
    SiftFsmRootV2, SiftFsmSlab, SiftFsmStructFence, SiftFsmStructQueue, SiftQueueDirectory,
    SiftShrinkBlock, class_blocks, class_floor, high_water_check,
};
