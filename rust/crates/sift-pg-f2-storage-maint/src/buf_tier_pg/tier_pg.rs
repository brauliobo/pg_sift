//! Tiering PostgreSQL GUC, SPI policy catalog, info/op dispatch, and curl C-ABI helpers
//! ported from `postgres/buf/tier/compact.c`.

use core::ffi::{c_char, c_int, c_long, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{PgError, guard};
use sift_pg_sys::pg;

use crate::f2::manifest::rt::io_meta::sift_meta_seal;
use crate::f2::manifest::tierdir::sift_tier_grace_us;
use crate::f2::storage::tier::policy::{
    CSiftTierPolicy, CSiftTierPolicyRow, CSiftTtlPolicy, CTierPgOp, sift_rs_tier_policies_evict_all_cb,
    sift_rs_tier_policies_evict_one_cb, sift_rs_tier_policies_inval_cb, sift_rs_tier_policies_oldest_cb,
};
use crate::f2::storage::tier::vac::sift_rs_tier_validate_cache_dir_raw;
use crate::storage::tier::curl_policy::CSiftCurl;
use sift_f2_manifest::SiftColMetaPageData;

const SIFT_BUF_LOCK_EXCLUSIVE: c_int = 2;
const SIFT_F2_MAINT_LOCK_BLKNO: u32 = 0xFFFF_F800;
use sift_abi::SIFT_RS_BLCKSZ as BLCKSZ;
const PAGE_HDR_SIZE: usize = 24;

const SIFT_TIER_SINGLE_PUT_MAX: i64 = 5i64 << 30;
const SIFT_ROCOMPAT_TTL: u64 = 1u64 << 4;
#[cfg(feature = "testing")]
const SIFT_CP_TTL_DROP_PRE_P2: c_int = 8;
#[cfg(feature = "testing")]
const SIFT_CP_TTL_DROP_POST_P2: c_int = 9;
#[cfg(feature = "testing")]
const SIFT_CP_TIER_EVICT_POST_P2: c_int = 7;
#[cfg(feature = "testing")]
const SIFT_CP_TIER_UPLOAD_POST_REMOTE_PRE_COMMIT: c_int = 6;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_TIER: c_int = 12;

static POLICIES_HASH: AtomicU32 = AtomicU32::new(0);
static SIFT_TIER_CACHE_DIR: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());

#[repr(C)]
struct CacheKind {
    name: *const c_char,
    oldest: extern "C" fn(usize) -> u64,
    evict_one: extern "C" fn(usize) -> bool,
    evict_all: extern "C" fn(usize),
}

// SAFETY: only read by the single PostgreSQL backend process.
unsafe impl Sync for CacheKind {}

static POLICIES_KIND: CacheKind = CacheKind {
    name: c"tier_policies".as_ptr(),
    oldest: sift_rs_tier_policies_oldest_cb,
    evict_one: sift_rs_tier_policies_evict_one_cb,
    evict_all: sift_rs_tier_policies_evict_all_cb,
};

#[repr(C)]
struct OwnerSql {
    sql: *const c_char,
    nargs: c_int,
    types: *const u32,
    values: *const pg::Datum,
    nulls: *const c_char,
    read_only: bool,
    limit: c_long,
    expect: c_int,
    rows: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    out: *mut c_void,
}

#[repr(C)]
struct SpiReadBox {
    cx: pg::MemoryContext,
    out: *mut c_void,
    n: c_int,
    found: bool,
}

unsafe extern "C" {
    static sift_format_version: c_int;
    fn sift_tbl_is_table(rel: *mut HostRel) -> bool;
    fn sift_f2_rel_invalidate(relid: u32);
    fn sift_cache_create_context(name: *const c_char) -> *mut HostMemCtx;
    fn sift_cache_register(kind: *const CacheKind);
    fn sift_syscache_register(cacheid: c_int, func: unsafe extern "C-unwind" fn(pg::Datum, c_int, u32), arg: pg::Datum);
    #[cfg(feature = "testing")]
    fn sift_test_phase_wait(phase: c_int);
}

unsafe extern "C-unwind" {
    fn sift_owner_sql(relid: u32, q: *const OwnerSql);
    fn sift_col_meta_lock(rel: *mut HostRel, mode: c_int) -> pg::Buffer;
}

