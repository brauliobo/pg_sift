//! Test-only SQL entrypoints for table, VM, rowlock, and scope tests (ported from `postgres/test/scope.c`).

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK};
use sift_pg_base::pg::externs::{relation_close, table_close};
use sift_pg_base::pg::index_entries::index_beginscan_0;
use sift_pg_base::pg::sql_call::{Row, SqlText};
use sift_pg_base::pg::{PgError, SqlCall, guard, pg_entry};
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_f1::store::host::SIFT_METAPAGE_BLKNO;
use sift_pg_sys::pg as pg_sys;
use sift_pg_table::leaf::test_sql::{
    sift_rs_test_delta_maintenance, sift_rs_test_filter_pages_run, sift_rs_test_locate_ref,
    sift_rs_test_maint_budgeted_vm_body, sift_rs_test_maint_budgeted_vm_seed, sift_rs_test_plan_index_run,
    sift_rs_test_plan_table_run, sift_rs_test_scan_work_fmt, sift_rs_test_set_next_vblock,
    sift_rs_test_tbl_par_scan_run, sift_rs_test_vm_lease_floor,
};
use sift_pg_table::leaf::vm::sift_rs_test_vm_lease_fill;

const SIFT_ROWLOCK_PREPARE_HELD: u16 = 1 << 5;
const SIFT_ROWLOCK_STAGED_INSERT: u16 = 1 << 6;
const VM_SET_XL_INFO: u8 = 0x10;
const SIFT_PAR_PART_REF_SIZE: usize = 456;

use sift_pg_f2_storage::wal_pg::redo::sift_vm_redo_test;

fn rel_must_exist(relid: u32) -> Result<u32, PgError> {
    // SAFETY: `sift_crt_pg_must_exist` checks `SearchSysCacheExists1(RELOID, relid)` and raises if missing.
    let verified = unsafe { crate::crt::host::pg::sift_crt_pg_must_exist(u64::from(relid))? };
    Ok(verified as u32)
}

fn rs_call(f: impl FnOnce(&mut SiftErrBuf) -> sift_abi::SiftStatus) -> Result<(), PgError> {
    let mut eb = SiftErrBuf::default();
    let st = f(&mut eb);
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}

fn tid_pack(tid: &pg_sys::ItemPointerData) -> u64 {
    let blk = (u32::from(tid.ip_blkid.bi_hi) << 16) | u32::from(tid.ip_blkid.bi_lo);
    (u64::from(blk) << 16) | u64::from(tid.ip_posid)
}

fn cstr_buf_to_text(buf: &[c_char]) -> Result<SqlText, PgError> {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    // SAFETY: `buf[..len]` contains initialized bytes with no interior NULs.
    let bytes = unsafe { sift_pg_base::guard::opt_slice(buf.as_ptr().cast::<u8>(), len) };
    Ok(SqlText::new(bytes)?)
}

#[pg_entry(sql)]
pub fn sift_test_f2_gcache_refs(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::f2::gcache_fb::sift_rs_test_f2_gcache_refs())
}

#[pg_entry(sql)]
pub fn sift_test_chain_cache_pages(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::leaf::cache::sift_rs_test_chain_cache_pages())
}

#[pg_entry(sql)]
pub fn sift_test_f2_cd_reads(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::leaf::cd_exec::sift_rs_test_f2_cd_reads())
}

#[pg_entry(sql)]
pub fn sift_test_col_delta_reencodes(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::cd::flush::sift_rs_test_cd_reencodes())
}

#[pg_entry(sql)]
pub fn sift_test_col_delta_partlist_reads(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::cd::flush::sift_rs_test_cd_partlist_reads())
}

#[pg_entry(sql)]
pub fn sift_test_rowlock_staged(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::lock::api::sift_tbl_test_rowlock_flag_count(SIFT_ROWLOCK_STAGED_INSERT))
}

#[pg_entry(sql)]
pub fn sift_test_rowlock_prepared(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_table::lock::api::sift_tbl_test_rowlock_flag_count(SIFT_ROWLOCK_PREPARE_HELD))
}

#[pg_entry(sql)]
pub fn sift_test_vm_horizon_xid(call: SqlCall<'_>) -> Result<i64, PgError> {
    let fx = CFullTransactionId { value: call.value::<i64>(0) as u64 };
    let next = CFullTransactionId { value: call.value::<i64>(1) as u64 };
    Ok(i64::from(sift_pg_table::f2::vm::sift_vm_horizon_xid(fx, next)))
}

