pub(crate) use super::pg_direct::*;
use crate::crt::errctx_extlock::CCheckStepFn;
use core::ffi::c_char;
use sift_abi::handles::{
    ArrayType, BackgroundWorker, BufferAccessStrategyData, BufferUsage, BulkWriteState, LOCKTAG,
    LockData, MaintainResult, PGIOAlignedBlock, ParallelContext, PartRow, PlanState, Query,
    ResourceOwnerData, ReturnSetInfo, SiftApiRel, SiftApiSpace, SiftArgState, SiftBoundValue,
    SiftCacheKind, SiftCheck, SiftCombHdr, SiftCombQueue, SiftCrtDsaAttachReq, SiftDependEdge,
    SiftDependScan, SiftDirSnapshot, SiftExtentList, SiftFacetRecheck, SiftMaintClaim,
    SiftMetaLeaseSlot, SiftMetaReads, SiftOwnerSql, SiftParBarrier, SiftPhaseInputs,
    SiftRefusalNote, SiftResource, SiftShmDHashCtrl, SiftStoreSchema, StatusRow,
    TBMPrivateIterator, TIDBitmap, TableScanDescData, WalUsage, XLogReaderState,
};
sift_pg_base::pg_extern! {
    pub(super) fn sift_crt_pg_error_context(what: *const c_char, name: *const c_char, segmented: bool, segment: u64);
    pub(super) fn sift_crt_pg_ctype_c(collid: u32) -> bool;
    pub(super) fn sift_crt_pg_deterministic(collid: u32) -> bool;
    pub(super) fn sift_crt_pg_lock_count(locks: *const LockData) -> i32;
    pub(super) fn sift_crt_pg_lock_entry(locks: *const LockData, index: i32, pid: *mut i32) -> u32;
    pub(super) fn sift_crt_pg_lock_free(locks: *mut LockData);
    pub(super) fn sift_crt_pg_set_latch(procno: i32);
    pub(super) fn sift_crt_pg_backoff(tries: i32);
    pub(super) fn sift_crt_pg_worker_type() -> *const c_char;
    pub(super) fn sift_crt_pg_stamp_worker(worker: *mut BackgroundWorker, build: *const c_char);
    pub(super) fn sift_crt_pg_worker_build() -> *const c_char;
}
use sift_abi::{HostMemCtx, HostRel, PgErrorData, PgExplainState, PgNode, SiftErrBuf, SiftStatus};
macro_rules! pg_actions {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*);)*) => {
        mod raw_actions {
            use super::*;
            unsafe extern "C" {
                $(
                    $(#[$attr])*
                    pub(super) fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;
                )*
            }
        }
        $(
            $(#[$attr])*
            #[inline]
            pub(crate) unsafe fn $name($($arg: $ty),*) -> Result<(), sift_host::SiftError> {
                sift_pg_base::pg::pg_try(|eb| unsafe { raw_actions::$name($($arg,)* eb) })
            }
        )*
    };
}
macro_rules! pg_ret_actions {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*);)*) => {
        mod raw_ret_actions {
            use super::*;
            unsafe extern "C" {
                $(
                    $(#[$attr])*
                    pub(super) fn $name($($arg: $ty,)* out_ret: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
                )*
            }
        }
        $(
            $(#[$attr])*
            #[inline]
            pub(crate) unsafe fn $name($($arg: $ty),*) -> Result<u64, sift_host::SiftError> {
                let mut ret = 0u64;
                sift_pg_base::pg::pg_try(|eb| unsafe { raw_ret_actions::$name($($arg,)* &mut ret, eb) })?;
                Ok(ret)
            }
        )*
    };
}
macro_rules! pg_ptr_actions {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        mod raw_ptr_actions {
            use super::*;
            unsafe extern "C" {
                $(
                    $(#[$attr])*
                    pub(super) fn $name($($arg: $ty,)* out_ret: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
                )*
            }
        }
        $(
            $(#[$attr])*
            #[inline]
            pub(crate) unsafe fn $name($($arg: $ty),*) -> Result<$ret, sift_host::SiftError> {
                let mut ret = 0u64;
                sift_pg_base::pg::pg_try(|eb| unsafe { raw_ptr_actions::$name($($arg,)* &mut ret, eb) })?;
                Ok(core::ptr::with_exposed_provenance_mut::<u8>(ret as usize).cast())
            }
        )*
    };
}
macro_rules! pg_queries {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*);)*) => {
        unsafe extern "C" {
            $(
                $(#[$attr])*
                pub(crate) fn $name($($arg: $ty),*) -> u64;
            )*
        }
    };
}
macro_rules! pg_ptr_queries {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*) -> *const $ret:ty;)*) => {
        mod raw_const_queries {
            use super::*;
            unsafe extern "C" {
                $(
                    $(#[$attr])*
                    pub(super) fn $name($($arg: $ty),*) -> u64;
                )*
            }
        }
        $(
            $(#[$attr])*
            #[inline]
            pub(crate) unsafe fn $name($($arg: $ty),*) -> *const $ret {
                core::ptr::with_exposed_provenance(unsafe { raw_const_queries::$name($($arg),*) } as usize)
            }
        )*
    };
    (mut; $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*) -> *mut $ret:ty;)*) => {
        mod raw_mut_queries {
            use super::*;
            unsafe extern "C" {
                $(
                    $(#[$attr])*
                    pub(super) fn $name($($arg: $ty),*) -> u64;
                )*
            }
        }
        $(
            $(#[$attr])*
            #[inline]
            pub(crate) unsafe fn $name($($arg: $ty),*) -> *mut $ret {
                core::ptr::with_exposed_provenance_mut(unsafe { raw_mut_queries::$name($($arg),*) } as usize)
            }
        )*
    };
}
#[inline]
pub(crate) unsafe fn sift_crt_pg_arg_ptr<T>(p0: *const sift_abi::HostCallInfo, i0: i64) -> *mut T {
    core::ptr::with_exposed_provenance_mut(unsafe { sift_crt_pg_arg(p0, i0) } as usize)
}
pg_actions! {
    sift_crt_pg_evict_all(p0: *mut SiftCacheKind);
    sift_crt_pg_seek_block(p0: *mut sift_abi::HostBufFile, i1: i64);
    sift_crt_pg_put_values(p0: *mut ReturnSetInfo, p1: *mut u64, p2: *mut bool);
    sift_crt_pg_open_group(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_close_group(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_phase_total(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, p2: *mut SiftBoundValue);
    sift_crt_pg_test_wait(i1: i64);
    sift_crt_pg_gate_verify();
    sift_crt_pg_run_phase(i1: i64);
    sift_crt_pg_disk_limit(u0: u64);
    sift_crt_pg_notice(p0: *mut core::ffi::c_char);
    sift_crt_pg_read_page(index: *mut HostRel, dst: *mut u8, block: u32, gen_id: u64, kind: i32, used: *mut u32);
    sift_crt_pg_peek_meta(index: *mut HostRel, held: i32, dst: *mut u8, is_new: *mut bool, valid: *mut bool, kind: *mut u16, used: *mut u32);
    sift_crt_pg_rescan(p0: *mut sift_abi::HostRel);
    sift_crt_pg_derived_request(p0: *mut sift_abi::HostRel);
    sift_crt_pg_rescan_one(oid: u32);
    sift_crt_pg_restart_derived(index: *mut HostRel, restart: *mut bool);
    sift_crt_pg_derived_wants_restart(index: *mut HostRel, restart: *mut bool);
    sift_crt_pg_run_step(step: CCheckStepFn, arg: *mut u8, cx: *mut sift_abi::HostMemCtx, error: *mut *mut PgErrorData, code: *mut i32);
    sift_crt_pg_status_row(candidate: *mut u8, row: *mut u8, cx: *mut HostMemCtx, rollback: bool, error: *mut *mut sift_abi::PgErrorData, result: *mut u64);
    sift_crt_pg_extent_add(p0: *mut SiftExtentList, u0: u64);
    sift_crt_pg_next_buffer(p0: *mut sift_abi::HostReadStream, u0: u64, out_u1: *mut u64, out_i0: *mut i64);
    sift_crt_pg_read_buffer(index: *mut HostRel, block: u32, timed: bool, elapsed: *mut u64, buffer: *mut i32);
    sift_crt_pg_page_data(index: *mut HostRel, gen_id: u64, lock: bool, buf: i32, end: usize, data: *mut *const u8);
    sift_crt_pg_wait_latch(u0: u64, i0: i64);
    sift_crt_pg_log_pages(p0: *mut sift_abi::HostRel, p1: *mut i32, p2: *mut core::ffi::c_char, i0: i64);
    sift_crt_pg_depend_begin(p0: *mut SiftDependScan, u0: u64, u1: u64, u2: u64);
    sift_crt_pg_depend_end(p0: *mut SiftDependScan);
    sift_crt_pg_owner_sql(p0: *mut SiftOwnerSql, u0: u64);
    sift_crt_pg_lock_vacuum(p0: *mut sift_abi::HostRel);
    sift_crt_pg_lock_extension(p0: *mut sift_abi::HostRel);
    sift_crt_pg_arrive_wait(p0: *mut SiftParBarrier, u0: u64);
    sift_crt_pg_sleep_joined(p0: *mut SiftParBarrier, u0: u64);
    sift_crt_pg_rethrow(p0: *mut PgErrorData);
    sift_crt_pg_worker_ok(index: *mut sift_abi::HostRel, job: i32, start: i64);
    sift_crt_pg_update_reads(p0: *mut sift_abi::HostRel, p1: *mut u8, p2: *mut SiftMetaReads, i0: i64);
    sift_crt_pg_check_derived(p0: *mut SiftCheck, u0: u64);
    sift_crt_pg_prevent_write(p0: *mut core::ffi::c_char);
    sift_crt_pg_json_swap(p0: *mut Query);
    sift_crt_pg_facet_begin(p0: *mut SiftFacetRecheck, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, p3: *mut sift_abi::HostSnap, u0: u64);
    sift_crt_pg_facet_end(p0: *mut SiftFacetRecheck);
    sift_crt_pg_tbm_end(p0: *mut TBMPrivateIterator);
    sift_crt_pg_filter_build(p0: *mut core::ffi::c_char);
    sift_crt_pg_record_reuse(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_replay_reuse(p0: *mut sift_abi::ffi::CRelFileLocator, u0: u64);
    sift_crt_pg_invalid_reuse(u0: u64);
    sift_crt_pg_postwal_fault();
    sift_crt_pg_phase_inputs(p0: *mut SiftPhaseInputs);
    sift_crt_pg_resource_bound(p0: *mut SiftPhaseInputs, p1: *mut SiftBoundValue, i1: i64);
    sift_crt_pg_bulk_write(p0: *mut BulkWriteState, p1: *mut PGIOAlignedBlock, u0: u64);
    sift_crt_pg_bulk_finish(p0: *mut BulkWriteState);
    sift_crt_pg_reserve_blocks(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char);
    sift_crt_pg_store_release(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::ffi::CSiftExtent, i1: i64);
    sift_crt_pg_parallel_attach(p0: *mut ParallelContext, what: *const core::ffi::c_char, index: *mut sift_abi::HostRel);
    sift_crt_pg_parallel_destroy(p0: *mut ParallelContext);
    sift_crt_pg_worker_activity(toc: *mut u8);
    sift_crt_pg_instr_start();
    sift_crt_pg_instr_end(p0: *mut BufferUsage, p1: *mut WalUsage);
    sift_crt_pg_parts(p0: *mut SiftApiRel, p1: *mut PartRow);
    sift_crt_pg_derived_maintain(p1: *mut MaintainResult, u0: u64);
    sift_crt_pg_derived_status(p0: *mut StatusRow, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, p3: *mut sift_abi::HostRel);
    sift_crt_pg_start_tx();
    sift_crt_pg_scan_end(p0: *mut TableScanDescData);
    sift_crt_pg_backend_status(i1: i64, out_u0: *mut u64, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_i2: *mut i64);
    sift_crt_pg_deconstruct_array(p0: *mut ArrayType, u0: u64, u1: u64, i1: i64, out_p0: *mut *mut u64, out_p1: *mut *mut bool, out_i1: *mut i64);
}
pg_ret_actions! {
    sift_crt_pg_cache_oldest(p0: *mut SiftCacheKind);
    sift_crt_pg_evict_one(p0: *mut SiftCacheKind);
    sift_crt_pg_extend_zeroed(p0: *mut sift_abi::HostRel, p1: *mut BufferAccessStrategyData, u0: u64);
    sift_crt_pg_numeric_uint(u0: u64);
    sift_crt_pg_text_csv(p0: *mut core::ffi::c_char);
    sift_crt_pg_numeric_sub(u0: u64, u1: u64);
    sift_crt_pg_numeric_in(p0: *mut core::ffi::c_char);
    sift_crt_pg_row_visible(u0: u64, u1: u64);
    sift_crt_pg_walk_freelist(p0: *mut sift_abi::HostRel, p1: *mut u8, p2: *mut u8);
    sift_crt_pg_maint_step(p0: *mut sift_abi::HostRel, p1: *mut SiftMaintClaim);
    sift_crt_pg_lower_ascii(u0: u64);
    sift_crt_pg_log_reuse(p0: *mut sift_abi::HostRel, u0: u64, u1: u64);
    sift_crt_pg_depend_next(p0: *mut SiftDependScan, p1: *mut SiftDependEdge);
    sift_crt_pg_first_attr(u0: u64, out_u1: *mut u64);
    sift_crt_pg_lock_partition(p0: *mut sift_abi::HostRel, u0: u64, u1: u64, i1: i64, i2: i64);
    sift_crt_pg_check_removable(p0: *mut sift_abi::HostRel, u0: u64);
    sift_crt_pg_oldest_xid(p0: *mut sift_abi::HostRel);
    sift_crt_pg_extend_batch(p0: *mut sift_abi::HostRel, u0: u64);
    sift_crt_pg_register_worker(p0: *mut core::ffi::c_char, p1: *mut core::ffi::c_char, p2: *mut u8, u0: u64, u1: u64);
    sift_crt_pg_check_maintain(u0: u64, u1: u64);
    sift_crt_pg_invalidations(out_p0: *mut *mut u32);
    sift_crt_pg_scan_indexes(p0: *mut sift_abi::HostRel, p1: *mut u64, u0: u64, i1: i64);
    sift_crt_pg_class_info(u0: u64, u3: u64, out_p0: *mut *mut ArrayType, out_u1: *mut u64, out_u2: *mut u64);
    sift_crt_pg_index_list(p0: *mut sift_abi::HostRel, out_p0: *mut *mut u32);
    sift_crt_pg_index_options(p0: *mut sift_abi::HostRel, p2: *mut u8, out_p1: *mut *mut u8, out_p2: *mut *mut u8, out_u0: *mut u64);
    sift_crt_pg_may_inspect(u0: u64, u1: u64);
    sift_crt_pg_acl_mask(u0: u64, u1: u64);
    sift_crt_pg_try_lock_oid(u0: u64, i1: i64);
    sift_crt_pg_superuser(u0: u64);
    sift_crt_pg_is_owner(u0: u64, u1: u64);
    sift_crt_pg_inspect_target(u0: u64, out_p0: *mut *mut core::ffi::c_char, out_p1: *mut *mut core::ffi::c_char, out_u0: *mut u64, out_u1: *mut u64);
    sift_crt_pg_check_trigger(p0: *mut sift_abi::HostCallInfo, p1: *mut core::ffi::c_char);
    sift_crt_pg_json_calls(p0: *mut sift_abi::PgNode);
    sift_crt_pg_copy_datum(u0: u64, u1: u64, i1: i64);
    sift_crt_pg_compare_datum(p0: *mut SiftArgState, u0: u64);
    sift_crt_pg_estimate_datum(u0: u64, u1: u64, u2: u64, i1: i64);
    sift_crt_pg_restore_datum(p0: *mut core::ffi::c_char, out_p0: *mut *mut core::ffi::c_char, out_u0: *mut u64);
    sift_crt_pg_facet_verify(p0: *mut SiftFacetRecheck, p1: *mut sift_abi::ffi::CItemPointerData, p2: *mut u8, u0: u64);
    sift_crt_pg_tbm_next(p0: *mut TBMPrivateIterator, p1: *mut u32, p2: *mut bool, p3: *mut u16, p4: *mut i32);
    sift_crt_pg_reuse_data(p0: *mut XLogReaderState, out_p1: *mut *mut core::ffi::c_char, out_u0: *mut u64);
    sift_crt_pg_epoch_hold(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostMemCtx);
    sift_crt_pg_apply_batch(p0: *mut u8, p1: *mut u8, p2: *mut SiftCombHdr, u0: u64, out_p3: *mut *mut PgErrorData);
    sift_crt_pg_grow_lease(p0: *mut u8, p1: *mut u8, p2: *mut SiftMetaLeaseSlot, u0: u64, i0: i64, out_u1: *mut u64);
    sift_crt_pg_form_tuple(p0: *mut sift_abi::HostCallInfo, p1: *mut u64, p2: *mut bool, p3: *mut sift_abi::PgTupleDesc);
    sift_crt_pg_limit_defaults(p0: *mut SiftResource, p1: *mut SiftPhaseInputs);
    sift_crt_pg_reserve_below(p0: *mut sift_abi::HostRel, u0: u64, u1: u64, u2: u64, i1: i64, out_u3: *mut u64);
    sift_crt_pg_new_locked(p0: *mut sift_abi::HostRel, u0: u64);
    sift_crt_pg_parallel_init(p0: *mut ParallelContext, p1: *mut u64, u0: u64, i1: i64);
    sift_crt_pg_parallel_launch(p0: *mut ParallelContext);
    sift_crt_pg_exit_parallel();
    sift_crt_pg_enter_parallel();
    sift_crt_pg_serialize_snapshot(p0: *mut sift_abi::HostSnap, p1: *mut core::ffi::c_char);
    sift_crt_pg_snapshot_space(p0: *mut sift_abi::HostSnap);
    sift_crt_pg_instr_accum(p0: *mut BufferUsage, p1: *mut WalUsage, i2: i64);
    sift_crt_pg_space(p0: *mut SiftApiRel, p1: *mut SiftApiSpace);
    sift_crt_pg_long_words(p0: *mut SiftApiRel);
    sift_crt_pg_maintain(p0: *mut SiftApiRel, p1: *mut MaintainResult, u0: u64);
    sift_crt_pg_status(p0: *mut SiftApiRel, p1: *mut StatusRow, p2: *mut SiftApiSpace);
    sift_crt_pg_derived_base(p0: *mut sift_abi::HostRel, u0: u64);
    sift_crt_pg_pace_enter(u0: u64, i1: i64);
    sift_crt_pg_unapplied(p0: *mut sift_abi::HostRel, u0: u64);
    sift_crt_pg_backlog(p0: *mut SiftApiRel);
    sift_crt_pg_scan_next(p0: *mut TableScanDescData, p1: *mut u8);
    sift_crt_pg_index_info(u0: u64, out_u1: *mut u64, out_u2: *mut u64);
    sift_crt_pg_conflicts(p0: *mut LOCKTAG, i1: i64);
    sift_crt_pg_backend_count();
    sift_crt_pg_key_fits(u0: u64, u1: u64, i1: i64);
    sift_crt_pg_qual_array(p0: *mut PgNode, p1: *mut sift_abi::PgNode, p2: *mut sift_abi::PgNode);
}
pg_ptr_actions! {
    sift_crt_pg_resize_huge(p0: *mut sift_abi::HostMemCtx, p1: *mut u8, u0: u64) -> *mut u8;
    sift_crt_pg_create_generation(p0: *mut HostMemCtx, p1: *mut core::ffi::c_char) -> *mut HostMemCtx;
    sift_crt_pg_create_cache_root() -> *mut HostMemCtx;
    sift_crt_pg_create_slab(u0: u64, out_u1: *mut u64) -> *mut HostMemCtx;
    sift_crt_pg_enter_owner(p0: *mut *mut ResourceOwnerData) -> *mut ResourceOwnerData;
    sift_crt_pg_quote_ident(p0: *mut sift_abi::HostRel) -> *mut c_char;
    sift_crt_pg_progress_open(u0: u64, inputs: *mut u8) -> *mut HostRel;
    sift_crt_pg_alloc_local() -> *mut u8;
    sift_crt_pg_begin_stream(p0: *mut sift_abi::HostRel, p1: *mut BufferAccessStrategyData, p2: *mut u8, p3: *mut u8, u0: u64, u1: u64) -> *mut sift_abi::HostReadStream;
    sift_crt_pg_read_view(p0: *mut sift_abi::HostRel) -> *mut SiftDirSnapshot;
    sift_crt_pg_arg_meta(p0: *mut sift_abi::HostCallInfo, u0: u64, u1: u64, u2: u64) -> *mut u8;
    sift_crt_pg_arg_init(p0: *mut sift_abi::HostCallInfo) -> *mut HostMemCtx;
    sift_crt_pg_arg_bytea(p0: *mut sift_abi::HostCallInfo) -> *const u8;
    sift_crt_pg_serialize_datum(p0: *mut core::ffi::c_char, u0: u64, u1: u64, u2: u64, i1: i64) -> *mut u8;
    sift_crt_pg_tbm_begin(p0: *mut TIDBitmap) -> *mut u8;
    sift_crt_pg_bulk_start(p0: *mut sift_abi::HostRel, i1: i64) -> *mut BulkWriteState;
    sift_crt_pg_bulk_buffer(p0: *mut BulkWriteState) -> *mut u8;
    sift_crt_pg_parallel_create(p0: *mut core::ffi::c_char, i1: i64, out_u0: *mut u64, out_u1: *mut u64) -> *mut ParallelContext;
    sift_crt_pg_toc_insert(p0: *mut ParallelContext, u0: u64, u1: u64) -> *mut u8;
    sift_crt_pg_toc_lookup(p0: *mut u8, u0: u64, u1: u64) -> *mut u8;
    sift_crt_pg_worker_snapshot(u0: u64) -> *mut sift_abi::HostSnap;
    sift_crt_pg_register_snapshot(p0: *mut core::ffi::c_char) -> *mut sift_abi::HostSnap;
    sift_crt_pg_scan_begin(p0: *mut sift_abi::HostRel) -> *mut u8;
    sift_crt_pg_lock_status() -> *mut u8;
    sift_crt_pg_qual_copy(p0: *mut PgNode) -> *mut PgNode;
    sift_crt_pg_qual_right(p0: *mut PgNode) -> *mut PgNode;
}
pg_queries! {
    sift_crt_pg_track_lookup();
    sift_crt_pg_notices();
    sift_crt_pg_log_server(p0: *const core::ffi::c_char);
    sift_crt_pg_log(msg: *const u8, detail: *const u8, hint: *const u8);
    sift_crt_pg_phase_count();
    sift_crt_pg_resource_count();
    sift_crt_pg_progress_slots();
    sift_crt_pg_bounds_version();
    sift_crt_pg_agg_phase();
    sift_crt_pg_agg_resource();
    sift_crt_pg_progress_mutant();
    sift_crt_pg_read_usage(p0: *const u64, p1: *const u64);
    sift_crt_pg_dir_info(p0: *const SiftDirSnapshot, p1: *const u8);
    sift_crt_pg_memo_slot();
    sift_crt_pg_meta_size();
    sift_crt_pg_memo_begin();
    sift_crt_pg_opclass_slot();
    sift_crt_pg_memo_valid(p0: *const u64);
    sift_crt_pg_explain_text_format(p0: *const PgExplainState);
    sift_crt_pg_verbose(p0: *const sift_abi::PgExplainState);
    sift_crt_pg_explain_state(p0: *const PgExplainState);
    sift_crt_pg_take_refusals(p0: *const SiftRefusalNote);
    sift_crt_pg_plan_index(p0: *const PlanState);
    sift_crt_pg_lock_held();
    sift_crt_pg_combiner_layout(p0: *const u8);
    sift_crt_pg_lock_id(p0: *const sift_abi::HostRel, p1: *const u8);
    sift_crt_pg_no_xmin();
    #[cfg(not(feature = "testing"))]
    sift_crt_pg_planner();
    sift_crt_pg_rel_paths();
    sift_crt_pg_join_paths();
    sift_crt_pg_upper_paths();
    sift_crt_pg_executor_run();
    #[cfg(feature = "testing")]
    sift_crt_pg_test_plan();
    sift_crt_pg_standby_xmin();
    sift_crt_pg_can_interrupt();
    sift_crt_pg_dir_unlocked();
    sift_crt_pg_barrier(p0: *const SiftParBarrier, p1: *const u8);
    sift_crt_pg_worker_context(p0: *const core::ffi::c_char);
    sift_crt_pg_spin_init(p0: *const u8);
    sift_crt_pg_max_backends();
    sift_crt_pg_dhash_fields(p0: *const SiftShmDHashCtrl, p1: *const u8);
    sift_crt_pg_release_view(index: *mut sift_abi::HostRel, snap: *mut SiftDirSnapshot);
    sift_crt_pg_queue_fields(p0: *const SiftCombQueue, p1: *const u8);
    sift_crt_pg_lease_fields(p0: *const SiftMetaLeaseSlot, p1: *const u8);
    sift_crt_pg_shm_layout(p1: *const u8);
    sift_crt_pg_rel_info(oid: u32, fields: *mut u64);
    sift_crt_pg_quarantine(p1: *const u64);
    sift_crt_pg_shm_wait();
    sift_crt_pg_shm_wait_done();
    sift_crt_pg_opfamily(schema: *const SiftStoreSchema, att: i16);
    sift_crt_pg_arg(p0: *const sift_abi::HostCallInfo, i0: i64);
    sift_crt_pg_arg_null(p0: *const sift_abi::HostCallInfo, i0: i64);
    sift_crt_pg_arg_type(p0: *const sift_abi::HostCallInfo, i0: i64);
    #[cfg(feature = "testing")]
    sift_crt_pg_limit_count();
}
pg_ptr_queries! {
    sift_crt_pg_context_name(p0: *const HostMemCtx) -> *const c_char;
    sift_crt_pg_bounds_digest() -> *const c_char;
    sift_crt_pg_phases() -> *const u8;
    sift_crt_pg_resources() -> *const u8;
    sift_crt_pg_labels() -> *const u8;
    sift_crt_pg_module_version() -> *const c_char;
    sift_crt_pg_schema_column(schema: *const SiftStoreSchema, att: i16) -> *const u8;
    #[cfg(feature = "testing")]
    sift_crt_pg_limit_rows() -> *const u8;
    #[cfg(feature = "testing")]
    sift_crt_pg_defaults() -> *const i64;
}
pg_ptr_queries! { mut;
    sift_crt_pg_parent(p0: *const HostMemCtx) -> *mut HostMemCtx;
    sift_crt_pg_first_child(p0: *const HostMemCtx) -> *mut HostMemCtx;
    sift_crt_pg_next_child(p0: *const HostMemCtx) -> *mut HostMemCtx;
    #[cfg(feature = "testing")]
    sift_crt_pg_census_run() -> *mut u8;
    #[cfg(feature = "testing")]
    sift_crt_pg_census_util() -> *mut u8;
    sift_crt_pg_epoch_stats() -> *mut u8;
    sift_crt_pg_attach_dsa(p0: *const SiftCrtDsaAttachReq, p1: *const SiftShmDHashCtrl) -> *mut u8;
    sift_crt_pg_set_desc(p0: *const ReturnSetInfo) -> *mut u8;
    #[cfg(feature = "testing")]
    sift_crt_pg_effective() -> *mut i64;
}

unsafe extern "C" {
    pub(crate) fn sift_crt_pg_cache_check(
        value: *mut i32,
        extra: *mut *mut sift_abi::handles::GucExtra,
        source: i32,
    ) -> bool;
    pub(crate) fn sift_crt_pg_session_check(
        value: *mut *mut core::ffi::c_char,
        extra: *mut *mut sift_abi::handles::GucExtra,
        source: i32,
    ) -> bool;
    #[cfg(feature = "testing")]
    pub(crate) fn sift_crt_pg_limits_check(
        value: *mut *mut core::ffi::c_char,
        extra: *mut *mut sift_abi::handles::GucExtra,
        source: i32,
    ) -> bool;
}
