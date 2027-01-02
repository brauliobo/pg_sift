//! Runtime, reloption, cache, and PG entry leaf helpers ported from `postgres/rt/hooks.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::shared_types::CCacheKind;
use sift_pg_base::guard::{copy_opt, write_error};
use sift_pg_base::pg::error::pg_ereport;
use sift_pg_base::pg::{SqlState, pg_try_call};
use sift_pg_sys::pg as pg_sys;

const TYPEFUNC_COMPOSITE: c_int = 1;
const PROC_IN_VACUUM: u8 = 0x02;
const VACUUM_OPTION_PARALLEL_BULKDEL: u8 = 1;
const ERRCODE_INTERNAL_ERROR: SqlState = SqlState::new(b"XX000");

#[unsafe(no_mangle)]
pub static mut sift_relopt_kind: u32 = 0;

static mut LEAF_B_COLSTAT_CACHE: CCacheKind = CCacheKind {
    name: ptr::null(),
    oldest: None,
    evict_one: None,
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
};

unsafe extern "C-unwind" {
    fn sift_run_in_subxact(
        func: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
        arg: *mut c_void,
        run_cx: pg_sys::MemoryContext,
        err_cx: pg_sys::MemoryContext,
        flags: c_int,
    ) -> *mut pg_sys::ErrorData;
}

fn write_err_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => {
            // SAFETY: `err` is an optional caller-provided `SiftErrBuf` out-pointer.
            unsafe { write_error(err, &e) };
            e.status()
        }
    }
}

fn cstr_or_empty(p: *const c_char) -> &'static [u8] {
    if p.is_null() {
        b""
    } else {
        // SAFETY: caller passes a NUL-terminated C string.
        unsafe { CStr::from_ptr(p).to_bytes() }
    }
}

