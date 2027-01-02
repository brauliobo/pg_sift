//! Direct PostgreSQL leaves stripped from `postgres/rt/session.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CSiftColDef;
use sift_abi::handles::{SiftDirSnapshot, SiftMetaReads, SiftStoreSchema};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f1_store::wire::SIFT_META_BASE_SIZE;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::abi::shared_types::CSiftColSchema;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{externs, pg_try_eb};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;

const ALLOCSET_SMALL_MINSIZE: usize = 0;
const ALLOCSET_SMALL_INITSIZE: usize = 1024;
const CACHE_BLOCK_MAX: usize = 64 * 1024;
const SIFT_MEM_EXACT_BLOCK: usize = 128 * 1024;
const ROUND_DOWN: c_int = 0;
const ROUND_UP: c_int = 1;
const SIFT_META_READS_OFF: usize = 408;
const SIFT_META_MAINT_OK_AT_OFF: usize = 664;
const SIFT_META_MAINT_OK_MS_OFF: usize = 684;
const SIFT_META_MAINT_OK_JOB_OFF: usize = 688;

#[repr(C)]
struct MetaHead {
    _pad0: [u8; 24],
    next_gen: u64,
    _pad1: [u8; 20],
    high_water: u32,
}

#[repr(C)]
struct StoreSchemaHead {
    natts: c_int,
    _flags: [u8; 4],
    _atts: *mut c_void,
    leaves: *const CSiftColSchema<CSiftColDef>,
    att_first: *const c_int,
    att_nleaves: *const c_int,
    att_opfamily: *const u32,
}

#[repr(C)]
struct R3EpochHold {
    cb: pg::MemoryContextCallback,
    loc: pg::RelFileLocator,
}

#[repr(C)]
struct SiftWorkerSuccess {
    at: i64,
    ms: u32,
    job: u16,
}

#[repr(C)]
struct CrtReads {
    items: *const c_void,
    count: c_int,
    scans: *mut SiftMetaReads,
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_check_gate: bool;
}

unsafe extern "C-unwind" fn crt_epoch_hold_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to a live `R3EpochHold` allocated in the callback's memory context.
    unsafe {
        let loc = (&raw const (*arg.cast::<R3EpochHold>()).loc).cast::<sift_shm::RelFileLocator>().as_ref();
        crate::crt::host::shm::sift_crt_struct_epoch_release_hold(loc);
    }
}

unsafe extern "C" fn stamp_worker_success(meta: *mut c_void, arg: *mut c_void) -> bool {
    // SAFETY: `meta` is a live 704-byte `SiftMetaPageData` and `arg` is `&SiftWorkerSuccess`.
    unsafe {
        let note = &*arg.cast::<SiftWorkerSuccess>();
        let b = opt_slice_mut(meta.cast::<u8>(), SIFT_META_BASE_SIZE);
        b[SIFT_META_MAINT_OK_AT_OFF..SIFT_META_MAINT_OK_AT_OFF + 8].copy_from_slice(&note.at.to_ne_bytes());
        b[SIFT_META_MAINT_OK_MS_OFF..SIFT_META_MAINT_OK_MS_OFF + 4].copy_from_slice(&note.ms.to_ne_bytes());
        b[SIFT_META_MAINT_OK_JOB_OFF..SIFT_META_MAINT_OK_JOB_OFF + 2].copy_from_slice(&note.job.to_ne_bytes());
        true
    }
}

unsafe extern "C" fn apply_reads(meta: *mut c_void, arg: *mut c_void) -> bool {
    // SAFETY: `meta` is a live `SiftMetaPageData` and `arg` is `&CrtReads`.
    unsafe {
        let s = &*arg.cast::<CrtReads>();
        let reads = opt_slice_mut(meta.cast::<u8>(), SIFT_META_BASE_SIZE)[SIFT_META_READS_OFF..].as_mut_ptr().cast();
        crate::crt::host::runtime::sift_crt_reads_apply_meta(reads, s.items.cast(), s.count, s.scans.cast())
    }
}

macro_rules! rt_c_exports {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[unsafe(no_mangle)]
            #[allow(unused_braces, unused_unsafe)]
            pub extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds PostgreSQL FFI contract.
                unsafe { $body }
            }
        )*
    };
}

