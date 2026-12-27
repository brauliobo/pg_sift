use crate::crt::host::pg;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;

use crate::col::compress::{sift_colz_thread_fini, sift_colz_thread_init};
use crate::crt::host::cb_sql::par_pool_exit_cb;
use crate::crt::host::cb_sql::par_pool_fork_cb;
use crate::crt::host::cb_sql::par_pool_proc_exit_cb;
use crate::crt::host::pg_syms::ACCESS_SHARE_LOCK;
use crate::crt::host::pg_syms::GetCurrentCommandId;
use crate::crt::host::pg_syms::InterruptHoldoffCount;
use crate::crt::host::pg_syms::IsTransactionState;
use crate::crt::host::pg_syms::ProcDiePending;
use crate::crt::host::pg_syms::QueryCancelHoldoffCount;
use crate::crt::host::pg_syms::QueryCancelPending;
use crate::crt::host::pg_syms::SharedInvalidMessageCounter;
use crate::crt::host::pg_syms::get_op_opfamily_strategy;
use crate::crt::host::pg_syms::on_proc_exit;
use crate::crt::host::pg_syms::pgWalUsage;
use crate::crt::host::pg_syms::pthread_atfork;
use crate::crt::host::pg_syms::pthread_sigmask;
use crate::crt::host::pg_syms::relation_close;
use crate::crt::host::pg_syms::sift_catalog;
use crate::crt::host::pg_syms::sift_dsm_try;
use crate::crt::host::pg_syms::sift_format_version;
use crate::crt::host::pg_syms::sift_page_init_data;
use crate::crt::host::pg_syms::sigdelset;
use crate::crt::host::pg_syms::sigfillset;

use crate::abi::consts::{SIG_BLOCK, SIG_SETMASK};
use crate::crt::host::leaf::queries::relid_relam;
use crate::crt::host::leaf::queries::type_align;
std::thread_local! {
    static PAR_LEASE: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static PAR_LEASE_TRIED: Cell<bool> = const { Cell::new(false) };
    static PAR_EXIT_REG: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn par_lease_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe { crate::crt::host::par::sift_crt_par_lease_init(type_align(128, ptr).cast()) };
}

pub(crate) unsafe fn sql_rel_am(p0: *const c_void) -> u64 {
    unsafe {
        let mut raw = [0u8; 80];
        pg::sift_crt_pg_relation_info(p0, raw.as_mut_ptr().cast());
        let u = core::slice::from_raw_parts(raw.as_ptr().cast::<u32>(), 4);
        u64::from(u[3])
    }
}

pub(crate) unsafe fn sql_rel_close_share(p0: *const c_void) -> u64 {
    unsafe {
        relation_close(p0.cast_mut().cast(), ACCESS_SHARE_LOCK);
        0
    }
}

pub(crate) unsafe fn sql_now_and_wal(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        *p0.cast_mut().cast::<i64>() = crate::crt::host::sift_r3_host_now_us();
        *p1.cast_mut().cast::<u64>() = pgWalUsage.wal_bytes;
        0
    }
}

pub(crate) unsafe fn sql_note_maint_obs(p0: *const c_void) -> u64 {
    unsafe {
        #[repr(C)]
        struct CObs {
            relid: u32,
            eff_step: u32,
            start_ts: i64,
            wal_delta: u64,
            duration_ms: u64,
            res: *const crate::csys::sql_api::CMaintainResult,
        }
        let o = &*p0.cast::<CObs>();
        let r = &*o.res;
        let db = crate::crt::host::pg_syms::MyDatabaseId;
        if !r.busy {
            sift_pg_agg_plan::plan::maint::inspect::sift_maint_rel_obs_note_run(
                db,
                o.relid,
                o.wal_delta,
                o.duration_ms,
                0,
                0,
                5,
            );
        }
        sift_pg_agg_plan::plan::maint::inspect::sift_maint_history_note_step(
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
}

pub(crate) unsafe fn sql_api_close(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let r = &mut *p0.cast_mut().cast::<crate::csys::sql_api::CApiRel>();
        if !r.rel.is_null() {
            relation_close(r.rel, i0 as c_int);
            r.rel = ptr::null_mut();
        }
        0
    }
}

pub(crate) fn store_cat_am(i0: i64) -> u64 {
    unsafe {
        let cat = sift_catalog();
        if cat.is_null() {
            0
        } else if i0 != 0 {
            u64::from((*cat).tbl_am)
        } else {
            u64::from((*cat).col_am)
        }
    }
}

pub(crate) fn store_relid_relam(i0: i64) -> u64 {
    u64::from(relid_relam(i0 as u32))
}

pub(crate) unsafe fn qual_col_info(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let col = pg::sift_crt_pg_schema_column(p0, i0 as i16) as usize
            as *const sift_abi::ffi::CSiftColDef;

        let out = &mut *p1
            .cast_mut()
            .cast::<crate::csys::store_qual::CTableColInfo>();
        ptr::write_bytes(out, 0, 1);
        if !col.is_null() {
            let d = &*col;
            out.holds = true;
            out.flags = d.flags;
            out.lanes = d.lanes;
            out.store = d.store;
            out.col_type = d.col_type;
            out.scale = c_int::from(d.scale);
            out.opfamily = pg::sift_crt_pg_opfamily(p0, i0 as i16) as u32;
            out.is_varlena_timetz_other = matches!(d.col_type, 0 | 19 | 22);
        }
        0
    }
}