unsafe fn copy_cstr_trunc(dst: *mut c_char, cap: usize, src: *const c_char) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let bytes = cstr_or_empty(src);
    let n = bytes.len().min(cap - 1);
    // SAFETY: `dst` has at least `cap` writable bytes.
    unsafe {
        copy_opt(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_prefix(prefix: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe { pg_sys::MarkGUCPrefixReserved(prefix) });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_relopt_bool(
    kind: u32,
    name: *const c_char,
    description: *const c_char,
    def: bool,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe { pg_sys::add_bool_reloption(kind, name, description, def, lock) });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_relopt_int(
    kind: u32,
    name: *const c_char,
    description: *const c_char,
    def: c_int,
    min: c_int,
    max: c_int,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe { pg_sys::add_int_reloption(kind, name, description, def, min, max, lock) });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_relopt_real(
    kind: u32,
    name: *const c_char,
    description: *const c_char,
    def: f64,
    min: f64,
    max: f64,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe { pg_sys::add_real_reloption(kind, name, description, def, min, max, lock) });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_relopt_str(
    kind: u32,
    name: *const c_char,
    description: *const c_char,
    validator: *mut c_void,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let val_fn: pg_sys::validate_string_relopt =
            if validator.is_null() { None } else { Some(core::mem::transmute(validator)) };
        pg_sys::add_string_reloption(kind, name, description, c"".as_ptr(), val_fn, lock);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_relopt_kind(kind: *mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let k = pg_sys::add_reloption_kind().0;
        sift_relopt_kind = k;
        *kind = k;
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_register_relopt_enum(
    kind: u32,
    name: *const c_char,
    description: *const c_char,
    members: *const c_void,
    hint: *const c_char,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        pg_sys::add_enum_reloption(kind, name, description, members.cast_mut().cast(), 0, hint, lock);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_option_name(
    arg_p1: *mut *mut c_void,
    arg_p0: *mut c_void,
    arg_i320: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let elem = sift_pg_sys::pg_list_nth_ptr::<pg_sys::DefElem>(arg_p0.cast(), arg_i320 as usize)
            .unwrap_or(ptr::null_mut());
        *arg_p1 = (*elem).defname.cast();
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_quote(
    arg_p0: *mut *mut c_void,
    arg_b0: bool,
    arg_u320: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *arg_p0 = if arg_b0 {
            pg_sys::psprintf(c"\"%s\"".as_ptr(), (*arg_p0).cast::<c_char>())
        } else {
            pg_sys::psprintf(c"OID %u".as_ptr(), arg_u320)
        }
        .cast();
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_report(
    arg_i320: i32,
    arg_i321: i32,
    arg_p0: *mut c_void,
    arg_p1: *mut c_void,
    arg_p2: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        if pg_sys::errstart(arg_i320, ptr::null()) {
            if arg_i321 != 0 {
                pg_sys::errcode(arg_i321);
            }
            pg_sys::errmsg_internal(c"%s".as_ptr(), arg_p0.cast::<c_char>());
            if !arg_p1.is_null() {
                pg_sys::errhint(c"%s".as_ptr(), arg_p1.cast::<c_char>());
            }
            if !arg_p2.is_null() {
                pg_sys::errdetail(c"%s".as_ptr(), arg_p2.cast::<c_char>());
            }
            pg_sys::errfinish(c"hooks_pg.rs".as_ptr(), 0, c"sift_entry_pg_report".as_ptr());
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_snapshot(
    arg_p0: *mut c_void,
    arg_b0: *mut bool,
    arg_b1: *mut bool,
    arg_b2: *mut bool,
    arg_u320: *mut u32,
    arg_u321: *mut u32,
    arg_u322: *mut u32,
    arg_i320: *mut i32,
    arg_p1: *mut *mut c_void,
    arg_p2: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller passes a valid `Snapshot` and output pointers.
    unsafe {
        let sn = &*arg_p0.cast::<pg_sys::SnapshotData>();
        let mv = sn.snapshot_type == pg_sys::SnapshotType::SNAPSHOT_MVCC;
        *arg_b0 = mv;
        *arg_b1 = mv && sn.suboverflowed;
        *arg_b2 = mv && sn.takenDuringRecovery;
        *arg_u320 = if mv { sn.xmin } else { 0 };
        *arg_u321 = if mv { sn.xmax } else { 0 };
        *arg_u322 = if mv { sn.xcnt } else { 0 };
        *arg_i320 = if mv { sn.subxcnt } else { 0 };
        *arg_p1 = if mv { sn.xip.cast() } else { ptr::null_mut() };
        *arg_p2 = if mv { sn.subxip.cast() } else { ptr::null_mut() };
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_vacuum_error(arg_p0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let msg = format!(
        "{} writes a catalog row in a VACUUM or a parallel operation",
        String::from_utf8_lossy(cstr_or_empty(arg_p0.cast()))
    );
    write_err_status(Err(SiftError::host_sqlstate(ERRCODE_INTERNAL_ERROR.0 as u32, msg)), err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_locator(
    arg_p0: *mut c_void,
    arg_u320: *mut u32,
    arg_u321: *mut u32,
    arg_u322: *mut u32,
    arg_u323: *mut u32,
    arg_u324: *mut u32,
    arg_u325: *mut u32,
    arg_i320: *mut i32,
    arg_b0: *mut bool,
    arg_b1: *mut bool,
    arg_b2: *mut bool,
    arg_p1: *mut *mut c_void,
    arg_p2: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller passes a valid `Relation` and output pointers.
    unsafe {
        let idx = &*arg_p0.cast::<pg_sys::RelationData>();
        let rel = &*idx.rd_rel;
        *arg_u320 = idx.rd_locator.dbOid;
        *arg_u321 = idx.rd_locator.spcOid;
        *arg_u322 = idx.rd_locator.relNumber;
        *arg_u323 = idx.rd_id;
        *arg_u324 = rel.relam;
        *arg_u325 = if idx.rd_index.is_null() { pg_sys::InvalidOid } else { (*idx.rd_index).indrelid };
        *arg_i320 = i32::from(rel.relkind);
        *arg_b0 = rel.relpersistence == pg_sys::RELPERSISTENCE_TEMP as c_char;
        *arg_b1 = !idx.rd_index.is_null() && (*idx.rd_index).indisready;
        *arg_b2 = !idx.rd_index.is_null() && (*idx.rd_index).indisunique;
        *arg_p1 = rel.relname.data.as_ptr().cast_mut().cast();
        *arg_p2 = idx.rd_indexcxt.cast();
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_relation_info(
    arg_u320: u32,
    arg_b0: *mut bool,
    arg_u321: *mut u32,
    arg_u322: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let t = pg_sys::SearchSysCache1(pg_sys::SysCacheIdentifier::RELOID, arg_u320 as pg_sys::Datum);
        *arg_b0 = !t.is_null();
        if !t.is_null() {
            let cls = &*pg_sys::GETSTRUCT::<pg_sys::FormData_pg_class>(t);
            *arg_u321 = cls.relfilenode;
            *arg_u322 = cls.reltablespace;
            pg_sys::ReleaseSysCache(t);
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_database(arg_b0: *mut bool, arg_u320: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let cache_id = sift_pg_sys::pg_layout().databaseoid as c_int;
        *arg_b0 = pg_sys::SearchSysCacheExists(cache_id, arg_u320 as pg_sys::Datum, 0, 0, 0);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_shared_struct(
    arg_p2: *mut *mut c_void,
    arg_p0: *mut c_void,
    arg_u640: u64,
    arg_b2: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *arg_p2 = pg_sys::ShmemInitStruct(arg_p0.cast(), arg_u640 as pg_sys::Size, arg_b2);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_owner_state(
    arg_i320: i32,
    arg_p2: *mut *mut c_void,
    arg_p3: *mut *mut c_void,
    arg_b0: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        if arg_i320 == 0 {
            *arg_p2 = pg_sys::CurrentResourceOwner.cast();
            let next = pg_sys::ResourceOwnerCreate(pg_sys::CurrentResourceOwner, c"sift shared table".as_ptr());
            pg_sys::CurrentResourceOwner = next;
            *arg_p3 = next.cast();
        } else if arg_i320 == 1 {
            if arg_b0 {
                pg_sys::ResourceOwnerRelease(
                    (*arg_p3).cast(),
                    pg_sys::ResourceReleasePhase::RESOURCE_RELEASE_BEFORE_LOCKS,
                    false,
                    false,
                );
            }
            pg_sys::CurrentResourceOwner = (*arg_p2).cast();
            pg_sys::ResourceOwnerDelete((*arg_p3).cast());
        } else {
            pg_sys::CurrentResourceOwner = (*arg_p2).cast();
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_area_unpin(arg_p0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe { pg_sys::dsa_unpin(arg_p0) });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_subtransaction(
    arg_p6: *mut c_void,
    arg_p7: *mut c_void,
    arg_b2: *mut bool,
    arg_p3: *mut c_void,
    arg_u641: u64,
    arg_p4: *mut c_void,
    arg_u642: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let func: Option<unsafe extern "C-unwind" fn(*mut c_void)> =
            if arg_p6.is_null() { None } else { Some(core::mem::transmute(arg_p6)) };
        let e = sift_run_in_subxact(func, arg_p7, ptr::null_mut(), ptr::null_mut(), 0);
        *arg_b2 = !e.is_null();
        if !e.is_null() {
            copy_cstr_trunc(arg_p3.cast(), arg_u641 as usize, (*e).message);
            copy_cstr_trunc(arg_p4.cast(), arg_u642 as usize, (*e).hint);
            pg_sys::FreeErrorData(e);
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_am_routine(
    strategies: c_int,
    support: c_int,
    multicol: bool,
) -> *mut pg_sys::IndexAmRoutine {
    // SAFETY: `palloc0` allocates zero-initialized `IndexAmRoutine` in `CurrentMemoryContext`.
    unsafe {
        let am = pg_sys::palloc0(size_of::<pg_sys::IndexAmRoutine>()).cast::<pg_sys::IndexAmRoutine>();
        (*am).type_ = pg_sys::NodeTag::T_IndexAmRoutine;
        (*am).amstrategies = strategies as u16;
        (*am).amsupport = support as u16;
        (*am).amcanmulticol = multicol;
        (*am).amoptionalkey = multicol;
        (*am).amcanbuildparallel = true;
        (*am).amusemaintenanceworkmem = true;
        (*am).amparallelvacuumoptions = VACUUM_OPTION_PARALLEL_BULKDEL;
        (*am).amkeytype = pg_sys::InvalidOid;
        am
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_result_desc(
    fcinfo: pg_sys::FunctionCallInfo,
    td: *mut pg_sys::TupleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        if pg_sys::get_call_result_type(fcinfo, ptr::null_mut(), td) != TYPEFUNC_COMPOSITE {
            pg_ereport(pg_sys::ERROR, ERRCODE_INTERNAL_ERROR, "return type must be a row type", None);
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_result_row(
    fcinfo: pg_sys::FunctionCallInfo,
    values: *mut pg_sys::Datum,
    nulls: *mut bool,
) -> pg_sys::Datum {
    // SAFETY: `fcinfo`, `values`, and `nulls` belong to the active PostgreSQL function call.
    unsafe {
        let mut td: pg_sys::TupleDesc = ptr::null_mut();
        if pg_sys::get_call_result_type(fcinfo, ptr::null_mut(), &raw mut td) != TYPEFUNC_COMPOSITE {
            pg_ereport(pg_sys::ERROR, ERRCODE_INTERNAL_ERROR, "return type must be a row type", None);
        }
        let ht = pg_sys::heap_form_tuple(pg_sys::BlessTupleDesc(td), values, nulls);
        pg_sys::HeapTupleHeaderGetDatum((*ht).t_data)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_in_vacuum() -> bool {
    // SAFETY: `MyProc` is live on a PostgreSQL backend thread.
    unsafe { !pg_sys::MyProc.is_null() && ((*pg_sys::MyProc).statusFlags & PROC_IN_VACUUM) != 0 }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_xid_unassignable() -> bool {
    pg_sys::IsInParallelMode() && pg_sys::GetTopFullTransactionIdIfAny().value == 0
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_catalog_write_ok() -> bool {
    !pg_sys::IsInParallelMode() && !sift_in_vacuum()
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_pin_heap() {
    #[cfg(target_env = "gnu")]
    {
        unsafe extern "C" {
            fn mallopt(param: c_int, value: c_int) -> c_int;
        }
        // SAFETY: `M_MMAP_THRESHOLD` (-3) is a standard glibc allocator knob.
        unsafe {
            let _ = mallopt(-3, 128 * 1024);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_codec_context() -> *mut HostMemCtx {
    static mut CX: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: backend-local single-threaded PostgreSQL process.
    unsafe {
        if CX.is_null() {
            CX = crate::crt::host::cache_prog::sift_cache_create_context(c"sift cache codec".as_ptr());
        }
        CX
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_f2store_cache_room(u_0: u64, b_0: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *b_0 = crate::crt::host::cache_prog::sift_cache_room(u_0 as usize);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_f2store_cache_register(
    p_0: *mut c_void,
    p_1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64> =
            if p_0.is_null() { None } else { Some(core::mem::transmute(p_0)) };
        let evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool> =
            if p_1.is_null() { None } else { Some(core::mem::transmute(p_1)) };
        LEAF_B_COLSTAT_CACHE = CCacheKind {
            name: c"part column totals".as_ptr(),
            oldest,
            evict_one,
            evict_all: None,
            counts: ptr::null_mut(),
            bytes: None,
            ctx: ptr::null_mut(),
        };
        crate::crt::cachebudget_evict::sift_cache_register(&raw const LEAF_B_COLSTAT_CACHE);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_f2store_cache_commit(b_0: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *b_0 = crate::crt::host::cache_prog::sift_cache_commit();
    });
    write_err_status(res, err)
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_test_wait(key: c_int) {
    if crate::crt::errctx_extlock::sift_extension_any_held() {
        pg_ereport(
            pg_sys::ERROR,
            ERRCODE_INTERNAL_ERROR,
            "sift: a test gate waits for a heavyweight lock under the relation extension lock",
            None,
        );
    }
    // SAFETY: acquires and releases a session-scoped advisory share lock in PostgreSQL.
    unsafe {
        let tag = pg_sys::LOCKTAG {
            locktag_field1: pg_sys::MyDatabaseId,
            locktag_field2: 0x51F7,
            locktag_field3: key as u32,
            locktag_field4: 2,
            locktag_type: pg_sys::LOCKTAG_ADVISORY as u8,
            locktag_lockmethodid: 1,
        };
        let _ = pg_sys::LockAcquire(&raw const tag, pg_sys::ShareLock, false, false);
        pg_sys::LockRelease(&raw const tag, pg_sys::ShareLock, false);
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_test_wait_inval(key: c_int) {
    // SAFETY: calls `sift_test_wait` then processes pending invalidations.
    unsafe {
        sift_test_wait(key);
        pg_sys::AcceptInvalidationMessages();
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_test_hold(key: i64) {
    if key > 0 {
        // SAFETY: acquires and immediately releases the int8 advisory lock for `key`.
        unsafe {
            pg_sys::DirectFunctionCall1Coll(Some(pg_sys::pg_advisory_lock_int8), pg_sys::InvalidOid, key as usize);
            pg_sys::DirectFunctionCall1Coll(Some(pg_sys::pg_advisory_unlock_int8), pg_sys::InvalidOid, key as usize);
        }
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_hold_try(key: i64, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe { sift_test_hold(key) });
    write_err_status(res, err)
}
