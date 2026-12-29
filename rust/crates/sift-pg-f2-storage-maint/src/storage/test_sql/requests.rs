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
macro_rules! local_request {
    ($name:ident, $($field:ident: $ty:ty),+ => |$s:ident| $body:expr) => {
        #[derive(Debug, Default)]
        pub(super) struct $name {
            $(pub(super) $field: $ty,)+
        }
        impl $name {
            pub(super) fn call(&mut self) -> Result<(), SiftError> {
                let $s = self;
                unsafe { sift_pg_base::pg::pg_try_call(|| { $body }) }
            }
        }
    };
    ($name:ident => $body:expr) => {
        #[derive(Debug, Default)]
        pub(super) struct $name;
        impl $name {
            pub(super) fn call(&self) -> Result<(), SiftError> {
                unsafe { sift_pg_base::pg::pg_try_call(|| { $body }) }
            }
        }
    };
}
request!(Argument, sift_f2t_argument, fcinfo: *mut u8, index: i64, nargs: i64, datum: u64, is_null: bool);
request!(TextArgument, sift_f2t_text_argument, fcinfo: *mut u8, data: *mut u8, index: i64, length: u64);
request!(ArrayArgument, sift_f2t_array_argument, fcinfo: *mut u8, elements: *mut u8, index: i64, text_array: i64, count: u64, has_nulls: bool);
local_request!(TextDatum, bytes: *mut u8, length_or_datum: u64 => |c| {
    c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(c.bytes.cast(), c.length_or_datum as core::ffi::c_int).addr() as u64;
});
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
local_request!(CloseRelation, relation: *mut sift_abi::HostRel, lock: i64, kind: i64 => |c| {
    match c.kind {
        1 => sift_pg_base::pg::externs::index_close(c.relation, c.lock as core::ffi::c_int),
        2 => sift_pg_base::pg::externs::table_close(c.relation, c.lock as core::ffi::c_int),
        _ => sift_pg_base::pg::externs::relation_close(c.relation, c.lock as core::ffi::c_int),
    }
});
request!(RelationInfo, sift_f2t_relation_info, relation: *mut sift_abi::HostRel, locator: *mut u8, name: *mut core::ffi::c_char, kind: i64, major: i64, oid: u64, heap: u64, blocks: u64, database: u64, lock_id: u64, local: bool, column_index: bool, resolve_major: bool);
request!(Buffer, sift_f2t_buffer, relation: *mut sift_abi::HostRel, page: *mut u8, data: *mut u8, mode: i64, lock: i64, buffer: i64, block: u64, used: u64, seal: bool, meta: bool, wal: bool, dirty: bool);
request!(PageUpdate, sift_f2t_page_update, relation: *mut sift_abi::HostRel, log: *mut u8, page: *mut u8, data: *mut u8, mode: i64, buffer: i64, size: u64, seal: bool, meta: bool);
request!(BulkWrite, sift_f2t_bulk_write, relation: *mut sift_abi::HostRel, extents: *mut u8, data: *mut u8, count: i64, generation: u64, length: u64);
request!(AbortStream, sift_f2t_abort_stream, relation: *mut sift_abi::HostRel, block: u64, holdoff: u64);
request!(Lock, sift_f2t_lock, relation: *mut sift_abi::HostRel, action: i64, key: i64, database: u64, oid: u64, block: u64, held: bool);
request!(Insert, sift_f2t_insert, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, value: i64, unique: bool);
local_request!(ReadMeta, relation: *mut sift_abi::HostRel, meta: *mut u8, entries: *mut u8, count: u64, inline_entries: bool => |c| {
    let m = if c.inline_entries {
        let mut n = 0i32;
        let res = crate::f2::storage::root::rel::meta_ops::sift_col_meta_read_inline(c.relation, (&raw mut c.entries).cast(), &mut n);
        c.count = n as u64;
        res
    } else {
        crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(c.relation)
    };
    core::ptr::write(c.meta.cast(), m);
});
local_request!(InitMeta, relation: *mut sift_abi::HostRel, kind: i64, major: u64, minor: u64, flags: u64 => |c| {
    crate::f2::storage::root::rel::meta_api::sift_col_meta_init(c.relation, c.kind as i32, c.major, c.minor as u32, c.flags as u32);
});
local_request!(UpgradeMeta, relation: *mut sift_abi::HostRel, minor: i64, flags: u64 => |c| {
    crate::f2::storage::root::rel::meta::sift_col_meta_upgrade_minor(c.relation, c.minor as u16, c.flags);
});
local_request!(NextGeneration, relation: *mut sift_abi::HostRel, generation: u64 => |c| {
    c.generation = sift_pg_base::pg::externs::sift_manifest_new_gen(c.relation, c.generation as u32);
});
local_request!(SetProbed, relation: *mut sift_abi::HostRel, generation: u64, xid: u64 => |c| {
    crate::f2::storage::root::rel::meta_api::sift_col_meta_set_probed(c.relation, c.generation as u32, c.xid as u32);
});
request!(CommitManifest, sift_f2t_commit_manifest, relation: *mut sift_abi::HostRel, key: *mut u8, drop_gens: *mut c_void, parts: *mut c_void, release: *mut c_void, scopes: *mut c_void, drop_count: i64, add_count: i64, release_count: i64, update_count: i64, part_id: u64, signature: u64);
local_request!(CheckManifest, relation: *mut sift_abi::HostRel, count: u64 => |c| {
    c.count = crate::f2::manifest::mf::rt_parts::sift_manifest_check(c.relation);
});
local_request!(SplitManifest, relation: *mut sift_abi::HostRel, low: *mut c_void, high: *mut c_void, part_id: u64 => |c| {
    c.part_id = crate::f2::manifest::mf::rt_edit::sift_manifest_split(c.relation, c.part_id, c.low.cast(), c.high.cast());
});
local_request!(MergeManifest, relation: *mut sift_abi::HostRel, left_key: *mut c_void, right_key: *mut c_void, left_id: u64, right_id: u64 => |c| {
    crate::f2::manifest::mf::rt_edit::sift_manifest_merge(c.relation, c.left_id, c.left_key.cast(), c.right_id, c.right_key.cast());
});
local_request!(ReadScopes, relation: *mut sift_abi::HostRel, meta: *mut u8, scopes: *mut c_void, count: u64 => |c| {
    let mut n = 0i32;
    c.scopes = crate::f2::manifest::mf::rt_parts::sift_manifest_read_scopes(c.relation, c.meta.cast(), &mut n).cast();
    c.count = n as u64;
});
local_request!(FindKey, relation: *mut sift_abi::HostRel, key: *mut u8, entry: *mut u8 => |c| {
    crate::f2::manifest::mf::rt_read::sift_manifest_find_key(c.relation, c.key, c.entry.cast());
});
request!(FindVersion, sift_f2t_find_version, relation: *mut sift_abi::HostRel, key: *mut u8, entry: *mut u8, part_id: u64, version: u64, found: bool);
local_request!(RehomeOwners, relation: *mut sift_abi::HostRel, count: i64, block: u64, version: u64, changed: bool => |c| {
    let mut moved = 0i32;
    c.changed = crate::f2::manifest::mf::rt_owners::sift_manifest_rehome_owners(c.relation, c.block as u32, &mut c.version, &mut moved);
    c.count = i64::from(moved);
});
local_request!(RequireOwners, relation: *mut sift_abi::HostRel => |c| {
    crate::f2::manifest::mf::rt_owners::sift_manifest_require_owners(c.relation);
});
local_request!(ReadDelta, relation: *mut sift_abi::HostRel, entry: *mut u8, anchor: *mut c_void => |c| {
    let a = crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(c.relation, c.entry.cast());
    core::ptr::write(c.anchor.cast(), a);
});
local_request!(BeginBatch, relation: *mut sift_abi::HostRel, entry: *mut u8, batch: *mut u8, version: u64, flags: u64 => |c| {
    c.batch = crate::f2::manifest::mf::rt_owners::sift_manifest_batch_begin(c.relation, c.entry.cast(), c.version, c.flags as u32).cast();
});
local_request!(ExpectBatch, batch: *mut u8, part: *mut u8, flags: u64 => |c| {
    crate::f2::manifest::batch::sift_manifest_batch_expect(c.batch.cast(), c.part.cast(), c.flags as u32);
});
local_request!(RetireBatch, batch: *mut u8, extents: *mut u8, count: i64 => |c| {
    crate::f2::manifest::batch::sift_manifest_batch_retire(c.batch.cast(), c.extents.cast(), c.count as i32);
});
local_request!(PutBatch, batch: *mut u8, part: *mut u8 => |c| {
    crate::f2::manifest::mf::rt_owners::sift_manifest_batch_put(c.batch.cast(), c.part.cast());
});
local_request!(PublishBatch, batch: *mut u8, changed: bool => |c| {
    let _ = crate::f2::manifest::mf::rt_owners::sift_manifest_batch_publish(c.batch.cast(), &mut c.changed);
});
local_request!(EndBatch, batch: *mut u8 => |c| {
    crate::f2::manifest::mf::rt_owners::sift_manifest_batch_end(c.batch.cast());
});
request!(BeginRead, sift_f2t_begin_read, relation: *mut sift_abi::HostRel, reader: *mut u8, lock: bool);
local_request!(EndRead, reader: *mut u8 => |c| {
    crate::f2::manifest::mf::rt_read::sift_struct_read_end(c.reader.cast());
});
local_request!(RecheckVersion, reader: *mut u8, version: u64 => |c| {
    c.version = crate::f2::manifest::mf::rt_read::sift_mf_recheck_version(c.reader.cast());
});
request!(OpenSource, sift_f2t_open_source, entry: *mut u8, cursor: *mut u8);
request!(NextSource, sift_f2t_next_source, relation: *mut sift_abi::HostRel, entry: *mut u8, cursor: *mut u8, page: *mut u8, depth: i64, found: bool);
local_request!(CloseSource, cursor: *mut u8 => |c| {
    crate::f2::manifest::mf::rt_parts::sift_source_close(c.cursor.cast());
});
local_request!(Allocate, relation: *mut sift_abi::HostRel, extent: *mut c_void, blocks: i64 => |c| {
    let e = crate::f2::manifest::fsm::rt::sift_fsm_alloc(c.relation, c.blocks as u32);
    core::ptr::write(c.extent.cast(), e);
});
local_request!(AllocateBelow, relation: *mut sift_abi::HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64, limit: u64, exact: bool => |c| {
    c.count = i64::from(crate::f2::manifest::fsm::rt::sift_fsm_alloc_below(c.relation, c.blocks, c.limit as u32, c.exact, c.extents.cast(), c.capacity as i32));
});
local_request!(AllocateStream, relation: *mut sift_abi::HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64 => |c| {
    c.count = i64::from(crate::f2::manifest::fsm::rt::sift_fsm_alloc_stream(c.relation, c.blocks, c.extents.cast(), c.capacity as i32));
});
local_request!(AllocateMeta, relation: *mut sift_abi::HostRel, block: u64 => |c| {
    c.block = u64::from(crate::f2::manifest::fsm::rt_release::sift_fsm_alloc_meta_page(c.relation));
});
local_request!(Release, relation: *mut sift_abi::HostRel, extents: *mut u8, count: i64, xid: u64 => |c| {
    crate::f2::manifest::fsm::rt_release::sift_fsm_release(c.relation, c.extents.cast(), c.count as i32, c.xid);
});
local_request!(Reclaim, relation: *mut sift_abi::HostRel, count: u64 => |c| {
    c.count = crate::f2::manifest::fsm::rt_release::sift_fsm_reclaim(c.relation);
});
local_request!(Sweep, relation: *mut sift_abi::HostRel, count: u64 => |c| {
    c.count = crate::f2::manifest::fsm::rt_sweep::sift_fsm_sweep_orphans(c.relation);
});
local_request!(BulkExtent, relation: *mut sift_abi::HostRel, extent: *mut c_void, blocks: u64 => |c| {
    crate::f2::manifest::rt::bulk::sift_fsm_alloc_bulk_extent(c.relation, c.blocks as u32, c.extent.cast(), core::ptr::null_mut());
});
local_request!(DrainMeta, relation: *mut sift_abi::HostRel => |c| {
    crate::f2::manifest::fsm::rt_release::sift_fsm_meta_pool_drain(c.relation);
});
request!(ReleaseUnpublished, sift_f2t_release_unpublished, relation: *mut sift_abi::HostRel, guard: *mut u8, mode: i64);
request!(ReclaimBatch, sift_f2t_reclaim_batch, relation: *mut sift_abi::HostRel);
request!(ShareRoot, sift_f2t_share_root, relation: *mut sift_abi::HostRel, buffer: i64, holdoff: u64, head: u64);
local_request!(ReadTail, relation: *mut sift_abi::HostRel, entry: *mut u8, view: *mut u8, version: u64, versioned: bool => |c| {
    if c.versioned {
        crate::f2::manifest::mf::rt_tail::sift_part_tail_read_ver(c.relation, c.entry.cast(), c.version, c.view.cast());
    } else {
        crate::f2::manifest::mf::rt_tail::sift_part_tail_read(c.relation, c.entry.cast(), c.view.cast());
    }
});
local_request!(AttachStandby => {
    crate::f2::manifest::core_f2_dsm_rt::sift_standby_recycled_attach();
});
local_request!(Epoch, relation: *mut sift_abi::HostRel, epoch: u64, enter: bool => |c| {
    c.epoch = if c.enter {
        u64::from(crate::host::sift_struct_epoch_enter(c.relation))
    } else {
        crate::host::sift_struct_epoch_floor(c.relation)
    };
});
request!(CatchRelease, sift_f2t_catch_release, buffer: i64, holdoff: u64);
request!(Maintenance, sift_f2t_maintenance, relation: *mut sift_abi::HostRel, phase: i64, progress: bool, step: bool);
local_request!(FlushSlab, relation: *mut sift_abi::HostRel, key: *mut u8, spec: *mut u8, generation: u64, flushed: bool => |c| {
    c.flushed = crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush(c.relation, c.generation, c.key, c.spec.cast());
});
request!(CacheStats, sift_f2t_cache_stats, count: u64, reset: bool);
local_request!(ReadDeletes, relation: *mut sift_abi::HostRel, data: *mut u8, count: i64, pages: i64, generation: u64, block: u64 => |c| {
    let mut cnt = 0i32;
    let mut np = 0i32;
    c.data = crate::f2::storage::l0::del::pend::stamp::sift_pend_del_read(c.relation, c.generation, c.block as u32, &mut cnt, core::ptr::null_mut(), &mut np).cast();
    c.count = i64::from(cnt);
    c.pages = i64::from(np);
});
request!(TrySeal, sift_f2t_try_seal, relation: *mut sift_abi::HostRel, part: *mut u8, flags: u64, sealed: bool);
request!(OpenPreagg, sift_f2t_open_preagg, relation: *mut sift_abi::HostRel, part: *mut u8);
request!(Visibility, sift_f2t_visibility, relation: *mut sift_abi::HostRel, guard: *mut u8, visibility: *mut u8, generation: u64, heap_pages_offset: u64);
request!(Storage, sift_f2t_storage, relation: *mut sift_abi::HostRel, store: *mut u8, schema: *mut u8, first: *mut u8, leaves: *mut c_void, kind: i64);
local_request!(PlanCache, relation: *mut sift_abi::HostRel, context: *mut sift_abi::HostMemCtx, plan: *mut u8 => |c| {
    c.plan = crate::f2::storage::root::cache::sift_plan_cache_get(c.relation, c.context).cast_mut().cast();
});
local_request!(HasLevelZero, relation: *mut sift_abi::HostRel, plan: *mut u8, context: *mut sift_abi::HostMemCtx, found: bool => |c| {
    c.found = crate::f2::manifest::mf::rt_tail::sift_plan_has_l0(c.relation, (&raw mut c.plan).cast(), c.context);
});
local_request!(EvictPlans => {
    crate::f2::storage::root::cache::sift_plan_cache_evict_all();
});
request!(ScanPlan, sift_f2t_scan_plan, relation: *mut sift_abi::HostRel, plan: *mut u8);
local_request!(CheckKeys, relation: *mut sift_abi::HostRel, result: *mut u8 => |c| {
    c.result = crate::f2::storage::root::check::heap::sift_f2_check_keys(c.relation).cast();
});
local_request!(PackTails, relation: *mut sift_abi::HostRel, count: i64 => |c| {
    c.count = i64::from(crate::f2::storage::root::maint::pack::sift_compact_pack_tails(c.relation));
});
request!(BeginPull, sift_f2t_begin_pull, relation: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, spec: *mut u8, pull: *mut c_void);
request!(NextPull, sift_f2t_next_pull, pull: *mut c_void, batch: *mut u8);
request!(EndPull, sift_f2t_end_pull, pull: *mut c_void);
request!(CardView, sift_f2t_card_view, view: *mut u8, oid: u64, exact: bool);
request!(PinWindow, sift_f2t_pin_window, relation: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, window: *mut u8, schema: *mut u8, predicates: *mut sift_abi::PgList, count: i64);
request!(TakeTable, sift_f2t_take_table, window: *mut u8, relation: *mut sift_abi::HostRel, schema: *mut u8, pin: *mut u8);
request!(WindowStats, sift_f2t_window_stats, window: *mut u8, stats: u64);
request!(FeedWindow, sift_f2t_feed_window, window: *mut u8, arena: *mut u8, selection: *mut c_void, rows: u64, count: u64, found: bool);
local_request!(EndWindow, window: *mut u8 => |c| {
    crate::f2::storage::root::scan::pin_slot::sift_pin_win_end(c.window.cast());
});
request!(CreateArena, sift_f2t_create_arena, context: *mut sift_abi::HostMemCtx, arena: *mut u8, bytes: u64);
local_request!(HoldPin, relation: *mut sift_abi::HostRel, store: *mut u8, part: *mut u8, pin: *mut u8, generation: u64 => |c| {
    let raw = if !c.store.is_null() {
        crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(c.relation, c.store.cast(), c.part.cast(), c.generation as u32).cast()
    } else {
        c.part.cast()
    };
    c.pin = crate::f2::storage::root::stor::gbuf::sift_f2_pin_hold(raw).cast();
});
local_request!(Unhold, handle: *mut u8, buffer: bool => |c| {
    if c.buffer {
        crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_unhold(c.handle.cast());
    } else {
        crate::f2::storage::root::stor::gbuf::sift_f2_pin_unhold(c.handle.cast());
    }
});
local_request!(HoldBuffer, relation: *mut sift_abi::HostRel, store: *mut u8, pin: *mut u8, buffer: *mut u8, index: u64 => |c| {
    let gb = crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_load(c.relation, c.store.cast(), c.pin.cast(), c.index as u32);
    c.buffer = crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_hold(gb).cast();
});
local_request!(ReadBlock, relation: *mut sift_abi::HostRel, part: *mut u8, data: *mut u8, block: u64 => |c| {
    c.data = sift_pg_table::row::orch::sift_row_pack_read_block(c.relation, c.part.cast(), c.block as u32).cast();
});
request!(UnpackGranule, sift_f2t_unpack_granule, cube: *mut u8, data: *mut u8, buffer: *mut u8, size: u64, count: u64, valid: bool);
request!(ReadLedger, sift_f2t_read_ledger, relation: *mut sift_abi::HostRel, meta: *mut u8, ledger: *mut u8);
request!(LedgerRecord, sift_f2t_ledger_record, ledger: *mut u8, record: *mut u8, index: i64);
request!(DerivedPart, sift_f2t_derived_part, relation: *mut sift_abi::HostRel, part_id: u64);
request!(WriteLedger, sift_f2t_write_ledger, relation: *mut sift_abi::HostRel, before: *mut u8, after: *mut u8, guard: *mut u8);
