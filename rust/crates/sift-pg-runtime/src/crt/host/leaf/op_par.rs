use crate::crt::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::crt::host::CastPtrExt;
use crate::crt::host::cb_sql::{
    PREV_GUARD_START, PREV_OA_HOOK, cache_assign_cb, cache_reclaim_cb, cache_xact_cb, entry_finish,
    entry_start, forget_del_files, forget_sub_files, guard_exec_start, index_retire_begin,
    index_retire_xact, object_access, per_node, per_plan, subxact_entry, xact_entry,
};
use crate::crt::host::leaf::op_par;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, CParCommonHead, CSiftParLeader, CSiftParWorker,
    DefineCustomIntVariable, DefineCustomStringVariable, ExecutorFinish_hook, ExecutorRun_hook,
    ExecutorStart_hook, GUC_DISALLOW_IN_AUTO_FILE, GUC_DISALLOW_IN_FILE, GUC_NO_RESET,
    GUC_NO_RESET_ALL, GUC_NO_SHOW_ALL, GUC_NOT_IN_SAMPLE, GUC_UNIT_KB, GUC_UNIT_MS,
    IsTransactionState, MAX_KILOBYTES, PGC_S_OVERRIDE, PGC_SIGHUP, PGC_SUSET, ROW_EXCLUSIVE_LOCK,
    RegisterSubXactCallback, RegisterXactCallback, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
    SIFT_MAINT_MAX_WORKERS, SetConfigOption, create_upper_paths_hook, object_access_hook,
    planner_hook, set_join_pathlist_hook, set_rel_pathlist_hook, sift_backend_cache_kb,
    sift_col_track_init, sift_library_build, sift_log_min_duration, sift_maint_assign_max_workers,
    sift_maint_aux_workers, sift_max_maint_workers_val, sift_max_server_memory_usage,
    sift_r3_before_hooks, sift_r3_pg_explain_init, sift_r3_pg_rel_info_hook_sync,
    sift_r3_session_build_val, sift_r3_sift_hooks, sift_shared_cache_kb, table_close,
};
#[cfg(feature = "testing")]
use crate::crt::host::pg_syms::{ProcessUtility_hook, on_proc_exit};
use crate::crt::progress;
use crate::crt::progress_ops;
use crate::f1::ks::rel::sift_keystore_init;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostParallelLeader, SiftErrBuf, SiftStatus};
const SIFT_PAR_KEY_SHARED: u64 = 1;
const SIFT_PAR_KEY_PARTS: u64 = 2;
const SIFT_PAR_KEY_SNAPSHOT: u64 = 3;
const SIFT_PAR_KEY_WALUSAGE: u64 = 4;
const SIFT_PAR_KEY_BUFFERUSAGE: u64 = 5;
const SIFT_PAR_KEY_PROGRESS: u64 = 6;
#[repr(C)]
struct CR3ParLeader {
    pub_ldr: CSiftParLeader,
    pushed_active: bool,
}
unsafe extern "C" fn plain_rel_inval(_arg: usize, _cacheid: i32, _hashvalue: u32) {
    crate::crt::dispatch::sift_dispatch_invalidate();
}
pub(crate) struct WrkRegBgwArgs<'a0, 'a1> {
    pub(crate) a_p0: *mut u8,
    pub(crate) a_p1: *mut u8,
    pub(crate) a_u0: u64,
    pub(crate) a_u1: u64,
    pub(crate) a_i0: i64,
    pub(crate) a_i1: i64,
    pub(crate) out_ret: &'a0 mut u64,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn wrk_reg_bgw(
    WrkRegBgwArgs {
        a_p0,
        a_p1,
        a_u0,
        a_u1,
        a_i0,
        a_i1,
        out_ret,
        err,
    }: WrkRegBgwArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        #[repr(C)]
        struct CExtra {
            db: u32,
            kind: c_int,
            slot: c_int,
            claim: u64,
        }
        let ex = CExtra {
            db: crate::crt::host::pg_syms::MyDatabaseId,
            kind: a_i0 as c_int,
            slot: a_i1 as c_int,
            claim: a_u1,
        };
        let mut wa_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_register_worker(
            a_p0.cast(),
            a_p1.cast(),
            (&raw const ex).cast_mut().cast(),
            a_u0,
            mem::size_of::<CExtra>() as u64,
            &mut wa_ret,
            err
        ));
        *out_ret = wa_ret;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn wrk_subject_db(out_ret: &mut u64, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let db =
            crate::crt::host::pg_syms::get_database_name(crate::crt::host::pg_syms::MyDatabaseId);
        if db.is_null() {
            let mut pa_ret: u64 = 0;
            let pa_p0: *mut u8 = c"db".as_ptr().cast_mut().cast();
            st_try!(pg::sift_crt_pg_strdup(pa_p0.cast(), &mut pa_ret, err));
            *out_ret = pa_ret;
        } else {
            *out_ret = (db.cast::<c_void>()) as usize as u64;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_enter(a_u0: u64, out_ret: &mut u64, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let concurrent = a_u0 != 0;
        let mut pa_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_alloc_zero(
            ptr::null_mut(),
            mem::size_of::<CR3ParLeader>() as u64,
            &mut pa_ret,
            err
        ));
        let rl = &mut *pa_ret.cast_ptr::<CR3ParLeader>();
        let mut sa_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_push_snapshot(&mut sa_ret, err));
        rl.pushed_active = sa_ret != 0;
        let mut sn_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_worker_snapshot(
            u64::from(concurrent),
            &mut sn_ret,
            err
        ));
        rl.pub_ldr.snapshot = sn_ret as usize as *mut sift_abi::HostSnap;
        st_try!(pg::sift_crt_pg_enter_parallel(&mut 0, err));
        *out_ret = ((&raw mut rl.pub_ldr).cast::<c_void>()) as usize as u64;
        SiftStatus::Ok
    }
}
pub(crate) struct ParSetupArgs<'a0> {
    pub(crate) a_p0: *mut HostParallelLeader,
    pub(crate) a_p1: *mut u8,
    pub(crate) a_p2: *mut u8,
    pub(crate) a_u0: u64,
    pub(crate) a_u1: u64,
    pub(crate) a_i0: i64,
    pub(crate) out_ret: &'a0 mut u64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn par_setup(
    ParSetupArgs {
        a_p0,
        a_p1,
        a_p2,
        a_u0,
        a_u1,
        a_i0,
        out_ret,
        err,
    }: ParSetupArgs<'_>,
) -> SiftStatus {
    unsafe {
        let ldr = &mut *a_p0.cast::<CSiftParLeader>();
        let worker = a_p1;
        let snapshot = a_p2;
        let shared_sz = a_u0 as usize;
        let parts_sz = a_u1 as usize;
        let nworkers = a_i0 as c_int;
        let mut ca_u0: u64 = 0;
        let mut ca_u1: u64 = 0;
        let mut ca_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_parallel_create(
            worker.cast(),
            i64::from(nworkers),
            &mut ca_u0,
            &mut ca_u1,
            &mut ca_ret,
            err
        ));
        ldr.pcxt = (ca_ret as usize as *mut u8).cast();
        let wal_bytes = ca_u0 as usize;
        let buffer_bytes = ca_u1 as usize;
        let mut snap_sz = 0usize;
        if !snapshot.is_null() {
            let mut es_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_snapshot_space(
                snapshot.cast(),
                &mut es_ret,
                err
            ));
            snap_sz = es_ret as usize;
        }
        let prog = progress_ops::sift_progress_plan(nworkers);
        let mut szs = [0usize; 6];
        let mut nchunks = 0usize;
        let mut nkeys = 0u64;
        if prog.slot >= 0 {
            szs[nchunks] = mem::size_of::<progress::CProgressHandle>();
            nchunks += 1;
            nkeys += 1;
        }
        szs[nchunks] = shared_sz;
        nchunks += 1;
        nkeys += 1;
        szs[nchunks] = parts_sz;
        nchunks += 1;
        nkeys += 1;
        if snap_sz > 0 {
            szs[nchunks] = snap_sz;
            nchunks += 1;
            nkeys += 1;
        }
        szs[nchunks] = wal_bytes;
        nchunks += 1;
        nkeys += 1;
        szs[nchunks] = buffer_bytes;
        nchunks += 1;
        nkeys += 1;
        let mut da_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_parallel_init(
            ldr.pcxt.cast(),
            szs.as_mut_ptr().cast(),
            nkeys,
            nchunks as i64,
            &mut da_ret,
            err
        ));
        if da_ret == 0 {
            crate::crt::progress_ops::sift_progress_launched(0);
            let _ = crate::crt::host::leaf::op_par::par_end(a_p0, &mut *err);
            *out_ret = 0;
            return SiftStatus::Ok;
        }
        let alloc_ins = |key: u64, bytes: usize| -> Result<*mut u8, SiftStatus> {
            let mut ia_ret: u64 = 0;
            let st =
                pg::sift_crt_pg_toc_insert(ldr.pcxt.cast(), key, bytes as u64, &mut ia_ret, err);
            if st != SiftStatus::Ok {
                Err(st)
            } else {
                Ok(ia_ret as usize as *mut u8)
            }
        };
        if prog.slot >= 0 {
            let kp = match alloc_ins(
                SIFT_PAR_KEY_PROGRESS,
                mem::size_of::<progress::CProgressHandle>(),
            ) {
                Ok(p) => p,
                Err(st) => return st,
            };
            *kp.cast::<progress::CProgressHandle>() = prog;
        }
        ldr.shared = match alloc_ins(SIFT_PAR_KEY_SHARED, shared_sz) {
            Ok(p) => p.cast(),
            Err(st) => return st,
        };
        ldr.parts = match alloc_ins(SIFT_PAR_KEY_PARTS, parts_sz) {
            Ok(p) => p.cast(),
            Err(st) => return st,
        };
        if snap_sz > 0 {
            let sp = sift_pg_base::try_status!(value, alloc_ins(SIFT_PAR_KEY_SNAPSHOT, snap_sz));
            st_try!(pg::sift_crt_pg_serialize_snapshot(
                snapshot.cast(),
                sp.cast(),
                &mut 0,
                err
            ));
        }
        ldr.walusage = match alloc_ins(SIFT_PAR_KEY_WALUSAGE, wal_bytes) {
            Ok(p) => p.cast(),
            Err(st) => return st,
        };
        ldr.bufferusage = match alloc_ins(SIFT_PAR_KEY_BUFFERUSAGE, buffer_bytes) {
            Ok(p) => p.cast(),
            Err(st) => return st,
        };
        *out_ret = 1;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_launch_wrk(
    a_p0: *mut HostParallelLeader,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ldr = &mut *a_p0.cast::<CSiftParLeader>();
        let common = &mut *ldr.shared.cast::<CParCommonHead>();
        ldr.paced =
            crate::crt::host::pg_syms::sift_f2_pace_capture(common.pace.as_mut_ptr().cast());
        let mut la_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_parallel_launch(
            ldr.pcxt.cast(),
            &mut la_ret,
            err
        ));
        let n = la_ret as c_int;
        progress_ops::sift_progress_launched(n);
        #[cfg(feature = "testing")]
        {
            crate::crt::host::pg_syms::sift_test_par_workers = n;
        }
        ldr.aux_workers = n;
        sift_maint_aux_workers(n);
        *out_ret = n as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_launch_core(
    a_p0: *mut HostParallelLeader,
    what: *const core::ffi::c_char,
    index: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        st_try!(op_par::par_launch_wrk(a_p0, out_ret, err));
        if *out_ret == 0 {
            return SiftStatus::Ok;
        }
        let ldr = &*a_p0.cast::<CSiftParLeader>();
        st_try!(pg::sift_crt_pg_parallel_attach(
            ldr.pcxt.cast(),
            what,
            index.cast(),
            err
        ));
        *out_ret = 1;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_wait(a_p0: *mut HostParallelLeader, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let ldr = &mut *a_p0.cast::<CSiftParLeader>();
        if !ldr.pcxt.is_null() {
            st_try!(pg::sift_crt_pg_wait_workers(ldr.pcxt.cast(), err));
            sift_maint_aux_workers(-ldr.aux_workers);
            ldr.aux_workers = 0;
            progress_ops::sift_progress_pause();
            let nw = *ldr.pcxt.cast::<u8>().add(28).cast::<c_int>() as usize;
            let mut worker_wal = 0u64;
            for i in 0..nw {
                let mut ac_ret: u64 = 0;
                let st = pg::sift_crt_pg_instr_accum(
                    ldr.bufferusage.cast(),
                    ldr.walusage.cast(),
                    i as i64,
                    &mut ac_ret,
                    err,
                );
                if st != SiftStatus::Ok {
                    progress_ops::sift_progress_resume();
                    return st;
                }
                worker_wal = worker_wal.wrapping_add(ac_ret);
            }
            if ldr.paced && worker_wal > 0 {
                crate::crt::host::pg_syms::sift_f2_pace_advance_wal(worker_wal);
            }
            progress_ops::sift_progress_resume();
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_end(a_p0: *mut HostParallelLeader, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let rl = &mut *a_p0.cast::<CR3ParLeader>();
        let s = rl.pub_ldr.snapshot;
        let pushed = rl.pushed_active;
        rl.pushed_active = false;
        let _ = crate::crt::host::pg_syms::ConditionVariableCancelSleep();
        if rl.pub_ldr.aux_workers > 0 {
            sift_maint_aux_workers(-rl.pub_ldr.aux_workers);
            rl.pub_ldr.aux_workers = 0;
        }
        if !rl.pub_ldr.pcxt.is_null() {
            let _ = pg::sift_crt_pg_parallel_destroy(rl.pub_ldr.pcxt.cast(), err);
            rl.pub_ldr.pcxt = ptr::null_mut();
        }
        let _ = pg::sift_crt_pg_exit_parallel(&mut 0, err);
        if !s.is_null() {
            let _ = pg::sift_crt_pg_drop_snapshot(s.cast(), &mut 0, err);
        }
        if pushed {
            let _ = pg::sift_crt_pg_pop_snapshot(&mut 0, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_wrk_begin(
    a_p0: *mut u8,
    a_p1: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = &mut *a_p0.cast::<CSiftParWorker>();
        st_try!(pg::sift_crt_pg_worker_activity(a_p1.cast(), err));
        let toc = a_p1;
        ptr::write_bytes(w, 0, 1);
        w.toc = toc.cast();
        let lk = |key: u64, noerr: bool| -> Result<*mut u8, SiftStatus> {
            let mut la_ret: u64 = 0;
            let st =
                pg::sift_crt_pg_toc_lookup(toc.cast(), key, u64::from(noerr), &mut la_ret, err);
            if st != SiftStatus::Ok {
                Err(st)
            } else {
                Ok(la_ret as usize as *mut u8)
            }
        };
        let snap_raw = sift_pg_base::try_status!(value, lk(SIFT_PAR_KEY_SNAPSHOT, true));
        w.shared = match lk(SIFT_PAR_KEY_SHARED, false) {
            Ok(p) => p.cast(),
            Err(st) => return st,
        };
        w.parts = match lk(SIFT_PAR_KEY_PARTS, false) {
            Ok(p) => p.cast(),
            Err(st) => return st,
        };
        let c = &*w.shared.cast::<CParCommonHead>();
        w.heaplock = if c.heaplock != 0 {
            c.heaplock
        } else if c.isconcurrent {
            SHARE_UPDATE_EXCLUSIVE_LOCK
        } else {
            SHARE_LOCK
        };
        w.indexlock = if c.indexlock != 0 {
            c.indexlock
        } else if c.isconcurrent {
            ROW_EXCLUSIVE_LOCK
        } else {
            ACCESS_EXCLUSIVE_LOCK
        };
        if c.heaprelid == 0 {
            w.heap = ptr::null_mut();
            w.index = match crate::crt::host::open_relation(c.indexrelid, ACCESS_SHARE_LOCK, err) {
                Ok(p) => p.cast(),
                Err(st) => return st,
            };
            w.indexlock = ACCESS_SHARE_LOCK;
            w.info = ptr::null_mut();
        } else if c.indexrelid == 0 {
            w.heaplock = if c.heaplock != 0 {
                c.heaplock
            } else {
                ROW_EXCLUSIVE_LOCK
            };
            w.heap = match crate::crt::host::open_table(c.heaprelid, w.heaplock, err) {
                Ok(p) => p.cast(),
                Err(st) => return st,
            };
            w.index = ptr::null_mut();
            w.info = ptr::null_mut();
        } else {
            w.heap = match crate::crt::host::open_table(c.heaprelid, w.heaplock, err) {
                Ok(p) => p.cast(),
                Err(st) => return st,
            };
            if c.heaprelid == c.indexrelid {
                w.index = w.heap;
                w.indexlock = 0;
                w.info = ptr::null_mut();
            } else {
                w.index = match crate::crt::host::leaf::op::open_index_lock(
                    c.indexrelid,
                    w.indexlock,
                    err,
                ) {
                    Ok(p) => p.cast(),
                    Err(st) => return st,
                };
                let mut bi_ret: u64 = 0;
                st_try!(pg::sift_crt_pg_build_info(
                    w.index.cast(),
                    u64::from(c.isconcurrent),
                    &mut bi_ret,
                    err
                ));
                w.info = (bi_ret as usize as *mut u8).cast();
            }
        }
        w.restored = !snap_raw.is_null();
        if !snap_raw.is_null() {
            let mut rs_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_register_snapshot(
                snap_raw.cast(),
                &mut rs_ret,
                err
            ));
            w.snapshot = rs_ret as usize as *mut sift_abi::HostSnap;
        } else {
            let mut sn_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_worker_snapshot(0, &mut sn_ret, err));
            w.snapshot = sn_ret as usize as *mut sift_abi::HostSnap;
        }
        st_try!(pg::sift_crt_pg_instr_start(err));
        crate::crt::host::pg_syms::sift_f2_pace_attach_parallel(c.pace.as_ptr().cast());
        if let Ok(kp) = lk(SIFT_PAR_KEY_PROGRESS, true)
            && !kp.is_null()
        {
            let h = *kp.cast::<progress::CProgressHandle>();
            progress_ops::sift_progress_attach(
                h,
                crate::crt::host::pg_syms::ParallelWorkerNumber + 1,
            );
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn par_wrk_end(a_p0: *mut u8, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let w = &mut *a_p0.cast::<CSiftParWorker>();
        crate::crt::host::pg_syms::sift_f2_pace_detach_parallel();
        progress_ops::sift_progress_detach();
        if !w.toc.is_null() {
            let toc_lk = |key: u64| -> *mut u8 {
                let mut la_ret: u64 = 0;
                let _ = pg::sift_crt_pg_toc_lookup(w.toc.cast(), key, 1, &mut la_ret, err);
                la_ret as usize as *mut u8
            };
            let (bu, wu) = (
                toc_lk(SIFT_PAR_KEY_BUFFERUSAGE),
                toc_lk(SIFT_PAR_KEY_WALUSAGE),
            );
            if !bu.is_null() && !wu.is_null() {
                let _ = pg::sift_crt_pg_instr_end(bu.cast(), wu.cast(), err);
            }
        }
        if w.restored && !w.snapshot.is_null() {
            let _ = pg::sift_crt_pg_unregister_snapshot(w.snapshot.cast(), &mut 0, err);
            w.snapshot = ptr::null_mut();
        }
        if !w.index.is_null() && w.index != w.heap {
            crate::crt::host::pg_syms::relation_close(w.index, w.indexlock);
            w.index = ptr::null_mut();
        }
        if !w.heap.is_null() {
            table_close(w.heap, w.heaplock);
            w.heap = ptr::null_mut();
        }
        SiftStatus::Ok
    }
}
pub(crate) fn init_cache() {
    unsafe {
        sift_xact_callback(Some(cache_xact_cb), ptr::null_mut());
        crate::crt::host::shm_budget::sift_shm_register_cache_reclaim(Some(cache_reclaim_cb));
        DefineCustomIntVariable(
                    c"sift.backend_cache_kb".as_ptr(),
                    c"Memory per backend that every cache of the extension keeps together for the next statement (0: no cache is kept).".as_ptr(),
                    c"The least recently used entry that no statement holds is dropped from whichever cache has it when another needs room; an entry that alone is larger than the total is not kept.".as_ptr(),
                    &raw mut sift_backend_cache_kb,
                    32 * 1024,
                    0,
                    MAX_KILOBYTES,
                    PGC_SUSET,
                    GUC_UNIT_KB,
                    Some(pg::sift_crt_pg_cache_check),
                    Some(cache_assign_cb),
                    None,
                );
    }
}
pub(crate) fn init_explain() {
    unsafe {
        sift_r3_pg_explain_init(per_plan, per_node);
    }
}
pub(crate) fn init_build_guard() {
    unsafe {
        DefineCustomStringVariable(
                    c"sift.session_build".as_ptr(),
                    c"The build of pg_sift this session loaded; its parallel workers must run the same one.".as_ptr(),
                    ptr::null(),
                    &raw mut sift_r3_session_build_val,
                    c"".as_ptr(),
                    PGC_SUSET,
                    GUC_NO_SHOW_ALL
                        | GUC_NOT_IN_SAMPLE
                        | GUC_NO_RESET
                        | GUC_NO_RESET_ALL
                        | GUC_DISALLOW_IN_FILE
                        | GUC_DISALLOW_IN_AUTO_FILE,
                    Some(pg::sift_crt_pg_session_check),
                    None,
                    None,
                );
        SetConfigOption(
            c"sift.session_build".as_ptr(),
            sift_library_build(),
            PGC_SUSET,
            PGC_S_OVERRIDE,
        );
        PREV_GUARD_START.with(|c| c.set(ExecutorStart_hook));
        ExecutorStart_hook = Some(guard_exec_start);
    }
}
pub(crate) fn init_census() {
    #[cfg(feature = "testing")]
    unsafe {
        DefineCustomIntVariable(
            c"sift.test_mem_census_kb".as_ptr(),
            c"Log a memory census line when kept memory grows by at least this many kB (-1: off)."
                .as_ptr(),
            ptr::null(),
            &raw mut crate::crt::host::pg_syms::sift_r3_census_kb_val,
            -1,
            -1,
            MAX_KILOBYTES,
            PGC_USERSET,
            GUC_NOT_IN_SAMPLE,
            None,
            None,
            None,
        );
        crate::crt::host::pg_syms::sift_r3_census_prev_run = ExecutorRun_hook;
        ExecutorRun_hook = (pg::sift_crt_pg_census_run() as usize as *mut u8).cast();
        crate::crt::host::pg_syms::sift_r3_census_prev_util = ProcessUtility_hook;
        ProcessUtility_hook = (pg::sift_crt_pg_census_util() as usize as *mut u8).cast();
        on_proc_exit(crate::crt::host::cb_sql::census_exit_cb, 0);
    }
}
pub(crate) fn init_limits() {
    #[cfg(feature = "testing")]
    unsafe {
        let defs = pg::sift_crt_pg_defaults() as usize as *const i64;
        let eff = pg::sift_crt_pg_effective() as usize as *mut i64;
        let count = pg::sift_crt_pg_limit_count() as usize;
        if !defs.is_null() && !eff.is_null() {
            ptr::copy_nonoverlapping(defs, eff, count);
        }
        DefineCustomStringVariable(
            c"sift.test_limits".as_ptr(),
            c"Comma-separated id=value overrides for SIFT_LIMITS.".as_ptr(),
            ptr::null(),
            &raw mut crate::crt::host::pg_syms::sift_r3_test_limits_val,
            c"".as_ptr(),
            PGC_USERSET,
            GUC_NOT_IN_SAMPLE,
            Some(pg::sift_crt_pg_limits_check),
            Some(crate::crt::host::cb_sql::limits_assign_cb),
            None,
        );
    }
}
pub(crate) fn init_workers() {
    unsafe {
        DefineCustomIntVariable(
                    c"sift.max_maint_workers".as_ptr(),
                    c"The most background workers of sift (promotion, merge, tracking, rollup, table and quarantine workers) that run at once in the server.".as_ptr(),
                    c"A request that finds that many running is refused with a LOG line at most once an hour for its job, and its work is left to the inserting sessions, VACUUM and the next request. The server's own max_worker_processes still bounds the sum.".as_ptr(),
                    &raw mut sift_max_maint_workers_val,
                    2,
                    0,
                    SIFT_MAINT_MAX_WORKERS as c_int,
                    PGC_SIGHUP,
                    0,
                    None,
                    Some(sift_maint_assign_max_workers),
                    None,
                );
    }
}
pub(crate) fn init_begin_dispatch() {
    unsafe {
        sift_r3_before_hooks.planner = planner_hook.cast();
        sift_r3_pg_rel_info_hook_sync(false);
        sift_r3_before_hooks.rel_paths = set_rel_pathlist_hook;
        sift_r3_before_hooks.join_paths = set_join_pathlist_hook;
        sift_r3_before_hooks.upper_paths = create_upper_paths_hook;
        sift_r3_before_hooks.start = ExecutorStart_hook;
        sift_r3_before_hooks.run = ExecutorRun_hook;
        sift_r3_before_hooks.finish = ExecutorFinish_hook;
        RegisterXactCallback(xact_entry, ptr::null_mut());
        RegisterSubXactCallback(subxact_entry, ptr::null_mut());
    }
}
pub(crate) fn init_end_dispatch() {
    unsafe {
        let take_ptr = |hook: *mut *mut u8, before: *mut u8, dst: *mut *mut u8, entry: u64| {
            *dst = *hook;
            if *hook != before {
                *hook = core::ptr::with_exposed_provenance_mut(entry as usize);
            }
        };
        #[cfg(feature = "testing")]
        let plan_q = pg::sift_crt_pg_test_plan();
        #[cfg(not(feature = "testing"))]
        let plan_q = pg::sift_crt_pg_planner();
        take_ptr(
            (&raw mut planner_hook).cast(),
            sift_r3_before_hooks.planner.cast(),
            (&raw mut sift_r3_sift_hooks.planner).cast(),
            plan_q,
        );
        macro_rules! swap_hook {
            ($slot:expr, $field:ident, $entry:expr) => {{
                let cur = $slot;
                sift_r3_sift_hooks.$field = cur;
                if cur.map(|f| f as usize) != sift_r3_before_hooks.$field.map(|f| f as usize) {
                    $slot = Some($entry);
                }
            }};
        }
        for (slot, before, saved, q) in [
            (
                &raw mut set_rel_pathlist_hook,
                sift_r3_before_hooks.rel_paths,
                &raw mut sift_r3_sift_hooks.rel_paths,
                pg::sift_crt_pg_rel_paths(),
            ),
            (
                &raw mut set_join_pathlist_hook,
                sift_r3_before_hooks.join_paths,
                &raw mut sift_r3_sift_hooks.join_paths,
                pg::sift_crt_pg_join_paths(),
            ),
            (
                &raw mut create_upper_paths_hook,
                sift_r3_before_hooks.upper_paths,
                &raw mut sift_r3_sift_hooks.upper_paths,
                pg::sift_crt_pg_upper_paths(),
            ),
            (
                &raw mut ExecutorRun_hook,
                sift_r3_before_hooks.run,
                &raw mut sift_r3_sift_hooks.run,
                pg::sift_crt_pg_executor_run(),
            ),
        ] {
            take_ptr(slot.cast(), before.cast(), saved.cast(), q);
        }
        sift_r3_pg_rel_info_hook_sync(true);
        swap_hook!(ExecutorStart_hook, start, entry_start);
        swap_hook!(ExecutorFinish_hook, finish, entry_finish);
        crate::crt::dispatch::sift_syscache_register(
            crate::table::leaf::dispatch::pg_off::get(
                crate::table::leaf::dispatch::pg_off::SC_RELOID,
            ) as i32,
            Some(plain_rel_inval),
            0,
        );
        crate::crt::dispatch::sift_syscache_register(
            crate::table::leaf::dispatch::pg_off::get(
                crate::table::leaf::dispatch::pg_off::SC_INDEXRELID,
            ) as i32,
            Some(plain_rel_inval),
            0,
        );
    }
}
pub(crate) fn init_ops() {
    unsafe {
        DefineCustomIntVariable(
                    c"sift.log_min_duration".as_ptr(),
                    c"Logs the promotions, merges and maintenance worker runs of an index that take at least this long (ms), -1 to log none.".as_ptr(),
                    ptr::null(),
                    &raw mut sift_log_min_duration,
                    1000,
                    -1,
                    i32::MAX,
                    PGC_SUSET,
                    GUC_UNIT_MS,
                    None,
                    None,
                    None,
                );
        PREV_OA_HOOK.with(|c| c.set(object_access_hook));
        object_access_hook = Some(object_access);
        sift_xact_callback(Some(index_retire_xact), ptr::null_mut());
        if IsTransactionState() {
            index_retire_begin();
        }
        sift_xact_callback(Some(forget_del_files), ptr::null_mut());
        sift_subxact_callback(Some(forget_sub_files), ptr::null_mut());
        sift_col_track_init();
        sift_keystore_init();
    }
}
pub(crate) fn init_shm_budget() {
    unsafe {
        DefineCustomIntVariable(
                    c"sift.shared_cache_kb".as_ptr(),
                    c"Deprecated no-op (kept for configuration compatibility; pg_sift uses PostgreSQL shared_buffers and backend-local caches).".as_ptr(),
                    ptr::null(),
                    &raw mut sift_shared_cache_kb,
                    0,
                    0,
                    MAX_KILOBYTES,
                    PGC_SIGHUP,
                    GUC_UNIT_KB,
                    None,
                    None,
                    None,
                );
        DefineCustomIntVariable(
                    c"sift.max_server_memory_usage".as_ptr(),
                    c"Cluster-wide memory admission cap across per-backend caches and operators (0: unbounded).".as_ptr(),
                    c"Triggers spill/backpressure above 80% and refuses new cache growth at 100% before OOM.".as_ptr(),
                    &raw mut sift_max_server_memory_usage,
                    0,
                    0,
                    MAX_KILOBYTES,
                    PGC_SUSET,
                    GUC_UNIT_KB,
                    None,
                    Some(crate::crt::host::cb_sql::shm_max_mem_assign_cb),
                    None,
                );
        #[cfg(feature = "testing")]
        DefineCustomBoolVariable(
            c"sift.enable_shared_cache".as_ptr(),
            c"Testing no-op (shared cache tier removed).".as_ptr(),
            ptr::null(),
            &raw mut crate::crt::host::pg_syms::sift_enable_shared_cache_val,
            false,
            PGC_USERSET,
            GUC_NOT_IN_SAMPLE,
            None,
            None,
            None,
        );
    }
}

#[cfg(feature = "testing")]
use crate::{abi::consts::PGC_USERSET, pg::externs::DefineCustomBoolVariable};
