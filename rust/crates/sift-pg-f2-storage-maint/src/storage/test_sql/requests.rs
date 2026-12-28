use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
macro_rules! request {
    ($name:ident, $function:ident, $($field:ident: $ty:ty),+) => {
        #[repr(C)]
        #[derive(Debug,Default)]
        pub(super) struct $name {
            $(pub(super) $field: $ty,)+
        }
        impl $name {
            pub(super) fn call(&mut self) -> Result<(), SiftError> {
                unsafe extern "C" {
                    fn $function(request:*mut $name, err:*mut SiftErrBuf)->SiftStatus;
                }
                crate::guard::call_host(|err|unsafe{$function(self,err)})
            }
        }
    };
    ($name:ident, $function:ident) => {
        #[derive(Default,Debug)]
        pub(super) struct $name;
        impl $name {
            pub(super) fn call(&self)->Result<(),SiftError>{
                unsafe extern "C"{fn $function(err:*mut SiftErrBuf)->SiftStatus;}
                crate::guard::call_host(|err|unsafe{$function(err)})
            }
        }
    };
}
request!(Argument, sift_f2t_argument, fcinfo: *mut u8, index: i64, nargs: i64, datum: u64, is_null: bool);
request!(TextArgument, sift_f2t_text_argument, fcinfo: *mut u8, data: *mut u8, index: i64, length: u64);
request!(ArrayArgument, sift_f2t_array_argument, fcinfo: *mut u8, elements: *mut u8, index: i64, text_array: i64, count: u64, has_nulls: bool);
request!(TextDatum, sift_f2t_text_datum, bytes: *mut u8, length_or_datum: u64);
request!(ByteaDatum, sift_f2t_bytea_datum, bytes: *mut u8, length_or_datum: u64);
request!(IntegerArray, sift_f2t_integer_array, values: *mut u64, count: i64, datum: u64);
request!(RecordDatum, sift_f2t_record_datum, fcinfo: *mut u8, values: *mut u64, nulls: *mut bool, datum: u64);
request!(BeginSet, sift_f2t_begin_set, fcinfo: *mut u8, result: *mut u8);
request!(AppendRow, sift_f2t_append_row, result: *mut u8, values: *mut u64, nulls: *mut bool);
request!(ItemPointer, sift_f2t_item_pointer, tid: u64);
request!(PayloadText, sift_f2t_payload_text, bytes: *mut u8, length_or_datum: u64, path: bool, numeric: bool);
request!(Subtransaction, sift_f2t_subtransaction, relation: *mut sift_abi::HostRel, kind: i64, mode: i64, result: u64, check: bool);
request!(Usage, sift_f2t_usage, hits: i64, reads: i64, dirtied: i64, written: i64, temp_reads: i64, temp_writes: i64, wal_bytes: u64);
request!(Transaction, sift_f2t_transaction, snapshot: *mut sift_abi::HostSnap, context: *mut sift_abi::HostMemCtx, flags: i64, xid: u64, top_xid: u64, next_xid: u64, database: u64, sub_xid: u64);
request!(MemoryContext, sift_f2t_memory_context, context: *mut sift_abi::HostMemCtx, name: *mut core::ffi::c_char, action: i64);
request!(CString, sift_f2t_c_string, text: *mut u8, datum: u64);
request!(OpenRelation, sift_f2t_open_relation, relation: *mut sift_abi::HostRel, lock: i64, kind: i64, oid: u64);
request!(CloseRelation, sift_f2t_close_relation, relation: *mut sift_abi::HostRel, lock: i64, kind: i64);
request!(RelationInfo, sift_f2t_relation_info, relation: *mut sift_abi::HostRel, locator: *mut u8, name: *mut core::ffi::c_char, kind: i64, major: i64, oid: u64, heap: u64, blocks: u64, database: u64, lock_id: u64, local: bool, column_index: bool, resolve_major: bool);
request!(Buffer, sift_f2t_buffer, relation: *mut sift_abi::HostRel, page: *mut u8, data: *mut u8, mode: i64, lock: i64, buffer: i64, block: u64, used: u64, seal: bool, meta: bool, wal: bool, dirty: bool);
request!(PageUpdate, sift_f2t_page_update, relation: *mut sift_abi::HostRel, log: *mut u8, page: *mut u8, data: *mut u8, mode: i64, buffer: i64, size: u64, seal: bool, meta: bool);
request!(BulkWrite, sift_f2t_bulk_write, relation: *mut sift_abi::HostRel, extents: *mut u8, data: *mut u8, count: i64, generation: u64, length: u64);
request!(AbortStream, sift_f2t_abort_stream, relation: *mut sift_abi::HostRel, block: u64, holdoff: u64);
request!(Lock, sift_f2t_lock, relation: *mut sift_abi::HostRel, action: i64, key: i64, database: u64, oid: u64, block: u64, held: bool);
request!(Insert, sift_f2t_insert, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, value: i64, unique: bool);
request!(ReadMeta, sift_f2t_read_meta, relation: *mut sift_abi::HostRel, meta: *mut u8, entries: *mut u8, count: u64, inline_entries: bool);
request!(InitMeta, sift_f2t_init_meta, relation: *mut sift_abi::HostRel, kind: i64, major: u64, minor: u64, flags: u64);
request!(UpgradeMeta, sift_f2t_upgrade_meta, relation: *mut sift_abi::HostRel, minor: i64, flags: u64);
request!(NextGeneration, sift_f2t_next_generation, relation: *mut sift_abi::HostRel, generation: u64);
request!(SetProbed, sift_f2t_set_probed, relation: *mut sift_abi::HostRel, generation: u64, xid: u64);
request!(CommitManifest, sift_f2t_commit_manifest, relation: *mut sift_abi::HostRel, key: *mut u8, drop_gens: *mut c_void, parts: *mut c_void, release: *mut c_void, scopes: *mut c_void, drop_count: i64, add_count: i64, release_count: i64, update_count: i64, part_id: u64, signature: u64);
request!(CheckManifest, sift_f2t_check_manifest, relation: *mut sift_abi::HostRel, count: u64);
request!(SplitManifest, sift_f2t_split_manifest, relation: *mut sift_abi::HostRel, low: *mut c_void, high: *mut c_void, part_id: u64);
request!(MergeManifest, sift_f2t_merge_manifest, relation: *mut sift_abi::HostRel, left_key: *mut c_void, right_key: *mut c_void, left_id: u64, right_id: u64);
request!(ReadScopes, sift_f2t_read_scopes, relation: *mut sift_abi::HostRel, meta: *mut u8, scopes: *mut c_void, count: u64);
request!(FindKey, sift_f2t_find_key, relation: *mut sift_abi::HostRel, key: *mut u8, entry: *mut u8);
request!(FindVersion, sift_f2t_find_version, relation: *mut sift_abi::HostRel, key: *mut u8, entry: *mut u8, part_id: u64, version: u64, found: bool);
request!(RehomeOwners, sift_f2t_rehome_owners, relation: *mut sift_abi::HostRel, count: i64, block: u64, version: u64, changed: bool);
request!(RequireOwners, sift_f2t_require_owners, relation: *mut sift_abi::HostRel);
request!(ReadDelta, sift_f2t_read_delta, relation: *mut sift_abi::HostRel, entry: *mut u8, anchor: *mut c_void);
request!(BeginBatch, sift_f2t_begin_batch, relation: *mut sift_abi::HostRel, entry: *mut u8, batch: *mut u8, version: u64, flags: u64);
request!(ExpectBatch, sift_f2t_expect_batch, batch: *mut u8, part: *mut u8, flags: u64);
request!(RetireBatch, sift_f2t_retire_batch, batch: *mut u8, extents: *mut u8, count: i64);
request!(PutBatch, sift_f2t_put_batch, batch: *mut u8, part: *mut u8);
request!(PublishBatch, sift_f2t_publish_batch, batch: *mut u8, changed: bool);
request!(EndBatch, sift_f2t_end_batch, batch: *mut u8);
request!(BeginRead, sift_f2t_begin_read, relation: *mut sift_abi::HostRel, reader: *mut u8, lock: bool);
request!(EndRead, sift_f2t_end_read, reader: *mut u8);
request!(RecheckVersion, sift_f2t_recheck_version, reader: *mut u8, version: u64);
request!(OpenSource, sift_f2t_open_source, entry: *mut u8, cursor: *mut u8);
request!(NextSource, sift_f2t_next_source, relation: *mut sift_abi::HostRel, entry: *mut u8, cursor: *mut u8, page: *mut u8, depth: i64, found: bool);
request!(CloseSource, sift_f2t_close_source, cursor: *mut u8);
request!(Allocate, sift_f2t_allocate, relation: *mut sift_abi::HostRel, extent: *mut c_void, blocks: i64);
request!(AllocateBelow, sift_f2t_allocate_below, relation: *mut sift_abi::HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64, limit: u64, exact: bool);
request!(AllocateStream, sift_f2t_allocate_stream, relation: *mut sift_abi::HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64);
request!(AllocateMeta, sift_f2t_allocate_meta, relation: *mut sift_abi::HostRel, block: u64);
request!(Release, sift_f2t_release, relation: *mut sift_abi::HostRel, extents: *mut u8, count: i64, xid: u64);
request!(Reclaim, sift_f2t_reclaim, relation: *mut sift_abi::HostRel, count: u64);
request!(Sweep, sift_f2t_sweep, relation: *mut sift_abi::HostRel, count: u64);
request!(BulkExtent, sift_f2t_bulk_extent, relation: *mut sift_abi::HostRel, extent: *mut c_void, blocks: u64);
request!(DrainMeta, sift_f2t_drain_meta, relation: *mut sift_abi::HostRel);
request!(ReleaseUnpublished, sift_f2t_release_unpublished, relation: *mut sift_abi::HostRel, guard: *mut u8, mode: i64);
request!(ReclaimBatch, sift_f2t_reclaim_batch, relation: *mut sift_abi::HostRel);
request!(ShareRoot, sift_f2t_share_root, relation: *mut sift_abi::HostRel, buffer: i64, holdoff: u64, head: u64);
request!(ReadTail, sift_f2t_read_tail, relation: *mut sift_abi::HostRel, entry: *mut u8, view: *mut u8, version: u64, versioned: bool);
request!(AttachStandby, sift_f2t_attach_standby);
request!(Epoch, sift_f2t_epoch, relation: *mut sift_abi::HostRel, epoch: u64, enter: bool);
request!(CatchRelease, sift_f2t_catch_release, buffer: i64, holdoff: u64);
request!(Maintenance, sift_f2t_maintenance, relation: *mut sift_abi::HostRel, phase: i64, progress: bool, step: bool);
request!(FlushSlab, sift_f2t_flush_slab, relation: *mut sift_abi::HostRel, key: *mut u8, spec: *mut u8, generation: u64, flushed: bool);
request!(CacheStats, sift_f2t_cache_stats, count: u64, reset: bool);
request!(ReadDeletes, sift_f2t_read_deletes, relation: *mut sift_abi::HostRel, data: *mut u8, count: i64, pages: i64, generation: u64, block: u64);
request!(TrySeal, sift_f2t_try_seal, relation: *mut sift_abi::HostRel, part: *mut u8, flags: u64, sealed: bool);
request!(OpenPreagg, sift_f2t_open_preagg, relation: *mut sift_abi::HostRel, part: *mut u8);
request!(Visibility, sift_f2t_visibility, relation: *mut sift_abi::HostRel, guard: *mut u8, visibility: *mut u8, generation: u64, heap_pages_offset: u64);
request!(Storage, sift_f2t_storage, relation: *mut sift_abi::HostRel, store: *mut u8, schema: *mut u8, first: *mut u8, leaves: *mut c_void, kind: i64);
request!(PlanCache, sift_f2t_plan_cache, relation: *mut sift_abi::HostRel, context: *mut sift_abi::HostMemCtx, plan: *mut u8);
request!(HasLevelZero, sift_f2t_has_level_zero, relation: *mut sift_abi::HostRel, plan: *mut u8, context: *mut sift_abi::HostMemCtx, found: bool);
request!(EvictPlans, sift_f2t_evict_plans);
request!(ScanPlan, sift_f2t_scan_plan, relation: *mut sift_abi::HostRel, plan: *mut u8);
request!(CheckKeys, sift_f2t_check_keys, relation: *mut sift_abi::HostRel, result: *mut u8);
request!(PackTails, sift_f2t_pack_tails, relation: *mut sift_abi::HostRel, count: i64);
request!(BeginPull, sift_f2t_begin_pull, relation: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, spec: *mut u8, pull: *mut c_void);
request!(NextPull, sift_f2t_next_pull, pull: *mut c_void, batch: *mut u8);
request!(EndPull, sift_f2t_end_pull, pull: *mut c_void);
request!(CardView, sift_f2t_card_view, view: *mut u8, oid: u64, exact: bool);
request!(PinWindow, sift_f2t_pin_window, relation: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, window: *mut u8, schema: *mut u8, predicates: *mut sift_abi::PgList, count: i64);
request!(TakeTable, sift_f2t_take_table, window: *mut u8, relation: *mut sift_abi::HostRel, schema: *mut u8, pin: *mut u8);
request!(WindowStats, sift_f2t_window_stats, window: *mut u8, stats: u64);
request!(FeedWindow, sift_f2t_feed_window, window: *mut u8, arena: *mut u8, selection: *mut c_void, rows: u64, count: u64, found: bool);
request!(EndWindow, sift_f2t_end_window, window: *mut u8);
request!(CreateArena, sift_f2t_create_arena, context: *mut sift_abi::HostMemCtx, arena: *mut u8, bytes: u64);
request!(HoldPin, sift_f2t_hold_pin, relation: *mut sift_abi::HostRel, store: *mut u8, part: *mut u8, pin: *mut u8, generation: u64);
request!(Unhold, sift_f2t_unhold, handle: *mut u8, buffer: bool);
request!(HoldBuffer, sift_f2t_hold_buffer, relation: *mut sift_abi::HostRel, store: *mut u8, pin: *mut u8, buffer: *mut u8, index: u64);
request!(ReadBlock, sift_f2t_read_block, relation: *mut sift_abi::HostRel, part: *mut u8, data: *mut u8, block: u64);
request!(UnpackGranule, sift_f2t_unpack_granule, cube: *mut u8, data: *mut u8, buffer: *mut u8, size: u64, count: u64, valid: bool);
request!(ReadLedger, sift_f2t_read_ledger, relation: *mut sift_abi::HostRel, meta: *mut u8, ledger: *mut u8);
request!(LedgerRecord, sift_f2t_ledger_record, ledger: *mut u8, record: *mut u8, index: i64);
request!(DerivedPart, sift_f2t_derived_part, relation: *mut sift_abi::HostRel, part_id: u64);
request!(WriteLedger, sift_f2t_write_ledger, relation: *mut sift_abi::HostRel, before: *mut u8, after: *mut u8, guard: *mut u8);
