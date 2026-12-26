//! Part 2 non-throwing leaf query dispatcher (SQL / Store / Qual / Par / FC, Q 260..399).

//! queries to direct PG symbols or `sift_crt_leaf_query` (`core_rt_pg_ext.c`).

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;

use super::cb_sql::{r3_par_pool_exit_cb, r3_par_pool_fork_cb, r3_par_pool_proc_exit_cb};
use super::pg_syms::{
    ACCESS_SHARE_LOCK, B_BACKEND, GetCurrentCommandId, InterruptHoldoffCount, InterruptPending,
    IsTransactionState, IsUnderPostmaster, MyBackendType, ParallelWorkerNumber, ProcDiePending,
    QueryCancelHoldoffCount, QueryCancelPending, SharedInvalidMessageCounter, get_am_name,
    get_element_type, get_op_opfamily_strategy, max_parallel_workers,
    max_parallel_workers_per_gather, on_proc_exit, pgWalUsage, pthread_atfork, pthread_sigmask,
    relation_close, sift_catalog, sift_dsm_try, sift_f2_pace_fg_leave, sift_format_version,
    sift_maint_aux_workers, sift_page_init_data, sift_parallel_scan, sigdelset, sigfillset,
};
use super::{
    Q_FC_ARG, Q_FC_ARGTYPE, Q_FC_COLL, Q_FC_ISNULL, Q_FC_RESULTINFO, Q_PAGE_INIT, Q_PAR_ARENA_INIT,
    Q_PAR_AUX_WORKERS, Q_PAR_COLZ_FINI, Q_PAR_COLZ_INIT, Q_PAR_INT_PEND, Q_PAR_LEASE_CLEAR,
    Q_PAR_LEASE_GET, Q_PAR_LOG_SPAWNED, Q_PAR_MAX_PER_GATHER, Q_PAR_MAX_WORKERS,
    Q_PAR_POOL_REG_EXIT, Q_PAR_SCAN_ON, Q_PAR_SHOULD_CANCEL, Q_PAR_SIGMASK_POP, Q_PAR_SIGMASK_PUSH,
    Q_PAR_USABLE, Q_QUAL_CLAUSE_KIND, Q_QUAL_COL_INFO, Q_QUAL_CONST_INFO, Q_QUAL_ELEM_TYPE,
    Q_QUAL_F4_NAN, Q_QUAL_F8_NAN, Q_QUAL_NT_INSPECT, Q_QUAL_OP_STRAT, Q_QUAL_OPEXPR_OPNO,
    Q_QUAL_OPEXPR_STRIP_LHS, Q_QUAL_SAOP_INSPECT, Q_QUAL_STRIP_VAR, Q_REL_INDEX_READY,
    Q_SQL_API_CLOSE, Q_SQL_FG_PACE_LEAVE, Q_SQL_GET_AM_NAME, Q_SQL_NOTE_MAINT_OBS,
    Q_SQL_NOW_AND_WAL, Q_SQL_REL_AM, Q_SQL_REL_CLOSE_SHARE, Q_SQL_REL_HAS_STORAGE, Q_STORE_CAT_AM,
    Q_STORE_MEMO_ENV, Q_STORE_NOTE_FOREIGN, Q_STORE_RELID_RELAM, sift_crt_leaf_query,
};
use crate::r3_col_ffi::compress::{sift_colz_thread_fini, sift_colz_thread_init};

use super::leaf_q_ext::{relid_relam, type_align};
use crate::abi::consts::{SIG_BLOCK, SIG_SETMASK};
std::thread_local! {
    static PAR_LEASE: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static PAR_LEASE_TRIED: Cell<bool> = const { Cell::new(false) };
    static PAR_EXIT_REG: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn par_lease_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        super::par_host::sift_crt_par_lease_init(type_align(128, ptr).cast());
    }
}

