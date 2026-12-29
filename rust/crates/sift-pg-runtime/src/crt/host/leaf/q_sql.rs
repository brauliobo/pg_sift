use crate::abi::consts::{SIG_BLOCK, SIG_SETMASK};
use crate::abi::pg_types;
use crate::col::compress::{sift_colz_thread_fini, sift_colz_thread_init};
use crate::crt::host::cb_sql::{par_pool_exit_cb, par_pool_fork_cb, par_pool_proc_exit_cb};
use crate::crt::host::leaf::queries::{relid_relam, type_align};
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, GetCurrentCommandId, InterruptHoldoffCount, IsTransactionState,
    ProcDiePending, QueryCancelHoldoffCount, QueryCancelPending, SharedInvalidMessageCounter,
    get_op_opfamily_strategy, on_proc_exit, pgWalUsage, pthread_atfork, pthread_sigmask,
    relation_close, sift_catalog, sift_dsm_try, sift_format_version, sift_page_init_data,
    sigdelset, sigfillset,
};
use crate::crt::host::shm_budget;
use crate::crt::host::{par, pg};
use crate::csys::{par_pool, sql_api, store_qual};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_abi::PgNode;
use sift_pg_agg_plan_cold::plan::maint::inspect;
use sift_pg_col::host::types;
sift_pg_base::pg_backend_local! {
    static PAR_LEASE: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    static PAR_LEASE_TRIED: Cell<bool> = const { Cell::new(false) };
    static PAR_EXIT_REG: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn par_lease_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe { par::sift_crt_par_lease_init(type_align(128, ptr.cast()).cast()) };
}
pub(crate) unsafe fn sql_rel_am(p0: *const u8) -> u64 {
    unsafe {
        let mut raw = [0u8; 80];
        pg::sift_crt_pg_relation_info(p0.cast(), raw.as_mut_ptr().cast());
        let u = sift_pg_base::guard::opt_slice(raw.as_ptr().cast::<u32>(), 4);
        u64::from(u[3])
    }
}
pub(crate) unsafe fn sql_rel_close_share(p0: *const u8) -> u64 {
    unsafe {
        relation_close(p0.cast_mut().cast(), ACCESS_SHARE_LOCK);
        0
    }
}
pub(crate) unsafe fn sql_now_and_wal(p0: *const u8, p1: *const u8) -> u64 {
    unsafe {
        p0.cast_mut()
            .cast::<i64>()
            .write_unaligned(crate::crt::host::sift_r3_host_now_us());
        p1.cast_mut()
            .cast::<u64>()
            .write_unaligned(pgWalUsage.wal_bytes);
        0
    }
}
pub(crate) unsafe fn sql_note_maint_obs(p0: *const u8) -> u64 {
    unsafe {
        #[repr(C)]
        struct CObs {
            relid: u32,
            eff_step: u32,
            start_ts: i64,
            wal_delta: u64,
            duration_ms: u64,
            res: *const sql_api::CMaintainResult,
        }
        let o = &*p0.cast::<CObs>();
        let r = &*o.res;
        let db = crate::crt::host::pg_syms::MyDatabaseId;
        if !r.busy {
            inspect::sift_maint_rel_obs_note_run(db, o.relid, o.wal_delta, o.duration_ms, 0, 0, 5);
        }
        inspect::sift_maint_history_note_step(
            sift_pg_agg_plan_cold::plan::maint::inspect::SiftMaintHistoryNoteStepArgs {
                db,
                rel: o.relid,
                kind: 14,
                tier: 1,
                step: o.eff_step,
                trigger: 5,
                flags: 3,
                started_at: o.start_ts,
                bytes_written: 0,
                wal_bytes: o.wal_delta as i64,
                blocks_before: r.blocks_before,
                blocks_after: r.blocks_after,
                shrink_blocked: r.shrink_blocked,
                sqlstate: 0,
            },
        );
        0
    }
}
pub(crate) unsafe fn sql_api_close(p0: *const u8, i0: i64) -> u64 {
    unsafe {
        let r = &mut *p0.cast_mut().cast::<sql_api::CApiRel>();
        if !r.rel.is_null() {
            relation_close(r.rel, i0 as i32);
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
pub(crate) unsafe fn qual_col_info(p0: *const u8, p1: *const u8, i0: i64) -> u64 {
    unsafe {
        let col = pg::sift_crt_pg_schema_column(p0.cast(), i0 as i16) as usize
            as *const sift_abi::ffi::CSiftColDef;
        let out = &mut *p1.cast_mut().cast::<store_qual::CTableColInfo>();
        sift_pg_base::zero::zero_slice(out, 1);
        if !col.is_null() {
            let d = &*col;
            out.holds = true;
            out.flags = d.flags;
            out.lanes = d.lanes;
            out.store = d.store;
            out.col_type = d.col_type;
            out.scale = c_int::from(d.scale);
            out.opfamily = pg::sift_crt_pg_opfamily(p0.cast(), i0 as i16) as u32;
            out.is_varlena_timetz_other = matches!(d.col_type, 0 | 19 | 22);
        }
        0
    }
}
pub(crate) unsafe fn qual_const_info(p0: *const PgNode, p1: *const u8) -> u64 {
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
pub(crate) unsafe fn qual_strip_var(p0: *const PgNode, p1: *const u8) -> u64 {
    unsafe {
        let mut raw = [0u64; 4];
        pg::sift_crt_pg_var_fields(p0, raw.as_mut_ptr().cast());
        let out = &mut *p1.cast_mut().cast::<pg_types::CStripVarOut>();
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
pub(crate) unsafe fn qual_saop_inspect(p0: *const PgNode, p1: *const u8) -> u64 {
    unsafe {
        let mut raw = [0u64; 4];
        pg::sift_crt_pg_array_fields(p0, raw.as_mut_ptr().cast());
        #[repr(C)]
        struct CSaopOut {
            l: *mut u8,
            r: *mut u8,
            opno: u32,
            use_or: bool,
        }
        let out = &mut *p1.cast_mut().cast::<CSaopOut>();
        out.l = (raw[0] as usize as *mut u8).cast();
        out.r = (raw[1] as usize as *mut u8).cast();
        out.opno = (raw[2] & 0xFFFF_FFFF) as u32;
        out.use_or = (raw[2] >> 32) != 0;
        0
    }
}
pub(crate) unsafe fn store_memo_env(p0: *const u8) -> u64 {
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
pub(crate) fn par_lease_get() -> *mut u8 {
    unsafe {
        if !PAR_LEASE_TRIED.with(Cell::get) {
            PAR_LEASE_TRIED.with(|c| c.set(true));
            let raw = sift_dsm_try(
                c"sift_par_helpers_2".as_ptr(),
                mem::size_of::<par_pool::CParLease>() + 128,
                par_lease_init,
            );
            if !raw.is_null() {
                PAR_LEASE.with(|c| c.set(type_align(128, raw.cast())));
            }
        }
        PAR_LEASE.with(Cell::get)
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
            shm_budget::sift_shm_register_before_exit(par_pool_exit_cb, 0);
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
pub(crate) unsafe fn par_sigmask_push(p0: *const u8, i0: i64) -> u64 {
    unsafe {
        if (i0 as usize) < 128 {
            return 0;
        }
        let mut full = [0u8; 128];
        if sigfillset(full.as_mut_ptr().cast()) != 0 {
            return 0;
        }
        let fault_sigs: [c_int; 7] = if cfg!(target_os = "macos") {
            [4, 5, 6, 8, 10, 11, 12]
        } else {
            [4, 5, 6, 7, 8, 11, 31]
        };
        for sig in fault_sigs {
            let _ = sigdelset(full.as_mut_ptr().cast(), sig);
        }
        u64::from(pthread_sigmask(SIG_BLOCK, full.as_ptr().cast(), p0.cast_mut().cast()) == 0)
    }
}
pub(crate) unsafe fn par_sigmask_pop(p0: *const u8) -> u64 {
    unsafe {
        let _ = pthread_sigmask(SIG_SETMASK, p0.cast(), ptr::null_mut());
        0
    }
}
pub(crate) unsafe fn par_arena_init(p0: *const u8, p1: *const u8, i0: i64) -> u64 {
    unsafe {
        use types::CArena;
        let arenas = p0.cast_mut().cast::<CArena>();
        let slab = p1.cast_mut().cast::<u8>();
        let sz = sift_pg_base::guard::opt_slice(i0 as usize as *const usize, 3);
        if sz.len() < 3 {
            return 0;
        }
        *arenas = CArena {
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
pub(crate) unsafe fn page_init(p0: *const u8, p1: *const u8, i0: i64) -> u64 {
    unsafe {
        sift_page_init_data(
            p0.cast_mut().cast(),
            i0 as u16,
            p1.cast::<u64>().read_unaligned(),
        );
        0
    }
}