rt_c_exports! {
    sift_r3_host_rel_name(r: pg::Relation) -> *const c_char => (*(*r).rd_rel).relname.data.as_ptr();
    sift_r3_host_rel_oid(r: pg::Relation) -> pg::Oid => (*r).rd_id;
    sift_r3_host_now_us() -> i64 => pg::GetCurrentTimestamp();
    sift_r3_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus => {
        match sift_pg_base::pg::check_interrupts() {
            Ok(()) => SiftStatus::Ok,
            Err(e) => sift_pg_base::guard::write_error(&mut *err, &e),
        }
    };
    sift_r3_host_alloc_exact_cx(p: *mut HostMemCtx, n: *const c_char, o: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *o = pg::AllocSetContextCreateInternal(p.cast(), n, 0, SIFT_MEM_EXACT_BLOCK, SIFT_MEM_EXACT_BLOCK).cast();
        })
    };
    sift_r3_host_cache_create_child(p: *mut HostMemCtx, n: *const c_char, o: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *o = pg::AllocSetContextCreateInternal(p.cast(), n, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX).cast();
        })
    };
    sift_r3_host_mcxt_allocated(cx: *mut HostMemCtx, rec: bool) -> usize => externs::MemoryContextMemAllocated(cx, rec);
    sift_r3_host_mcxt_chunk_ctx(p: *mut c_void) -> *mut HostMemCtx => pg::GetMemoryChunkContext(p).cast();
    sift_r3_host_read_next_fxid() -> u64 => pg::ReadNextFullTransactionId().value;
    sift_r3_host_recovery_in_progress() -> bool => pg::RecoveryInProgress();
    sift_par_host_pfree(p: *mut c_void) -> () => {
        if !p.is_null() {
            pg::pfree(p);
        }
    };
    sift_shm_host_spin_lock(l: *mut c_void) -> () => pg::SpinLockAcquire(l.cast());
    sift_shm_host_spin_unlock(l: *mut c_void) -> () => pg::SpinLockRelease(l.cast());
}

pub(crate) fn sift_crt_pg_test_wait(i1: i64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    // SAFETY: Calls PG test wait gate under `pg_try_call`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::sift_test_phase_wait(i1 as c_int))?;
    }
    #[cfg(not(feature = "testing"))]
    let _ = i1;
    Ok(())
}

pub(crate) fn sift_crt_pg_gate_verify() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    // SAFETY: Checks `sift_test_check_gate` and calls PG test wait gate under `pg_try_call`.
    unsafe {
        if sift_test_check_gate {
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::sift_test_phase_wait(19))?;
        }
    }
    Ok(())
}

pub(crate) fn sift_crt_pg_wait_latch(u0: u64, i0: i64) -> Result<(), SiftError> {
    // SAFETY: Waits on `MyLatch` and processes pending interrupts under `pg_try_call`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = pg::WaitLatch(
                pg::MyLatch,
                (pg::WL_LATCH_SET | pg::WL_TIMEOUT | pg::WL_EXIT_ON_PM_DEATH) as c_int,
                i0,
                u0 as u32,
            );
            pg::ResetLatch(pg::MyLatch);
            if pg::InterruptPending != 0 {
                pg::ProcessInterrupts();
            }
        })
    }
}

pub(crate) fn sift_crt_pg_key_fits(u0: u64, u1: u64, i1: i64) -> Result<u64, SiftError> {
    sift_pg_base::pg::pg_try_call(|| {
        let fits = crate::root::col::types::sift_col_numeric_key_fits(i1 as c_int, u0 as usize)
            && (u1 == 0
                || sift_pg_col::types::sift_col_numeric_key(i1 as c_int, u0 as usize, ROUND_DOWN)
                    == sift_pg_col::types::sift_col_numeric_key(i1 as c_int, u0 as usize, ROUND_UP));
        u64::from(fits)
    })
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) sift_crt_pg_numeric_in(p0: *mut c_char) -> u64 => {
        pg::DirectFunctionCall3Coll(Some(pg::numeric_in), 0, pg::PointerGetDatum(p0), 0, pg::Int32GetDatum(-1)) as u64
    };
    pub(crate) sift_crt_pg_epoch_hold(p0: *mut HostRel, p1: *mut HostMemCtx) -> u64 => {
        let h = pg::MemoryContextAlloc(p1.cast(), size_of::<R3EpochHold>()).cast::<R3EpochHold>();
        if !crate::crt::host::shm::sift_struct_epoch_enter(p0) {
            pg::pfree(h.cast());
            return 0;
        }
        (*h).loc = (*p0.cast::<pg::RelationData>()).rd_locator;
        (*h).cb = pg::MemoryContextCallback { func: Some(crt_epoch_hold_cb), arg: h.cast(), next: ptr::null_mut() };
        pg::MemoryContextRegisterResetCallback(p1.cast(), &raw mut (*h).cb);
        1
    };
    pub(crate) sift_crt_pg_unapplied(p0: *mut HostRel, u0: u64) -> u64 => {
        let ops = sift_pg_table::am::router::sift_tbl_ops_of_major(u0 as u16);
        u64::from(!ops.is_null() && (*ops).options_unapplied.is_some_and(|f| f(p0.as_ref())))
    };
    pub(crate) sift_crt_pg_worker_ok(index: *mut HostRel, job: i32, start: i64) -> () => {
        let now = pg::GetCurrentTimestamp();
        let ms = ((now - start) / 1000).clamp(0, i64::from(u32::MAX)) as u32;
        let mut note = SiftWorkerSuccess { at: now, ms, job: job as u16 };
        sift_pg_f1::store::directory_exports::sift_meta_update(index, stamp_worker_success, (&raw mut note).cast());
    };
    pub(crate) sift_crt_pg_update_reads(p0: *mut HostRel, p1: *mut u8, p2: *mut SiftMetaReads, i0: i64) -> () => {
        let mut st = CrtReads { items: p1.cast(), count: i0 as c_int, scans: p2 };
        sift_pg_f1::store::directory_exports::sift_meta_update(p0, apply_reads, (&raw mut st).cast());
    };
    pub(crate) sift_crt_pg_register_worker(p0: *mut c_char, p1: *mut c_char, p2: *mut u8, u0: u64, u1: u64) -> u64 => {
        let mut bw = pg::BackgroundWorker::new_zeroed();
        bw.bgw_flags = (pg::BGWORKER_SHMEM_ACCESS | pg::BGWORKER_BACKEND_DATABASE_CONNECTION) as c_int;
        bw.bgw_start_time = pg::BgWorkerStartTime::BgWorkerStart_RecoveryFinished;
        bw.bgw_restart_time = pg::BGW_NEVER_RESTART as c_int;
        let write_cstr = |dst: &mut [c_char], s: &str| {
            let bytes = s.as_bytes();
            let n = bytes.len().min(dst.len().saturating_sub(1));
            for (d, &b) in dst[..n].iter_mut().zip(&bytes[..n]) {
                *d = b as c_char;
            }
            dst[n] = 0;
        };
        write_cstr(&mut bw.bgw_library_name, "pg_sift");
        write_cstr(&mut bw.bgw_function_name, "sift_worker_main");
        write_cstr(&mut bw.bgw_name, &format!("sift {} {}", cstr_lossy(p0), cstr_lossy(p1)));
        write_cstr(&mut bw.bgw_type, &format!("sift {}", cstr_lossy(p0)));
        bw.bgw_main_arg = u0 as usize;
        if u1 > 0 && !p2.is_null() {
            let copy_len = (u1 as usize).min(bw.bgw_extra.len());
            sift_pg_base::guard::copy_opt(p2, bw.bgw_extra.as_mut_ptr().cast::<u8>(), copy_len);
        }
        crate::crt::host::misc::sift_bgw_stamp_build(Some(&mut bw));
        let mut h: *mut pg::BackgroundWorkerHandle = ptr::null_mut();
        u64::from(pg::RegisterDynamicBackgroundWorker(&raw mut bw, &raw mut h))
    };
}

