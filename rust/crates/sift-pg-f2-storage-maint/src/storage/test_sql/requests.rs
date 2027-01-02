use crate::f2::manifest::{batch, core_f2_dsm_rt, fsm, mf};
use crate::f2::storage::{l0, root};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{EXCLUSIVE_LOCK, SIFT_PT_DATA};
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as pg_sys;

const SIFT_SUBXACT_ROLLBACK: c_int = 1;
const SIFT_JOB_VACUUM: i32 = 2;

unsafe extern "C" {
    static sift_test_phase_gate: c_int;
    fn sift_test_hold(key: i64);
    fn sift_cf_cc_stats_take(reset: bool) -> u64;
    fn sift_run_in_subxact(
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        run_cx: *mut HostMemCtx,
        err_cx: *mut HostMemCtx,
        flags: c_int,
    ) -> *mut pg_sys::ErrorData;
}

unsafe extern "C" fn f2t_subxact_body(arg: *mut c_void) {
    // SAFETY: `arg` points to the live `Subtransaction` request on the caller stack.
    let c = unsafe { &*arg.cast::<Subtransaction>() };
    let rel = unsafe { c.relation.as_ref() };
    if let Err(err) = super::decoders::dispatch_subxact(c.kind as i32, rel, c.mode as i32, c.check) {
        // SAFETY: raises the error into the active `sift_run_in_subxact` PG_TRY block.
        unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(err)) };
    }
}

macro_rules! local_request {
    ($name:ident, $($field:ident: $ty:ty),+ => |$s:ident| $body:expr) => {
        #[derive(Debug, Default)]
        pub(super) struct $name { $(pub(super) $field: $ty,)+ }
        impl $name {
            pub(super) fn call(&mut self) -> Result<(), SiftError> {
                let $s = self;
                #[allow(unused_unsafe)]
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
                #[allow(unused_unsafe)]
                sift_pg_base::pg::pg_try_call(|| unsafe { $body })
            }
        }
    };
}

