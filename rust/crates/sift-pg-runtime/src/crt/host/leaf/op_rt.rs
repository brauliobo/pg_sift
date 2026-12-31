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
use crate::csys::dsmreg_entry::c_str;
use crate::csys::shm_dsmreg::{DsmOpen, open};
use crate::shm::combiner;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::{HostRel, HostSnap};
use sift_f2_fsm::wire;
use sift_f2_part::f2_check::HeapTidTracker;
use sift_host::SiftError;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::pg::index_entries::{Faults, btrees_of, indexed_rows, stray_entries};
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel, PgError, RegisteredSnap, RelFields, SqlState};
use sift_pg_base::zero::FromZeros;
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
        for i in 0..SIFT_PART_LOCK_STRIPES {
            combiner::CombQueue::init(base.cast::<combiner::CombQueue>().add(i), tranche);
        }
    }
}
unsafe extern "C" fn mc_apply_batch(ctx: *mut c_void, batch: *const *mut combiner::CCombHdr, n: u32) {
    unsafe { manifest_combiner::publish_batch(ctx.cast(), batch, n) }
}
pub(crate) unsafe fn fsm_reuse_log(a_p0: *mut u8, a_p1: *mut u8, a_u0: u64) -> Result<(), SiftError> {
    unsafe {
        let n = (a_u0 as usize).min(64);
        if n == 0 {
            return Ok(());
        }
        let mut rel_info = [0u32; 5];
        pg::sift_crt_pg_locator(a_p0.cast_const().cast(), rel_info.as_mut_ptr().cast());
        let mut rec = CSiftXlStructReuse {
            locator: pg_types::CRelFileLocator { spc_oid: rel_info[1], db_oid: rel_info[2], rel_number: rel_info[3] },
            blocks: [0; 64],
        };
        let exts = sift_pg_base::guard::opt_slice(a_p1.cast::<wire::SiftFsmExtent>(), n);
        for (dst, ext) in rec.blocks.iter_mut().zip(exts.iter()) {
            *dst = ext.start;
        }
        let wa_u0: u64 = (mem::offset_of!(CSiftXlStructReuse, blocks) + n * 4) as u64;
        pg::sift_crt_pg_record_reuse(a_p0.cast(), crate::ffi_ptr(&raw const rec), wa_u0)
    }
}
pub(crate) unsafe fn fsm_reuse_redo(a_p0: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let mut ra_p1 = core::ptr::null_mut();
        let mut ra_u0: u64 = 0;
        let ra_ret = pg::sift_crt_pg_reuse_data(a_p0.cast(), &mut ra_p1, &mut ra_u0)?;
        let len = ra_u0 as usize;
        let header = mem::offset_of!(CSiftXlStructReuse, blocks);
        if len <= header || len > mem::size_of::<CSiftXlStructReuse>() || (len - header) % 4 != 0 {
            return pg::sift_crt_pg_invalid_reuse(ra_u0);
        }
        if ra_ret == 0 {
            return Ok(());
        }
        let mut rec = <CSiftXlStructReuse as FromZeros>::new_zeroed();
        sift_pg_base::guard::copy_opt(ra_p1.cast::<u8>(), (&raw mut rec).cast::<u8>(), len);
        let count = (len - header) / 4;
        for &blk in &rec.blocks[..count] {
            pg::sift_crt_pg_replay_reuse(crate::ffi_ptr(&raw const rec.locator), u64::from(blk))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn scope_refresh_owner(a_p0: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let fc = a_p0;
        if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 0) != 0 {
            return Err(pg_err(ERRCODE_NULL_NOT_ALLOWED, "scope follow record must not be null", None, None));
        }
        let arg0 = pg::sift_crt_pg_arg(fc.cast_const().cast(), 0);
        let mut ga_u1: u64 = 0;
        let ga_ret = pg::sift_crt_pg_first_attr(arg0, &mut ga_u1)?;
        let pairs_oid = if ga_u1 != 0 { 0u32 } else { ga_ret as u32 };
        let verified_oid = pg::sift_crt_pg_must_exist(u64::from(pairs_oid))?;
        let t0 = pg::sift_crt_pg_arg_type(fc.cast_const().cast(), 0) as u32;
        let types = [t0, INT8ARRAYOID, INT8ARRAYOID];
        let n1 = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 1) != 0;
        let n2 = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 2) != 0;
        let values = [
            arg0 as usize,
            if n1 { 0 } else { pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) as usize },
            if n2 { 0 } else { pg::sift_crt_pg_arg(fc.cast_const().cast(), 2) as usize },
        ];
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
        let res = pg::sift_crt_pg_owner_sql(crate::ffi_ptr(&raw const q), u64::from(verified_oid));
        let _ = small::sift_rs_r3_follow_set_refreshing(prev);
        res
    }
}
pub(crate) unsafe fn mc_submit(
    arena: *const combiner::CCombArena,
    queue: *mut u8,
    adapter: *mut manifest_combiner::CMcAdapter,
    req: *mut combiner::CCombHdr,
    used: usize,
) {
    let ops = combiner::CCombOps {
        same_group: manifest_combiner::sift_rs_r3_mc_same_relation,
        apply: mc_apply_batch,
        max_batch: manifest_combiner::SIFT_MC_MAX_BATCH as u32,
        gather_spins: 0,
        apply_unlocked: false,
    };
    unsafe { shm::sift_comb_submit(arena, queue.cast(), &ops, adapter.cast(), req, used) };
}
pub(crate) fn part_stripes() -> Result<*mut u8, SiftError> {
    unsafe {
        partition_memory(&PART_STRIPES_SHM, c"sift_part_lock".as_ptr(), SIFT_PART_LOCK_STRIPES, part_stripes_init, true)
    }
}
pub(crate) fn part_appends() -> Result<*mut u8, SiftError> {
    unsafe {
        partition_memory(
            &PART_APPENDS_SHM,
            c"sift_part_appends".as_ptr(),
            SIFT_PART_APPEND_SLOTS,
            queries::zero_init::<[[u8; 128]; SIFT_PART_APPEND_SLOTS], 128>,
            false,
        )
    }
}
pub(crate) unsafe fn part_lock_acq(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
    a_i1: i64,
) -> Result<u64, SiftError> {
    unsafe { pg::sift_crt_pg_lock_partition(a_p0.cast(), a_u0, a_u1, a_i0, a_i1) }
}
pub(crate) unsafe fn check_put_prob(
    ck: &CCheck,
    segment: u64,
    message: *const c_char,
    detail: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let text = pg::sift_crt_pg_cstring_text(message.cast())?;
        let more = if detail.is_null() { 0 } else { pg::sift_crt_pg_cstring_text(detail.cast())? };
        let nulls = [false, segment == SIFT_CHECK_WHOLE, false, detail.is_null()];
        crate::crt::host::crt_put_srf_row(ck.rows.cast(), &[ck.relid as usize, segment as usize, text, more], &nulls)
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
pub(crate) unsafe fn check_dispatch_rel(a_p0: *mut u8, a_u0: u64, a_u1: u64) -> Result<(), SiftError> {
    unsafe {
        let relid = a_u0 as u32;
        let am = queries::relid_relam(relid);
        let cat = &*sift_catalog();
        if am == cat.tbl_am {
            pg::sift_crt_pg_check_table(a_p0.cast(), a_u0)?;
            if a_u1 == 0 {
                return Ok(());
            }
            let mut ck = a_p0.cast::<CCheck>().as_mut();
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
                let detail = detail.as_ref().map_or(ptr::null(), |detail| detail.as_ptr());
                check_put_prob(ck, SIFT_CHECK_WHOLE, message.as_ptr(), detail)?;
                ck.nproblems += 1;
            }
            Ok(())
        } else if crate::crt::host::pg_syms::sift_am_oid_is_derived(am) {
            pg::sift_crt_pg_check_derived(a_p0.cast(), a_u0)
        } else if am == cat.col_am {
            pg::sift_crt_pg_check_col(a_p0.cast(), a_u0, a_u1)
        } else {
            pg::sift_crt_pg_check_bm25(a_p0.cast(), a_u0, a_u1)
        }
    }
}
pub(crate) unsafe fn check_one_exec(a_p0: *mut u8, a_u0: u64, a_u1: u64, a_i0: i64) -> Result<(), SiftError> {
    unsafe {
        let (fc, relid, heapall, max_problems) = (a_p0, a_u0 as u32, a_u1 != 0, a_i0 as i32);
        let rsi = pg::sift_crt_pg_init_srf(fc.cast())?;
        let ck = &mut *pg::sift_crt_pg_alloc_zero(ptr::null_mut(), mem::size_of::<CCheck>() as u64)?.cast::<CCheck>();
        (ck.relid, ck.rows, ck.max_problems, ck.cx) =
            (relid, rsi.cast(), max_problems, crate::crt::host::pg_syms::CurrentMemoryContext);
        let scratch = pg::sift_crt_pg_create_allocset(ck.cx, c"sift check".as_ptr())?;
        let res = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
            sift_pg_base::pg::pg_try(|eb| {
                errctx_extlock::sift_rs_r3_check_relation(core::ptr::from_mut(ck).cast(), relid, heapall, eb)
            })
        };
        MemoryContextDelete(scratch.cast());
        res
    }
}
unsafe fn partition_memory(
    cache: &'static sift_pg_base::backend_cell::PgBackendStatic<Cell<*mut u8>>,
    name: *const c_char,
    count: usize,
    init: crate::crt::host::pg_syms::SiftDsmInitFn,
    register: bool,
) -> Result<*mut u8, SiftError> {
    let mut aligned = cache.with(Cell::get);
    if aligned.is_null() {
        let how = DsmOpen { any_size: true, ..Default::default() };
        let raw = unsafe { open(c_str(name), count * 128 + 128, init, how) }?;
        aligned = raw.wrapping_byte_add(raw.cast::<u8>().align_offset(128)).cast();
        cache.with(|c| c.set(aligned));
        if register {
            unsafe { sift_pg_tranche_register(c_int::from(aligned.cast::<u16>().read_unaligned()), name) }
        }
    }
    Ok(aligned)
}

sift_pg_base::from_zeros!(CSiftXlStructReuse);
