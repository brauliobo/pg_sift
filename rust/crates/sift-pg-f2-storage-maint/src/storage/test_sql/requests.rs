use crate::f2::manifest::{batch, core_f2_dsm_rt, fsm, mf};
use crate::f2::storage::{l0, root};
use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

macro_rules! request {
    ($name:ident, $function:ident, $($field:ident: $ty:ty),+) => {
        #[repr(C)]
        #[derive(Debug, Default)]
        pub(super) struct $name { $(pub(super) $field: $ty,)+ }
        impl $name {
            pub(super) fn call(&mut self) -> Result<(), SiftError> {
                unsafe extern "C" { fn $function(request: *mut $name, err: *mut SiftErrBuf) -> SiftStatus; }
                crate::guard::call_host(|err| unsafe { $function(self, err) })
            }
            #[allow(dead_code)]
            pub(super) fn run(mut self) -> Result<Self, SiftError> {
                self.call()?;
                Ok(self)
            }
        }
    };
    ($name:ident, $function:ident) => {
        #[derive(Default, Debug)]
        pub(super) struct $name;
        impl $name {
            pub(super) fn call(&self) -> Result<(), SiftError> {
                unsafe extern "C" { fn $function(err: *mut SiftErrBuf) -> SiftStatus; }
                crate::guard::call_host(|err| unsafe { $function(err) })
            }
        }
    };
}
macro_rules! local_request {
    ($name:ident, $($field:ident: $ty:ty),+ => |$s:ident| $body:expr) => {
        #[derive(Debug, Default)]
        pub(super) struct $name { $(pub(super) $field: $ty,)+ }
        impl $name {
            pub(super) fn call(&mut self) -> Result<(), SiftError> {
                let $s = self;
                unsafe { sift_pg_base::pg::pg_try_call(|| { $body }) }
            }
            #[allow(dead_code)]
            pub(super) fn run(mut self) -> Result<Self, SiftError> {
                self.call()?;
                Ok(self)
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
local_request!(TextDatum, bytes: *mut u8, length_or_datum: u64 => |c| c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(c.bytes.cast(), c.length_or_datum as core::ffi::c_int).addr() as u64);
request!(ByteaDatum, sift_f2t_bytea_datum, bytes: *mut u8, length_or_datum: u64);
local_request!(IntegerArray, values: *mut u64, count: i64, datum: u64 => |c| c.datum = sift_pg_base::pg::externs::construct_array_builtin(c.values.cast(), c.count as core::ffi::c_int, sift_abi::pg::INT8OID).addr() as u64);
request!(RecordDatum, sift_f2t_record_datum, fcinfo: *mut u8, values: *mut u64, nulls: *mut bool, datum: u64);
request!(BeginSet, sift_f2t_begin_set, fcinfo: *mut u8, result: *mut u8);
request!(AppendRow, sift_f2t_append_row, result: *mut u8, values: *mut u64, nulls: *mut bool);
request!(ItemPointer, sift_f2t_item_pointer, tid: u64);
request!(PayloadText, sift_f2t_payload_text, bytes: *mut u8, length_or_datum: u64, path: bool, numeric: bool);
request!(Subtransaction, sift_f2t_subtransaction, relation: *mut HostRel, kind: i64, mode: i64, result: u64, check: bool);
request!(Usage, sift_f2t_usage, hits: i64, reads: i64, dirtied: i64, written: i64, temp_reads: i64, temp_writes: i64, wal_bytes: u64);
request!(Transaction, sift_f2t_transaction, snapshot: *mut HostSnap, context: *mut HostMemCtx, flags: i64, xid: u64, top_xid: u64, next_xid: u64, database: u64, sub_xid: u64);
local_request!(MemoryContext, context: *mut HostMemCtx, name: *mut core::ffi::c_char, action: i64 => |c| c.context = match c.action {
    0 => sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(c.context.cast()),
    _ => (crate::host::bindings().crt.sift_mem_allocset_create)(c.context, c.name),
});
request!(CString, sift_f2t_c_string, text: *mut u8, datum: u64);
request!(OpenRelation, sift_f2t_open_relation, relation: *mut HostRel, lock: i64, kind: i64, oid: u64);
local_request!(CloseRelation, relation: *mut HostRel, lock: i64, kind: i64 => |c| match c.kind {
    1 => sift_pg_base::pg::externs::index_close(c.relation, c.lock as core::ffi::c_int),
    2 => sift_pg_base::pg::externs::table_close(c.relation, c.lock as core::ffi::c_int),
    _ => sift_pg_base::pg::externs::relation_close(c.relation, c.lock as core::ffi::c_int),
});
request!(RelationInfo, sift_f2t_relation_info, relation: *mut HostRel, locator: *mut u8, name: *mut core::ffi::c_char, kind: i64, major: i64, oid: u64, heap: u64, blocks: u64, database: u64, lock_id: u64, local: bool, column_index: bool, resolve_major: bool);
request!(Buffer, sift_f2t_buffer, relation: *mut HostRel, page: *mut u8, data: *mut u8, mode: i64, lock: i64, buffer: i64, block: u64, used: u64, seal: bool, meta: bool, wal: bool, dirty: bool);
request!(PageUpdate, sift_f2t_page_update, relation: *mut HostRel, log: *mut u8, page: *mut u8, data: *mut u8, mode: i64, buffer: i64, size: u64, seal: bool, meta: bool);
request!(BulkWrite, sift_f2t_bulk_write, relation: *mut HostRel, extents: *mut u8, data: *mut u8, count: i64, generation: u64, length: u64);
request!(AbortStream, sift_f2t_abort_stream, relation: *mut HostRel, block: u64, holdoff: u64);
request!(Lock, sift_f2t_lock, relation: *mut HostRel, action: i64, key: i64, database: u64, oid: u64, block: u64, held: bool);
request!(Insert, sift_f2t_insert, index: *mut HostRel, heap: *mut HostRel, value: i64, unique: bool);
local_request!(ReadMeta, relation: *mut HostRel, meta: *mut u8, entries: *mut u8, count: u64, inline_entries: bool => |c| {
    let m = if c.inline_entries { let mut n = 0i32; let r = root::rel::meta_ops::sift_col_meta_read_inline(c.relation, (&raw mut c.entries).cast(), &mut n); c.count = n as u64; r } else { root::rel::meta_ops::sift_col_meta_read(c.relation) };
    core::ptr::write(c.meta.cast(), m);
});
local_request!(InitMeta, relation: *mut HostRel, kind: i64, major: u64, minor: u64, flags: u64 => |c| root::rel::meta_api::sift_col_meta_init(c.relation, c.kind as i32, c.major, c.minor as u32, c.flags as u32));
local_request!(UpgradeMeta, relation: *mut HostRel, minor: i64, flags: u64 => |c| root::rel::meta::sift_col_meta_upgrade_minor(c.relation, c.minor as u16, c.flags));
local_request!(NextGeneration, relation: *mut HostRel, generation: u64 => |c| c.generation = sift_pg_base::pg::externs::sift_manifest_new_gen(c.relation, c.generation as u32));
local_request!(SetProbed, relation: *mut HostRel, generation: u64, xid: u64 => |c| root::rel::meta_api::sift_col_meta_set_probed(&*c.relation, c.generation as u32, c.xid as u32));
local_request!(CommitManifest, relation: *mut HostRel, key: *mut u8, drop_gens: *mut u8, parts: *mut u8, release: *mut u8, scopes: *mut u8, drop_count: i64, add_count: i64, release_count: i64, update_count: i64, part_id: u64, signature: u64 => |c| {
    let ed = sift_pg_table::types::CSiftManifestEdit { part_id: c.part_id, key_lo: c.key, drop_gens: c.drop_gens.cast(), ndrop: c.drop_count as i32, add_parts: c.parts.cast(), nadd: c.add_count as i32, key_sig: c.signature as u32, release: c.release.cast(), nrelease: c.release_count as i32, update_scopes: c.scopes.cast(), nupdate_scopes: c.update_count as i32, ..Default::default() };
    c.part_id = mf::rt_write::sift_manifest_commit(c.relation, &ed);
});
local_request!(CheckManifest, relation: *mut HostRel, count: u64 => |c| c.count = mf::rt_parts::sift_manifest_check(c.relation));
local_request!(SplitManifest, relation: *mut HostRel, low: *mut u8, high: *mut u8, part_id: u64 => |c| c.part_id = mf::rt_edit::sift_manifest_split(&*c.relation, c.part_id, &*c.low.cast::<[u8; 40]>(), &*c.high.cast::<[u8; 40]>()));
local_request!(MergeManifest, relation: *mut HostRel, left_key: *mut u8, right_key: *mut u8, left_id: u64, right_id: u64 => |c| mf::rt_edit::sift_manifest_merge(c.relation, c.left_id, c.left_key.cast(), c.right_id, c.right_key.cast()));
local_request!(ReadScopes, relation: *mut HostRel, meta: *mut u8, scopes: *mut u8, count: u64 => |c| { let mut n = 0i32; c.scopes = mf::rt_parts::sift_manifest_read_scopes(c.relation, c.meta.cast(), &mut n).cast(); c.count = n as u64; });
local_request!(FindKey, relation: *mut HostRel, key: *mut u8, entry: *mut u8 => |c| c.entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>().write(mf::rt_read::sift_manifest_find_key(&*c.relation, c.key.cast::<sift_f2_manifest::bounds::BoundBytes>().as_ref()).1));
request!(FindVersion, sift_f2t_find_version, relation: *mut HostRel, key: *mut u8, entry: *mut u8, part_id: u64, version: u64, found: bool);
local_request!(RehomeOwners, relation: *mut HostRel, count: i64, block: u64, version: u64, changed: bool => |c| { let mut m = 0i32; c.changed = mf::rt_owners::sift_manifest_rehome_owners(&*c.relation, c.block as u32, &mut c.version, &mut m); c.count = i64::from(m); });
local_request!(RequireOwners, relation: *mut HostRel => |c| mf::rt_owners::sift_manifest_require_owners(&*c.relation));
local_request!(ReadDelta, relation: *mut HostRel, entry: *mut u8, anchor: *mut u8 => |c| core::ptr::write(c.anchor.cast(), mf::rt_parts::sift_manifest_read_col_delta(&*c.relation, &*c.entry.cast())));
local_request!(BeginBatch, relation: *mut HostRel, entry: *mut u8, batch: *mut u8, version: u64, flags: u64 => |c| c.batch = batch::sift_manifest_batch_begin(c.relation, c.entry.cast(), c.version, c.flags as u32).cast());
local_request!(ExpectBatch, batch: *mut u8, part: *mut u8, flags: u64 => |c| batch::sift_manifest_batch_expect(&mut *c.batch.cast(), &*c.part.cast(), c.flags as u32));
local_request!(RetireBatch, batch: *mut u8, extents: *mut u8, count: i64 => |c| batch::sift_manifest_batch_retire(&mut *c.batch.cast(), sift_pg_base::guard::opt_slice(c.extents.cast(), c.count.max(0) as usize)));
local_request!(PutBatch, batch: *mut u8, part: *mut u8 => |c| batch::sift_manifest_batch_put(&mut *c.batch.cast(), &*c.part.cast()));
local_request!(PublishBatch, batch: *mut u8, changed: bool => |c| c.changed = batch::sift_manifest_batch_publish(&mut *c.batch.cast()));
local_request!(EndBatch, batch: *mut u8 => |c| batch::sift_manifest_batch_end(c.batch.cast()));
local_request!(BeginRead, relation: *mut HostRel, reader: *mut u8, lock: bool => |c| {
    let p = sift_pg_base::pg::server::MemoryContextAllocZero(sift_pg_base::pg::mcxt_current(), core::mem::size_of::<mf::io::CSiftStructRead>());
    c.reader = p;
    if c.lock { mf::rt_read::sift_struct_read_lock(&*c.relation, p.cast()); } else { mf::rt_read::sift_struct_read_begin(c.relation, p.cast()); }
});
local_request!(EndRead, reader: *mut u8 => |c| mf::rt_read::sift_struct_read_end(c.reader.cast()));
local_request!(RecheckVersion, reader: *mut u8, version: u64 => |c| c.version = mf::rt_read::sift_mf_recheck_version(&*c.reader.cast()));
local_request!(OpenSource, entry: *mut u8, cursor: *mut u8 => |c| {
    let p = sift_pg_base::pg::server::MemoryContextAllocZero(sift_pg_base::pg::mcxt_current(), core::mem::size_of::<sift_pg_table::types::CSiftSourceCursor>());
    c.cursor = p;
    mf::rt_parts::sift_source_begin(&mut *p.cast(),&*c.entry.cast());
});
local_request!(NextSource, relation: *mut HostRel, entry: *mut u8, cursor: *mut u8, page: *mut u8, depth: i64, found: bool => |c| {
    c.found = mf::rt_parts::sift_source_next(c.relation, c.entry.cast(), c.cursor.cast(), c.page.cast());
    c.depth = i64::from((*c.cursor.cast::<sift_pg_table::types::CSiftSourceCursor>()).depth);
});
local_request!(CloseSource, cursor: *mut u8 => |c| mf::rt_parts::sift_source_close(&mut *c.cursor.cast()));
local_request!(Allocate, relation: *mut HostRel, extent: *mut u8, blocks: i64 => |c| core::ptr::write(c.extent.cast(), fsm::rt::sift_fsm_alloc(&*c.relation, c.blocks as u32)));
local_request!(AllocateBelow, relation: *mut HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64, limit: u64, exact: bool => |c| c.count = i64::from(fsm::rt::sift_fsm_alloc_below(c.relation, c.blocks, c.limit as u32, c.exact, c.extents.cast(), c.capacity as i32)));
local_request!(AllocateStream, relation: *mut HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64 => |c| c.count = i64::from(fsm::rt::sift_fsm_alloc_stream(c.relation, c.blocks, c.extents.cast(), c.capacity as i32)));
local_request!(AllocateMeta, relation: *mut HostRel, block: u64 => |c| c.block = u64::from(fsm::rt_release::sift_fsm_alloc_meta_page(&*c.relation)));
local_request!(Release, relation: *mut HostRel, extents: *mut u8, count: i64, xid: u64 => |c| fsm::rt_release::sift_fsm_release(&*c.relation, c.extents.cast(), c.count as i32, c.xid));
local_request!(Reclaim, relation: *mut HostRel, count: u64 => |c| c.count = fsm::rt_release::sift_fsm_reclaim(&*c.relation));
local_request!(Sweep, relation: *mut HostRel, count: u64 => |c| c.count = fsm::rt_sweep::sift_fsm_sweep_orphans(&*c.relation));
local_request!(BulkExtent, relation: *mut HostRel, extent: *mut u8, blocks: u64 => |c| crate::f2::manifest::rt::bulk::sift_fsm_alloc_bulk_extent(&*c.relation, c.blocks as u32, &mut *c.extent.cast(), None));
local_request!(DrainMeta, relation: *mut HostRel => |c| fsm::rt_release::sift_fsm_meta_pool_drain(&*c.relation));
local_request!(ReadTail, relation: *mut HostRel, entry: *mut u8, view: *mut u8, version: u64, versioned: bool => |c| if c.versioned { mf::rt_tail::sift_part_tail_read_ver(&*c.relation,&*c.entry.cast(),c.version,&mut *c.view.cast()); } else { mf::rt_tail::sift_part_tail_read(c.relation, c.entry.cast(), c.view.cast()); });
local_request!(AttachStandby => core_f2_dsm_rt::sift_standby_recycled_attach());
local_request!(Epoch, relation: *mut HostRel, epoch: u64, enter: bool => |c| c.epoch = if c.enter { u64::from((crate::host::bindings().crt.sift_struct_epoch_enter)(c.relation)) } else { (crate::host::bindings().crt.sift_struct_epoch_floor)(c.relation) });
request!(Maintenance, sift_f2t_maintenance, relation: *mut HostRel, phase: i64, progress: bool, step: bool);
local_request!(FlushSlab, relation: *mut HostRel, key: *mut u8, spec: *mut u8, generation: u64, flushed: bool => |c| c.flushed = l0::ops::l0_api::sift_l0_slab_flush(sift_pg_base::pg::held(c.relation), c.generation, c.key, c.spec.cast()));
request!(CacheStats, sift_f2t_cache_stats, count: u64, reset: bool);
local_request!(ReadDeletes, relation: *mut HostRel, data: *mut u8, count: i64, pages: i64, generation: u64, block: u64 => |c| { let (mut cnt, mut np) = (0i32, 0i32); c.data = l0::del::pend::stamp::sift_pend_del_read(&*c.relation, c.generation, c.block as u32, &mut cnt, core::ptr::null_mut(), &mut np).cast(); c.count = i64::from(cnt); c.pages = i64::from(np); });
local_request!(TrySeal, relation: *mut HostRel, part: *mut u8, flags: u64, sealed: bool => |c| {
    let mut hc = <crate::host::CXidHorizonCache as sift_pg_base::zero::FromZeros>::new_zeroed();
    (crate::host::bindings().crt.sift_xid_horizon_init)(&mut hc, sift_pg_core::sys::common::CFullTransactionId { value: sift_pg_base::pg::externs::ReadNextFullTransactionId() });
    c.sealed = root::trampolines::sift_part_try_seal(&*c.relation, c.flags as u32, &mut *c.part.cast(), &mut *(&raw mut hc).cast());
});
local_request!(OpenPreagg, relation: *mut HostRel, part: *mut u8 => |c| { sift_pg_base::pg::frame::pg_result(c.relation, || sift_pg_f2_storage::storage::preagg::v2_read::section::open_preagg(sift_pg_base::pg::held(c.relation), c.part.cast()).map(drop)); });
request!(Visibility, sift_f2t_visibility, relation: *mut HostRel, guard: *mut u8, visibility: *mut u8, generation: u64, heap_pages_offset: u64);
request!(Storage, sift_f2t_storage, relation: *mut HostRel, store: *mut u8, schema: *mut u8, first: *mut u8, leaves: *mut c_void, kind: i64);
local_request!(PlanCache, relation: *mut HostRel, context: *mut HostMemCtx, plan: *mut u8 => |c| c.plan = root::cache::sift_plan_cache_get(c.relation, c.context) as *mut _);
local_request!(HasLevelZero, relation: *mut HostRel, plan: *mut u8, context: *mut HostMemCtx, found: bool => |c| c.found = mf::rt_tail::sift_plan_has_l0(&*c.relation, (&raw mut c.plan).cast(), <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(c.context)));
local_request!(EvictPlans => root::cache::sift_plan_cache_evict_all());
request!(ScanPlan, sift_f2t_scan_plan, relation: *mut HostRel, plan: *mut u8);
local_request!(CheckKeys, relation: *mut HostRel, result: *mut u8 => |c| c.result = root::check::heap::sift_f2_check_keys(c.relation).cast());
local_request!(PackTails, relation: *mut HostRel, count: i64 => |c| c.count = i64::from(root::maint::pack::sift_compact_pack_tails(c.relation)));
request!(BeginPull, sift_f2t_begin_pull, relation: *mut HostRel, snapshot: *mut HostSnap, spec: *mut u8, pull: *mut c_void);
request!(NextPull, sift_f2t_next_pull, pull: *mut c_void, batch: *mut u8);
request!(EndPull, sift_f2t_end_pull, pull: *mut c_void);
request!(CardView, sift_f2t_card_view, view: *mut u8, oid: u64, exact: bool);
local_request!(PinWindow, relation: *mut HostRel, snapshot: *mut HostSnap, window: *mut u8, schema: *mut u8, predicates: *mut sift_abi::PgList, count: i64 => |c| {
    let w = root::scan::pin_win::sift_pin_win_new(&*c.relation, c.snapshot, core::ptr::null(), 0, 1, core::ptr::null(), core::ptr::null_mut());
    c.window = w.cast();
    root::scan::pin_win::sift_pin_win_table_preds(w, c.schema.cast(), c.predicates.cast(), c.count as i32);
});
local_request!(TakeTable, window: *mut u8, relation: *mut HostRel, schema: *mut u8, pin: *mut u8 => |c| {
    let _ = root::scan::pin_win::sift_pin_win_take_table(c.window.cast(), c.relation, c.schema.cast(), core::ptr::null(), c.pin.cast(), 0, true, core::ptr::null(), core::ptr::null_mut());
});
local_request!(WindowStats, window: *mut u8, stats: u64 => |c| {
    c.stats = u64::from(root::scan::pin_win::sift_pin_win_items(c.window.cast())) | (u64::from(root::scan::pin_win::sift_pin_win_refused(c.window.cast())) << 32);
});
request!(FeedWindow, sift_f2t_feed_window, window: *mut u8, arena: *mut u8, selection: *mut c_void, rows: u64, count: u64, found: bool);
local_request!(EndWindow, window: *mut u8 => |c| root::scan::pin_slot::sift_pin_win_end(c.window.cast()));
local_request!(CreateArena, context: *mut HostMemCtx, arena: *mut u8, bytes: u64 => |c| c.arena = sift_pg_core::sys::runtime::arena::sift_arena_create(c.context, c.bytes as usize).cast());
local_request!(HoldPin, relation: *mut HostRel, store: *mut u8, part: *mut u8, pin: *mut u8, generation: u64 => |c| {
    let raw = if !c.store.is_null() { l0::gbuf::pin_cache::sift_f2_pin_open(c.relation, c.store.cast(), c.part.cast(), c.generation as u32).cast() } else { c.part.cast() };
    c.pin = root::stor::gbuf::sift_f2_pin_hold(&*raw).cast();
});
local_request!(Unhold, handle: *mut u8, buffer: bool => |c| if c.buffer { root::stor::gbuf::sift_f2_gbuf_unhold(&*c.handle.cast()); } else { root::stor::gbuf::sift_f2_pin_unhold(c.handle.cast()); });
local_request!(HoldBuffer, relation: *mut HostRel, store: *mut u8, pin: *mut u8, buffer: *mut u8, index: u64 => |c| c.buffer = root::stor::gbuf::sift_f2_gbuf_hold(&*root::stor::gbuf::sift_f2_gbuf_load(&*c.relation, c.store.cast(), &*c.pin.cast(), c.index as u32)).cast());
request!(UnpackGranule, sift_f2t_unpack_granule, cube: *mut u8, data: *mut u8, buffer: *mut u8, size: u64, count: u64, valid: bool);
request!(ReadLedger, sift_f2t_read_ledger, relation: *mut HostRel, meta: *mut u8, ledger: *mut u8);
#[derive(Debug, Default)]
pub(super) struct LedgerRecord {
    pub(super) ledger: *mut u8,
    pub(super) record: *mut u8,
    pub(super) index: i64,
}
impl LedgerRecord {
    pub(super) fn call(&mut self) -> Result<(), SiftError> {
        let ledger = self.ledger.cast::<crate::host::SiftDerivedLedger>();
        let rec = unsafe { (*ledger).record(self.index as usize) }?;
        unsafe { self.record.cast::<crate::host::SiftDerivedRecord>().write(rec) };
        Ok(())
    }
}
request!(DerivedPart, sift_f2t_derived_part, relation: *mut HostRel, part_id: u64);
request!(WriteLedger, sift_f2t_write_ledger, relation: *mut HostRel, before: *mut u8, after: *mut u8, guard: *mut u8);