pub(super) unsafe fn rel_must_exist(relid: u32) -> u32 {
    // SAFETY: checks `RELOID` syscache and raises `ERRCODE_UNDEFINED_TABLE` if missing.
    unsafe {
        if !pg::SearchSysCacheExists(pg::SysCacheIdentifier::RELOID.0 as c_int, relid as pg::Datum, 0, 0, 0) {
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                let _ = pg::errcode(pg::ERRCODE_UNDEFINED_TABLE as c_int);
                let _ = pg::errmsg(c"relation with OID %u does not exist".as_ptr(), relid);
                pg::errfinish(ptr::null(), 0, ptr::null());
            }
        }
        relid
    }
}

unsafe fn rel_reject_partitioned(rel: *mut HostRel) {
    // SAFETY: `rel` is a valid open relation.
    unsafe {
        let rel_d = &*rel.cast::<pg::RelationData>();
        if (*rel_d.rd_rel).relkind == pg::RELKIND_PARTITIONED_TABLE as c_char {
            let name = (*rel_d.rd_rel).relname.data.as_ptr();
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                let _ = pg::errcode(pg::ERRCODE_WRONG_OBJECT_TYPE as c_int);
                let _ = pg::errmsg(c"\"%s\" is a partitioned table, which holds no parts".as_ptr(), name);
                let _ = pg::errhint(c"Run it on the partitions of \"%s\".".as_ptr(), name);
                pg::errfinish(ptr::null(), 0, ptr::null());
            }
        }
    }
}

unsafe extern "C-unwind" fn policies_invalidated_cb(_arg: pg::Datum, _cacheid: c_int, hv: u32) {
    if hv == 0 || hv == POLICIES_HASH.load(Ordering::Relaxed) {
        sift_rs_tier_policies_inval_cb(hv);
    }
}

