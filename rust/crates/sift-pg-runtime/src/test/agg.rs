//! Test-only PG leaf ops, SQL test entrypoints, and agg test GUCs ported from `postgres/test/agg.c`.

use crate::crt::test::{
    TestArgument, TestMaintenance, TestParallel, TestRelation, sift_rs_core_test_bool_cb, sift_rs_core_test_cb,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_MK_DERIVED_REFRESH;
use sift_maint::sched::request::CMaintClaim;
use sift_pg_agg_exec::par::group::{CSiftParGroupBatch, CSiftParGroupHooks};
use sift_pg_agg_exec::par::group_key::{CSiftParGroupRow, CSiftParGroupSpec};
use sift_pg_base::abi::consts::{ACCESS_EXCLUSIVE_LOCK, NO_LOCK, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK};
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::externs::{CacheInvalidateRelcache, construct_array, relation_close};
use sift_pg_base::pg::mcxt::PgMcxtGuard;
use sift_pg_base::pg::sql_call::Row;
use sift_pg_base::pg::{PgError, SqlCall, guard, pg_entry, pg_try_call};
use sift_pg_core::sys::runtime::par_run::{CParCfg, CParRange};
use sift_pg_core::sys::runtime::shm_par::{CShmArena, CShmErr};
use sift_pg_sys::pg as pg_sys;

const WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN: u32 = 0x0A00_0005;

static TEST_AGG_WAIT: AtomicBool = AtomicBool::new(false);
static TEST_ITEM_GATE: AtomicI32 = AtomicI32::new(0);

unsafe extern "C" {
    static mut sift_maint_wait_max_us: i64;
    static mut sift_dsm_test_build: [c_char; 16];
    static mut sift_dsm_deferred: [u8; 256];
    fn sift_test_hold(key: i64);
}

unsafe extern "C" fn ct_dsm_noop(_ptr: *mut c_void, _arg: *mut c_void) {}
unsafe extern "C" fn ct_dsm_layout(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: calls the Rust core test callback registered for DSM layout verification.
    unsafe { sift_rs_core_test_cb(0, ptr, ptr::null_mut(), 0, 0) };
}
unsafe extern "C" fn ct_exit_lease(code: c_int, arg: usize) {
    // SAFETY: calls the Rust core test callback registered for exit lease cleanup.
    unsafe { sift_rs_core_test_cb(3, ptr::null_mut(), ptr::null_mut(), i64::from(code), arg as u64) };
}
unsafe extern "C" fn ct_par_fill(
    arg: *mut c_void,
    worker: c_int,
    lo: u32,
    hi: u32,
    _scratch: *mut CShmArena,
    b: *mut CSiftParGroupBatch,
    _err: *mut CShmErr,
) -> bool {
    // SAFETY: calls the Rust core test bool callback for parallel group fill.
    unsafe { sift_rs_core_test_bool_cb(0, arg, b.cast(), (i64::from(lo) << 32) | i64::from(hi), worker as u64) }
}
unsafe extern "C" fn ct_par_emit(arg: *mut c_void, worker: c_int, row: *const CSiftParGroupRow) {
    // SAFETY: calls the Rust core test callback for parallel group emit.
    unsafe { sift_rs_core_test_cb(5, arg, row.cast_mut().cast(), i64::from(worker), 0) };
}
unsafe extern "C" fn ct_par_overflow(_arg: *mut c_void, _left: *const CParRange, _nleft: u32) {
    // SAFETY: reports overflow error to PostgreSQL.
    unsafe {
        if pg_sys::errstart(pg_sys::ERROR as c_int, ptr::null()) {
            pg_sys::errmsg_internal(c"sift._test_par_group: the arenas were made too small".as_ptr());
            pg_sys::errfinish(c"agg.rs".as_ptr(), line!() as c_int, c"ct_par_overflow".as_ptr());
        }
    }
}
unsafe extern "C-unwind" fn ct_build_cb(
    _index: pg_sys::Relation,
    _tid: pg_sys::ItemPointer,
    values: *mut pg_sys::Datum,
    isnull: *mut bool,
    _alive: bool,
    arg: *mut c_void,
) {
    // SAFETY: `values` and `isnull` have at least 1 column from the test table build scan.
    unsafe {
        if !*isnull {
            sift_rs_core_test_cb(6, arg, ptr::null_mut(), i64::from(*values as i32), 0);
        }
    }
}

#[inline]
const fn buffer_align(sz: usize) -> usize {
    (sz + 31) & !31
}

fn spool_roundtrip(total: u64) -> bool {
    use sift_pg_core::sys::runtime::spool::{
        sift_spool_begin, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind, sift_spool_write,
    };
    let sp = sift_spool_begin();
    let mut buf = [0u8; 777];
    let mut at = 0u64;
    // SAFETY: `sp` was opened by `sift_spool_begin` and `buf` is a live stack array.
    unsafe {
        while at < total {
            let n = (total - at).min(1 + (at % (buf.len() as u64))) as usize;
            for (i, slot) in buf[..n].iter_mut().enumerate() {
                *slot = ((at + i as u64).wrapping_mul(31).wrapping_add(7)) as u8;
            }
            sift_spool_write(sp.cast(), buf.as_ptr().cast(), n);
            at += n as u64;
        }
        let mut same = sift_spool_len(sp.cast()) == total;
        sift_spool_rewind(sp.cast());
        at = 0;
        while at < total {
            let n = (total - at).min(513) as usize;
            sift_spool_read(sp.cast(), buf.as_mut_ptr().cast(), n);
            for (i, &b) in buf[..n].iter().enumerate() {
                same &= b == ((at + i as u64).wrapping_mul(31).wrapping_add(7)) as u8;
            }
            at += n as u64;
        }
        sift_spool_close(sp.cast());
        same
    }
}

pub(crate) fn run_test_argument(a: &mut TestArgument) -> Result<(), SiftError> {
    // SAFETY: `a.p0` is the active `FunctionCallInfoBaseData` and caller selects a valid opcode `a.n0`.
    unsafe {
        pg_try_call(|| {
            let fc = a.p0.cast::<pg_sys::FunctionCallInfoBaseData>();
            let idx = a.n1 as c_int;
            match a.n0 {
                0 => {
                    let nargs = i32::from((*fc).nargs);
                    a.n2 = nargs as u32;
                    let arg = (idx >= 0 && idx < nargs)
                        .then(|| &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(idx as usize));
                    a.b0 = arg.is_none_or(|v| v.isnull);
                    a.u0 = if a.b0 { 0 } else { arg.map_or(0, |v| v.value as u64) };
                }
                1 => {
                    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(idx as usize);
                    let t = pg_sys::pg_detoast_datum_packed(arg.value as *mut pg_sys::varlena).cast();
                    a.p1 = pg_sys::text_to_cstring(t).cast();
                }
                2 => {
                    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(idx as usize);
                    let arr = pg_sys::pg_detoast_datum(arg.value as *mut pg_sys::varlena).cast::<pg_sys::ArrayType>();
                    let ndim = (*arr).ndim;
                    let dims = arr.add(1).cast::<c_int>();
                    let has_null = (*arr).dataoffset != 0;
                    let data_off = if has_null {
                        (*arr).dataoffset as usize
                    } else {
                        let base = core::mem::size_of::<pg_sys::ArrayType>() + 2 * (ndim.max(0) as usize) * 4;
                        (base + 7) & !7
                    };
                    a.p1 = arr.cast::<u8>().add(data_off).cast();
                    a.i0 = i64::from(pg_sys::ArrayGetNItems(ndim, dims));
                }
                3 => {
                    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(idx as usize);
                    let arr = pg_sys::pg_detoast_datum(arg.value as *mut pg_sys::varlena).cast::<pg_sys::ArrayType>();
                    let (mut d, mut n, mut cnt) = (ptr::null_mut(), ptr::null_mut(), 0i32);
                    pg_sys::deconstruct_array(arr, a.n2, a.i0 as c_int, true, a.i1 as c_char, &mut d, &mut n, &mut cnt);
                    a.p1 = d.cast();
                    a.p2 = n.cast();
                    a.i2 = i64::from(cnt);
                }
                4 => {
                    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(idx as usize);
                    a.p1 = pg_sys::pg_detoast_datum(arg.value as *mut pg_sys::varlena).cast();
                }
                5 => {
                    let arg = &*(&raw const (*fc).args).cast::<pg_sys::NullableDatum>().add(idx as usize);
                    a.u0 = arg.value as u64;
                }
                6 => {
                    let s = cstr_bytes(a.p1.cast::<c_char>());
                    a.u0 = sift_pg_base::pg::server::cstring_to_text_with_len(a.p1.cast::<c_char>(), s.len() as c_int)
                        .addr() as u64;
                }
                7 => {
                    a.u0 = sift_pg_base::pg::server::cstring_to_text_with_len(a.p1.cast::<c_char>(), a.u0 as c_int)
                        .addr() as u64;
                }
                8 => sift_pg_base::pg::server::InitMaterializedSRF(fc.cast(), 0),
                9 => {
                    let rsi = (*fc).resultinfo.cast::<pg_sys::ReturnSetInfo>();
                    pg_sys::tuplestore_putvalues((*rsi).setResult, (*rsi).setDesc, a.p1.cast(), a.p2.cast());
                }
                10 | 11 => {
                    a.u0 = sift_pg_base::pg::server::sift_result_row(fc.cast(), a.p1.cast(), a.p2.cast());
                }
                12 => {
                    a.u0 = construct_array(a.p1.cast(), a.i0 as c_int, a.n2, a.i1 as c_int, true, a.i2 as c_char).addr()
                        as u64;
                }
                13 => {
                    let rsi = (*fc).resultinfo.cast::<pg_sys::ReturnSetInfo>();
                    a.p1 = (*(*rsi).econtext).ecxt_per_query_memory.cast();
                }
                _ => {}
            }
        })
    }
}

pub(crate) fn run_test_relation(a: &mut TestRelation) -> Result<(), SiftError> {
    // SAFETY: test-only dispatcher; caller provides valid PG/sift pointers for the selected opcode `a.n0`.
    unsafe {
        pg_try_call(|| match a.n0 {
            0 => {
                let relid = crate::crt::host::pg::sift_crt_pg_must_exist(u64::from(a.n1))? as u32;
                if a.b0 {
                    crate::crt::host::sql_inspect::sift_inspect_expect(relid, a.p1.cast(), ptr::null());
                }
                let rel = pg_sys::relation_open(relid, a.i0 as c_int);
                a.p0 = rel.cast();
                a.n2 = (*(*rel).rd_rel).relkind as u8 as u32;
                Ok::<(), SiftError>(())
            }
            1 => {
                relation_close(a.p0.cast(), a.i0 as c_int);
                Ok(())
            }
            2 => {
                let rel = a.p0.cast::<pg_sys::RelationData>();
                let am = pg_sys::get_am_name((*(*rel).rd_rel).relam);
                let is_test = !am.is_null() && cstr_bytes(am) == b"sift_store_test";
                a.b0 = !is_test && crate::crt::host::io_meta::sift_meta_is_f2(rel.cast());
                Ok(())
            }
            3 => {
                let rel = a.p0.cast::<pg_sys::RelationData>();
                if (*rel).rd_smgr.is_null() {
                    (*rel).rd_smgr = pg_sys::smgropen((*rel).rd_locator, (*rel).rd_backend);
                    pg_sys::smgrpin((*rel).rd_smgr);
                }
                let smgr = (*rel).rd_smgr;
                a.i0 = if pg_sys::smgrexists(smgr, pg_sys::ForkNumber::INIT_FORKNUM) {
                    i64::from(pg_sys::smgrnblocks(smgr, pg_sys::ForkNumber::INIT_FORKNUM))
                } else {
                    -1
                };
                Ok(())
            }
            4 => {
                a.p1 = crate::crt::host::io_stream::sift_sw_begin(a.p0.cast(), a.u0).cast();
                Ok(())
            }
            5 => {
                a.u0 =
                    crate::crt::writer::sift_sw_tell(a.p0.cast::<sift_pg_base::abi::engine::CStreamWriter>().as_ref());
                Ok(())
            }
            6 => {
                crate::runtime::stream::sift_sw_align(
                    a.p0.cast::<sift_pg_base::abi::engine::CStreamWriter>().as_mut(),
                    a.n1 as usize,
                );
                Ok(())
            }
            7 => {
                crate::crt::host::io_stream::sift_sw_write(a.p0.cast(), a.p1.cast(), a.u0 as usize);
                Ok(())
            }
            8 => {
                let mut n = 0i32;
                a.p1 = crate::crt::host::io_stream::sift_sw_finish(a.p0.cast(), &mut n).cast();
                a.i0 = i64::from(n);
                Ok(())
            }
            9 => {
                a.n1 = crate::crt::host::io_stream::sift_wt_write_page(
                    a.p0.cast::<sift_abi::HostWriteTarget>().as_mut(),
                    a.p1.cast::<sift_page::PageBytes>().as_ref(),
                );
                Ok(())
            }
            10 => {
                a.n1 = crate::runtime::stream::sift_wt_write_seghdr(
                    a.p0.cast(),
                    a.p1.cast(),
                    a.p2.cast(),
                    a.n2,
                    a.p3.cast(),
                    a.n3,
                );
                Ok(())
            }
            11 => {
                let opts = crate::crt::catalog_callbacks::sift_index_options(a.p1.cast::<sift_abi::HostRel>().as_ref());
                crate::crt::host::io_stream::sift_store_init_meta(a.p0.cast(), opts.cast(), 0, c"".as_ptr());
                Ok(())
            }
            12 => {
                crate::crt::host::io_reader::sift_sr_init(a.p0.cast(), a.p1.cast(), a.p2.cast(), a.i0 as c_int, a.u0);
                Ok(())
            }
            13 => {
                crate::crt::host::io_reader::sift_sr_prefetch(
                    a.p0.cast::<sift_pg_base::abi::engine::CStreamReader>().as_mut(),
                    a.u0,
                    a.u1,
                );
                Ok(())
            }
            14 => {
                a.p2 = crate::crt::host::io_reader::sift_sr_get(a.p0.cast(), a.u0, a.u1 as usize, a.p1.cast())
                    .cast_mut()
                    .cast();
                Ok(())
            }
            16 => {
                crate::crt::reader::sift_sr_release(a.p0.cast());
                Ok(())
            }
            17 => {
                a.i0 = pg_sys::table_index_build_scan(
                    a.p0.cast(),
                    a.p1.cast(),
                    a.p2.cast(),
                    false,
                    Some(ct_build_cb),
                    a.p3,
                    ptr::null_mut(),
                ) as i64;
                Ok(())
            }
            18 => {
                crate::crt::host::memory_transactions::sift_check_relation(None, a.n1, false);
                Ok(())
            }
            19 => {
                crate::crt::host::io_meta::sift_store_verify(a.p0.cast());
                Ok(())
            }
            20 => {
                crate::maint::core_ops_req::sift_maint_schedule_f1_retry(a.p0.cast::<sift_abi::HostRel>().as_ref(), 0);
                Ok(())
            }
            21 => {
                crate::crt::meta_peek::sift_meta_memo_inval(a.p0.cast());
                CacheInvalidateRelcache(a.p0.cast());
                Ok(())
            }
            22 => {
                crate::maint::sift_cache_discard_all();
                Ok(())
            }
            23 => {
                a.b0 = spool_roundtrip(a.i0 as u64);
                Ok(())
            }
            24 => {
                a.p0 = sift_pg_core::sys::runtime::spool::sift_spool_begin();
                Ok(())
            }
            25 => {
                pg_sys::pg_usleep(a.i0);
                Ok(())
            }
            26 => {
                a.u0 = (pg_sys::pgBufferUsage.shared_blks_hit + pg_sys::pgBufferUsage.shared_blks_read) as u64;
                Ok(())
            }
            27 => {
                a.i0 = sift_maint_wait_max_us;
                sift_maint_wait_max_us = 0;
                Ok(())
            }
            28 => {
                (*a.p0.cast::<sift_pg_base::abi::engine::CStreamReader>()).cold = true;
                Ok(())
            }
            _ => Ok(()),
        })?
    }
}

pub(crate) fn run_test_maintenance(a: &mut TestMaintenance) -> Result<(), SiftError> {
    // SAFETY: test-only maintenance dispatcher; caller supplies valid pointers/arguments for opcode `a.n0`.
    unsafe {
        pg_try_call(|| match a.n0 {
            0 => crate::maint::pacer::sift_pacer_note_starved(a.i0 as u32, pg_sys::MyDatabaseId, a.i1),
            1 => a.b0 = crate::maint::pacer::sift_pacer_should_yield(a.i0 as u32, 0, a.i1),
            2 => crate::maint::pacer::sift_pacer_test_note_foreground(a.i0),
            3 => crate::maint::pacer::sift_pacer_test_state(Some(&mut a.u0), Some(&mut a.u1)),
            4 => crate::maint::pacer::sift_pacer_snapshot(a.p0.cast::<crate::maint::pacer::CPacerSnapshot>().as_mut()),
            5 => crate::maint::pacer::sift_pacer_test_reset(),
            6 => {
                a.i0 = i64::from(crate::maint::pacer::sift_pacer_wal_rate_kbps());
                a.i1 = crate::maint::pace_crash::sift_f2_step_budget() as i64;
                a.n1 = pg_sys::MyDatabaseId;
                a.n2 = pg_sys::MyProcPid as u32;
                a.n3 = pg_sys::MyProcNumber as u32;
            }
            7 => match a.n1 {
                0 => pg_sys::InvalidateCatalogSnapshot(),
                1 => sift_pg_base::pg::externs::sift_test_phase_wait_id(a.i0 as c_int),
                2 => a.b0 = pg_sys::ActiveSnapshotSet(),
                _ => {}
            },
            9 => match a.n1 {
                0 => {
                    let src = cstr_bytes(a.p0.cast::<c_char>());
                    let dst = &mut *(&raw mut sift_dsm_test_build);
                    a.b0 = src.len() < dst.len();
                    let n = src.len().min(dst.len() - 1);
                    for (d, &b) in dst[..n].iter_mut().zip(&src[..n]) {
                        *d = b as c_char;
                    }
                    dst[n] = 0;
                }
                1 => a.p0 = pg_sys::ShmemAllocNoError(a.u0 as usize),
                2 => {
                    let mut bw = core::mem::MaybeUninit::<pg_sys::BackgroundWorker>::zeroed();
                    let b = &mut *bw.as_mut_ptr();
                    b.bgw_flags = (pg_sys::BGWORKER_SHMEM_ACCESS as c_int)
                        | if a.b0 { pg_sys::BGWORKER_BACKEND_DATABASE_CONNECTION as c_int } else { 0 };
                    b.bgw_start_time = pg_sys::BgWorkerStartTime::BgWorkerStart_RecoveryFinished;
                    b.bgw_restart_time = pg_sys::BGW_NEVER_RESTART;
                    b.bgw_main_arg = pg_sys::MyDatabaseId as usize;
                    b.bgw_notify_pid = pg_sys::MyProcPid;
                    let copy_cstr = |dst: &mut [c_char], src: &[u8]| {
                        let n = src.len().min(dst.len() - 1);
                        for (d, &byte) in dst[..n].iter_mut().zip(&src[..n]) {
                            *d = byte as c_char;
                        }
                        dst[n] = 0;
                    };
                    copy_cstr(&mut b.bgw_library_name, b"pg_sift");
                    copy_cstr(&mut b.bgw_function_name, b"sift_test_maint_pg_worker_main");
                    copy_cstr(&mut b.bgw_name, b"sift test slot holder");
                    copy_cstr(&mut b.bgw_type, b"sift test slot holder");
                    let mut handle: *mut pg_sys::BackgroundWorkerHandle = ptr::null_mut();
                    let mut pid: pg_sys::pid_t = 0;
                    a.b1 = pg_sys::RegisterDynamicBackgroundWorker(b, &mut handle)
                        && pg_sys::WaitForBackgroundWorkerStartup(handle, &mut pid)
                            == pg_sys::BgwHandleStatus::BGWH_STARTED;
                    a.i0 = i64::from(pid);
                }
                3 => {
                    crate::maint::pqsignal_die();
                    pg_sys::BackgroundWorkerUnblockSignals();
                    if ((*pg_sys::MyBgworkerEntry).bgw_flags & (pg_sys::BGWORKER_BACKEND_DATABASE_CONNECTION as c_int))
                        != 0
                    {
                        pg_sys::BackgroundWorkerInitializeConnectionByOid(a.u0 as u32, 0, 0);
                    }
                    loop {
                        pg_sys::ResetLatch(pg_sys::MyLatch);
                        if pg_sys::InterruptPending != 0 {
                            pg_sys::ProcessInterrupts();
                        }
                        let _ = pg_sys::WaitLatch(
                            pg_sys::MyLatch,
                            (pg_sys::WL_LATCH_SET | pg_sys::WL_EXIT_ON_PM_DEATH) as c_int,
                            -1,
                            pg_sys::PG_WAIT_EXTENSION,
                        );
                    }
                }
                4 => {
                    let _ = crate::maint::runtime_loops::sift_maint_step_begin();
                    a.u0 = pg_sys::pgWalUsage.wal_bytes;
                }
                5 => {
                    if a.b0 {
                        pg_sys::pgWalUsage.wal_bytes = a.u0;
                    } else {
                        pg_sys::pgWalUsage.wal_bytes = pg_sys::pgWalUsage.wal_bytes.wrapping_add(a.u0);
                    }
                    a.u1 = pg_sys::pgWalUsage.wal_bytes;
                }
                6 => crate::maint::runtime_loops::sift_maint_written(a.u0),
                7 => a.b0 = crate::maint::runtime_loops::sift_maint_step_can_write_est(a.u0, a.u1, a.b1),
                8 => crate::maint::runtime_loops::sift_maint_step_end(),
                9 => {
                    pg_sys::LockRelationOid(a.n2, ACCESS_EXCLUSIVE_LOCK);
                    a.u0 = pg_sys::pgWalUsage.wal_bytes;
                }
                10 => {
                    crate::crt::worker::sift_worker_queue_tier(a.i0 as c_int);
                    a.b0 = crate::maint::runtime_loops::sift_maint_step_spent(a.i1 as u64);
                    crate::crt::worker::sift_worker_queue_leave();
                }
                11 => {
                    let cl = &*a.p0.cast::<CMaintClaim>();
                    if cl.kind == SIFT_MK_DERIVED_REFRESH {
                        a.i0 = i64::from(sift_pg_f2_scope::preagg::derived_maint_api::maint_step::sift_derived_step(
                            cl.rel,
                        ));
                    } else {
                        let r = crate::crt::host::sql_inspect::sift_open_target(
                            cl.rel,
                            SHARE_UPDATE_EXCLUSIVE_LOCK,
                            pg_sys::ACL_MAINTAIN as u32,
                        );
                        a.i0 = i64::from(crate::maint::step_drain::sift_maint_relation_step(
                            r.cast::<sift_abi::HostRel>().as_ref(),
                            Some(cl),
                        ));
                        relation_close(r.cast(), NO_LOCK);
                    }
                    a.u0 = crate::maint::runtime_loops::sift_maint_step_bytes();
                    a.u1 = pg_sys::pgWalUsage.wal_bytes;
                }
                12 => {
                    a.i0 = i64::from(crate::crt::worker::sift_worker_test_hold(a.i0 as c_int));
                    a.i1 = i64::from(crate::crt::worker::sift_worker_legacy_active());
                    a.i2 = i64::from(crate::maint::runtime::sift_maint_active_workers());
                }
                _ => {}
            },
            _ => {}
        })
    }
}

pub(crate) fn run_test_parallel(a: &mut TestParallel) -> Result<(), SiftError> {
    // SAFETY: test-only parallel/DSM dispatcher; caller provides valid PG/sift pointers for opcode `a.n0`.
    unsafe {
        pg_try_call(|| match a.n0 {
            0 => {
                pg_sys::EnterParallelMode();
                let pcxt = pg_sys::CreateParallelContext(c"pg_sift".as_ptr(), a.p0.cast(), a.i0 as c_int);
                (*pcxt).estimator.number_of_keys += 1;
                (*pcxt).estimator.space_for_chunks += buffer_align(a.u0 as usize);
                pg_sys::InitializeParallelDSM(pcxt);
                if (*pcxt).seg.is_null() {
                    return Err(SiftError::oom("no shared memory for the parallel test", ""));
                }
                a.p1 = pcxt.cast();
                a.p2 = pg_sys::shm_toc_allocate((*pcxt).toc, a.u0 as usize);
                Ok::<(), SiftError>(())
            }
            1 => {
                pg_sys::shm_toc_insert((*a.p0.cast::<pg_sys::ParallelContext>()).toc, a.u0, a.p1);
                Ok(())
            }
            2 => {
                a.p1 = pg_sys::shm_toc_lookup(a.p0.cast(), a.u0, false);
                Ok(())
            }
            3 => {
                let pcxt = a.p0.cast::<pg_sys::ParallelContext>();
                pg_sys::LaunchParallelWorkers(pcxt);
                if a.b0 {
                    pg_sys::WaitForParallelWorkersToAttach(pcxt);
                }
                a.i0 = i64::from((*pcxt).nworkers_launched);
                Ok(())
            }
            4 => {
                pg_sys::WaitForParallelWorkersToFinish(a.p0.cast());
                Ok(())
            }
            5 => {
                pg_sys::DestroyParallelContext(a.p0.cast());
                pg_sys::ExitParallelMode();
                Ok(())
            }
            6 => {
                match a.n1 {
                    0 => a.u0 = crate::csys::par_morsel::sift_morsel_size(a.n2) as u64,
                    1 => crate::crt::host::par::sift_morsel_init(a.p0.cast(), a.n2, a.p1.cast(), a.n3),
                    2 => crate::crt::host::par::sift_morsel_init_weighted(
                        a.p0.cast(),
                        a.n2,
                        a.p1.cast(),
                        a.p2.cast(),
                        a.n3,
                    ),
                    3 => {
                        a.b0 = sift_pg_core::sys::runtime::shm_morsel::sift_morsel_claim(
                            a.p0.cast::<sift_shm::morsel::MorselHead>().as_ref(),
                            (pg_sys::ParallelWorkerNumber + 1) as u32,
                            a.p1.cast::<core::mem::MaybeUninit<sift_shm::morsel::Morsel>>().as_mut(),
                        );
                    }
                    4 => a.i0 = i64::from(pg_sys::ParallelWorkerNumber),
                    _ => {}
                }
                Ok(())
            }
            7 => {
                match a.n1 {
                    0 => pg_sys::ConditionVariableInit(a.p0.cast()),
                    1 => pg_sys::ConditionVariableBroadcast(a.p0.cast()),
                    2 => {
                        pg_sys::ConditionVariablePrepareToSleep(a.p0.cast());
                        let flag = &*a.p1.cast::<AtomicU32>();
                        while flag.load(Ordering::Acquire) == 0 {
                            pg_sys::ConditionVariableSleep(a.p0.cast(), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
                        }
                        pg_sys::ConditionVariableCancelSleep();
                    }
                    3 => {
                        pg_sys::QueryCancelPending = 1;
                        pg_sys::InterruptPending = 1;
                        pg_sys::SetLatch(pg_sys::MyLatch);
                    }
                    4 => crate::crt::host::worker_par::sift_par_barrier_init(a.p0.cast()),
                    5 => crate::crt::parbuild::sift_par_barrier_join(a.p0.cast(), a.p1.cast(), a.p2.cast()),
                    6 => {
                        a.b0 = crate::crt::host::worker_par::sift_par_barrier_arrive(
                            a.p0.cast(),
                            WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN,
                        )
                    }
                    7 => crate::crt::host::worker_par::sift_par_barrier_await(
                        a.p0.cast(),
                        a.n2 as c_int,
                        WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN,
                    ),
                    8 => crate::crt::host::worker_par::sift_par_barrier_lead(
                        a.p0.cast(),
                        WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN,
                    ),
                    9 => crate::crt::parbuild::sift_par_barrier_finish(a.p0.cast()),
                    10 => crate::crt::parbuild::sift_par_barrier_leave(a.p0.cast()),
                    _ => {}
                }
                Ok(())
            }
            8 => {
                if a.n1 == 0 {
                    a.i0 = i64::from(crate::csys::par_pool::sift_par_pool_threads());
                } else if a.n1 == 1 {
                    let sp = CSiftParGroupSpec {
                        nk: 1,
                        strs: 0,
                        nsum: 1,
                        float_sums: 0,
                        avg_sums: 0,
                        wide_sums: 0,
                        min_i64: 0,
                        max_i64: 0,
                        min_f64: 0,
                        max_f64: 0,
                        key1_u32: false,
                        str_nulls_last: false,
                        has_knulls: false,
                        topk: 0,
                        order: 0,
                        desc: false,
                    };
                    let hooks = CSiftParGroupHooks {
                        fill: Some(ct_par_fill),
                        emit: Some(ct_par_emit),
                        overflow: Some(ct_par_overflow),
                        arg: a.p0,
                    };
                    let cx = sift_pg_base::pg::mcxt::mcxt_create_small_here(c"par test run")?;
                    let run_res = {
                        let _mcxt = PgMcxtGuard::switch(cx);
                        let w = a.i0 as u32;
                        let rows = a.n2;
                        let ar = crate::crt::host::par::sift_par_arenas_create(
                            cx,
                            w,
                            1 << 20,
                            (rows as usize) * 64 / (w as usize) + (32 << 20),
                            64 << 20,
                        );
                        let mut se = [0u8; 256];
                        let g = sift_pg_agg_exec::par::group_p2::sift_par_group_create(
                            ar.cast(),
                            &sp,
                            a.b0,
                            u64::from(rows),
                            &hooks,
                            se.as_mut_ptr().cast(),
                        );
                        if g.is_null() {
                            sift_pg_core::sys::runtime::arena::sift_err_rethrow(ptr::null_mut(), se.as_ptr().cast());
                        }
                        let cfg = CParCfg { mode: 0, nthreads: w, items: rows, ring_slots: 0 };
                        guard(|| {
                            crate::crt::host::par::sift_par_run(
                                &cfg,
                                (&raw const sift_pg_agg_exec::par::group_p2::sift_par_group_ops).cast(),
                                g.cast(),
                                ar,
                                ptr::null_mut(),
                            )
                        })
                    };
                    sift_pg_base::pg::mcxt::host_mcxt_delete(cx)?;
                    if !run_res? {
                        return Err(SiftError::invariant("sift._test_par_group: the run overflowed"));
                    }
                }
                Ok(())
            }
            9 => {
                match a.n1 {
                    0 => a.p0 = (&raw mut sift_dsm_deferred).cast(),
                    1 => crate::csys::dsmreg_entry::sift_dsm_test_register(a.p0.cast(), a.i0 as usize, ct_dsm_noop),
                    2 => {
                        a.p1 = crate::csys::dsmreg_entry::sift_dsm_join(
                            a.p0.cast(),
                            a.i0 as usize,
                            if a.b0 { ct_dsm_layout } else { ct_dsm_noop },
                        );
                    }
                    3 => {
                        let mut failed = false;
                        a.b0 = !crate::csys::dsmreg_entry::sift_dsm_attach(
                            a.p0.cast(),
                            a.i0 as usize,
                            ct_dsm_noop,
                            &mut failed,
                            c"the test tables".as_ptr(),
                            ptr::null(),
                            false,
                        )
                        .is_null();
                    }
                    4 => a.i0 = i64::from(crate::csys::dsmreg_entry::sift_dsm_test_magic(a.n2)),
                    5 => {
                        let (mut nm, mut bd) = (ptr::null(), ptr::null());
                        let (mut sz, mut h, mut us) = (0u64, 0u32, 0u32);
                        a.b1 = crate::csys::dsmreg_entry::sift_dsm_entry(
                            a.i0 as c_int,
                            a.b0,
                            &mut nm,
                            &mut bd,
                            &mut sz,
                            &mut h,
                            &mut us,
                        );
                        a.p0 = nm.cast_mut().cast();
                        a.p1 = bd.cast_mut().cast();
                        a.u0 = sz;
                        a.n2 = h;
                        a.n3 = us;
                    }
                    6 => {
                        let seg = pg_sys::dsm_attach(a.u0 as u32);
                        if !seg.is_null() {
                            pg_sys::dsm_detach(seg);
                        }
                        a.b0 = !seg.is_null();
                    }
                    8 => {
                        crate::crt::host::shm_budget::sift_shm_register_before_exit(ct_exit_lease, a.i0 as i32 as usize)
                    }
                    _ => {}
                }
                Ok(())
            }
            _ => Ok(()),
        })?
    }
}

#[pg_entry(export, abi = "C", entry = sift_agg_test_wait)]
pub fn agg_test_wait() -> Result<(), PgError> {
    if !TEST_AGG_WAIT.load(Ordering::Relaxed) {
        return Ok(());
    }
    // SAFETY: acquires and immediately releases the test advisory lock `(0x51F7, 1)`.
    guard(|| unsafe {
        let mut tag = pg_sys::LOCKTAG {
            locktag_field1: pg_sys::MyDatabaseId,
            locktag_field2: 0x51F7,
            locktag_field3: 1,
            locktag_field4: 2,
            locktag_type: pg_sys::LOCKTAG_ADVISORY as u8,
            locktag_lockmethodid: 1,
        };
        let _ = pg_sys::LockAcquire(&mut tag, SHARE_LOCK, false, false);
        pg_sys::LockRelease(&tag, SHARE_LOCK, false);
    })?;
    Ok(())
}

#[pg_entry(export, abi = "C", entry = sift_agg_test_item_gate)]
pub fn agg_test_item_gate() -> Result<(), PgError> {
    // SAFETY: waits on the test item gate advisory lock when non-zero.
    guard(|| unsafe { sift_test_hold(i64::from(TEST_ITEM_GATE.load(Ordering::Relaxed))) })?;
    Ok(())
}

#[pg_entry(export, abi = "C", entry = sift_agg_define_test_gucs)]
pub fn agg_define_test_gucs() -> Result<(), PgError> {
    // SAFETY: registers testing-only PostgreSQL custom GUCs backed by static storage.
    guard(|| unsafe {
        pg_sys::DefineCustomBoolVariable(
            c"sift.test_agg_wait".as_ptr(),
            c"Testing: a top-N scan waits, once its source is open and before it reads a unit, and an aggregate scan before it offers a part, for the advisory lock (20983, 1) to be free.".as_ptr(),
            ptr::null(),
            TEST_AGG_WAIT.as_ptr(),
            false,
            pg_sys::GucContext::PGC_USERSET,
            0,
            None,
            None,
            None,
        );
        pg_sys::DefineCustomIntVariable(
            c"sift.test_fail_on_reset".as_ptr(),
            c"Testing: the registration of a reset callback that runs out of memory, counted from the next one (0 = none).".as_ptr(),
            ptr::null(),
            sift_pg_base::pg::owned::sift_test_fail_on_reset.as_ptr(),
            0,
            0,
            i32::MAX,
            pg_sys::GucContext::PGC_USERSET,
            0,
            None,
            None,
            None,
        );
        pg_sys::DefineCustomIntVariable(
            c"sift.test_item_gate".as_ptr(),
            c"Testing: the participants of a parallel aggregate wait for the advisory lock of this number before each item (0 = none).".as_ptr(),
            ptr::null(),
            TEST_ITEM_GATE.as_ptr(),
            0,
            0,
            i32::MAX,
            pg_sys::GucContext::PGC_USERSET,
            0,
            None,
            None,
            None,
        );
        pg_sys::DefineCustomIntVariable(
            c"sift.test_agg_par_min_rows".as_ptr(),
            c"Testing: rows below which an aggregate scan takes no workers (0 = the workers the settings allow, whatever they save).".as_ptr(),
            ptr::null(),
            crate::sift_agg_par_min_rows.as_ptr(),
            80000,
            0,
            i32::MAX,
            pg_sys::GucContext::PGC_USERSET,
            0,
            None,
            None,
            None,
        );
    })?;
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_test_card_est(call: SqlCall<'_>) -> Result<Row, PgError> {
    use sift_pg_agg_plan_cold::plan::cost::card_test::{SiftRsCardTestOut, sift_rs_test_card_est};
    let pred = call.text(5)?.unwrap_or_default();
    let pred_c = std::ffi::CString::new(pred).map_err(|_| SiftError::invariant("NUL in predicate"))?;
    let granule_rows = call.value::<i32>(6);
    let granules_per_part = call.value::<i32>(7);
    let sample_want = call.value::<i32>(8);
    // SAFETY: arguments 0..3 are `int8[]`, 3..5 are `bool[]`, 5 is `text`, 6..9 are `int4`.
    let est = unsafe {
        let unpack_i64 = |idx: usize, expected: Option<usize>| -> Result<(Vec<i64>, Vec<bool>), PgError> {
            let datum = call.value::<i64>(idx) as usize;
            let (mut d, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            guard(|| {
                let arr = pg_sys::pg_detoast_datum(datum as *mut pg_sys::varlena).cast::<pg_sys::ArrayType>();
                pg_sys::deconstruct_array(arr, pg_sys::INT8OID, 8, true, b'd' as c_char, &mut d, &mut nl, &mut n);
            })?;
            let nu = n.max(0) as usize;
            if let Some(exp) = expected
                && nu != exp
            {
                return Err(SiftError::invalid("the column arrays differ in length").into());
            }
            let ds = sift_pg_base::guard::opt_slice(d.cast_const(), nu);
            let ns = sift_pg_base::guard::opt_slice(nl.cast_const(), nu);
            let vals = ds.iter().zip(ns).map(|(&dv, &is_n)| if is_n { 0 } else { dv as i64 }).collect();
            Ok((vals, ns.to_vec()))
        };
        let unpack_bool = |idx: usize| -> Result<(Vec<bool>, Vec<bool>), PgError> {
            let datum = call.value::<i64>(idx) as usize;
            let (mut d, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            guard(|| {
                let arr = pg_sys::pg_detoast_datum(datum as *mut pg_sys::varlena).cast::<pg_sys::ArrayType>();
                pg_sys::deconstruct_array(arr, pg_sys::BOOLOID, 1, true, b'c' as c_char, &mut d, &mut nl, &mut n);
            })?;
            let nu = n.max(0) as usize;
            let ds = sift_pg_base::guard::opt_slice(d.cast_const(), nu);
            let ns = sift_pg_base::guard::opt_slice(nl.cast_const(), nu);
            let vals = ds.iter().zip(ns).map(|(&dv, &is_n)| !is_n && dv != 0).collect();
            Ok((vals, ns.to_vec()))
        };
        let (c0, n0) = unpack_i64(0, None)?;
        let n = c0.len();
        let (c1, n1) = unpack_i64(1, Some(n))?;
        let (c2, n2) = unpack_i64(2, Some(n))?;
        let (_, dn) = unpack_bool(3)?;
        let (present, _) = unpack_bool(4)?;
        let mut out = SiftRsCardTestOut {
            est_rows: 0.0,
            selectivity: 0.0,
            g_eff: 0.0,
            g_total: 0.0,
            confidence: 0.0,
            exact_zero: false,
            used_scope_l2: false,
            ndv_c1: 0.0,
        };
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_test_card_est(
            n as u32,
            c0.as_ptr(),
            n0.as_ptr(),
            c1.as_ptr(),
            n1.as_ptr(),
            c2.as_ptr(),
            n2.as_ptr(),
            dn.as_ptr(),
            present.as_ptr(),
            pred_c.as_ptr(),
            granule_rows,
            granules_per_part,
            sample_want,
            &mut out,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(st, &eb)?;
        out
    };
    let vals = [
        est.est_rows.to_bits(),
        est.selectivity.to_bits(),
        est.g_eff.to_bits(),
        est.g_total.to_bits(),
        est.confidence.to_bits(),
        u64::from(est.exact_zero),
        u64::from(est.used_scope_l2),
        est.ndv_c1.to_bits(),
    ];
    // SAFETY: SQL function returns an 8-column composite row.
    Ok(call.row(vals, [false; 8])?)
}