#[pg_entry(sql)]
pub fn sift_test_vm_lease_floor(call: SqlCall<'_>) -> Result<i64, PgError> {
    let mut out = 0i64;
    rs_call(|eb| sift_rs_test_vm_lease_floor(call.value::<u32>(0), call.value::<i64>(1), Some(&mut out), Some(eb)))?;
    Ok(out)
}

#[pg_entry(sql)]
pub fn sift_test_tbl_par_scan(call: SqlCall<'_>) -> Result<i64, PgError> {
    let step = call.text(1)?.unwrap_or_default();
    let step_c = std::ffi::CString::new(step).map_err(|_| SiftError::invariant("NUL in step"))?;
    let win = sift_pg_f2_storage::storage::root::scan::par::sift_f2_plan_window() as i64;
    let mut out = 0i64;
    rs_call(|eb| unsafe {
        sift_rs_test_tbl_par_scan_run(
            call.value::<u32>(0),
            sift_pg_base::pg::borrow::PgRef::from_raw(step_c.as_ptr().cast_mut()),
            win,
            Some(&mut out),
            Some(eb),
        )
    })?;
    Ok(out)
}

#[pg_entry(sql)]
pub fn sift_test_delta_maintenance(call: SqlCall<'_>) -> Result<i64, PgError> {
    let mut out = 0i64;
    rs_call(|eb| {
        sift_rs_test_delta_maintenance(call.value::<u32>(0), call.value::<bool>(1), Some(&mut out), Some(eb))
    })?;
    Ok(out)
}

#[pg_entry(sql)]
pub fn sift_test_tbl_set_next_vblock(call: SqlCall<'_>) -> Result<(), PgError> {
    rs_call(|eb| sift_rs_test_set_next_vblock(call.value::<u32>(0), call.value::<i64>(1) as u64, Some(eb)))
}

#[pg_entry(sql)]
pub fn sift_test_vm_lease_fill(call: SqlCall<'_>) -> Result<i32, PgError> {
    let mut out = 0i32;
    rs_call(|eb| sift_rs_test_vm_lease_fill(call.value::<i32>(0), Some(&mut out), Some(eb)))?;
    Ok(out)
}

#[pg_entry(sql)]
pub fn sift_test_f2_locate_ref(call: SqlCall<'_>) -> Result<bool, PgError> {
    let mut found = false;
    // SAFETY: PostgreSQL passes a valid `ItemPointer` datum for `tid` arguments.
    let tid = tid_pack(unsafe { &*(call.value::<i64>(1) as usize as *const pg_sys::ItemPointerData) });
    rs_call(|eb| sift_rs_test_locate_ref(call.value::<u32>(0), tid, Some(&mut found), Some(eb)))?;
    Ok(found)
}

#[pg_entry(sql)]
pub fn sift_test_tbl_scan_work(_call: SqlCall<'_>) -> Result<SqlText, PgError> {
    let mut buf = [0 as c_char; 256];
    unsafe {
        sift_rs_test_scan_work_fmt(sift_pg_base::pg::borrow::PgRef::from_raw(buf.as_mut_ptr()), buf.len());
    }
    cstr_buf_to_text(&buf)
}

#[pg_entry(sql)]
pub fn sift_test_f2_filter_pages(call: SqlCall<'_>) -> Result<i64, PgError> {
    let oid = rel_must_exist(call.value::<u32>(0))?;
    // SAFETY: `oid` was validated; `relation_open` acquires `AccessShareLock` and is balanced below.
    unsafe {
        let rel = guard(|| pg_sys::relation_open(oid, ACCESS_SHARE_LOCK))?;
        let res = (|| -> Result<i64, PgError> {
            let arr_datum = call.value::<i64>(1) as usize;
            let mut pages: *mut usize = ptr::null_mut();
            let mut npages: c_int = 0;
            let mut growth = 0i64;
            let snap = guard(|| {
                let arr = pg_sys::pg_detoast_datum(arr_datum as *mut pg_sys::varlena).cast::<pg_sys::ArrayType>();
                pg_sys::deconstruct_array_builtin(arr, pg_sys::TIDOID, &mut pages, ptr::null_mut(), &mut npages);
                pg_sys::GetActiveSnapshot()
            })?;
            rs_call(|eb| {
                sift_rs_test_filter_pages_run(
                    rel.cast::<HostRel>().as_mut(),
                    snap.cast::<sift_abi::HostSnap>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(pages),
                    npages,
                    call.value::<i32>(2),
                    Some(&mut growth),
                    Some(eb),
                )
            })?;
            Ok(growth)
        })();
        let close = guard(|| relation_close(rel.cast(), ACCESS_SHARE_LOCK));
        let out = res?;
        close?;
        Ok(out)
    }
}

