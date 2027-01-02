use super::super::host::{BridgeSearchInput, PositionArgs, TestMerge};
use super::*;

pub(crate) fn blob_arg(call_info: &HostCallInfo) -> Result<&[u8], SiftError> {
    c_try!(inner(ci: &HostCallInfo) -> (*const u8, usize) => {
        let f = ptr::from_ref(ci).cast::<pg::FunctionCallInfoBaseData>();
        let v = pg::pg_detoast_datum_packed(pg::DatumGetPointer(pg::PG_GETARG_DATUM(f.cast_mut(), 0)));
        (pg::VARDATA_ANY(v.cast()).cast(), pg::VARSIZE_ANY_EXHDR(v.cast()))
    });
    let (p, n) = inner(call_info)?;
    c_leaf!(slice(p: *const u8, n: usize, _ci: &HostCallInfo) -> &[u8] => sift_pg_base::guard::opt_slice(p, n));
    Ok(slice(p, n, call_info))
}

pub(crate) fn text_arg(call_info: &HostCallInfo) -> Result<&[u8], SiftError> {
    c_try!(inner(ci: &HostCallInfo) -> (*const u8, usize) => {
        let f = ptr::from_ref(ci).cast::<pg::FunctionCallInfoBaseData>();
        let v = pg::pg_detoast_datum_packed(pg::DatumGetPointer(pg::PG_GETARG_DATUM(f.cast_mut(), 1)));
        (pg::VARDATA_ANY(v.cast()).cast(), pg::VARSIZE_ANY_EXHDR(v.cast()))
    });
    let (p, n) = inner(call_info)?;
    c_leaf!(slice(p: *const u8, n: usize, _ci: &HostCallInfo) -> &[u8] => sift_pg_base::guard::opt_slice(p, n));
    Ok(slice(p, n, call_info))
}

c_leaf!(position_args(call_info: &HostCallInfo) -> PositionArgs => {
    let f = ptr::from_ref(call_info).cast::<pg::FunctionCallInfoBaseData>();
    PositionArgs { count: i64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 1) as i32), value: pg::PG_GETARG_DATUM(f.cast_mut(), 0) as u64 }
});

c_try!(raw_bytea(data: *const u8, len: u64) -> u64 => {
    pg::PointerGetDatum(bm25_make_bytea(data, len as usize)) as u64
});

pub(crate) fn walk_args(call_info: &HostCallInfo) -> Result<(&[u8], i64, i64, i64, i64), SiftError> {
    c_try!(inner(ci: &HostCallInfo) -> (*const u8, usize, i64, i64, i64, i64) => {
        let f = ptr::from_ref(ci).cast::<pg::FunctionCallInfoBaseData>();
        let b = pg::pg_detoast_datum_packed(pg::DatumGetPointer(pg::PG_GETARG_DATUM(f.cast_mut(), 0)));
        (
            pg::VARDATA_ANY(b.cast()).cast(),
            pg::VARSIZE_ANY_EXHDR(b.cast()),
            i64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 1) as i32),
            i64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 2) as i32),
            i64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 3) as i32),
            i64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 4) as i32),
        )
    });
    let (p, n, a, b, c, d) = inner(call_info)?;
    c_leaf!(slice(p: *const u8, n: usize, _ci: &HostCallInfo) -> &[u8] => sift_pg_base::guard::opt_slice(p, n));
    Ok((slice(p, n, call_info), a, b, c, d))
}

pub(crate) fn bridge_args(call_info: &HostCallInfo) -> Result<BridgeSearchInput<'_>, SiftError> {
    c_try!(inner(ci: &HostCallInfo) -> (*const u8, usize, *mut ArrayType, i64, u64, u64) => {
        let f = ptr::from_ref(ci).cast::<pg::FunctionCallInfoBaseData>();
        let q = pg::pg_detoast_datum_packed(pg::DatumGetPointer(pg::PG_GETARG_DATUM(f.cast_mut(), 1)));
        let arr = pg::pg_detoast_datum(pg::DatumGetPointer(pg::PG_GETARG_DATUM(f.cast_mut(), 2)));
        (
            pg::VARDATA_ANY(q.cast()).cast(),
            pg::VARSIZE_ANY_EXHDR(q.cast()),
            arr.cast(),
            pg::PG_GETARG_DATUM(f.cast_mut(), 3) as i64,
            u64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 0) as u32),
            u64::from(pg::PG_GETARG_DATUM(f.cast_mut(), 4) as u32),
        )
    });
    let (p, n, arr, limit, oid, flags) = inner(call_info)?;
    c_leaf!(build(p: *const u8, n: usize, arr: *mut ArrayType, limit: i64, oid: u64, flags: u64, _ci: &HostCallInfo) -> Result<BridgeSearchInput<'_>, SiftError> => {
        Ok(BridgeSearchInput {
            query: sift_pg_base::guard::opt_slice(p, n),
            array: sift_pg_base::pg::planner::live(arr)?,
            limit,
            oid,
            flags,
        })
    });
    build(p, n, arr, limit, oid, flags, call_info)
}