unsafe extern "C-unwind" fn check_tier_cache_dir(
    newval: *mut *mut c_char,
    _extra: *mut *mut c_void,
    _src: pg::GucSource,
) -> bool {
    // SAFETY: PostgreSQL invokes GUC check hooks with a valid `newval` slot and live `DataDir`.
    unsafe {
        let detail = sift_rs_tier_validate_cache_dir_raw(*newval, pg::DataDir);
        if !detail.is_null() {
            pg::pre_format_elog_string(0, ptr::null());
            pg::GUC_check_errdetail_string = pg::format_elog_string(c"%s".as_ptr(), detail);
        }
        detail.is_null()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tier_define_gucs() {
    // SAFETY: registers the `sift.tier_cache_dir` GUC backed by `SIFT_TIER_CACHE_DIR`.
    unsafe {
        pg::DefineCustomStringVariable(
            c"sift.tier_cache_dir".as_ptr(),
            c"Optional persistent local NVMe cache root outside the data directory for cold-tier segments (empty: ephemeral pgsql_tmp).".as_ptr(),
            ptr::null(),
            SIFT_TIER_CACHE_DIR.as_ptr(),
            c"".as_ptr(),
            pg::GucContext::PGC_SIGHUP,
            0,
            Some(check_tier_cache_dir),
            None,
            None,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_r3_tier_single_put_max() -> u64 {
    // SAFETY: static limit name string.
    unsafe { crate::c::sift_host_limit_get(c"tier_single_put_max".as_ptr(), SIFT_TIER_SINGLE_PUT_MAX) as u64 }
}

unsafe fn owner_execute(q: &OwnerSql) {
    // SAFETY: caller runs inside a PostgreSQL guard frame.
    unsafe {
        let ns = pg::get_namespace_oid(c"sift".as_ptr(), false);
        let relid = pg::get_relname_relid(c"tier_policies".as_ptr(), ns);
        if relid == pg::InvalidOid {
            if !q.read_only {
                let err = SiftError::invariant("sift: a policy write without sift.tier_policies");
                pg_global::result(|| Err(err));
            }
            return;
        }
        let hv = pg::GetSysCacheHashValue(pg::SysCacheIdentifier::RELOID, relid as pg::Datum, 0, 0, 0);
        POLICIES_HASH.store(hv, Ordering::Relaxed);
        sift_owner_sql(relid, q);
        if !q.read_only {
            sift_f2_rel_invalidate(relid);
        }
    }
}

unsafe fn spi_text(cx: pg::MemoryContext, tup: pg::HeapTuple, col: c_int) -> *mut c_char {
    // SAFETY: `tup` belongs to `SPI_tuptable` and `col` is a 1-based text column.
    unsafe {
        let mut isnull = false;
        let d = pg::SPI_getbinval(tup, (*pg::SPI_tuptable).tupdesc, col, &mut isnull);
        if isnull {
            ptr::null_mut()
        } else {
            let s = pg::text_to_cstring(pg::pg_detoast_datum_packed(d as *mut pg::varlena));
            pg::MemoryContextStrdup(cx, s)
        }
    }
}

unsafe extern "C-unwind" fn spi_read_policy(arg: *mut c_void) {
    // SAFETY: `arg` points to a live `SpiReadBox` with `out` pointing to `CSiftTierPolicy`.
    unsafe {
        let r = &mut *arg.cast::<SpiReadBox>();
        r.found = pg::SPI_processed == 1;
        if r.found {
            let tup = *(*pg::SPI_tuptable).vals;
            let td = (*pg::SPI_tuptable).tupdesc;
            let mut n = false;
            *r.out.cast::<CSiftTierPolicy>() = CSiftTierPolicy {
                policy_id: pg::SPI_getbinval(tup, td, 1, &mut n) as i32 as u32,
                _pad0: 0,
                uri: spi_text(r.cx, tup, 2),
                endpoint: spi_text(r.cx, tup, 3),
                move_after_us: pg::SPI_getbinval(tup, td, 4, &mut n) as i64,
                cache_mb: pg::SPI_getbinval(tup, td, 5, &mut n) as i32 as u32,
                _pad1: 0,
                scope_id: pg::SPI_getbinval(tup, td, 6, &mut n) as i64 as u64,
                db_oid: pg::SPI_getbinval(tup, td, 7, &mut n) as u32,
                _pad2: 0,
            };
        }
    }
}

unsafe extern "C-unwind" fn spi_read_ttl(arg: *mut c_void) {
    // SAFETY: `arg` points to a live `SpiReadBox` with `out` pointing to `CSiftTtlPolicy`.
    unsafe {
        let r = &mut *arg.cast::<SpiReadBox>();
        r.found = pg::SPI_processed == 1;
        if r.found {
            let tup = *(*pg::SPI_tuptable).vals;
            let td = (*pg::SPI_tuptable).tupdesc;
            let mut n = false;
            *r.out.cast::<CSiftTtlPolicy>() = CSiftTtlPolicy {
                col: spi_text(r.cx, tup, 1),
                retention_us: pg::SPI_getbinval(tup, td, 2, &mut n) as i64,
            };
        }
    }
}

unsafe extern "C-unwind" fn spi_read_all(arg: *mut c_void) {
    // SAFETY: `arg` points to a live `SpiReadBox`; allocates bounded by tier policy catalog rows.
    unsafe {
        let r = &mut *arg.cast::<SpiReadBox>();
        let count = (pg::SPI_processed as c_int).max(1) as usize;
        let bytes = count.saturating_mul(size_of::<CSiftTierPolicyRow>());
        let rows = pg::MemoryContextAlloc(r.cx, bytes).cast::<CSiftTierPolicyRow>();
        r.n = pg::SPI_processed as c_int;
        let td = (*pg::SPI_tuptable).tupdesc;
        for i in 0..r.n as usize {
            let mut n = false;
            let tup = *(*pg::SPI_tuptable).vals.add(i);
            *rows.add(i) = CSiftTierPolicyRow {
                relid: pg::SPI_getbinval(tup, td, 1, &mut n) as u32,
                _pad0: 0,
                uri: spi_text(r.cx, tup, 2),
                scope_id: pg::SPI_getbinval(tup, td, 3, &mut n) as i64 as u64,
            };
        }
        r.out = rows.cast();
    }
}

unsafe extern "C" fn read_local_stream_cb(arg: *mut c_void, off: u64, n: u64, dst: *mut c_void) {
    // SAFETY: `arg` points to the caller's live `CTierPgOp`.
    unsafe {
        let a = &*arg.cast::<CTierPgOp>();
        crate::f2::storage::part::base::api::sift_part_read_bytes(a.rel, a.part, off, n, dst.cast());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_pg_info(op: c_int, a: *mut CTierPgOp) {
    // SAFETY: caller passes a valid `CTierPgOp` matching `op`.
    unsafe {
        let a = &mut *a;
        match op {
            0 => {
                a.s0 = SIFT_TIER_CACHE_DIR.load(Ordering::Relaxed);
                a.s1 = pg::DataDir;
                a.u0 = u64::from(pg::MyDatabaseId);
                a.i0 = pg::GetCurrentTimestamp();
                a.n0 = sift_format_version;
                a.b0 = pg::superuser();
            }
            1 => {
                let rel = a.rel.cast::<pg::RelationData>();
                a.u0 = u64::from((*rel).rd_id);
                a.u1 = u64::from((*rel).rd_locator.relNumber);
                a.u2 = (u64::from((*rel).rd_locator.spcOid) << 32) | u64::from((*rel).rd_locator.dbOid);
                a.s0 = (*(*rel).rd_rel).relname.data.as_ptr();
                a.b0 = (*(*rel).rd_rel).relkind == pg::RELKIND_INDEX as c_char;
                a.b1 = a.b0 && sift_pg_col::am::index_api::sift_col_is_index(a.rel);
                a.b2 = sift_tbl_is_table(a.rel);
            }
            2 => {
                let rel = a.rel.cast::<pg::RelationData>();
                a.s0 = (*pg::TupleDescAttr((*rel).rd_att, (a.n0 - 1) as usize)).attname.data.as_ptr();
            }
            3 => {
                a.u0 = pg::GetXLogInsertRecPtr();
                a.u1 = pg::XLogGetReplicationSlotMinimumLSN();
                a.u2 = (crate::host::bindings().crt.sift_standby_replay_floor)();
                a.i0 = sift_tier_grace_us();
            }
            4 =>
            {
                #[cfg(feature = "testing")]
                match a.n0 {
                    0 => (crate::host::bindings().crt.sift_crash_point)(SIFT_CP_TTL_DROP_PRE_P2),
                    1 => (crate::host::bindings().crt.sift_crash_point)(SIFT_CP_TTL_DROP_POST_P2),
                    2 => (crate::host::bindings().crt.sift_crash_point)(SIFT_CP_TIER_EVICT_POST_P2),
                    3 => (crate::host::bindings().crt.sift_crash_point)(SIFT_CP_TIER_UPLOAD_POST_REMOTE_PRE_COMMIT),
                    4 => sift_test_phase_wait(SIFT_F2_GATE_TIER),
                    _ => {}
                }
            }
            5 => match a.n0 {
                0 => pg::UnlockRelation(a.rel.cast(), pg::AccessExclusiveLock as pg::LOCKMODE),
                3 => pg::UnlockPage(a.rel.cast(), SIFT_F2_MAINT_LOCK_BLKNO, pg::ExclusiveLock as pg::LOCKMODE),
                4 => pg::relation_close(a.rel.cast(), a.n1),
                _ => {}
            },
            6 => {
                let rid = a.u0 as u32;
                let tbl = if pg::get_rel_relkind(rid) == pg::RELKIND_INDEX as c_char {
                    pg::IndexGetRelation(rid, true)
                } else {
                    rid
                };
                let mut miss = false;
                a.b0 = tbl != pg::InvalidOid
                    && pg::pg_class_aclcheck_ext(tbl, pg::GetUserId(), pg::ACL_SELECT as pg::AclMode, &mut miss)
                        == pg::AclResult::ACLCHECK_OK
                    && !miss;
            }
            7 => {
                let iv = &*a.p0.cast::<pg::Interval>();
                a.i0 = iv.time;
                a.n0 = iv.day;
                a.n1 = iv.month;
            }
            8 => a.p0 = read_local_stream_cb as *const () as *mut c_void,
            _ => {}
        }
    }
}

unsafe fn tier_pg_op_inner(op: c_int, a: &mut CTierPgOp) {
    // SAFETY: called inside `guard(...)` on the PostgreSQL backend thread.
    unsafe {
        if (1..=3).contains(&op) {
            let mut r = SpiReadBox {
                cx: pg::CurrentMemoryContext,
                out: if op == 3 { ptr::null_mut() } else { a.p0 },
                n: 0,
                found: false,
            };
            let atyp = if op == 1 && a.b0 { pg::INT4OID } else { pg::OIDOID };
            let aval: pg::Datum = if op == 1 && a.b0 {
                (a.u0 as i32) as isize as pg::Datum
            } else if op == 1 {
                (a.u0 as u32) as pg::Datum
            } else if op == 2 {
                (*a.rel.cast::<pg::RelationData>()).rd_id as pg::Datum
            } else {
                pg::InvalidOid as pg::Datum
            };
            let sql = match op {
                3 => c"SELECT relid::oid, uri, scope_id FROM sift.tier_policies ORDER BY policy_id".as_ptr(),
                2 => c"SELECT col, (extract(epoch FROM retention) * 1000000)::int8 FROM sift.ttl_policies WHERE relid::oid = $1".as_ptr(),
                _ if a.b0 => c"SELECT policy_id, uri, endpoint, (extract(epoch FROM move_after) * 1000000)::int8, cache_mb, scope_id, db_oid FROM sift.tier_policies WHERE policy_id = $1".as_ptr(),
                _ => c"SELECT policy_id, uri, endpoint, (extract(epoch FROM move_after) * 1000000)::int8, cache_mb, scope_id, db_oid FROM sift.tier_policies WHERE relid::oid = $1".as_ptr(),
            };
            let q = OwnerSql {
                sql,
                nargs: if op == 3 { 0 } else { 1 },
                types: &atyp,
                values: &aval,
                nulls: ptr::null(),
                read_only: true,
                limit: if op == 3 { 0 } else { 1 },
                expect: pg::SPI_OK_SELECT,
                rows: Some(match op {
                    3 => spi_read_all,
                    2 => spi_read_ttl,
                    _ => spi_read_policy,
                }),
                out: (&raw mut r).cast(),
            };
            owner_execute(&q);
            if op == 3 {
                a.p0 = r.out;
                a.n0 = r.n;
            } else {
                a.b1 = r.found;
            }
        } else if op == 4 {
            let mut types = [pg::OIDOID, pg::TEXTOID, pg::INTERVALOID, pg::TEXTOID, pg::INT8OID, pg::OIDOID];
            let mut vals = [0usize; 6];
            vals[0] = (*a.rel.cast::<pg::RelationData>()).rd_id as pg::Datum;
            let mut nulls: *const c_char = ptr::null();
            let mut nargs = 1;
            let mut expect = pg::SPI_OK_DELETE;
            let sql = if a.n0 == 0 || a.n0 == 3 {
                vals[1] = pg::cstring_to_text(a.s0) as pg::Datum;
                vals[2] = a.p0 as pg::Datum;
                vals[3] = if !a.s1.is_null() { pg::cstring_to_text(a.s1) as pg::Datum } else { 0 };
                vals[4] = a.u0 as pg::Datum;
                vals[5] = pg::MyDatabaseId as pg::Datum;
                expect = pg::SPI_OK_INSERT;
                if a.n0 == 0 {
                    nulls = if !a.s1.is_null() { c"      ".as_ptr() } else { c"   n  ".as_ptr() };
                    nargs = 6;
                    c"INSERT INTO sift.tier_policies (relid, uri, move_after, endpoint, scope_id, db_oid) VALUES ($1, $2, $3, $4, $5, $6)".as_ptr()
                } else {
                    nargs = 3;
                    c"INSERT INTO sift.ttl_policies (relid, col, retention) VALUES ($1, $2, $3) ON CONFLICT (relid) DO UPDATE SET col = $2, retention = $3".as_ptr()
                }
            } else if a.n0 == 1 {
                types[1] = pg::INTERVALOID;
                vals[1] = a.p0 as pg::Datum;
                nargs = 2;
                expect = pg::SPI_OK_UPDATE;
                c"UPDATE sift.tier_policies SET move_after = $2 WHERE relid::oid = $1".as_ptr()
            } else if a.n0 == 2 {
                c"DELETE FROM sift.tier_policies WHERE relid::oid = $1".as_ptr()
            } else {
                c"DELETE FROM sift.ttl_policies WHERE relid::oid = $1".as_ptr()
            };
            let q = OwnerSql {
                sql,
                nargs,
                types: types.as_ptr(),
                values: vals.as_ptr(),
                nulls,
                read_only: false,
                limit: 0,
                expect,
                rows: None,
                out: ptr::null_mut(),
            };
            owner_execute(&q);
        } else if op == 5 {
            a.p0 = sift_cache_create_context(c"sift cache tier policies".as_ptr()).cast();
            sift_cache_register(&POLICIES_KIND);
            sift_syscache_register(pg::SysCacheIdentifier::RELOID.0 as c_int, policies_invalidated_cb, 0);
        } else if op == 7 {
            if pg::MakePGDirectory(a.s0) != 0 && std::io::Error::last_os_error().raw_os_error() != Some(17) {
                if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                    let _ = pg::errcode(pg::ERRCODE_IO_ERROR as c_int);
                    let _ = pg::errmsg(c"could not create directory \"%s\": %m".as_ptr(), a.s0);
                    pg::errfinish(ptr::null(), 0, ptr::null());
                }
            }
        } else if op == 8 {
            if pg::errstart(a.n0, ptr::null()) {
                if a.n1 != 0 {
                    let _ = pg::errcode(a.n1);
                }
                let _ = pg::errmsg(c"%s".as_ptr(), a.s0);
                if !a.s1.is_null() {
                    let _ = pg::errhint(c"%s".as_ptr(), a.s1);
                }
                pg::errfinish(ptr::null(), 0, ptr::null());
            }
        } else if op == 10 {
            a.b0 = pg::ConditionalLockRelation(a.rel.cast(), pg::AccessExclusiveLock as pg::LOCKMODE);
        } else if op == 11 {
            a.b0 = pg::ConditionalLockPage(a.rel.cast(), SIFT_F2_MAINT_LOCK_BLKNO, pg::ExclusiveLock as pg::LOCKMODE);
        } else if op == 22 {
            match a.n0 {
                0 => {
                    (crate::host::bindings().crt.sift_require_writable)(a.s0);
                    let mode = if a.n2 != 0 { a.n2 } else { pg::ShareUpdateExclusiveLock as pg::LOCKMODE };
                    a.rel = (crate::host::bindings().crt.sift_open_target)(a.u0 as u32, mode, a.u1 as u32).cast();
                    rel_reject_partitioned(a.rel);
                }
                1 => {
                    a.rel = (crate::host::bindings().crt.sift_open_target)(
                        a.u0 as u32,
                        pg::AccessShareLock as pg::LOCKMODE,
                        pg::ACL_SELECT as u32,
                    )
                    .cast();
                }
                2 => {
                    a.rel = (crate::host::bindings().crt.sift_try_open_listed)(
                        a.u0 as u32,
                        pg::AccessShareLock as pg::LOCKMODE,
                        None,
                    )
                    .cast();
                }
                3 | 4 => {
                    if a.n0 == 3 {
                        let _ = rel_must_exist(a.u0 as u32);
                    }
                    let stmt = if !a.s0.is_null() { a.s0 } else { c"sift.set_ttl()".as_ptr() };
                    pg::PreventInTransactionBlock(true, stmt);
                }
                _ => {}
            }
            if (a.n0 == 0 || a.n0 == 2) && !a.rel.is_null() {
                let rel = a.rel.cast::<pg::RelationData>();
                let is_sift = ((*(*rel).rd_rel).relkind == pg::RELKIND_INDEX as c_char
                    && sift_pg_col::am::index_api::sift_col_is_index(a.rel))
                    || sift_tbl_is_table(a.rel);
                if is_sift {
                    a.n1 = c_int::from((crate::host::bindings().crt.sift_meta_resolve_major)(a.rel.as_ref()));
                }
            }
        } else if op == 24 {
            let rel = a.rel.cast::<pg::RelationData>();
            let attno = pg::get_attnum((*rel).rd_id, a.s0);
            let desc = (*rel).rd_att;
            a.n0 = c_int::from(attno);
            a.b0 = attno > 0
                && c_int::from(attno) <= (*desc).natts
                && (*pg::TupleDescAttr(desc, (attno - 1) as usize)).attnotnull;
            a.s1 = pg::quote_identifier(a.s0);
        } else if op == 25 {
            let buf = sift_col_meta_lock(a.rel, SIFT_BUF_LOCK_EXCLUSIVE);
            let state = pg::GenericXLogStart(a.rel.cast());
            let p0 = pg::GenericXLogRegisterBuffer(state, buf, 0);
            let m = &mut *p0.cast::<u8>().add(PAGE_HDR_SIZE).cast::<SiftColMetaPageData>();
            if a.b0 {
                m.common.ro_compat_flags |= SIFT_ROCOMPAT_TTL;
            } else {
                m.common.ro_compat_flags &= !SIFT_ROCOMPAT_TTL;
            }
            sift_meta_seal(Some(&mut *p0.cast::<[u8; BLCKSZ]>()), usize::from(m.common.struct_size));
            let _ = pg::GenericXLogFinish(state);
            pg::UnlockReleaseBuffer(buf);
        } else if op == 27 {
            let rsi = &*a.p0.cast::<pg::ReturnSetInfo>();
            let mut vals: [pg::Datum; 7] = [
                (a.u0 as u32) as pg::Datum,
                a.u1 as pg::Datum,
                a.u2 as pg::Datum,
                pg::cstring_to_text(a.s0) as pg::Datum,
                a.i0 as pg::Datum,
                a.i1 as pg::Datum,
                a.p1 as pg::Datum,
            ];
            let mut nulls = [false, false, false, false, false, false, a.b0];
            pg::tuplestore_putvalues(rsi.setResult, rsi.setDesc, vals.as_mut_ptr(), nulls.as_mut_ptr());
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_pg_op_try(op: c_int, a: *mut CTierPgOp, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller passes a valid `CTierPgOp` and optional `SiftErrBuf`.
    let res = guard(|| unsafe { tier_pg_op_inner(op, &mut *a) }).map_err(SiftError::from);
    // SAFETY: `err` is null or a valid writable `SiftErrBuf`.
    super::write_status(unsafe { err.as_mut() }, res)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_c_guarded(
    func: unsafe extern "C-unwind" fn(*mut c_void),
    arg: *mut c_void,
) -> *mut c_void {
    // SAFETY: executes `func(arg)` inside a PG error guard and boxes any caught `PgError`.
    match guard(|| unsafe { func(arg) }) {
        Ok(()) => ptr::null_mut(),
        Err(e) => Box::into_raw(Box::new(e)).cast(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_c_grow_buf(slot: *mut *mut c_char, cap: u64) -> *mut c_void {
    // SAFETY: `slot` points to a valid buffer pointer; grows via `palloc`/`repalloc` inside `guard`.
    match guard(|| unsafe {
        let cur = *slot;
        *slot = if !cur.is_null() {
            pg::repalloc(cur.cast(), cap as pg::Size).cast()
        } else {
            pg::palloc(cap as pg::Size).cast()
        };
    }) {
        Ok(()) => ptr::null_mut(),
        Err(e) => Box::into_raw(Box::new(e)).cast(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_c_setopt(
    c: *mut CSiftCurl,
    easy: *mut c_void,
    kind: c_int,
    opt: c_int,
    ival: i64,
    pval: *const c_void,
) -> c_int {
    // SAFETY: `c` holds valid libcurl variadic function pointers; `kind` selects the argument type.
    unsafe {
        let c = &*c;
        match kind {
            0 => {
                let f: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int = core::mem::transmute(c.easy_setopt);
                f(easy, opt, ival as c_long)
            }
            1 => {
                let f: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int = core::mem::transmute(c.easy_setopt);
                f(easy, opt, pval)
            }
            2 => {
                let f: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int = core::mem::transmute(c.easy_setopt);
                f(easy, opt, ival)
            }
            _ => {
                let f: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int = core::mem::transmute(c.easy_getinfo);
                f(easy, opt, pval as *mut c_long)
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_c_ctl(op: c_int, p: *mut c_void) -> c_int {
    // SAFETY: accesses PostgreSQL interrupt flags or frees/rethrows a caught `ErrorData*`.
    unsafe {
        match op {
            0 => c_int::from(pg::InterruptPending != 0),
            1 => c_int::from(pg::QueryCancelPending != 0 || pg::ProcDiePending != 0),
            2 => {
                if !p.is_null() {
                    drop(Box::from_raw(p.cast::<PgError>()));
                }
                0
            }
            3 => {
                let err = SiftError::from(*Box::from_raw(p.cast::<PgError>()));
                pg_global::result(|| Err(err));
                0
            }
            _ => 0,
        }
    }
}