pub(crate) unsafe fn dispatch_q_part2_sql(
    op: u32,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> u64 {
    // SAFETY: each arm upholds the exact PG / Sift C-ABI contract for its query.
    unsafe {
        match op {
            // ---- SQL Host ----
            Q_SQL_GET_AM_NAME => get_am_name(i0 as u32) as usize as u64,
            Q_SQL_REL_AM => {
                let mut raw = [0u8; 80];
                sift_crt_leaf_query(29, p0, raw.as_mut_ptr().cast(), 0);
                let u = core::slice::from_raw_parts(raw.as_ptr().cast::<u32>(), 4);
                u64::from(u[3])
            }
            Q_SQL_REL_CLOSE_SHARE => {
                relation_close(p0.cast_mut(), ACCESS_SHARE_LOCK);
                0
            }
            Q_SQL_NOW_AND_WAL => {
                *p0.cast_mut().cast::<i64>() = super::sift_r3_host_now_us();
                *p1.cast_mut().cast::<u64>() = pgWalUsage.wal_bytes;
                0
            }
            Q_SQL_NOTE_MAINT_OBS => {
                #[repr(C)]
                struct CObs {
                    relid: u32,
                    eff_step: u32,
                    start_ts: i64,
                    wal_delta: u64,
                    duration_ms: u64,
                    res: *const crate::sys::csys::sql_api::CMaintainResult,
                }
                let o = &*p0.cast::<CObs>();
                let r = &*o.res;
                let db = super::pg_syms::MyDatabaseId;
                if !r.busy {
                    crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_run(
                        db,
                        o.relid,
                        o.wal_delta,
                        o.duration_ms,
                        0,
                        0,
                        5,
                    );
                }
                crate::r3_ajsp_ffi::maint_inspect::sift_maint_history_note_step(
                    db,
                    o.relid,
                    14,
                    1,
                    o.eff_step,
                    5,
                    3,
                    o.start_ts,
                    0,
                    o.wal_delta as i64,
                    r.blocks_before,
                    r.blocks_after,
                    r.shrink_blocked,
                    0,
                );
                0
            }
            Q_SQL_API_CLOSE => {
                let r = &mut *p0.cast_mut().cast::<crate::sys::csys::sql_api::CApiRel>();
                if !r.rel.is_null() {
                    relation_close(r.rel, i0 as c_int);
                    r.rel = ptr::null_mut();
                }
                0
            }
            Q_SQL_FG_PACE_LEAVE => {
                sift_f2_pace_fg_leave();
                0
            }
            Q_SQL_REL_HAS_STORAGE => {
                let mut o = [0u32; 5];
                sift_crt_leaf_query(54, p0, o.as_mut_ptr().cast(), 0);
                u64::from(((o[4] >> 16) & 1) != 0)
            }

            // ---- Store & Qual Host ----
            Q_STORE_CAT_AM => {
                let cat = sift_catalog();
                if cat.is_null() {
                    0
                } else if i0 != 0 {
                    u64::from((*cat).tbl_am)
                } else {
                    u64::from((*cat).col_am)
                }
            }
            Q_STORE_RELID_RELAM => u64::from(relid_relam(i0 as u32)),
            Q_STORE_NOTE_FOREIGN => 0,
            Q_QUAL_COL_INFO => {
                let col = sift_crt_leaf_query(260, p0, i0 as usize as *const c_void, 2) as usize
                    as *const sift_abi::ffi::CSiftColDef;
                let opf = sift_crt_leaf_query(260, p0, i0 as usize as *const c_void, 3) as u32;
                let out = &mut *p1
                    .cast_mut()
                    .cast::<crate::sys::csys::store_qual::CTableColInfo>();
                ptr::write_bytes(out, 0, 1);
                if !col.is_null() {
                    let d = &*col;
                    out.holds = true;
                    out.flags = d.flags;
                    out.lanes = d.lanes;
                    out.store = d.store;
                    out.col_type = d.col_type;
                    out.scale = c_int::from(d.scale);
                    out.opfamily = opf;
                    out.is_varlena_timetz_other = matches!(d.col_type, 0 | 19 | 22);
                }
                0
            }
            Q_QUAL_CONST_INFO => {
                let mut raw = [0u64; 4];
                sift_crt_leaf_query(260, p0, raw.as_mut_ptr().cast(), 4);
                #[repr(C)]
                struct CConstOut {
                    datum: usize,
                    typid: u32,
                    is_const: bool,
                    is_null: bool,
                }
                let out = &mut *p1.cast_mut().cast::<CConstOut>();
                out.is_const = raw[0] != 0;
                out.is_null = raw[1] != 0;
                out.typid = raw[2] as u32;
                out.datum = raw[3] as usize;
                0
            }
            Q_QUAL_F4_NAN => u64::from(f32::from_bits(i0 as u32).is_nan()),
            Q_QUAL_F8_NAN => u64::from(f64::from_bits(i0 as u64).is_nan()),
            Q_QUAL_STRIP_VAR => {
                let mut raw = [0u64; 4];
                sift_crt_leaf_query(260, p0, raw.as_mut_ptr().cast(), 7);
                let out = &mut *p1.cast_mut().cast::<crate::abi::pg_types::CStripVarOut>();
                out.is_var = raw[0] != 0;
                out.levelsup = raw[1] as u32;
                out.attno = raw[2] as u16 as i16;
                0
            }
            Q_QUAL_CLAUSE_KIND => sift_crt_leaf_query(260, p0, ptr::null(), 8),
            Q_QUAL_OPEXPR_OPNO => sift_crt_leaf_query(260, p0, ptr::null(), 9),
            Q_QUAL_OP_STRAT => {
                let opno = ((i0 >> 32) & 0xFFFF_FFFF) as u32;
                let opf = (i0 & 0xFFFF_FFFF) as u32;
                i64::from(get_op_opfamily_strategy(opno, opf)) as u64
            }
            Q_QUAL_OPEXPR_STRIP_LHS => sift_crt_leaf_query(260, p0, p1, 10),
            Q_QUAL_SAOP_INSPECT => {
                let mut raw = [0u64; 4];
                sift_crt_leaf_query(260, p0, raw.as_mut_ptr().cast(), 11);
                #[repr(C)]
                struct CSaopOut {
                    l: *mut c_void,
                    r: *mut c_void,
                    opno: u32,
                    use_or: bool,
                }
                let out = &mut *p1.cast_mut().cast::<CSaopOut>();
                out.l = raw[0] as usize as *mut c_void;
                out.r = raw[1] as usize as *mut c_void;
                out.opno = (raw[2] & 0xFFFF_FFFF) as u32;
                out.use_or = (raw[2] >> 32) != 0;
                0
            }
            Q_QUAL_ELEM_TYPE => u64::from(get_element_type(i0 as u32)),
            Q_QUAL_NT_INSPECT => sift_crt_leaf_query(260, p0, p1, 12),
            Q_STORE_MEMO_ENV => {
                #[repr(C)]
                struct CMemoEnv {
                    inval: u64,
                    qgen: u64,
                    cid: u32,
                    fmt: i32,
                    in_tx: bool,
                    quar: bool,
                }
                let out = &mut *p0.cast_mut().cast::<CMemoEnv>();
                let mut qgen = 0u64;
                let quar = sift_crt_leaf_query(200, ptr::null(), (&raw mut qgen).cast(), 18) != 0;
                out.inval = SharedInvalidMessageCounter;
                out.qgen = qgen;
                out.in_tx = IsTransactionState();
                out.cid = if out.in_tx {
                    GetCurrentCommandId(false)
                } else {
                    0
                };
                out.fmt = sift_format_version;
                out.quar = quar;
                0
            }

            // ---- Par Host ----
            Q_PAR_USABLE => u64::from(
                IsUnderPostmaster && MyBackendType == B_BACKEND && ParallelWorkerNumber < 0,
            ),
            Q_PAR_MAX_WORKERS => i64::from(max_parallel_workers) as u64,
            Q_PAR_MAX_PER_GATHER => i64::from(max_parallel_workers_per_gather) as u64,
            Q_PAR_SCAN_ON => u64::from(sift_parallel_scan),
            Q_PAR_LEASE_GET => {
                if !PAR_LEASE_TRIED.with(Cell::get) {
                    PAR_LEASE_TRIED.with(|c| c.set(true));
                    let raw = sift_dsm_try(
                        c"sift_par_helpers_2".as_ptr(),
                        core::mem::size_of::<crate::sys::csys::par_pool::CParLease>() + 128,
                        par_lease_init,
                    );
                    if !raw.is_null() {
                        PAR_LEASE.with(|c| c.set(type_align(128, raw)));
                    }
                }
                PAR_LEASE.with(Cell::get) as usize as u64
            }
            Q_PAR_LEASE_CLEAR => {
                PAR_LEASE.with(|c| c.set(ptr::null_mut()));
                PAR_LEASE_TRIED.with(|c| c.set(false));
                0
            }
            Q_PAR_POOL_REG_EXIT => {
                if !PAR_EXIT_REG.with(Cell::get) {
                    PAR_EXIT_REG.with(|c| c.set(true));
                    super::shm_budget_host::sift_shm_register_before_exit(r3_par_pool_exit_cb, 0);
                    on_proc_exit(r3_par_pool_proc_exit_cb, 0);
                    let _ = pthread_atfork(None, None, Some(r3_par_pool_fork_cb));
                }
                0
            }
            Q_PAR_AUX_WORKERS => {
                sift_maint_aux_workers(i0 as c_int);
                0
            }
            Q_PAR_COLZ_INIT => {
                sift_colz_thread_init();
                0
            }
            Q_PAR_COLZ_FINI => {
                sift_colz_thread_fini();
                0
            }
            Q_PAR_SHOULD_CANCEL => u64::from(
                InterruptHoldoffCount == 0
                    && (ProcDiePending != 0
                        || (QueryCancelPending != 0 && QueryCancelHoldoffCount == 0)),
            ),
            Q_PAR_INT_PEND => u64::from(InterruptPending != 0),
            Q_PAR_SIGMASK_PUSH => {
                if (i0 as usize) < 128 {
                    return 0;
                }
                let mut full = [0u8; 128];
                if sigfillset(full.as_mut_ptr().cast()) != 0 {
                    return 0;
                }
                // Hardware fault signals must stay unblocked in worker threads.
                let fault_sigs: [c_int; 7] = if cfg!(target_os = "macos") {
                    [4, 5, 6, 8, 10, 11, 12]
                } else {
                    [4, 5, 6, 7, 8, 11, 31]
                };
                for sig in fault_sigs {
                    let _ = sigdelset(full.as_mut_ptr().cast(), sig);
                }
                u64::from(pthread_sigmask(SIG_BLOCK, full.as_ptr().cast(), p0.cast_mut()) == 0)
            }
            Q_PAR_SIGMASK_POP => {
                let _ = pthread_sigmask(SIG_SETMASK, p0, ptr::null_mut());
                0
            }
            Q_PAR_LOG_SPAWNED => 0,
            Q_PAR_ARENA_INIT => {
                #[repr(C)]
                struct CArena {
                    base: *mut u8,
                    cap: usize,
                    used: usize,
                    high_water: usize,
                }
                let arenas = p0.cast_mut().cast::<CArena>();
                let slab = p1.cast_mut().cast::<u8>();
                let sz = core::slice::from_raw_parts(i0 as usize as *const usize, 3);
                *arenas.add(0) = CArena {
                    base: slab,
                    cap: sz[0],
                    used: 0,
                    high_water: 0,
                };
                *arenas.add(1) = CArena {
                    base: slab.add(sz[0]),
                    cap: sz[1],
                    used: 0,
                    high_water: 0,
                };
                *arenas.add(2) = CArena {
                    base: slab.add(sz[0] + sz[1]),
                    cap: sz[2],
                    used: 0,
                    high_water: 0,
                };
                0
            }

            // ---- SQL Misc / FC queries ----
            Q_PAGE_INIT => {
                sift_page_init_data(p0.cast_mut(), i0 as u16, *p1.cast::<u64>());
                0
            }
            Q_FC_ARG => sift_crt_leaf_query(340, p0, ptr::null(), i0),
            Q_FC_ISNULL => sift_crt_leaf_query(340, p0, ptr::null(), 100 + i0),
            Q_FC_COLL => sift_crt_leaf_query(340, p0, ptr::null(), 200),
            Q_FC_ARGTYPE => sift_crt_leaf_query(340, p0, ptr::null(), 300 + i0),
            Q_FC_RESULTINFO => sift_crt_leaf_query(340, p0, ptr::null(), 400),
            Q_REL_INDEX_READY => sift_crt_leaf_query(340, p0, ptr::null(), 401),
            _ => 0,
        }
    }
}
