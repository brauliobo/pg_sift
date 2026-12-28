pub(crate) use crate::host::sift_r3_host_maint_ring;
use crate::manifest::pg_io::CSiftXlog;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg_leaf;
pub type PlanPartMatch = unsafe extern "C" fn(
    *const sift_f2_manifest::wire::SiftPartitionEntry,
    *mut sift_abi::HostF2Scan,
) -> bool;
pub type OwnerVisit = unsafe extern "C" fn(*mut c_void, u32);
sift_pg_base::pg_leaf!(Cf2Alloc, sift_cf2_pg_alloc, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut u8, in p0: *mut sift_abi::HostMemCtx, in u0: u64, in b0: bool, in b1: bool);
sift_pg_base::pg_leaf!(Cf2Resize, sift_cf2_pg_resize, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut u8, in b0: bool, in p0: *mut u8, in u0: u64);
sift_pg_base::pg_leaf!(Cf2Generation, sift_cf2_pg_generation, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut sift_abi::HostMemCtx, in p0: *mut sift_abi::HostMemCtx, in p1: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(Cf2CacheContext, sift_cf2_pg_cache_context, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut sift_abi::HostMemCtx, in p0: *mut sift_abi::HostMemCtx, in p1: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(Cf2DeltaWrite, sift_cf2_pg_delta_write, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_pg_table::leaf::cd_disk::CSiftColDeltaWriter, in n0: u32, out n1: u32, in n2: u32, in p1: *mut c_void, out b0: bool, out u0: u64, in i0: i64, in n3: u32, in p2: *mut sift_pg_table::types::CSiftColDeltaBatch);
sift_pg_base::pg_leaf!(Cf2DeltaRead, sift_cf2_pg_delta_read, call(err: *mut SiftErrBuf) -> SiftStatus, out p4: *mut c_void, in n0: u32, in p0: *mut c_void, in n1: u32, in p1: *mut c_void, in p2: *mut sift_pg_table::cd::dir_cov_pg::CSiftColDeltaPrune, in p3: *mut sift_pg_table::types::CSiftColDeltaChain);
sift_pg_base::pg_leaf!(Cf2DeltaApply, sift_cf2_pg_delta_apply, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_pg_table::leaf::cd_exec::CSiftColDeltaOps, in p1: *mut sift_pg_table::types::CSiftColDeltaLast, out b0: bool, out b1: bool, out b2: bool, in p2: *mut sift_abi::ffi::CRelFileLocator, in u0: u64, in n0: u32, out b3: bool);
sift_pg_base::pg_leaf!(Cf2Visible, sift_cf2_pg_visible, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_pg_table::leaf::cd_exec::CSiftColDeltaOps, in n0: u32, in n1: u32);
sift_pg_base::pg_leaf!(Cf2XidTest, sift_cf2_pg_xid_test, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut c_void, in p1: *mut c_void, in n0: u32);
sift_pg_base::pg_leaf!(Cf2Collector, sift_cf2_pg_collector, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut sift_pg_table::types::CSiftColDeltaCollector, in p0: *mut c_void, in p1: *mut c_void, in u0: u64, in n0: u32);
sift_pg_base::pg_leaf!(Cf2Observe, sift_cf2_pg_observe, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::handles::SiftColDeltaMapObserver, in i0: i64);
sift_pg_base::pg_leaf!(Cf2LoadLeaves, sift_cf2_pg_load_leaves, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void, in p1: *mut c_void, in p2: *mut i32, in i0: i64);
sift_pg_base::pg_leaf!(Cf2GroupCell, sift_cf2_pg_group_cell, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void, in n0: u32, in n1: u32, in b0: bool, in n2: u32, in n3: u32, in p1: *mut c_void, in p2: *mut c_void);
sift_pg_base::pg_leaf!(Cf2StreamUntailed, sift_cf2_pg_stream_untailed, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, in n0: u32, out n1: u32);
sift_pg_base::pg_leaf!(Cf2StreamLength, sift_cf2_pg_stream_length, call(err: *mut SiftErrBuf) -> SiftStatus, out n1: u32, in p0: *mut sift_abi::HostRel, in n0: u32);
sift_pg_base::pg_leaf!(Cf2MetaPage, sift_cf2_pg_meta_page, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut u8, out i1: i64, in p0: *mut sift_abi::HostRel, in i0: i64);
sift_pg_base::pg_leaf!(Cf2MetaRead, sift_cf2_pg_meta_read, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut sift_f2_manifest::wire::SiftColMetaPageData, in p2: *mut *mut sift_f2_manifest::wire::SiftPartitionEntry, in p0: *mut sift_abi::HostRel, in p3: *mut i32);
sift_pg_base::pg_leaf!(Cf2MetaCopy, sift_cf2_pg_meta_copy, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut *mut sift_f2_manifest::wire::SiftPartitionEntry, in p1: *mut i32);
sift_pg_base::pg_leaf!(Cf2MetaVersion, sift_cf2_pg_meta_version, call(err: *mut SiftErrBuf) -> SiftStatus, out u0: u64, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2MetaNow, sift_cf2_pg_meta_now, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftColMetaPageData);
sift_pg_base::pg_leaf!(Cf2WalStart, sift_cf2_pg_wal_start, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut CSiftXlog, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2WalRegister, sift_cf2_pg_wal_register, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut u8, in p0: *mut CSiftXlog, in i0: i64, in i1: i64);
sift_pg_base::pg_leaf!(Cf2WalFinish, sift_cf2_pg_wal_finish, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut CSiftXlog);
sift_pg_base::pg_leaf!(Cf2Blocks, sift_cf2_pg_blocks, call(err: *mut SiftErrBuf) -> SiftStatus, out n0: u32, in b0: bool, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2Point, sift_cf2_pg_point, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void);
sift_pg_base::pg_leaf!(Cf2Gate, sift_cf2_pg_gate, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32);
sift_pg_base::pg_leaf!(Cf2Horizon, sift_cf2_pg_horizon, call(err: *mut SiftErrBuf) -> SiftStatus, out u0: u64, in b0: bool, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2SnapshotConflict, sift_cf2_pg_snapshot_conflict, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in u0: u64);
sift_pg_base::pg_leaf!(Cf2ReuseLog, sift_cf2_pg_reuse_log, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_fsm::wire::SiftFsmExtent, in n0: u32);
sift_pg_base::pg_leaf!(Cf2Maintenance, sift_cf2_pg_maintenance, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in b0: bool);
sift_pg_base::pg_leaf!(Cf2Fence, sift_cf2_pg_fence, call(err: *mut SiftErrBuf) -> SiftStatus, out u1: u64, in p0: *mut sift_abi::HostRel, in n0: u32, in n1: u32, in u0: u64);
sift_pg_base::pg_leaf!(Cf2TryRelation, sift_cf2_pg_try_relation, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, in b1: bool);
sift_pg_base::pg_leaf!(Cf2WaitTail, sift_cf2_pg_wait_tail, call(err: *mut SiftErrBuf) -> SiftStatus, in b0: bool);
sift_pg_base::pg_leaf!(Cf2InvalidateBlocks, sift_cf2_pg_invalidate_blocks, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, out n0: u32, out b0: bool);
sift_pg_base::pg_leaf!(Cf2TryPage, sift_cf2_pg_try_page, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, in n0: u32);
sift_pg_base::pg_leaf!(Cf2SplitLock, sift_cf2_pg_split_lock, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in b0: bool);
sift_pg_base::pg_leaf!(Cf2PartLock, sift_cf2_pg_part_lock, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in u0: u64, in b0: bool);
sift_pg_base::pg_leaf!(Cf2Allocset, sift_cf2_pg_allocset, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut core::ffi::c_char, out p1: *mut sift_abi::HostMemCtx, out p2: *mut sift_abi::HostMemCtx);
sift_pg_base::pg_leaf!(Cf2FsmCallback, sift_cf2_pg_fsm_callback, call(err: *mut SiftErrBuf) -> SiftStatus, in callback: Option<unsafe extern "C" fn(*mut crate::manifest::pg_io::CFsmCtx,*mut c_void)>, in p1: *mut crate::manifest::pg_io::CFsmCtx, in p2: *mut c_void);
sift_pg_base::pg_leaf!(Cf2PreferredPage, sift_cf2_pg_preferred_page, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, out n0: u32);
sift_pg_base::pg_leaf!(Cf2Spool, sift_cf2_pg_spool, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void, in n0: u32, in p1: *mut c_void, in u0: u64);
sift_pg_base::pg_leaf!(Cf2File, sift_cf2_pg_file, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void, in n0: u32, in p1: *mut c_void, in u0: u64);
sift_pg_base::pg_leaf!(Cf2Own, sift_cf2_pg_own, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut sift_abi::handles::SiftRsOwned, in p0: *mut c_void, in p1: *mut c_void);
sift_pg_base::pg_leaf!(Cf2Publish, sift_cf2_pg_publish, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut sift_pg_table::types::CSiftManifestPublish, in p0: *mut sift_abi::HostRel, in b0: bool);
sift_pg_base::pg_leaf!(Cf2Transaction, sift_cf2_pg_transaction, call(err: *mut SiftErrBuf) -> SiftStatus, out u0: u64);
sift_pg_base::pg_leaf!(Cf2Lease, sift_cf2_pg_lease, call(err: *mut SiftErrBuf) -> SiftStatus, out u0: u64, in p0: *mut sift_abi::HostRel, in n0: u32, in p1: *mut c_void);
sift_pg_base::pg_leaf!(Cf2ManifestWrite, sift_cf2_pg_manifest_write, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in n0: u32, in p1: *mut u8);
sift_pg_base::pg_leaf!(Cf2Combine, sift_cf2_pg_combine, call(err: *mut SiftErrBuf) -> SiftStatus, in b0: bool, in p0: *mut c_void, in p1: *mut c_void, in p2: *mut c_void, in p3: *mut c_void, in p4: *mut c_void, out u0: u64);
sift_pg_base::pg_leaf!(Cf2TailView, sift_cf2_pg_tail_view, call(err: *mut SiftErrBuf) -> SiftStatus, in p1: *mut sift_pg_table::types::CSiftPartTailView, in p0: *mut sift_abi::HostRel, in n0: u32, in u0: u64, in b0: bool, in p2: *mut sift_abi::HostMemCtx, out p4: *mut c_void, out p3: *mut u32);
sift_pg_base::pg_leaf!(Cf2PlanCache, sift_cf2_pg_plan_cache, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftColMetaPageData, out b1: bool, in b0: bool, out p3: *mut sift_pg_table::types::CSiftPlanSnapshot, in p2: *mut sift_abi::HostMemCtx);
sift_pg_base::pg_leaf!(Cf2ManifestMatch, sift_cf2_pg_manifest_match, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p2: *mut c_void, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftPartitionEntry, in p3: *mut c_void);
sift_pg_base::pg_leaf!(Cf2PartMatch, sift_cf2_pg_part_match, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in matches: Option<PlanPartMatch>, in p0: *mut sift_f2_manifest::wire::SiftPartitionEntry, in p2: *mut sift_abi::HostF2Scan);
sift_pg_base::pg_leaf!(Cf2VisitPart, sift_cf2_pg_visit_part, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in visit: Option<sift_pg_table::types::ManifestPartVisit>, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftPartitionEntry, in p2: *mut sift_pg_table::types::CSiftPartTailView, in u0: u64, in p4: *mut c_void);
sift_pg_base::pg_leaf!(Cf2VisitBlock, sift_cf2_pg_visit_block, call(err: *mut SiftErrBuf) -> SiftStatus, in callback: Option<OwnerVisit>, in p1: *mut c_void, in n0: u32);
sift_pg_base::pg_leaf!(Cf2TestPoint, sift_cf2_pg_test_point, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32);
sift_pg_base::pg_leaf!(Cf2EmitBlock, sift_cf2_pg_emit_block, call(err: *mut SiftErrBuf) -> SiftStatus, in callback: Option<crate::manifest::pg_io::SiftF2BlockEmitFn>, in p1: *mut c_void, in n0: u32, in u0: u64, in n1: u32, in n2: u32);
sift_pg_base::pg_leaf!(Cf2StoreContext, sift_cf2_pg_store_context, call(err: *mut SiftErrBuf) -> SiftStatus, in p1: *mut sift_abi::HostMemCtx, in p2: *mut sift_f2_manifest::wire::SiftPartDesc, in p0: *mut sift_abi::HostRel, in n2: u32, in n1: u32, in u0: u64, in n0: u32, out b0: bool, out n3: u32, out p3: *mut c_void, out i0: i64);
sift_pg_base::pg_leaf!(Cf2StoreOpen, sift_cf2_pg_store_open, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_abi::HostMemCtx, in p2: *mut sift_f2_manifest::wire::SiftPartDesc, in n0: u32, out p3: *mut c_void, out i0: i64);
sift_pg_base::pg_leaf!(Cf2DeltaExtents, sift_cf2_pg_delta_extents, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in n0: u32, out b0: bool, in p1: *mut sift_f2_manifest::wire::SiftColDeltaAnchor, out p2: *mut c_void, out i0: i64);
sift_pg_base::pg_leaf!(Cf2DvExtents, sift_cf2_pg_dv_extents, call(err: *mut SiftErrBuf) -> SiftStatus, out i0: i64, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftPartDesc, out p2: *mut c_void);
sift_pg_base::pg_leaf!(Cf2StoreExtents, sift_cf2_pg_store_extents, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in b0: bool, in u0: u64, in n0: u32, in p2: *mut c_void, in p3: *mut c_void, in p1: *mut sift_abi::HostMemCtx, out p4: *mut c_void, out i0: i64);
sift_pg_base::pg_leaf!(Cf2Ledger, sift_cf2_pg_ledger, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftColMetaPageData, out p2: *mut u32, out i0: i64, out p3: *mut crate::host::SiftDerivedRecord, out i1: i64, out n0: u32);
sift_pg_base::pg_leaf!(
    Cf2VacuumDelay,
    sift_cf2_pg_vacuum_delay,
    call(err: *mut SiftErrBuf) -> SiftStatus,
);
sift_pg_base::pg_leaf!(Cf2Extend, sift_cf2_pg_extend, call(err: *mut SiftErrBuf) -> SiftStatus, out i0: i64, in p0: *mut sift_abi::HostRel, in n0: u32);
sift_pg_base::pg_leaf!(Cf2AlignedBlocks, sift_cf2_pg_aligned_blocks, call(err: *mut SiftErrBuf) -> SiftStatus, out p0: *mut c_void, in i0: i64);
sift_pg_base::pg_leaf!(Cf2LogPages, sift_cf2_pg_log_pages, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut c_void, in p2: *mut *mut u8, in i0: i64);
sift_pg_base::pg_leaf!(Cf2DiskFull, sift_cf2_pg_disk_full, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32);
sift_pg_base::pg_leaf!(Cf2Smgr, sift_cf2_pg_smgr, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in n3: u32, out n2: u32, in n0: u32, in n1: u32);
sift_pg_base::pg_leaf!(Cf2BulkStart, sift_cf2_pg_bulk_start, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut c_void, in n0: u32, in p0: *mut c_void);
sift_pg_base::pg_leaf!(Cf2BulkWrite, sift_cf2_pg_bulk_write, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::handles::BulkWriteState, in n0: u32, in p1: *mut c_void);
sift_pg_base::pg_leaf!(Cf2BulkFinish, sift_cf2_pg_bulk_finish, call(err: *mut SiftErrBuf) -> SiftStatus, in b0: bool, in p0: *mut sift_abi::handles::BulkWriteState);
sift_pg_base::pg_leaf!(Cf2Prepare, sift_cf2_pg_prepare, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2FillPages, sift_cf2_pg_fill_pages, call(err: *mut SiftErrBuf) -> SiftStatus, in callback: Option<crate::manifest::rt::bulk::SiftPagesFillFn>, in p1: *mut u8, in i0: i64, in p2: *mut u32, in i1: i64, in p3: *mut c_void);
sift_pg_base::pg_leaf!(Cf2AllocateBlock, sift_cf2_pg_allocate_block, call(err: *mut SiftErrBuf) -> SiftStatus, out n0: u32, in callback: Option<crate::manifest::rt::bulk::SiftBlkAllocFn>, in p1: *mut sift_abi::HostRel, in p2: *mut sift_abi::HostBuildGuard);
sift_pg_base::pg_leaf!(Cf2FillChain, sift_cf2_pg_fill_chain, call(err: *mut SiftErrBuf) -> SiftStatus, in callback: Option<crate::manifest::rt::bulk::SiftChainFillFn>, in p1: *mut u8, in i0: i64, in i1: i64, in n0: u32, in p2: *mut c_void);
sift_pg_base::pg_leaf!(Cf2ChainPage, sift_cf2_pg_chain_page, call(err: *mut SiftErrBuf) -> SiftStatus, out n1: u32, in callback: Option<crate::manifest::rt::bulk::SiftChainPageFn>, in p1: *mut sift_abi::HostRel, in n0: u32, in p2: *mut u8, in p3: *mut c_void);
sift_pg_base::pg_leaf!(Cf2StreamBegin, sift_cf2_pg_stream_begin, call(err: *mut SiftErrBuf) -> SiftStatus, in n1: u32, out p2: *mut sift_abi::handles::BufferAccessStrategyData, out p3: *mut sift_abi::HostReadStream, in n0: u32, in p0: *mut sift_abi::HostRel, in p1: *mut c_void);
sift_pg_base::pg_leaf!(Cf2StreamNext, sift_cf2_pg_stream_next, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostReadStream, out i0: i64, out p3: *mut crate::manifest::rt::io_meta::CSiftIoBufMeta, in p1: *mut sift_abi::HostRel, in n0: u32, in b0: bool, in b1: bool, in p2: *mut c_void);
sift_pg_base::pg_leaf!(Cf2ReadGuard, sift_cf2_pg_read_guard, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2Partition, sift_cf2_pg_partition, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in callback: Option<sift_pg_table::types::SiftF2PartitionFn>, in p1: *mut sift_abi::HostRel, in p2: *mut sift_f2_manifest::wire::SiftPartitionEntry, in p3: *mut sift_pg_table::types::CSiftPartTailView, in p4: *mut sift_f2_manifest::wire::SiftPartDesc, in i0: i64, in p5: *mut c_void);
sift_pg_base::pg_leaf!(Cf2InspectDead, sift_cf2_pg_inspect_dead, call(err: *mut SiftErrBuf) -> SiftStatus, out i0: i64, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftColMetaPageData, in b0: bool, out u0: u64);
sift_pg_base::pg_leaf!(Cf2InspectParts, sift_cf2_pg_inspect_parts, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, in p0: *mut c_void, in p1: *mut c_void, in p2: *mut c_void, in u0: u64);
sift_pg_base::pg_leaf!(Cf2Crowded, sift_cf2_pg_crowded, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2SlabRows, sift_cf2_pg_slab_rows, call(err: *mut SiftErrBuf) -> SiftStatus, out n1: u32, in p0: *mut sift_abi::HostRel, in u0: u64, in n0: u32);
sift_pg_base::pg_leaf!(Cf2PendingLive, sift_cf2_pg_pending_live, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut sift_abi::handles::SiftPendDelRec, in p0: *mut sift_abi::HostRel, in u0: u64, in n0: u32, out i0: i64);
sift_pg_base::pg_leaf!(Cf2PendingIndex, sift_cf2_pg_pending_index, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut sift_pg_table::types::CSiftPendDelIndex, in p0: *mut u64, in i0: i64);
sift_pg_base::pg_leaf!(Cf2PendingPages, sift_cf2_pg_pending_pages, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in u0: u64, in n0: u32, out i0: i64);
sift_pg_base::pg_leaf!(Cf2FoldDue, sift_cf2_pg_fold_due, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftColDeltaAnchor, in u0: u64);
sift_pg_base::pg_leaf!(Cf2CompactCut, sift_cf2_pg_compact_cut, call(err: *mut SiftErrBuf) -> SiftStatus, in b1: bool, in p0: *mut sift_abi::HostRel, in b0: bool, in u0: u64, in p1: *mut sift_f2_manifest::wire::SiftPartDesc, in i0: i64, out b3: bool, in b2: bool, out n0: u32);
sift_pg_base::pg_leaf!(Cf2OpenDesc, sift_cf2_pg_open_desc, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftPartDesc, in n0: u32, out p2: *mut sift_pg_col::host::types::CSiftPart, out p3: *mut c_void, out i0: i64, out u0: u64, out n1: u32);
sift_pg_base::pg_leaf!(Cf2DirtyGranules, sift_cf2_pg_dirty_granules, call(err: *mut SiftErrBuf) -> SiftStatus, out n1: u32, in p0: *mut sift_abi::HostRel, in p1: *mut sift_f2_manifest::wire::SiftPartDesc, in p2: *mut u16, in n0: u32, in p3: *mut u64);
sift_pg_base::pg_leaf!(Cf2ReadSection, sift_cf2_pg_read_section, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut c_void, in b0: bool, in p0: *mut sift_abi::HostRel, in p1: *mut sift_pg_col::host::types::CSiftPart, out u0: u64);
sift_pg_base::pg_leaf!(Cf2OpenPart, sift_cf2_pg_open_part, call(err: *mut SiftErrBuf) -> SiftStatus, out u1: u64, in p0: *mut sift_abi::HostRel, in n0: u32, in u0: u64, out b0: bool, in n1: u32);
sift_pg_base::pg_leaf!(Cf2Status, sift_cf2_pg_status, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::handles::StatusRow, in p1: *mut crate::manifest::rt::inspect::CF2StatusFill);
sift_pg_base::pg_leaf!(Cf2Heap, sift_cf2_pg_heap, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in b0: bool, out b1: bool);
sift_pg_base::pg_leaf!(Cf2Vacuum, sift_cf2_pg_vacuum, call(err: *mut SiftErrBuf) -> SiftStatus, in b0: bool, in p0: *mut sift_abi::HostRel, in b1: bool, out n0: u32);
sift_pg_base::pg_leaf!(Cf2OpenRelation, sift_cf2_pg_open_relation, call(err: *mut SiftErrBuf) -> SiftStatus, out p0: *mut sift_abi::HostRel, in b0: bool, in n0: u32);
sift_pg_base::pg_leaf!(Cf2ReadGranule, sift_cf2_pg_read_granule, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_pg_col::host::types::CSiftPart, in p2: *mut u64);
sift_pg_base::pg_leaf!(Cf2LoadBlock, sift_cf2_pg_load_block, call(err: *mut SiftErrBuf) -> SiftStatus, out n0: u32, in p0: *mut c_void, in p1: *mut c_void, in p2: *mut u8);
sift_pg_base::pg_leaf!(Cf2QualifiedName, sift_cf2_pg_qualified_name, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut core::ffi::c_char, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2Options, sift_cf2_pg_options, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, out b1: bool, out b2: bool);
sift_pg_base::pg_leaf!(Cf2ScopeCount, sift_cf2_pg_scope_count, call(err: *mut SiftErrBuf) -> SiftStatus, out n0: u32, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(Cf2RegisterUnref, sift_cf2_pg_register_unref, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostMemCtx, in p1: *mut c_void);
sift_pg_base::pg_leaf!(PeekPhase, sift_peek_pg_phase, read() -> (), in n0: u32, in n1: u32);
sift_pg_base::pg_leaf!(PeekSwitchContext, sift_peek_pg_switch_context, read() -> (), out p1: *mut sift_abi::HostMemCtx, in p0: *mut sift_abi::HostMemCtx);
sift_pg_base::pg_leaf!(PeekPage, sift_peek_pg_page, read() -> (), out p0: *mut u8, in i0: i64);
sift_pg_base::pg_leaf!(PeekRelation, sift_peek_pg_relation, read() -> (), in p0: *mut sift_abi::HostRel, out p1: *mut sift_abi::ffi::CRelFileLocator, out p2: *mut c_void, out n0: u32, out n1: u32, out i0: i64, out n2: u32);
sift_pg_base::pg_leaf!(PeekEnvironment, sift_peek_pg_environment, read() -> (), out n0: u32, out i0: i64, out i1: i64, out n1: u32);
sift_pg_base::pg_leaf!(PeekRuntime, sift_peek_pg_runtime, read() -> (), in n0: u32, in i0: i64, in p0: *mut sift_abi::handles::SiftLruHold);
sift_pg_base::pg_leaf!(PeekUsage, sift_peek_pg_usage, read() -> (), out u0: u64, out u1: u64);
sift_pg_base::pg_leaf!(PeekAppendCount, sift_peek_pg_append_count, read() -> (), in p0: *mut sift_abi::HostRel, in n0: u32);
sift_pg_base::pg_leaf!(PeekLimit, sift_peek_pg_limit, read() -> (), out i1: i64, in i0: i64, in i2: i64);
sift_pg_base::pg_leaf!(PeekReport, sift_peek_pg_report, read() -> (), in n0: u32, in p0: *mut core::ffi::c_char, in p1: *mut core::ffi::c_char, in p2: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(PeekPhaseLog, sift_peek_pg_phase_log, read() -> (), in b0: bool);
unsafe extern "C" {
    /* `core_f2_pg_rt.c` runtime leaves */
    pub fn sift_cf2_rt_swept_cache_register();
    pub fn sift_cf2_rt_register_alloc_cbs(
        xact_cb: unsafe extern "C" fn(c_int),
        subxact_cb: unsafe extern "C" fn(bool, u32, u32),
        exit_cb: unsafe extern "C" fn(bool),
    );
    pub fn sift_cf2_rt_blk_holdoff(buf: i32) -> u32;
    pub fn sift_cf2_rt_wide_lru_op(
        op: u32,
        key: *const u8,
        entry: *mut c_void,
        bytes_io: *mut u32,
        data_io: *mut *mut c_void,
    ) -> *mut c_void;
    pub fn sift_cf2_rt_proc_info(max_slots: *mut c_int, my_slot: *mut c_int);
    pub fn sift_cf2_rt_xlog_crit(
        op: u32,
        rel: *mut HostRel,
        buf: i32,
        d0: *const c_void,
        l0: u32,
        d1: *const c_void,
        l1: u32,
        rmid: u8,
        info: u8,
        flags: u32,
    );
    pub fn sift_cf2_redo_record(
        r: *mut sift_abi::handles::XLogReaderState,
        data: *mut *const c_void,
        len: *mut u32,
    ) -> bool;
    pub fn sift_cf2_redo_will_init(r: *mut sift_abi::handles::XLogReaderState) -> bool;
    pub fn sift_cf2_redo_block(
        r: *mut sift_abi::handles::XLogReaderState,
        data: *mut *const c_void,
        len: *mut u32,
    ) -> bool;
    pub fn sift_cf2_redo_read(
        r: *mut sift_abi::handles::XLogReaderState,
        mode: u32,
        buf: *mut i32,
    ) -> bool;
    pub fn sift_cf2_redo_conflict(mode: u32, locator: *const c_void);
    pub fn sift_cf2_redo_dirty(r: *mut sift_abi::handles::XLogReaderState, mode: u32, buffer: i32);
    pub fn sift_cf2_redo_is(r: *mut sift_abi::handles::XLogReaderState, mode: u32) -> bool;
    pub fn sift_cf2_rt_xlog_desc_append(buf: *mut u8, s: *const c_char);
    pub fn sift_blk_share_now(buf: i32) -> bool;
    pub fn sift_f2_maintenance_busy(rel: *mut HostRel) -> bool;
    pub fn sift_vm_rmgr_active() -> bool;
    /* Direct non-throwing PostgreSQL server symbols & globals */
    pub static mut CurrentMemoryContext: *mut HostMemCtx;
    pub static mut TopTransactionContext: *mut HostMemCtx;
    pub static NBuffers: i32;
    pub static max_standby_streaming_delay: c_int;
    pub static mut InterruptHoldoffCount: u32;
    pub fn CheckRelationLockedByMe(rel: *mut HostRel, lockmode: c_int, orstronger: bool) -> bool;
    pub fn GenericXLogAbort(state: *mut c_void);
    pub fn FreeAccessStrategy(bas: *mut sift_abi::handles::BufferAccessStrategyData);
    pub fn pgstat_progress_start_command(cmdtype: c_int, relid: u32);
    pub fn pgstat_progress_end_command();
    /* Direct non-throwing sift C helpers in other shards */
}
pub use crate::abi::externs::MemoryContextDelete;
pub use crate::host::{
    sift_cache_adopt_in, sift_cache_commit, sift_cache_room, sift_part_appends,
    sift_struct_epoch_advance, sift_struct_epoch_attach, sift_struct_epoch_enter,
    sift_struct_epoch_floor, sift_struct_epoch_leave,
};
pub use crate::pg::externs::sift_pg_lock_buffer as LockBuffer;
pub use crate::pg::externs::{
    BufFileClose, BufferGetBlockNumber, GetCurrentSubTransactionId, GetCurrentTimestamp,
    GetTopFullTransactionIdIfAny, IsInParallelMode, IsTransactionState, MemoryContextMemAllocated,
    MemoryContextReset, ReadNextFullTransactionId, RecoveryInProgress, ReleaseBuffer, UnlockPage,
    UnlockRelation, UnlockRelationOid, UnlockReleaseBuffer, hash_bytes_extended, index_close,
    pfree, pgstat_progress_parallel_incr_param, pgstat_progress_update_multi_param,
    pgstat_progress_update_param, read_stream_end, relation_close, sift_cf2_rt_spin_acquire,
    sift_cf2_rt_spin_init, sift_cf2_rt_spin_release, sift_fsm_scanned_here, sift_rs_owned_drop,
    sift_xid_unassignable,
};
#[inline]
pub unsafe fn sift_col_meta_set_inline(
    page: *mut u8,
    ents: *const sift_f2_manifest::wire::SiftPartitionEntry,
    n: c_int,
) {
    unsafe {
        crate::f2::storage::root::rel::meta_api::sift_col_meta_set_inline(page, ents.cast(), n)
    }
}
pub use crate::host::sift_index_ident;
pub use crate::host::sift_shm_is_exiting;
pub use sift_pg_core::sys::runtime::spool::sift_spool_len;
#[inline]
pub unsafe extern "C" fn sift_spool_close(s: *mut sift_abi::handles::SiftSpool) {
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_close(s.cast()) }
}
#[inline]
pub unsafe fn sift_part_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut u64 {
    unsafe { crate::host::sift_part_append_counter(loc, part_id) }.cast()
}
#[inline]
pub unsafe fn sift_part_cd_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut u64 {
    unsafe { crate::host::sift_part_cd_append_counter(loc, part_id) }.cast()
}
pub use crate::host::{
    sift_comb_queue_init, sift_mc_init, sift_shm_dhash_attach, sift_shm_dhash_ctrl_init,
};
#[inline]
pub(crate) unsafe fn sift_xlog_abort(x: &mut CSiftXlog) {
    unsafe {
        if !x.state.is_null() {
            GenericXLogAbort(x.state);
            x.state = ptr::null_mut();
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_xlog_release(x: *mut CSiftXlog) {
    unsafe {
        for i in 0..(*x).n.max(0) as usize {
            UnlockReleaseBuffer((*x).buf[i]);
        }
        (*x).n = 0;
    }
}
#[inline]
pub(crate) unsafe fn sift_xlog_abort_release(x: *mut CSiftXlog) {
    unsafe {
        sift_xlog_abort(&mut *x);
        sift_xlog_release(x);
    }
}
#[inline]
pub(crate) unsafe fn sift_lru_hold(owner: *mut sift_abi::handles::SiftLruHold) {
    let mut a = pg_leaf!(PeekRuntime; n0: 6, p0: owner);
    unsafe { a.read() };
}
#[inline]
pub(crate) unsafe fn sift_lru_release(owner: *mut sift_abi::handles::SiftLruHold) {
    let mut a = pg_leaf!(PeekRuntime; n0: 7, p0: owner);
    unsafe { a.read() };
}
#[inline]
pub fn sift_f24_ext_write_allowed() -> bool {
    (cf2_env_flags().n0 & 128) != 0
}
#[inline]
pub(crate) fn is_parallel_worker() -> bool {
    (cf2_env_flags().n0 & 64) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_maint_lock_release(rel: *mut HostRel) {
    unsafe { UnlockPage(rel, 0xFFFF_F800, 7) };
}
#[inline]
pub(crate) unsafe fn sift_build_heap_total(heap: *mut HostRel) -> bool {
    unsafe {
        let tuples = cf2_rel_flags(heap).i0;
        if tuples <= 0 {
            return false;
        }
        pgstat_progress_update_param(11, tuples);
        true
    }
}
#[inline]
pub(crate) fn sift_part_tid_excludes(
    dr: &sift_f2_manifest::wire::SiftPartDesc,
    lo: u64,
    hi: u64,
) -> bool {
    dr.tid_max != 0 && (dr.tid_max < lo || dr.tid_min > hi)
}
#[inline]
pub(crate) unsafe fn sift_pdel_idx_may_hit_granule(
    px: *const sift_abi::handles::SiftPendDelIndex,
    ix: *const c_void,
) -> bool {
    unsafe {
        let p = px.cast::<u64>();
        let i = ix.cast::<u64>();
        let (p_min, p_max, p_bloom) = (*p, *p.add(1), *p.add(2));
        let (i_min, i_max, i_bloom) = (*i, *i.add(1), *i.add(2));
        i_max >= p_min && i_min <= p_max && (i_bloom & p_bloom) != 0
    }
}
#[inline]
pub(crate) unsafe fn cf2_rel_flags(rel: *mut HostRel) -> PeekRelation {
    let mut a = pg_leaf!(PeekRelation; p0: rel);
    unsafe { a.read() };
    a
}
#[inline]
pub(crate) fn cf2_env_flags() -> PeekEnvironment {
    let mut a = PeekEnvironment::default();
    unsafe { a.read() };
    a
}
pub use sift_pg_table::types::sift_manifest_publish_unlock;