local_request!(Argument, fcinfo: *mut u8, index: i64, nargs: i64, datum: u64, is_null: bool => |c| {
    let fc = c.fcinfo.cast::<pg_sys::FunctionCallInfoBaseData>();
    let nargs = i64::from((*fc).nargs);
    c.nargs = nargs;
    if c.index < 0 || c.index >= nargs {
        c.is_null = true;
        c.datum = 0;
    } else {
        let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(c.index as usize);
        c.is_null = arg.isnull;
        c.datum = if arg.isnull { 0 } else { arg.value as u64 };
    }
});
local_request!(TextArgument, fcinfo: *mut u8, data: *mut u8, index: i64, length: u64 => |c| {
    let fc = c.fcinfo.cast::<pg_sys::FunctionCallInfoBaseData>();
    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(c.index as usize);
    let t = pg_sys::pg_detoast_datum_packed(ptr::with_exposed_provenance_mut(arg.value)).cast::<u8>();
    let b0 = *t;
    if (b0 & 0x01) != 0 {
        c.data = t.add(1);
        c.length = u64::from((b0 >> 1) - 1);
    } else {
        let hdr = t.cast::<u32>().read_unaligned();
        c.data = t.add(4);
        c.length = u64::from((hdr >> 2) - 4);
    }
});
local_request!(ArrayArgument, fcinfo: *mut u8, elements: *mut u8, index: i64, text_array: i64, count: u64, has_nulls: bool => |c| {
    let fc = c.fcinfo.cast::<pg_sys::FunctionCallInfoBaseData>();
    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(c.index as usize);
    let arr = pg_sys::pg_detoast_datum(ptr::with_exposed_provenance_mut(arg.value)).cast::<pg_sys::ArrayType>();
    if c.text_array == 1 {
        let (mut elems, mut cnt) = (ptr::null_mut(), 0i32);
        pg_sys::deconstruct_array_builtin(arr, sift_abi::pg::TEXTOID, &mut elems, ptr::null_mut(), &mut cnt);
        c.elements = elems.cast();
        c.count = cnt as u64;
    } else {
        let ndim = (*arr).ndim;
        let dims = arr.add(1).cast::<c_int>();
        let data_off = if (*arr).dataoffset != 0 {
            (*arr).dataoffset as usize
        } else {
            let base = core::mem::size_of::<pg_sys::ArrayType>() + 2 * (ndim.max(0) as usize) * 4;
            (base + 7) & !7
        };
        c.elements = arr.cast::<u8>().add(data_off);
        c.count = pg_sys::ArrayGetNItems(ndim, dims) as u64;
        c.has_nulls = pg_sys::array_contains_nulls(arr);
    }
});
local_request!(TextDatum, bytes: *mut u8, length_or_datum: u64 => |c| c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(c.bytes.cast(), c.length_or_datum as c_int).addr() as u64);
local_request!(ByteaDatum, bytes: *mut u8, length_or_datum: u64 => |c| c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(c.bytes.cast(), c.length_or_datum as c_int).addr() as u64);
local_request!(IntegerArray, values: *mut u64, count: i64, datum: u64 => |c| c.datum = sift_pg_base::pg::externs::construct_array_builtin(c.values.cast(), c.count as c_int, sift_abi::pg::INT8OID).addr() as u64);
local_request!(RecordDatum, fcinfo: *mut u8, values: *mut u64, nulls: *mut bool, datum: u64 => |c| {
    c.datum = sift_pg_base::pg::server::sift_result_row(c.fcinfo.cast(), c.values.cast(), c.nulls);
});
local_request!(BeginSet, fcinfo: *mut u8, result: *mut u8 => |c| {
    let fc = c.fcinfo.cast::<pg_sys::FunctionCallInfoBaseData>();
    sift_pg_base::pg::server::InitMaterializedSRF(fc.cast(), 0);
    c.result = (*fc).resultinfo.cast();
});
local_request!(AppendRow, result: *mut u8, values: *mut u64, nulls: *mut bool => |c| {
    let rsi = c.result.cast::<pg_sys::ReturnSetInfo>();
    pg_sys::tuplestore_putvalues((*rsi).setResult, (*rsi).setDesc, c.values.cast(), c.nulls);
});
local_request!(ItemPointer, tid: u64 => |c| {
    let raw = sift_pg_base::pg::server::MemoryContextAllocZero(
        sift_pg_base::pg::mcxt_current(),
        core::mem::size_of::<pg_sys::ItemPointerData>(),
    )
    .cast::<pg_sys::ItemPointerData>();
    let blk = (c.tid >> 16) as u32;
    (*raw).ip_blkid.bi_hi = (blk >> 16) as u16;
    (*raw).ip_blkid.bi_lo = blk as u16;
    (*raw).ip_posid = (c.tid & 0xFFFF) as u16;
    c.tid = raw.addr() as u64;
});
local_request!(PayloadText, bytes: *mut u8, length_or_datum: u64, path: bool, numeric: bool => |c| {
    let len = c.length_or_datum as usize;
    let copy = sift_pg_base::pg::server::MemoryContextAllocZero(sift_pg_base::pg::mcxt_current(), len);
    copy_opt(c.bytes, copy, len);
    if c.path {
        let jb = copy.cast::<pg_sys::Jsonb>();
        let txt = pg_sys::JsonbToCString(ptr::null_mut(), &raw mut (*jb).root, len as c_int);
        let b = cstr_bytes(txt);
        c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(txt, b.len() as c_int).addr() as u64;
    } else if c.numeric {
        let d = pg_sys::DirectFunctionCall1Coll(Some(pg_sys::numeric_out), 0, copy.addr());
        let txt = ptr::with_exposed_provenance::<c_char>(d);
        let b = cstr_bytes(txt);
        c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(txt, b.len() as c_int).addr() as u64;
    } else {
        let s = format!("bytes:{}", len as u32);
        c.length_or_datum = sift_pg_base::pg::server::cstring_to_text_with_len(s.as_ptr().cast(), s.len() as c_int).addr() as u64;
    }
});
local_request!(Subtransaction, relation: *mut HostRel, kind: i64, mode: i64, result: u64, check: bool => |c| {
    let e = sift_run_in_subxact(f2t_subxact_body, ptr::from_mut(c).cast(), ptr::null_mut(), ptr::null_mut(), SIFT_SUBXACT_ROLLBACK);
    let msg = if e.is_null() {
        String::from("ok")
    } else {
        let code = cstr_bytes(pg_sys::unpack_sql_state((*e).sqlerrcode));
        let text = cstr_bytes((*e).message);
        let out = format!("{} {}", String::from_utf8_lossy(code), String::from_utf8_lossy(text));
        sift_pg_base::pg::externs::FreeErrorData(e.cast());
        out
    };
    c.result = sift_pg_base::pg::server::cstring_to_text_with_len(msg.as_ptr().cast(), msg.len() as c_int).addr() as u64;
});
local_request!(Usage, hits: i64, reads: i64, dirtied: i64, written: i64, temp_reads: i64, temp_writes: i64, wal_bytes: u64 => |c| {
    c.wal_bytes = pg_sys::pgWalUsage.wal_bytes;
    c.hits = pg_sys::pgBufferUsage.shared_blks_hit;
    c.reads = pg_sys::pgBufferUsage.shared_blks_read;
    c.dirtied = pg_sys::pgBufferUsage.shared_blks_dirtied;
    c.written = pg_sys::pgBufferUsage.shared_blks_written;
    c.temp_reads = pg_sys::pgBufferUsage.temp_blks_read;
    c.temp_writes = pg_sys::pgBufferUsage.temp_blks_written;
});
local_request!(Transaction, snapshot: *mut HostSnap, context: *mut HostMemCtx, flags: i64, xid: u64, top_xid: u64, next_xid: u64, database: u64, sub_xid: u64 => |c| {
    c.xid = if (c.flags & 1) != 0 { u64::from(pg_sys::GetCurrentTransactionId()) } else { 0 };
    c.top_xid = if (c.flags & 2) != 0 { pg_sys::GetTopFullTransactionId().value } else { 0 };
    c.next_xid = if (c.flags & 4) != 0 { sift_pg_base::pg::externs::ReadNextFullTransactionId() } else { 0 };
    c.snapshot = if (c.flags & 8) != 0 { pg_sys::GetActiveSnapshot().cast() } else { ptr::null_mut() };
    c.context = sift_pg_base::pg::mcxt_current();
    c.database = u64::from(pg_sys::MyDatabaseId);
    c.sub_xid = u64::from(pg_sys::GetCurrentSubTransactionId());
});
local_request!(MemoryContext, context: *mut HostMemCtx, name: *mut c_char, action: i64 => |c| c.context = match c.action {
    0 => sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(c.context.cast()),
    _ => (crate::host::bindings().crt.sift_mem_allocset_create)(c.context, c.name),
});
local_request!(CString, text: *mut u8, datum: u64 => |c| {
    let t = pg_sys::pg_detoast_datum_packed(ptr::with_exposed_provenance_mut(c.datum as usize)).cast();
    c.text = pg_sys::text_to_cstring(t).cast();
});
local_request!(OpenRelation, relation: *mut HostRel, lock: i64, kind: i64, oid: u64 => |c| {
    let relid = match (crate::host::bindings().crt.sift_rel_must_exist)(c.oid as u32) {
        Ok(id) => id,
        Err(err) => {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(err));
            0
        }
    };
    if matches!(c.kind, 1 | 2 | 5) {
        let want = match c.kind {
            2 => c"sift_col".as_ptr(),
            5 => c"sift_store_test".as_ptr(),
            _ => ptr::null(),
        };
        (crate::host::bindings().crt.sift_inspect_expect)(relid, want, ptr::null());
    }
    c.relation = match c.kind {
        3 => pg_sys::index_open(relid, c.lock as c_int).cast(),
        4 => pg_sys::table_open(relid, c.lock as c_int).cast(),
        _ => pg_sys::relation_open(relid, c.lock as c_int).cast(),
    };
});
local_request!(CloseRelation, relation: *mut HostRel, lock: i64, kind: i64 => |c| match c.kind {
    1 => sift_pg_base::pg::externs::index_close(c.relation, c.lock as c_int),
    2 => sift_pg_base::pg::externs::table_close(c.relation, c.lock as c_int),
    _ => sift_pg_base::pg::externs::relation_close(c.relation, c.lock as c_int),
});
local_request!(RelationInfo, relation: *mut HostRel, locator: *mut u8, name: *mut c_char, kind: i64, major: i64, oid: u64, heap: u64, blocks: u64, database: u64, lock_id: u64, local: bool, column_index: bool, resolve_major: bool => |c| {
    let rel = c.relation.cast::<pg_sys::RelationData>();
    c.oid = u64::from((*rel).rd_id);
    c.heap = if (*rel).rd_index.is_null() { 0 } else { u64::from((*(*rel).rd_index).indrelid) };
    c.kind = i64::from((*(*rel).rd_rel).relkind as u8);
    c.blocks = u64::from(pg_sys::RelationGetNumberOfBlocksInFork(rel, pg_sys::ForkNumber::MAIN_FORKNUM));
    c.local = (*rel).rd_backend != -1;
    c.database = u64::from((*rel).rd_lockInfo.lockRelId.dbId);
    c.lock_id = u64::from((*rel).rd_lockInfo.lockRelId.relId);
    c.locator = (&raw mut (*rel).rd_locator).cast();
    c.name = (*(*rel).rd_rel).relname.data.as_mut_ptr();
    c.column_index = sift_pg_col::am::index_api::sift_col_is_index(c.relation);
    c.major = if c.resolve_major { i64::from((crate::host::bindings().crt.sift_meta_resolve_major)(c.relation.as_ref())) } else { 0 };
});
local_request!(Buffer, relation: *mut HostRel, page: *mut u8, data: *mut u8, mode: i64, lock: i64, buffer: i64, block: u64, used: u64, seal: bool, meta: bool, wal: bool, dirty: bool => |c| {
    let rel = c.relation;
    if c.mode <= 2 {
        let buf = match c.mode {
            0 => crate::f2::manifest::rt::io_meta::sift_blk_read(&*rel, c.block as u32, c.lock as c_int),
            2 => crate::f2::manifest::rt::io_meta::sift_blk_read(&*rel, 0, c.lock as c_int),
            _ => {
                let b = pg_sys::ReadBuffer(rel.cast(), c.block as u32);
                let lock = match c.lock {
                    0 => pg_sys::BufferLockMode::BUFFER_LOCK_UNLOCK,
                    1 => pg_sys::BufferLockMode::BUFFER_LOCK_SHARE,
                    _ => pg_sys::BufferLockMode::BUFFER_LOCK_EXCLUSIVE,
                };
                pg_sys::LockBuffer(b, lock);
                b
            }
        };
        let pg = pg_sys::BufferGetPage(buf).cast::<u8>();
        c.buffer = i64::from(buf);
        c.page = pg;
        c.data = pg.add(24);
        c.used = u64::from(pg.add(12).cast::<u16>().read_unaligned().saturating_sub(24));
    } else if c.mode == 3 {
        let buf = c.buffer as pg_sys::Buffer;
        let pg = pg_sys::BufferGetPage(buf).cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
        if c.seal {
            crate::f2::manifest::core_io::sift_page_seal(pg.as_mut());
        }
        if c.meta {
            crate::f2::manifest::rt::io_meta::sift_meta_seal(pg.as_mut(), c.used as usize);
        }
        if c.dirty {
            pg_sys::MarkBufferDirty(buf);
        }
        if c.wal {
            pg_sys::CritSectionCount += 1;
            let _ = pg_sys::log_newpage_buffer(buf, false);
            pg_sys::CritSectionCount -= 1;
        }
        pg_sys::UnlockReleaseBuffer(buf);
    } else {
        let b = (crate::host::bindings().crt.sift_extend_zeroed_to)(rel.as_ref(), c.block as u32);
        pg_sys::UnlockReleaseBuffer(b);
    }
});
local_request!(PageUpdate, relation: *mut HostRel, log: *mut u8, page: *mut u8, data: *mut u8, mode: i64, buffer: i64, size: u64, seal: bool, meta: bool => |c| {
    if c.mode == 0 {
        let x = sift_pg_base::pg::server::MemoryContextAllocZero(
            sift_pg_base::pg::mcxt_current(),
            core::mem::size_of::<sift_pg_table::types::CSiftXlog>(),
        )
        .cast::<sift_pg_table::types::CSiftXlog>();
        if let Err(err) = sift_pg_f2_storage::manifest::core_f2_wrap::sift_f2_pg_xlog_start_try(c.relation.as_ref(), &mut *x) {
            sift_pg_base::pg::frame::pg_result(c.relation, || Err(err));
        }
        let pg = match sift_pg_f2_storage::manifest::core_f2_wrap::sift_f2_pg_xlog_register_try(&mut *x, c.buffer as i32, 0) {
            Ok(p) => ptr::from_mut(p).cast::<u8>(),
            Err(err) => {
                sift_pg_base::pg::frame::pg_result(c.relation, || Err(err));
                ptr::null_mut()
            }
        };
        c.log = x.cast();
        c.page = pg;
        c.data = pg.add(24);
        let m = &*c.data.cast::<sift_f2_manifest::wire::SiftColMetaPageData>();
        c.size = (core::mem::size_of::<sift_f2_manifest::wire::SiftColMetaPageData>() + m.inline_len as usize) as u64;
    } else {
        let pg = c.page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
        if c.seal {
            crate::f2::manifest::core_io::sift_page_seal(pg.as_mut());
        }
        if c.meta {
            crate::f2::manifest::rt::io_meta::sift_meta_seal(pg.as_mut(), c.size as usize);
        }
        crate::f2::manifest::rt::io_meta::sift_xlog_done(c.log.cast());
    }
});
local_request!(BulkWrite, relation: *mut HostRel, extents: *mut u8, data: *mut u8, count: i64, generation: u64, length: u64 => |c| {
    let mut w = <crate::f2::manifest::rt::bulk::CSiftPartBulkWriter as FromZeros>::new_zeroed();
    let exts = c.extents.cast::<sift_abi::ffi::CSiftExtent>();
    crate::f2::manifest::rt::bulk::sift_bulk_extend(c.relation, exts, c.count as c_int);
    crate::f2::manifest::rt::bulk::sift_bulk_begin(&mut w, &*c.relation);
    let pg = crate::f2::manifest::rt::bulk::sift_bulk_page(&mut w, (*exts).start);
    crate::f2::manifest::rt::io_meta::sift_page_init_part(pg.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>().as_mut(), u32::from(SIFT_PT_DATA), c.generation, 0);
    if c.length > 0 {
        copy_opt(c.data, pg.add(24), c.length as usize);
    }
    pg.add(12).cast::<u16>().write_unaligned((24 + c.length) as u16);
    crate::f2::manifest::rt::bulk::sift_bulk_end(&mut w);
});
local_request!(AbortStream, relation: *mut HostRel, block: u64, holdoff: u64 => |c| {
    c.block = u64::from(sift_pg_f2_storage::storage::build::core::stream_finish::abort_stream_test(
        c.relation,
        c.block as u32,
        c.holdoff as u32,
    ));
});
local_request!(Lock, relation: *mut HostRel, action: i64, key: i64, database: u64, oid: u64, block: u64, held: bool => |c| {
    match c.action {
        0 => {
            let _ = pg_sys::DirectFunctionCall1Coll(Some(pg_sys::pg_advisory_xact_lock_int8), 0, c.key as usize);
        }
        1 => sift_test_hold(c.key),
        2 => {
            let tag = pg_sys::LOCKTAG {
                locktag_field1: c.database as u32,
                locktag_field2: c.oid as u32,
                locktag_field3: c.block as u32,
                locktag_field4: 0,
                locktag_type: pg_sys::LOCKTAG_PAGE as u8,
                locktag_lockmethodid: 1,
            };
            c.held = sift_pg_base::pg::externs::LockHeldByMe(&tag, EXCLUSIVE_LOCK, false);
        }
        4 => mf::rt_read::sift_manifest_lock_pair(&*c.relation, c.database, c.oid, c.held),
        _ => {
            let mut tag = pg_sys::LOCKTAG {
                locktag_field1: c.database as u32,
                locktag_field2: c.oid as u32,
                locktag_field3: c.block as u32,
                locktag_field4: c.key as u16,
                locktag_type: pg_sys::LOCKTAG_ADVISORY as u8,
                locktag_lockmethodid: 1,
            };
            let _ = pg_sys::LockAcquire(&mut tag, EXCLUSIVE_LOCK, false, false);
        }
    }
});
local_request!(Insert, index: *mut HostRel, heap: *mut HostRel, value: i64, unique: bool => |c| {
    let mut vals: [pg_sys::Datum; 1] = [c.value as i32 as usize];
    let mut isnull: [bool; 1] = [false];
    let mut tid = pg_sys::ItemPointerData {
        ip_blkid: pg_sys::BlockIdData { bi_hi: 0, bi_lo: 1000 },
        ip_posid: 1,
    };
    let info = pg_sys::BuildIndexInfo(c.index.cast());
    c.unique = pg_sys::index_insert(
        c.index.cast(),
        vals.as_mut_ptr(),
        isnull.as_mut_ptr(),
        &mut tid,
        c.heap.cast(),
        pg_sys::IndexUniqueCheck::UNIQUE_CHECK_PARTIAL,
        false,
        info,
    );
});
local_request!(ReadMeta, relation: *mut HostRel, meta: *mut u8, entries: *mut u8, count: u64, inline_entries: bool => |c| {
    let m = if c.inline_entries { let mut n = 0i32; let r = root::rel::meta_ops::sift_col_meta_read_inline(c.relation, (&raw mut c.entries).cast(), &mut n); c.count = n as u64; r } else { root::rel::meta_ops::sift_col_meta_read(c.relation) };
    ptr::write(c.meta.cast(), m);
});
local_request!(InitMeta, relation: *mut HostRel, kind: i64, major: u64, minor: u64, flags: u64 => |c| root::rel::meta_api::sift_col_meta_init(c.relation, c.kind as i32, c.major, c.minor as u32, c.flags as u32));
local_request!(UpgradeMeta, relation: *mut HostRel, minor: i64, flags: u64 => |c| root::rel::meta::sift_col_meta_upgrade_minor(c.relation, c.minor as u16, c.flags));
local_request!(NextGeneration, relation: *mut HostRel, generation: u64 => |c| c.generation = sift_pg_base::pg::externs::sift_manifest_new_gen(c.relation, c.generation as u32));
local_request!(SetProbed, relation: *mut HostRel, generation: u64, xid: u64 => |c| root::rel::meta_api::sift_col_meta_set_probed(&*c.relation, c.generation as u32, c.xid as u32));
local_request!(CommitManifest, relation: *mut HostRel, key: *mut u8, drop_gens: *mut u8, parts: *mut u8, release: *mut u8, scopes: *mut u8, drop_count: i64, add_count: i64, release_count: i64, update_count: i64, part_id: u64, signature: u64 => |c| {
    let ed = sift_pg_table::types::CSiftManifestEdit { part_id: c.part_id, key_lo: c.key, drop_gens: c.drop_gens.cast(), ndrop: c.drop_count as i32, add_parts: c.parts.cast(), nadd: c.add_count as i32, key_sig: c.signature as u32, release: c.release.cast(), nrelease: c.release_count as i32, update_scopes: c.scopes.cast(), nupdate_scopes: c.update_count as i32, ..Default::default() };
    c.part_id = mf::rt_write::sift_manifest_commit(c.relation, &ed);
});
local_request!(CheckManifest, relation: *mut HostRel, count: u64 => |c| c.count = mf::rt_parts::sift_manifest_check(&*c.relation));
local_request!(SplitManifest, relation: *mut HostRel, low: *mut u8, high: *mut u8, part_id: u64 => |c| c.part_id = mf::rt_edit::sift_manifest_split(&*c.relation, c.part_id, &*c.low.cast::<[u8; 40]>(), &*c.high.cast::<[u8; 40]>()));
local_request!(MergeManifest, relation: *mut HostRel, left_key: *mut u8, right_key: *mut u8, left_id: u64, right_id: u64 => |c| mf::rt_edit::sift_manifest_merge(c.relation, c.left_id, c.left_key.cast(), c.right_id, c.right_key.cast()));
local_request!(ReadScopes, relation: *mut HostRel, meta: *mut u8, scopes: *mut u8, count: u64 => |c| { let mut n = 0i32; c.scopes = mf::rt_parts::sift_manifest_read_scopes(c.relation, c.meta.cast(), &mut n).cast(); c.count = n as u64; });
local_request!(FindKey, relation: *mut HostRel, key: *mut u8, entry: *mut u8 => |c| c.entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>().write(mf::rt_read::sift_manifest_find_key(&*c.relation, c.key.cast::<sift_f2_manifest::bounds::BoundBytes>().as_ref()).1));
local_request!(FindVersion, relation: *mut HostRel, key: *mut u8, entry: *mut u8, part_id: u64, version: u64, found: bool => |c| {
    let zero = [0u8; 40];
    let k = if c.key.is_null() { &zero } else { &*c.key.cast::<[u8; 40]>() };
    c.found = mf::rt_read::sift_manifest_find_entry_ver(&*c.relation, c.part_id, Some(k), &mut *c.entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>(), Some(&mut c.version));
});
local_request!(RehomeOwners, relation: *mut HostRel, count: i64, block: u64, version: u64, changed: bool => |c| { let mut m = 0i32; c.changed = mf::rt_owners::sift_manifest_rehome_owners(&*c.relation, c.block as u32, &mut c.version, &mut m); c.count = i64::from(m); });
local_request!(RequireOwners, relation: *mut HostRel => |c| mf::rt_owners::sift_manifest_require_owners(&*c.relation));
local_request!(ReadDelta, relation: *mut HostRel, entry: *mut u8, anchor: *mut u8 => |c| ptr::write(c.anchor.cast(), mf::rt_parts::sift_manifest_read_col_delta(&*c.relation, &*c.entry.cast())));
local_request!(BeginBatch, relation: *mut HostRel, entry: *mut u8, batch: *mut u8, version: u64, flags: u64 => |c| c.batch = batch::sift_manifest_batch_begin(&*c.relation, &*c.entry.cast(), c.version, c.flags as u32).as_ptr().cast());
local_request!(ExpectBatch, batch: *mut u8, part: *mut u8, flags: u64 => |c| batch::sift_manifest_batch_expect(&mut *c.batch.cast(), &*c.part.cast(), c.flags as u32));
local_request!(RetireBatch, batch: *mut u8, extents: *mut u8, count: i64 => |c| batch::sift_manifest_batch_retire(&mut *c.batch.cast(), opt_slice(c.extents.cast(), c.count.max(0) as usize)));
local_request!(PutBatch, batch: *mut u8, part: *mut u8 => |c| batch::sift_manifest_batch_put(&mut *c.batch.cast(), &*c.part.cast()));
local_request!(PublishBatch, batch: *mut u8, changed: bool => |c| c.changed = batch::sift_manifest_batch_publish(&mut *c.batch.cast()));
local_request!(EndBatch, batch: *mut u8 => |c| if let Some(h) = sift_pg_base::pg::borrow::PgRef::from_raw(c.batch.cast()) { batch::sift_manifest_batch_end(h); });
local_request!(BeginRead, relation: *mut HostRel, reader: *mut u8, lock: bool => |c| {
    let p = sift_pg_base::pg::server::MemoryContextAllocZero(sift_pg_base::pg::mcxt_current(), core::mem::size_of::<mf::io::CSiftStructRead>());
    c.reader = p;
    if c.lock { mf::rt_read::sift_struct_read_lock(&*c.relation, &mut *p.cast()); } else { mf::rt_read::sift_struct_read_begin(c.relation, p.cast()); }
});
local_request!(EndRead, reader: *mut u8 => |c| mf::rt_read::sift_struct_read_end(c.reader.cast()));
local_request!(RecheckVersion, reader: *mut u8, version: u64 => |c| c.version = mf::rt_read::sift_mf_recheck_version(&*c.reader.cast()));
local_request!(OpenSource, entry: *mut u8, cursor: *mut u8 => |c| {
    let p = sift_pg_base::pg::server::MemoryContextAllocZero(sift_pg_base::pg::mcxt_current(), core::mem::size_of::<sift_pg_table::types::CSiftSourceCursor>());
    c.cursor = p;
    mf::rt_parts::sift_source_begin(&mut *p.cast(), &*c.entry.cast());
});
local_request!(NextSource, relation: *mut HostRel, entry: *mut u8, cursor: *mut u8, page: *mut u8, depth: i64, found: bool => |c| {
    c.found = mf::rt_parts::sift_source_next(c.relation, c.entry.cast(), c.cursor.cast(), c.page.cast());
    c.depth = i64::from((*c.cursor.cast::<sift_pg_table::types::CSiftSourceCursor>()).depth);
});
local_request!(CloseSource, cursor: *mut u8 => |c| mf::rt_parts::sift_source_close(&mut *c.cursor.cast()));
local_request!(Allocate, relation: *mut HostRel, extent: *mut u8, blocks: i64 => |c| ptr::write(c.extent.cast(), fsm::rt::sift_fsm_alloc(&*c.relation, c.blocks as u32)));
local_request!(AllocateBelow, relation: *mut HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64, limit: u64, exact: bool => |c| c.count = i64::from(fsm::rt::sift_fsm_alloc_below(c.relation, c.blocks, c.limit as u32, c.exact, c.extents.cast(), c.capacity as i32)));
local_request!(AllocateStream, relation: *mut HostRel, extents: *mut u8, capacity: i64, count: i64, blocks: u64 => |c| c.count = i64::from(fsm::rt::sift_fsm_alloc_stream(c.relation, c.blocks, c.extents.cast(), c.capacity as i32)));
local_request!(AllocateMeta, relation: *mut HostRel, block: u64 => |c| c.block = u64::from(fsm::rt_release::sift_fsm_alloc_meta_page(&*c.relation)));
local_request!(Release, relation: *mut HostRel, extents: *mut u8, count: i64, xid: u64 => |c| { let p: *const _ = c.extents.cast(); fsm::rt_release::sift_fsm_release(&*c.relation, opt_slice(p, c.count.max(0) as usize), c.xid); });
local_request!(Reclaim, relation: *mut HostRel, count: u64 => |c| c.count = fsm::rt_release::sift_fsm_reclaim(&*c.relation));
local_request!(Sweep, relation: *mut HostRel, count: u64 => |c| c.count = fsm::rt_sweep::sift_fsm_sweep_orphans(&*c.relation));
local_request!(BulkExtent, relation: *mut HostRel, extent: *mut u8, blocks: u64 => |c| crate::f2::manifest::rt::bulk::sift_fsm_alloc_bulk_extent(&*sift_pg_base::pg::mcxt_current(), &*c.relation, c.blocks as u32, &mut *c.extent.cast(), None));
local_request!(DrainMeta, relation: *mut HostRel => |c| fsm::rt_release::sift_fsm_meta_pool_drain(&*c.relation));
local_request!(ReadTail, relation: *mut HostRel, entry: *mut u8, view: *mut u8, version: u64, versioned: bool => |c| if c.versioned { mf::rt_tail::sift_part_tail_read_ver(&*c.relation, &*c.entry.cast(), c.version, &mut *c.view.cast()); } else { mf::rt_tail::sift_part_tail_read(c.relation, c.entry.cast(), c.view.cast()); });
local_request!(AttachStandby => core_f2_dsm_rt::sift_standby_recycled_attach());
local_request!(Epoch, relation: *mut HostRel, epoch: u64, enter: bool => |c| c.epoch = if c.enter { u64::from((crate::host::bindings().crt.sift_struct_epoch_enter)(c.relation)) } else { (crate::host::bindings().crt.sift_struct_epoch_floor)(c.relation) });
local_request!(Maintenance, relation: *mut HostRel, phase: i64, progress: bool, step: bool => |c| {
    let b = crate::host::bindings();
    match c.phase {
        0 => {
            c.progress = sift_test_phase_gate > 0 && (b.crt.sift_progress_begin)(c.relation, SIFT_JOB_VACUUM);
            if c.progress {
                (b.crt.sift_progress_phase)(c.relation, c"rehome".as_ptr());
            }
            if c.step {
                let _ = (b.maint.sift_maint_step_begin)();
            }
        }
        1 => {
            let store = sift_pg_f2_storage::storage::store::sift_f2_store_open(c.relation);
            let hz = (b.crt.sift_horizon)(c.relation);
            let cut = sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_hot_cut(root::rel::rel::sift_f2_rel(c.relation).cast());
            root::tail::sift_f2_tail_relocate(&*c.relation, &*store.cast(), hz.value, cut);
        }
        _ => {
            if c.step {
                (b.maint.sift_maint_step_end)();
            }
            (b.crt.sift_progress_end)(c.progress);
        }
    }
});
local_request!(FlushSlab, relation: *mut HostRel, key: *mut u8, spec: *mut u8, generation: u64, flushed: bool => |c| c.flushed = l0::ops::l0_api::sift_l0_slab_flush(sift_pg_base::pg::held(c.relation), c.generation, &*c.key.cast(), &*c.spec.cast()));
local_request!(CacheStats, count: u64, reset: bool => |c| c.count += sift_cf_cc_stats_take(c.reset));
local_request!(TrySeal, relation: *mut HostRel, part: *mut u8, flags: u64, sealed: bool => |c| {
    let mut hc = <crate::host::CXidHorizonCache as FromZeros>::new_zeroed();
    (crate::host::bindings().crt.sift_xid_horizon_init)(&mut hc, sift_pg_core::sys::common::CFullTransactionId { value: sift_pg_base::pg::externs::ReadNextFullTransactionId() });
    c.sealed = root::trampolines::sift_part_try_seal(&*c.relation, c.flags as u32, &mut *c.part.cast(), &mut *(&raw mut hc).cast());
});
local_request!(OpenPreagg, relation: *mut HostRel, part: *mut u8 => |c| { sift_pg_base::pg::frame::pg_result(c.relation, || sift_pg_f2_storage::storage::preagg::v2_read::section::open_preagg(sift_pg_base::pg::held(c.relation), &*c.part.cast()).map(drop)); });
local_request!(Visibility, relation: *mut HostRel, guard: *mut u8, visibility: *mut u8, generation: u64, heap_pages_offset: u64 => |c| {
    let cx = sift_pg_base::pg::mcxt_current();
    let g = sift_pg_base::pg::server::MemoryContextAllocZero(cx, core::mem::size_of::<sift_pg_f2_storage::manifest::core_ext_vis::CSiftVisF2Guard>());
    c.guard = g;
    sift_pg_f2_storage::manifest::core_ext_vis::sift_vis_f2_begin(&mut *g.cast(), c.relation.as_ref(), c.generation);
    c.visibility = sift_pg_base::pg::server::MemoryContextAllocZero(cx, core::mem::size_of::<sift_pg_base::abi::engine::CSiftVis>());
    c.heap_pages_offset = core::mem::offset_of!(sift_pg_base::abi::engine::CSiftVis, heap_pages) as u64;
});
local_request!(Storage, relation: *mut HostRel, store: *mut u8, schema: *mut u8, first: *mut u8, leaves: *mut c_void, kind: i64 => |c| {
    match c.kind {
        0 => {
            let r = sift_pg_col::am::index_api::sift_col_rel(c.relation).cast::<sift_pg_col::am::index_options::CSiftColRel>();
            c.store = r.cast();
            c.schema = (*r).schema.cast();
            c.first = (*r).first.cast();
            c.leaves = ptr::with_exposed_provenance_mut((*r).nleaves as usize);
        }
        1 => c.store = root::rel::rel::sift_f2_rel(c.relation).cast(),
        _ => c.store = sift_pg_f2_storage::storage::store::sift_f2_store_open(c.relation).cast(),
    }
});
local_request!(PlanCache, relation: *mut HostRel, context: *mut HostMemCtx, plan: *mut u8 => |c| c.plan = root::cache::sift_plan_cache_get(c.relation, c.context) as *mut _);
local_request!(HasLevelZero, relation: *mut HostRel, plan: *mut u8, context: *mut HostMemCtx, found: bool => |c| c.found = mf::rt_tail::sift_plan_has_l0(&*c.relation, &mut *(&raw mut c.plan).cast(), <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(c.context)));
local_request!(EvictPlans => root::cache::sift_plan_cache_evict_all());
local_request!(ScanPlan, relation: *mut HostRel, plan: *mut u8 => |c| {
    let mut scan = <sift_pg_f2_storage::storage::build::scan::types::CScanPgInfo as FromZeros>::new_zeroed();
    scan.cx = sift_pg_base::pg::mcxt_current();
    c.plan = sift_pg_f2_storage::storage::build::scan::sift_f2_scan_plan_get(c.relation, (&raw const scan).cast()).cast_mut().cast();
});
local_request!(CheckKeys, relation: *mut HostRel, result: *mut u8 => |c| c.result = root::check::heap::sift_f2_check_keys(c.relation).cast());
local_request!(PackTails, relation: *mut HostRel, count: i64 => |c| c.count = i64::from(root::maint::pack::sift_compact_pack_tails(c.relation)));
local_request!(BeginPull, relation: *mut HostRel, snapshot: *mut HostSnap, spec: *mut u8, pull: *mut c_void => |c| {
    c.pull = (crate::host::bindings().agg.sift_f2_pull_begin)(&*c.relation, c.snapshot.as_ref(), &*c.spec.cast());
});
local_request!(NextPull, pull: *mut c_void, batch: *mut u8 => |c| {
    c.batch = (crate::host::bindings().agg.sift_f2_pull_next)(c.pull.cast::<sift_abi::handles::SiftF2Pull>().as_mut()).cast_mut().cast();
});
local_request!(EndPull, pull: *mut c_void => |c| {
    (crate::host::bindings().agg.sift_f2_pull_end)(c.pull.cast::<sift_abi::handles::SiftF2Pull>().as_mut());
});
local_request!(CardView, view: *mut u8, oid: u64, exact: bool => |c| {
    c.view = (crate::host::bindings().agg.sift_f2_agg_card_view)(c.oid as u32, c.exact).cast_mut().cast();
});
local_request!(PinWindow, relation: *mut HostRel, snapshot: *mut HostSnap, window: *mut u8, schema: *mut u8, predicates: *mut sift_abi::PgList, count: i64 => |c| {
    let w = root::scan::pin_win::sift_pin_win_new(&*c.relation, c.snapshot, ptr::null(), 0, 1, ptr::null(), ptr::null_mut());
    c.window = w.cast();
    root::scan::pin_win::sift_pin_win_table_preds(w, c.schema.cast(), c.predicates.cast(), c.count as i32);
});
local_request!(TakeTable, window: *mut u8, relation: *mut HostRel, schema: *mut u8, pin: *mut u8 => |c| {
    let _ = root::scan::pin_win::sift_pin_win_take_table(c.window.cast(), c.relation, c.schema.cast(), ptr::null(), c.pin.cast(), 0, true, ptr::null(), ptr::null_mut());
});
local_request!(WindowStats, window: *mut u8, stats: u64 => |c| {
    c.stats = u64::from(root::scan::pin_win::sift_pin_win_items(c.window.cast())) | (u64::from(root::scan::pin_win::sift_pin_win_refused(c.window.cast())) << 32);
});
local_request!(FeedWindow, window: *mut u8, arena: *mut u8, selection: *mut c_void, rows: u64, count: u64, found: bool => |c| {
    let mut se = <sift_pg_core::sys::runtime::shm_par::CShmErr as FromZeros>::new_zeroed();
    (*c.arena.cast::<sift_pg_core::sys::runtime::shm_par::CShmArena>()).used = 0;
    let mut nactive = 0u32;
    c.found = root::scan::pin_win::sift_pin_win_feed(c.window.cast(), 0, c.rows as u32)
        && root::scan::pin_slot::sift_pin_slot_filter_a(
            root::scan::pin_win::sift_pin_win_slot(c.window.cast(), 0).cast(),
            c.arena.cast(),
            (&raw mut se).cast(),
            root::scan::pin_win::sift_pin_memo_new(c.arena.cast()).cast(),
            c.selection.cast(),
            &mut nactive,
        );
    c.count = u64::from(nactive);
});
local_request!(EndWindow, window: *mut u8 => |c| root::scan::pin_slot::sift_pin_win_end(&mut *c.window.cast()));
local_request!(CreateArena, context: *mut HostMemCtx, arena: *mut u8, bytes: u64 => |c| c.arena = sift_pg_core::sys::runtime::arena::sift_arena_create(c.context, c.bytes as usize).cast());
local_request!(HoldPin, relation: *mut HostRel, store: *mut u8, part: *mut u8, pin: *mut u8, generation: u64 => |c| {
    let raw = if !c.store.is_null() { l0::gbuf::pin_cache::sift_f2_pin_open(c.relation, c.store.cast(), c.part.cast(), c.generation as u32).cast() } else { c.part.cast() };
    c.pin = root::stor::gbuf::sift_f2_pin_hold(&*raw).cast();
});
local_request!(Unhold, handle: *mut u8, buffer: bool => |c| if c.buffer { root::stor::gbuf::sift_f2_gbuf_unhold(&*c.handle.cast()); } else { root::stor::gbuf::sift_f2_pin_unhold(c.handle.cast()); });
local_request!(HoldBuffer, relation: *mut HostRel, store: *mut u8, pin: *mut u8, buffer: *mut u8, index: u64 => |c| c.buffer = root::stor::gbuf::sift_f2_gbuf_hold(&*root::stor::gbuf::sift_f2_gbuf_load(&*c.relation, c.store.cast(), &*c.pin.cast(), c.index as u32)).cast());
local_request!(UnpackGranule, cube: *mut u8, data: *mut u8, buffer: *mut u8, size: u64, count: u64, valid: bool => |c| {
    let cd = &*c.cube.cast::<sift_f2_preagg::PreaggCubeDesc>();
    let wire = opt_slice(c.data, c.size as usize);
    let buf = &mut *c.buffer.cast::<sift_pg_f2_storage::storage::abi::SiftPartBuf>();
    let base = buf.len as usize;
    let mut written = 0usize;
    match sift_f2_preagg::wire::cube::compact_gran_unpack_into(cd, wire, |need| {
        if !sift_pg_f2_storage::storage::common::part_buf_reserve(buf, (base + need) as u64) {
            return None;
        }
        written = need;
        Some(opt_slice_mut(buf.data.add(base), need))
    }) {
        Ok(n) => {
            buf.len = (base + written) as u64;
            c.count = n as u64;
            c.valid = true;
        }
        Err(_) => c.valid = false,
    }
});
local_request!(ReadLedger, relation: *mut HostRel, meta: *mut u8, ledger: *mut u8 => |c| {
    (crate::host::bindings().preagg.sift_derived_ledger_read)(c.relation, c.meta, c.ledger, false);
});
local_request!(DerivedPart, relation: *mut HostRel, part_id: u64 => |c| {
    c.part_id = u64::from((crate::host::bindings().preagg.sift_derived_part_id)(&*c.relation));
});
local_request!(WriteLedger, relation: *mut HostRel, before: *mut u8, after: *mut u8, guard: *mut u8 => |c| {
    (crate::host::bindings().preagg.sift_derived_ledger_write)(c.relation, c.before, c.after, c.guard);
});
