use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_PART_APPEND_SLOTS, SIFT_PART_LOCK_STRIPES};
use crate::abi::pg_types;
use crate::crt::errctx_extlock::{self, CCheck};
use crate::crt::host::leaf::queries;
use crate::crt::host::pg_syms::{
    CSiftOwnerSql, INT8ARRAYOID, MemoryContextDelete, SIFT_CHECK_WHOLE, SPI_OK_SELECT, sift_catalog,
    sift_pg_tranche_new, sift_pg_tranche_register,
};
use crate::crt::host::shm;
use crate::crt::host::{ERRCODE_NULL_NOT_ALLOWED, pg_err};
use crate::crt::host::{memory_transactions, pg};
use crate::crt::memtrack::sift_mem_budget_bytes;
use crate::crt::{manifest_combiner, small};
use crate::csys::shm_dsmreg::{DsmOpen, open};
use crate::shm::combiner;
use core::cell::Cell;
use core::ffi::CStr;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::{HostRel, HostSnap};
use sift_f2_fsm::wire;
use sift_f2_part::f2_check::HeapTidTracker;
use sift_host::SiftError;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::pg::index_entries::{Faults, btrees_of, indexed_rows, stray_entries};
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel, PgError, RegisteredSnap, RelFields, SqlState};
use sift_pg_base::pg::{SqlCall, sql_call::SetRows};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::XLogReaderState;
#[repr(C)]
struct CSiftXlStructReuse {
    locator: pg_types::CRelFileLocator,
    blocks: [u32; 64],
}
sift_pg_base::pg_backend_local! {
    static PART_STRIPES_SHM: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    static PART_APPENDS_SHM: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
}
unsafe extern "C" fn part_stripes_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        let tranche = sift_pg_tranche_new(c"sift_part_lock".as_ptr());
        let queues = sift_pg_base::guard::opt_slice_mut(base.cast::<combiner::CombQueue>(), SIFT_PART_LOCK_STRIPES);
        for q in queues {
            combiner::CombQueue::init(q, tranche);
        }
    }
}
unsafe extern "C" fn mc_apply_batch(ctx: *mut c_void, batch: *const *mut combiner::CCombHdr, n: u32) {
    unsafe { manifest_combiner::publish_batch(&*ctx.cast(), crate::guard::opt_slice(batch, n as usize)) }
}
/// Writes to the WAL that the first blocks of `extents` are used again.
pub(crate) fn fsm_reuse_log(rel: &HostRel, extents: &[wire::SiftFsmExtent]) -> Result<(), SiftError> {
    let extents = &extents[..extents.len().min(64)];
    if extents.is_empty() {
        return Ok(());
    }
    let mut info = [0u32; 5];
    pg::sift_crt_pg_locator(rel, &mut info);
    // SAFETY: the relation is open, and the records are writable and live through the calls.
    unsafe {
        let mut rec = CSiftXlStructReuse {
            locator: pg_types::CRelFileLocator { spc_oid: info[1], db_oid: info[2], rel_number: info[3] },
            blocks: [0; 64],
        };
        for (block, extent) in rec.blocks.iter_mut().zip(extents) {
            *block = extent.start;
        }
        let len = (mem::offset_of!(CSiftXlStructReuse, blocks) + extents.len() * 4) as u64;
        pg::sift_crt_pg_record_reuse(rel.as_ptr().cast(), ptr::from_ref(&rec).cast_mut().cast(), len)
    }
}
pub(crate) fn fsm_reuse_redo(record: &mut XLogReaderState) -> Result<(), SiftError> {
    let a_p0 = ptr::from_mut(record);
    // SAFETY: the reader of the record that is replayed.
    unsafe {
        let mut ra_p1 = core::ptr::null_mut();
        let mut ra_u0: u64 = 0;
        let ra_ret = pg::sift_crt_pg_reuse_data(a_p0.cast(), &mut ra_p1, &mut ra_u0)?;
        let len = ra_u0 as usize;
        let header = mem::offset_of!(CSiftXlStructReuse, blocks);
        if len <= header || len > mem::size_of::<CSiftXlStructReuse>() || (len - header) % 4 != 0 {
            return Ok(sift_pg_base::pg::guard(|| {
                if sift_pg_sys::pg::errstart(sift_pg_sys::pg::PANIC, ptr::null()) {
                    let _ = sift_pg_sys::pg::errmsg_internal(
                        c"sift structural reuse: invalid record length %u".as_ptr(),
                        ra_u0 as u32,
                    );
                    sift_pg_sys::pg::errfinish(ptr::null(), 0, ptr::null());
                }
            })?);
        }
        if ra_ret == 0 {
            return Ok(());
        }
        let mut rec = <CSiftXlStructReuse as FromZeros>::new_zeroed();
        sift_pg_base::guard::copy_opt(ra_p1.cast::<u8>(), (&raw mut rec).cast::<u8>(), len);
        let (l, count) = (rec.locator, (len - header) / 4);
        let loc = sift_pg_sys::pg::RelFileLocator { spcOid: l.spc_oid, dbOid: l.db_oid, relNumber: l.rel_number };
        let (fork, mode) = (sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM, sift_pg_sys::pg::RBM_NORMAL_NO_LOG);
        for &blk in &rec.blocks[..count] {
            sift_pg_base::pg::guard(|| {
                let b = sift_pg_sys::pg::XLogReadBufferExtended(loc, fork, blk, mode, 0);
                if b != 0 {
                    sift_pg_sys::pg::LockBufferForCleanup(b);
                    sift_pg_sys::pg::UnlockReleaseBuffer(b);
                }
            })?;
        }
        Ok(())
    }
}
pub(crate) fn scope_refresh_owner(call: &SqlCall<'_>) -> Result<(), SiftError> {
    unsafe {
        let Some(record) = call.arg::<i64>(0) else {
            return Err(pg_err(ERRCODE_NULL_NOT_ALLOWED, "scope follow record must not be null", None, None));
        };
        let arg0 = record as u64;
        let mut is_null = false;
        let val = sift_pg_base::pg::guard(|| {
            let hdr = sift_pg_sys::pg::pg_detoast_datum(ptr::with_exposed_provenance_mut(arg0 as usize)).cast();
            sift_pg_sys::pg::GetAttributeByNum(hdr, 1, &raw mut is_null) as u64
        })?;
        let pairs_oid = if is_null { 0 } else { val as u32 };
        let verified_oid = pg::sift_crt_pg_must_exist(u64::from(pairs_oid))?;
        let types = [call.arg_type(0)?, INT8ARRAYOID, INT8ARRAYOID];
        let (n1, n2) = (call.is_null(1), call.is_null(2));
        let values = [arg0 as usize, call.value::<i64>(1) as usize, call.value::<i64>(2) as usize];
        let nulls = [b' ' as c_char, if n1 { b'n' } else { b' ' } as c_char, if n2 { b'n' } else { b' ' } as c_char];
        let q = CSiftOwnerSql {
            sql: c"SELECT sift._scope_refresh_for($1, $2, $3)".as_ptr(),
            nargs: 3,
            types: types.as_ptr(),
            values: values.as_ptr(),
            nulls: nulls.as_ptr(),
            read_only: false,
            limit: 0,
            expect: SPI_OK_SELECT,
            rows: None,
            out: ptr::null_mut(),
        };
        let prev = small::sift_rs_r3_follow_set_refreshing(true);
        let res = pg::sift_crt_pg_owner_sql(&q, verified_oid);
        let _ = small::sift_rs_r3_follow_set_refreshing(prev);
        res
    }
}
pub(crate) fn mc_submit(
    arena: &combiner::CCombArena,
    queue: core::ptr::NonNull<u8>,
    adapter: &mut manifest_combiner::CMcAdapter,
    req: &mut combiner::CCombHdr,
    used: usize,
) {
    let ops = combiner::CCombOps {
        same_group: manifest_combiner::sift_rs_r3_mc_same_relation,
        apply: mc_apply_batch,
        max_batch: manifest_combiner::SIFT_MC_MAX_BATCH as u32,
        gather_spins: 0,
        apply_unlocked: false,
    };
    unsafe { shm::sift_comb_submit(arena, queue.as_ptr().cast(), &ops, ptr::from_mut(adapter).cast(), req, used) };
}
pub(crate) fn part_stripes() -> Result<*mut u8, SiftError> {
    partition_memory(&PART_STRIPES_SHM, c"sift_part_lock", SIFT_PART_LOCK_STRIPES, part_stripes_init, true)
}
pub(crate) fn part_appends() -> Result<*mut u8, SiftError> {
    partition_memory(
        &PART_APPENDS_SHM,
        c"sift_part_appends",
        SIFT_PART_APPEND_SLOTS,
        queries::zero_init::<[[u8; 128]; SIFT_PART_APPEND_SLOTS], 128>,
        false,
    )
}
pub(crate) fn check_put_prob(
    ck: &CCheck,
    segment: u64,
    message: &CStr,
    detail: Option<&CStr>,
) -> Result<(), SiftError> {
    // SAFETY: the texts are C strings, and the check holds its result set.
    unsafe {
        let text = pg::sift_crt_pg_cstring_text(message.as_ptr().cast())?;
        let more = match detail {
            Some(detail) => pg::sift_crt_pg_cstring_text(detail.as_ptr().cast())?,
            None => 0,
        };
        let nulls = [false, segment == SIFT_CHECK_WHOLE, false, detail.is_none()];
        crate::crt::host::crt_put_srf_row(
            &mut *ck.rows.cast(),
            &[ck.relid as usize, segment as usize, text, more],
            &nulls,
        )
    }
}
/// The entries of deleted rows in a btree, and the rows that have no entry in it. Both are read again for each part of
/// the table whose addresses fit in `maintenance_work_mem`.
fn index_faults(table: &HostRel, index: &HostRel, snapshot: &HostSnap) -> Result<[Faults; 2], SiftError> {
    let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2).clamp(64 * 1024, 256 << 20);
    let (mut noted, mut lacking) = (HeapTidTracker::new(budget / size_of::<u64>(), 1), Faults::default());
    loop {
        let stray = stray_entries(table, index, snapshot, |row| noted.mark_live(row))?;
        indexed_rows(table, index, snapshot, |row| {
            if noted.lacks(row) {
                lacking.add(row);
            }
        })?;
        if !noted.next_pass() {
            return Ok([stray, lacking]);
        }
    }
}
/// The message and detail of up to `room` ways in which a btree of a table leads a query to a row that is gone, to the
/// one that has its address now, or past a row. With `cx`, a btree that cannot be compared is one of them and the next
/// one is compared; without, its error is raised.
fn btree_problems(
    relid: u32,
    cx: Option<McxtRef<'_>>,
    room: usize,
) -> Result<Vec<(String, Option<String>)>, SiftError> {
    let (table, snapshot) =
        (OpenRel::<sift_pg_base::pg::TableRel>::open(relid, LockMode::ACCESS_SHARE)?, RegisteredSnap::latest()?);
    let mut found = Vec::new();
    for index in btrees_of(&table)? {
        if found.len() >= room {
            break;
        }
        let (name, mut faults) = (index.name(), [Faults::default(); 2]);
        let mut compare = || index_faults(&table, &index, &snapshot).map(|found| faults = found);
        let damage = match cx {
            Some(cx) => memory_transactions::sift_check_run_caught(cx, &mut compare)?,
            None => compare().map(|()| None)?,
        };
        if let Some((why, detail)) = damage {
            found.push((format!("index \"{name}\" could not be compared with the table: {why}"), detail));
            continue;
        }
        let [stray, lacking] = faults;
        let place = |faults: Faults| format!("({},{})", faults.example >> 16, faults.example & 0xFFFF);
        let count =
            |faults: Faults, one, more| format!("{} {}", faults.count, if faults.count == 1 { one } else { more });
        if stray.count != 0 {
            let entries = count(stray, "entry", "entries");
            found.push((
                format!("index \"{name}\" has {entries} of deleted rows: REINDEX is required"),
                Some(format!(
                    "One leads to {}, where the table has no row or one with another key. REINDEX the other indexes of \
                     the table too: an entry whose row id is not used again yet is not found.",
                    place(stray)
                )),
            ));
        }
        if lacking.count != 0 {
            let rows = count(lacking, "row", "rows");
            found.push((
                format!("index \"{name}\" has no entry for {rows} of the table: REINDEX is required"),
                Some(format!("One is at {}. A query through the index does not find it.", place(lacking))),
            ));
        }
    }
    Ok(found)
}
/// Checks a relation of ours; with a record of a check it reports what it finds there, else it raises it.
pub(crate) fn check_dispatch_rel(mut ck: Option<&mut CCheck>, relid: u32, heapall: bool) -> Result<(), SiftError> {
    let record = ck.as_deref_mut().map_or(ptr::null_mut(), ptr::from_mut).cast::<u8>();
    let (a_p0, a_u0, a_u1) = (record, u64::from(relid), u64::from(heapall));
    // SAFETY: the record is null or the one of the running check.
    unsafe {
        let am = queries::relid_relam(relid);
        let cat = &*sift_catalog();
        if am == cat.tbl_am {
            pg::sift_crt_pg_check_table(ck.as_deref().map(|c| &*ptr::from_ref(c).cast()), a_u0)?;
            if !heapall {
                return Ok(());
            }
            let cx = ck.as_deref().map(|c| McxtRef::from_raw(c.cx.cast()));
            let room = ck.as_deref().map_or(1, |c| (c.max_problems - c.nproblems).max(0) as usize);
            let mut errctx: errctx_extlock::CErrCtx = FromZeros::new_zeroed();
            errctx_extlock::sift_errctx_push_diagnostic(&raw mut errctx, relid);
            let found = btree_problems(relid, cx, room);
            errctx_extlock::sift_errctx_pop(&raw mut errctx);
            for (message, detail) in found? {
                let Some(ck) = ck.as_deref_mut() else {
                    let error = PgError::new(SqlState::new(b"XX002"), message);
                    return Err(match detail {
                        Some(detail) => error.detail(detail),
                        None => error,
                    }
                    .into());
                };
                if ck.nproblems >= ck.max_problems {
                    break;
                }
                let (message, detail) = (cstring_lossy(message), detail.map(cstring_lossy));
                check_put_prob(ck, SIFT_CHECK_WHOLE, &message, detail.as_deref())?;
                ck.nproblems += 1;
            }
            Ok(())
        } else if crate::crt::host::pg_syms::sift_am_oid_is_derived(am) {
            pg::sift_crt_pg_check_derived(a_p0.cast(), a_u0)
        } else if am == cat.col_am {
            pg::sift_crt_pg_check_col(ck.as_deref_mut().map(|c| &mut *ptr::from_mut(c).cast()), a_u0, a_u1)
        } else {
            pg::sift_crt_pg_check_bm25(ck.as_deref().map(|c| &*ptr::from_ref(c).cast()), a_u0, a_u1)
        }
    }
}
pub(crate) fn check_one_exec(
    rows: &mut SetRows<'_>,
    relid: u32,
    heapall: bool,
    max_problems: i32,
) -> Result<(), SiftError> {
    // SAFETY: the record and the scratch context live until the check returns, and so do the rows.
    unsafe {
        let ck = &mut *pg::sift_crt_pg_alloc_zero(ptr::null_mut(), mem::size_of::<CCheck>() as u64)?.cast::<CCheck>();
        (ck.relid, ck.rows, ck.max_problems, ck.cx) =
            (relid, rows.as_ptr().cast(), max_problems, crate::crt::host::pg_syms::CurrentMemoryContext);
        let scratch = pg::sift_crt_pg_create_allocset(ck.cx, c"sift check".as_ptr())?;
        let res = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
            check_dispatch_rel(Some(ck), relid, heapall)
        };
        MemoryContextDelete(scratch.cast());
        res
    }
}
fn partition_memory(
    cache: &'static sift_pg_base::backend_cell::PgBackendStatic<Cell<*mut u8>>,
    name: &core::ffi::CStr,
    count: usize,
    init: crate::crt::host::pg_syms::SiftDsmInitFn,
    register: bool,
) -> Result<*mut u8, SiftError> {
    let mut aligned = cache.with(Cell::get);
    if aligned.is_null() {
        let how = DsmOpen { any_size: true, ..Default::default() };
        unsafe {
            let raw = open(name, count * 128 + 128, init, how)?;
            aligned = raw.wrapping_byte_add(raw.cast::<u8>().align_offset(128)).cast();
            cache.with(|c| c.set(aligned));
            if register {
                sift_pg_tranche_register(c_int::from(aligned.cast::<u16>().read_unaligned()), name.as_ptr());
            }
        }
    }
    Ok(aligned)
}

sift_pg_base::from_zeros!(CSiftXlStructReuse);