c_leaf!(read_stats(output: &mut [u64; super::super::hook_dispatch::READ_COUNTERS], reset: bool) => {
    let mid = [0, 0, sift_docdir_stats[0], sift_docdir_stats[1], sift_docdir_stats[2], sift_semi_cache_hits, 0, 0, sift_segcache_stats[0], sift_segcache_stats[1]];
    output[25..35].copy_from_slice(&mid);
    let preagg = (&raw const sift_preagg_read_stats).read();
    output[35..59].copy_from_slice(&preagg);
    if reset {
        sift_semi_cache_hits = 0;
        sift_docdir_stats = [0; 3];
        sift_segcache_stats = [0; 2];
        sift_preagg_read_stats = [0; 24];
    }
});

#[repr(C)]
struct ParPaceC {
    paced: bool,
    wal_only: bool,
    tier: c_int,
    delay: c_int,
    wal_rate: c_int,
    bucket_rel: Oid,
    queue_rel: Oid,
}
#[repr(C)]
struct ParCommonC {
    heaprelid: Oid,
    indexrelid: Oid,
    isconcurrent: bool,
    heaplock: c_int,
    indexlock: c_int,
    pace: ParPaceC,
}
#[repr(C)]
struct BuildSharedHead {
    common: ParCommonC,
    nparticipants: c_int,
    budget: usize,
    scan_budget: usize,
    spool_offset: usize,
    queue_offset: usize,
    resident_budget: usize,
    unique_offset: usize,
    part_live_offset: usize,
    parts_live: usize,
    unique_partitions: c_int,
    unique_sources: c_int,
    unique_next: c_int,
    unique_done: c_int,
    fileset: pg::SharedFileSet,
    mutex: pg::slock_t,
    reltuples: f64,
    indexed: f64,
    scan_cv: pg::ConditionVariable,
    nscanned: c_int,
    peak_kb: c_int,
}

c_leaf!(build_peak(shared: *mut c_void, bytes: u64, peak: u64, part: i64) => {
    if shared.is_null() {
        sift_test_build_peak = sift_test_build_peak.max(peak as c_int);
    } else {
        let sh = &mut *shared.cast::<BuildSharedHead>();
        let parts = shared.cast::<u8>().add(sh.part_live_offset).cast::<usize>();
        let local = bytes as usize;
        sift_pg_base::pg::externs::sift_shm_host_spin_lock(&raw mut sh.mutex);
        sh.parts_live = sh.parts_live - *parts.add(part as usize) + local;
        *parts.add(part as usize) = local;
        let arena = sift_build_spool_arena(shared);
        let used = sift_pg_core::sys::runtime::spool::sift_spool_arena_used(arena.as_ref());
        let total = sh.parts_live
            + used
            + sh.spool_offset
            + sift_pg_core::sys::runtime::spool::sift_spool_arena_size(0)
            + (sh.nparticipants - 1) as usize * (24 + 8 * 1024);
        let kb = ((total + 1023) / 1024).min(c_int::MAX as usize) as c_int;
        sh.peak_kb = sh.peak_kb.max(kb);
        sift_test_build_peak = sift_test_build_peak.max(sh.peak_kb);
        sift_pg_base::pg::externs::sift_shm_host_spin_unlock(&raw mut sh.mutex);
    }
});

c_leaf!(test_merge() -> TestMerge => {
    let who = if pg::ParallelWorkerNumber >= 0 { 2 } else { 1 };
    TestMerge { fail: i64::from(sift_test_fail_merge), participant: sift_test_fail_who == 0 || sift_test_fail_who == who }
});

unsafe extern "C-unwind" fn mem_watch_gone(arg: *mut c_void) {
    unsafe {
        if super::super::exports_plan::bm25_mem_watch_gone_cb(&*arg.cast()) {
            sift_test_merge_term = None;
        }
    }
}

c_leaf!(watch_merge(context: *mut c_void) => {
    sift_test_merge_term = Some(super::super::exports_plan::bm25_test_merge_term_cb);
    let cb = pg::MemoryContextAllocZero(context.cast(), size_of::<pg::MemoryContextCallback>()).cast::<pg::MemoryContextCallback>();
    (*cb).func = Some(mem_watch_gone);
    (*cb).arg = context;
    pg::MemoryContextRegisterResetCallback(context.cast(), cb);
});

pub(crate) fn cancel_merge() -> Result<(), SiftError> {
    Err(SiftError::new(sift_host::SiftErrorKind::Canceled))
}