pub(crate) fn sift_crt_pg_filter_build(p0: *mut c_char) -> Result<(), SiftError> {
    // SAFETY: `p0` is a NUL-terminated error message from the caller.
    Err(SiftError::corrupt_data(unsafe { cstr_lossy(p0) }.into_owned()))
}

sift_pg_base::pg_plain_fns! {
    pub(crate) sift_crt_pg_ctype_c(collid: u32) -> bool => sift_pg_sys::version::ctype_is_c(collid);
    pub(crate) sift_crt_pg_meta_size() -> u64 => SIFT_META_BASE_SIZE as u64;
    pub(crate) sift_crt_pg_module_version() -> *const c_char => c"6.0".as_ptr();
    pub(crate) sift_crt_pg_spin_init(p0: *const u8) -> u64 => { pg::SpinLockInit(p0.cast_mut().cast()); 0 };
    pub(crate) sift_crt_pg_dir_info(p0: *const SiftDirSnapshot, p1: *const u8) -> u64 => {
        let s = &*p0.cast::<CSiftDirSnapshot>();
        let meta = &*s.meta.as_ptr().cast::<MetaHead>();
        let hdr_sz = size_of::<CSiftDirSnapshot>();
        let segs = opt_slice(p0.cast::<u8>(), hdr_sz)[hdr_sz..].as_ptr();
        let o: [u64; 5] = [
            segs as usize as u64,
            (u64::from(s.nchain as u32) << 32) | u64::from(s.nsegs as u32),
            s.chain as usize as u64,
            (u64::from(meta.high_water) << 32) | u64::from(s.version),
            meta.next_gen,
        ];
        sift_pg_base::guard::copy_opt(o.as_ptr().cast::<u8>(), p1.cast_mut(), size_of_val(&o));
        0
    };
    pub(crate) sift_crt_pg_schema_column(p0: *const SiftStoreSchema, att: i16) -> *const u8 => {
        let s = &*p0.cast::<StoreSchemaHead>();
        if att > 0 && c_int::from(att) <= s.natts {
            let first = opt_slice(s.att_first, s.natts.max(0) as usize + 1)[att as usize];
            if first >= 0 {
                return ptr::from_ref(&(*s.leaves).cols()[first as usize]).cast();
            }
        }
        ptr::null()
    };
    pub(crate) sift_crt_pg_opfamily(p0: *const SiftStoreSchema, att: i16) -> u64 => {
        let s = &*p0.cast::<StoreSchemaHead>();
        u64::from(opt_slice(s.att_opfamily, s.natts.max(0) as usize + 1)[att as usize])
    };
}