pub(crate) unsafe fn qual_const_info(p0: *const sift_abi::PgNode, p1: *const c_void) -> u64 {
    unsafe {
        let mut raw = [0u64; 4];
        pg::sift_crt_pg_const_fields(p0, raw.as_mut_ptr().cast());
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
}

pub(crate) fn qual_f4_nan(i0: i64) -> u64 {
    u64::from(f32::from_bits(i0 as u32).is_nan())
}

pub(crate) fn qual_f8_nan(i0: i64) -> u64 {
    u64::from(f64::from_bits(i0 as u64).is_nan())
}

pub(crate) unsafe fn qual_strip_var(p0: *const sift_abi::PgNode, p1: *const c_void) -> u64 {
    unsafe {
        let mut raw = [0u64; 4];
        pg::sift_crt_pg_var_fields(p0, raw.as_mut_ptr().cast());
        let out = &mut *p1.cast_mut().cast::<crate::abi::pg_types::CStripVarOut>();
        out.is_var = raw[0] != 0;
        out.levelsup = raw[1] as u32;
        out.attno = raw[2] as u16 as i16;
        0
    }
}

pub(crate) fn qual_op_strat(i0: i64) -> u64 {
    unsafe {
        let opno = ((i0 >> 32) & 0xFFFF_FFFF) as u32;
        let opf = (i0 & 0xFFFF_FFFF) as u32;
        i64::from(get_op_opfamily_strategy(opno, opf)) as u64
    }
}

pub(crate) unsafe fn qual_saop_inspect(p0: *const sift_abi::PgNode, p1: *const c_void) -> u64 {
    unsafe {
        let mut raw = [0u64; 4];
        pg::sift_crt_pg_array_fields(p0, raw.as_mut_ptr().cast());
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
}

pub(crate) unsafe fn store_memo_env(p0: *const c_void) -> u64 {
    unsafe {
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
        let quar = pg::sift_crt_pg_quarantine((&raw mut qgen).cast()) != 0;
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
}

pub(crate) fn par_lease_get() -> u64 {
    unsafe {
        if !PAR_LEASE_TRIED.with(Cell::get) {
            PAR_LEASE_TRIED.with(|c| c.set(true));
            let raw = sift_dsm_try(
                c"sift_par_helpers_2".as_ptr(),
                core::mem::size_of::<crate::csys::par_pool::CParLease>() + 128,
                par_lease_init,
            );
            if !raw.is_null() {
                PAR_LEASE.with(|c| c.set(type_align(128, raw)));
            }
        }
        PAR_LEASE.with(Cell::get) as usize as u64
    }
}

pub(crate) fn par_lease_clear() -> u64 {
    PAR_LEASE.with(|c| c.set(ptr::null_mut()));
    PAR_LEASE_TRIED.with(|c| c.set(false));
    0
}

pub(crate) fn par_pool_reg_exit() -> u64 {
    unsafe {
        if !PAR_EXIT_REG.with(Cell::get) {
            PAR_EXIT_REG.with(|c| c.set(true));
            crate::crt::host::shm_budget::sift_shm_register_before_exit(par_pool_exit_cb, 0);
            on_proc_exit(par_pool_proc_exit_cb, 0);
            let _ = pthread_atfork(None, None, Some(par_pool_fork_cb));
        }
        0
    }
}

pub(crate) fn par_colz_init() -> u64 {
    sift_colz_thread_init();
    0
}

pub(crate) fn par_colz_fini() -> u64 {
    sift_colz_thread_fini();
    0
}

pub(crate) fn par_should_cancel() -> u64 {
    unsafe {
        u64::from(
            InterruptHoldoffCount == 0
                && (ProcDiePending != 0
                    || (QueryCancelPending != 0 && QueryCancelHoldoffCount == 0)),
        )
    }
}

pub(crate) unsafe fn par_sigmask_push(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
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
}

pub(crate) unsafe fn par_sigmask_pop(p0: *const c_void) -> u64 {
    unsafe {
        let _ = pthread_sigmask(SIG_SETMASK, p0, ptr::null_mut());
        0
    }
}

pub(crate) unsafe fn par_arena_init(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        use sift_pg_col::host::types::CArena;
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
}

pub(crate) unsafe fn page_init(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        sift_page_init_data(p0.cast_mut(), i0 as u16, *p1.cast::<u64>());
        0
    }
}