#[pg_entry(sql)]
pub fn sift_test_vm_redo_set(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut bytes = call.text(0)?.unwrap_or_default();
    // SAFETY: `DecodedXLogRecord` and `XLogReaderState` are zero-initialized on the stack and `bytes` lives across the call.
    guard(|| unsafe {
        let mut rec_slot = core::mem::MaybeUninit::<pg_sys::DecodedXLogRecord>::zeroed();
        let rec = &mut *rec_slot.as_mut_ptr();
        rec.max_block_id = -1;
        rec.main_data = bytes.as_mut_ptr().cast();
        rec.main_data_len = bytes.len() as u32;
        rec.header.xl_info = VM_SET_XL_INFO;
        let mut rdr_slot = core::mem::MaybeUninit::<pg_sys::XLogReaderState>::zeroed();
        let rdr = &mut *rdr_slot.as_mut_ptr();
        rdr.record = rec;
        sift_vm_redo_test(rdr);
    })?;
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_test_maint_budgeted_vm(call: SqlCall<'_>) -> Result<Row, PgError> {
    let oid = call.value::<u32>(0);
    let budget = call.value::<i32>(1);
    let rel = guard(|| {
        crate::crt::host::sql_inspect::sift_open_target(oid, SHARE_UPDATE_EXCLUSIVE_LOCK, pg_sys::ACL_MAINTAIN as u32)
    })?;
    // SAFETY: `rel` is an open `HostRel`; `pgWalUsage` is backend-local and restored unconditionally;
    // the SQL function returns `(bool, int8)`.
    unsafe {
        let mut oldest = 0u64;
        let seed = sift_rs_test_maint_budgeted_vm_seed(rel.cast::<HostRel>().as_mut(), budget, Some(&mut oldest));
        let mut removed = 0i64;
        let mut inc = false;
        let _ = crate::maint::runtime_loops::sift_maint_step_begin();
        pg_sys::pgWalUsage.wal_bytes += seed;
        let body_res = rs_call(|eb| {
            sift_rs_test_maint_budgeted_vm_body(
                rel.cast::<HostRel>().as_mut(),
                oldest,
                Some(&mut removed),
                Some(&mut inc),
                Some(eb),
            )
        });
        crate::maint::runtime_loops::sift_maint_step_end();
        pg_sys::pgWalUsage.wal_bytes -= seed;
        let close = guard(|| relation_close(rel.cast(), NO_LOCK));
        body_res?;
        close?;
        Ok(call.row([u64::from(inc), removed as u64], [false, false])?)
    }
}

#[pg_entry(sql)]
pub fn sift_test_f2_wait_meta_cleanup(call: SqlCall<'_>) -> Result<bool, PgError> {
    let oid = rel_must_exist(call.value::<u32>(0))?;
    // SAFETY: `oid` exists; `relation_open` acquires `AccessShareLock` and is closed below.
    guard(|| unsafe {
        let r = pg_sys::relation_open(oid, ACCESS_SHARE_LOCK);
        sift_pg_table::am::router::sift_tbl_require(r.cast::<HostRel>().as_ref());
        let b = sift_pg_f2_storage::manifest::rt::io_meta::sift_blk_pin(&*r.cast::<HostRel>(), SIFT_METAPAGE_BLKNO);
        pg_sys::LockBufferForCleanup(b);
        pg_sys::UnlockReleaseBuffer(b);
        relation_close(r.cast(), ACCESS_SHARE_LOCK);
    })?;
    Ok(true)
}

#[pg_entry(sql)]
pub fn sift_test_plan_pages(call: SqlCall<'_>) -> Result<SqlText, PgError> {
    let oid = rel_must_exist(call.value::<u32>(0))?;
    let bytes = call.value::<i32>(1) as usize;
    let mut buf = [0 as c_char; 128];
    // SAFETY: `oid` exists; PG relation/scan handles are opened and closed in LIFO order.
    unsafe {
        let (kind, snap) = guard(|| (pg_sys::get_rel_relkind(oid), pg_sys::GetActiveSnapshot()))?;
        if kind == pg_sys::RELKIND_INDEX {
            guard(|| {
                let index = pg_sys::index_open(oid, ACCESS_SHARE_LOCK);
                let heap = pg_sys::table_open((*(*index).rd_index).indrelid, ACCESS_SHARE_LOCK);
                let scan = index_beginscan_0(&mut *heap, &mut *index, snap);
                let probe = index_beginscan_0(&mut *heap, &mut *index, snap);
                pg_sys::index_rescan(scan, ptr::null_mut(), 0, ptr::null_mut(), 0);
                pg_sys::index_rescan(probe, ptr::null_mut(), 0, ptr::null_mut(), 0);
                sift_rs_test_plan_index_run(
                    index.cast::<HostRel>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(scan.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(probe.cast()),
                    bytes,
                    SIFT_PAR_PART_REF_SIZE,
                    sift_pg_base::pg::borrow::PgRef::from_raw(buf.as_mut_ptr()),
                    buf.len(),
                );
                pg_sys::index_endscan(probe);
                pg_sys::index_endscan(scan);
                table_close(heap.cast(), ACCESS_SHARE_LOCK);
                pg_sys::index_close(index, ACCESS_SHARE_LOCK);
            })?;
        } else {
            let rel = guard(|| pg_sys::table_open(oid, ACCESS_SHARE_LOCK))?;
            let res = rs_call(|eb| {
                sift_rs_test_plan_table_run(
                    rel.cast::<HostRel>().as_mut(),
                    snap.cast::<sift_abi::HostSnap>().as_mut(),
                    bytes,
                    SIFT_PAR_PART_REF_SIZE,
                    sift_pg_base::pg::borrow::PgRef::from_raw(buf.as_mut_ptr()),
                    buf.len(),
                    Some(eb),
                )
            });
            let close = guard(|| table_close(rel.cast(), ACCESS_SHARE_LOCK));
            res?;
            close?;
        }
    }
    cstr_buf_to_text(&buf)
}

#[pg_entry(sql)]
pub fn sift_test_rowlock_stats(call: SqlCall<'_>) -> Result<Row, PgError> {
    let (mut t, mut c, mut co) = (0i64, 0i64, 0i64);
    sift_pg_table::lock::api::sift_tbl_test_rowlock_stats_run(Some(&mut t), Some(&mut c), Some(&mut co));
    // SAFETY: SQL function returns `(int8, int8, int8)`.
    Ok(call.row([t as u64, c as u64, co as u64], [false, false, false])?)
}

macro_rules! f2s_test_sql_entries {
    ($($name:ident => $id:literal),* $(,)?) => {
        $(
            #[pg_entry(sql)]
            pub fn $name(call: SqlCall<'_>) -> Result<i64, PgError> {
                Ok(sift_pg_f2_scope::scope::store::pg::test_sql::sift_rs_f2b_test_sql(Some(call.host()), $id) as i64)
            }
        )*
    };
}

// Export the 28 scope test SQL trampolines (`sift_test_scope_storage` = id 14 validates `sift_scope` first).
f2s_test_sql_entries! {
    sift_test_scope_member_probes => 0,
    sift_test_scope_pack_legacy => 1,
    sift_test_f2_fast_flip_stats => 2,
    sift_test_f2_scope_build_stats => 3,
    sift_test_f2_scope_refresh_stats => 4,
    sift_test_f2_scope_drop_lineage => 5,
    sift_test_f2_scope_compact_bridged => 6,
    sift_test_f2_scope_v3_info => 7,
    sift_test_f2_scope_stream_stats => 8,
    sift_test_f2_scope_map_infer_puts => 9,
    sift_test_f2_scope_fanout_stats => 10,
    sift_test_f2_scope_proj_em_stats => 11,
    sift_test_scope_totals => 12,
    sift_test_scope_stale_chunk_move => 13,
    sift_test_f2_scope_keys => 15,
    sift_test_f2_scope_latest => 16,
    sift_test_f2_scope_info => 17,
    sift_test_f2_scope_map_keys => 18,
    sift_test_f2_scope_current => 19,
    sift_test_f2_scope_refresh => 20,
    sift_test_f2_scope_refresh_cas => 21,
    sift_test_f2_scope_rebuild => 22,
    sift_test_f2_scope_digest => 23,
    sift_test_f2_scope_pack_stats => 24,
    sift_test_f2_scope_chunks_rewritten => 25,
    sift_test_f2_scope_packed_read_blocks => 26,
    sift_test_scope_meta_linear => 27,
}

#[pg_entry(sql)]
pub fn sift_test_scope_storage(call: SqlCall<'_>) -> Result<i64, PgError> {
    let soid = call.value::<u32>(1);
    // SAFETY: `sift_inspect_expect` validates that `soid` is a `sift_scope` index (raises on mismatch).
    unsafe { crate::crt::host::sql_inspect::sift_inspect_expect(soid, c"sift_scope".as_ptr(), ptr::null()) };
    // SAFETY: `call` is live for the duration of the SQL call.
    Ok(sift_pg_f2_scope::scope::store::pg::test_sql::sift_rs_f2b_test_sql(Some(call.host()), 14) as i64)
}
