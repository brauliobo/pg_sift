pub mod cache_prog;
pub(crate) mod cb_hooks;
pub(crate) mod cb_sql;
pub mod hybrid_driver;
pub mod io_meta;
pub mod io_reader;
pub mod io_stream;
pub(crate) mod leaf_actions;
pub(crate) mod leaf_op;
pub(crate) mod leaf_op_io;
pub(crate) mod leaf_op_par;
pub(crate) mod leaf_op_rt;
pub(crate) mod leaf_op_sql;
pub(crate) mod leaf_q;
pub(crate) mod leaf_q_rt;
pub(crate) mod leaf_q_sql;
pub(crate) mod leaf_queries;
pub mod memory_transactions;
pub mod misc_host;
pub mod par_host;
mod pg;
pub mod pg_syms;
pub(crate) mod prog_sql;
pub mod prog_sql_emit;
pub(crate) mod prog_sql_rows;
pub mod runtime;
pub use memory_transactions as runtime_ext;
pub mod shm_budget_host;
pub mod shm_host;
pub(crate) mod sql_entry;
pub mod sql_host;
pub mod sql_misc;
pub mod store_host;
pub mod worker_par;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::set_err;

trait CastPtrExt {
    fn cast_ptr<T>(self) -> *mut T;
}

impl CastPtrExt for u64 {
    fn cast_ptr<T>(self) -> *mut T {
        self as usize as *mut T
    }
}

pub(crate) use crate::abi::consts::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_NULL_NOT_ALLOWED, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
    ERRCODE_TRIGGER_VIOLATED, ERRCODE_UNDEFINED_TABLE, ERRCODE_WRONG_OBJECT_TYPE, pg_sqlstate,
};
pub(crate) use crate::pg::externs::{
    sift_par_host_pfree, sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts,
    sift_r3_host_now_us, sift_r3_host_recovery_in_progress, sift_r3_host_rel_name,
    sift_r3_host_rel_oid, sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq,
    sift_shm_host_lwlock_rel, sift_shm_host_spin_lock, sift_shm_host_spin_unlock,
};

pub(crate) use crate::pg::externs::sift_fc_host_my_pid;

pub(crate) use crate::common::ERRCODE_OBJECT_NOT_IN_PREREQ;
pub(crate) const ERRCODE_INVALID_PARAM: u32 = crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE;

/// Populates `err` with a specific PostgreSQL SQLSTATE so `sift_pg_raise_status`
/// emits `ereport(ERROR, errcode(sqlstate), ...)` after unwinding Rust locals.
///
/// # Safety
/// `err` must be null or point to a valid writable `SiftErrBuf`.
pub(crate) unsafe fn set_pg_err(
    err: *mut SiftErrBuf,
    sqlstate: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftStatus {
    // SAFETY: delegates buffer copy to `set_err` and stamps SQLSTATE into `arg0`.
    let st = unsafe { set_err(err, SiftStatus::ErrHostPropagate, msg, detail, hint) };
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.arg0 = sqlstate;
    }
    st
}

pub(crate) unsafe fn open_relation(
    relid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa_ret: u64 = 0;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(lock);

    let st = unsafe { pg::sift_crt_pg_open_relation(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(oa_ret as usize as *mut c_void)
    } else {
        Err(st)
    }
}

pub(crate) unsafe fn open_table(
    relid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa_ret: u64 = 0;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(lock);

    let st = unsafe { pg::sift_crt_pg_open_table(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(oa_ret as usize as *mut c_void)
    } else {
        Err(st)
    }
}

pub(crate) unsafe fn palloc_copy_bytes(
    src: *const u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if bytes == 0 {
        return Ok(ptr::null_mut());
    }
    let pa_p0: *mut c_void = core::ptr::null_mut();
    let mut pa_ret: u64 = 0;
    let pa_u0: u64 = bytes as u64;

    let st = unsafe { pg::sift_crt_pg_alloc(pa_p0, pa_u0, &mut pa_ret, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let dst = pa_ret as usize as *mut u8;
    // SAFETY: `dst` has `bytes` writable bytes and `src` has `bytes` readable bytes.
    unsafe { ptr::copy_nonoverlapping(src, dst, bytes) };
    Ok(dst.cast())
}

pub(crate) unsafe fn crt_create_mcxt_mcxt_create_cache_in(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: creates PG MemoryContext under `pg_rs_call_out`.
    unsafe {
        sift_pg_f2_storage::storage::common::pg_rs_call_out(
            ptr::null_mut(),
            ptr::null_mut(),
            |out, eb| {
                return_value(out, |result| {
                    pg::sift_crt_pg_create_cache_child(parent, name.cast_mut().cast(), result, eb)
                })
            },
        )
    }
}
pub(crate) unsafe fn crt_create_mcxt_mcxt_create_allocset(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: creates PG MemoryContext under `pg_rs_call_out`.
    unsafe {
        sift_pg_f2_storage::storage::common::pg_rs_call_out(
            ptr::null_mut(),
            ptr::null_mut(),
            |out, eb| {
                return_value(out, |result| {
                    pg::sift_crt_pg_create_allocset(parent, name.cast_mut().cast(), result, eb)
                })
            },
        )
    }
}
pub(crate) unsafe fn crt_create_mcxt_mcxt_create_gen(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: creates PG MemoryContext under `pg_rs_call_out`.
    unsafe {
        sift_pg_f2_storage::storage::common::pg_rs_call_out(
            ptr::null_mut(),
            ptr::null_mut(),
            |out, eb| {
                return_value(out, |result| {
                    pg::sift_crt_pg_create_generation(parent, name.cast_mut().cast(), result, eb)
                })
            },
        )
    }
}

pub(crate) unsafe fn crt_put_srf_row(
    rsi: *mut c_void,
    vals: &[usize],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi,
            vals.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
}

pub(crate) unsafe fn crt_pg_void3_inspect_cat_trig_chk(
    p0: *mut c_void,
    p1: *const c_char,
    p2: *const c_char,
) {
    unsafe {
        super::pg_rs_call(ptr::null_mut(), |eb| {
            leaf_actions::inspect_cat_trig_chk(p0, p1.cast_mut().cast(), p2.cast_mut().cast(), eb)
        });
    }
}
pub(crate) unsafe fn crt_pg_void3_explain_prop_text(
    p0: *mut c_void,
    p1: *const c_char,
    p2: *const c_char,
) {
    unsafe {
        super::pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_explain_text(p0, p1.cast_mut().cast(), p2.cast_mut().cast(), eb)
        });
    }
}

/// Sets a `SIFT_STATUS_ERR_INVARIANT` error in `err`.
///
/// # Safety
/// `err` must be null or point to a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn set_invariant(err: *mut SiftErrBuf, msg: &str) -> SiftStatus {
    // SAFETY: forwards validated `err`.
    unsafe { set_err(err, SiftStatus::ErrInvariant, msg, None, None) }
}

pub(crate) trait LeafResult {
    fn from_word(word: u64) -> Self;
}

impl<T> LeafResult for *const T {
    fn from_word(word: u64) -> Self {
        word.cast_ptr()
    }
}
impl<T> LeafResult for *mut T {
    fn from_word(word: u64) -> Self {
        word.cast_ptr()
    }
}

impl LeafResult for bool {
    fn from_word(word: u64) -> Self {
        word != 0
    }
}

impl LeafResult for u32 {
    fn from_word(word: u64) -> Self {
        word as u32
    }
}

impl LeafResult for c_int {
    fn from_word(word: u64) -> Self {
        word as c_int
    }
}

impl LeafResult for u64 {
    fn from_word(word: u64) -> Self {
        word
    }
}

unsafe fn return_value<T: LeafResult>(
    out: *mut T,
    call: impl FnOnce(&mut u64) -> SiftStatus,
) -> SiftStatus {
    let mut value = 0;
    let status = call(&mut value);
    if status == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = T::from_word(value) }
    }
    status
}

fn outputs<T: Default>(call: impl FnOnce(&mut T) -> SiftStatus) -> Result<T, SiftStatus> {
    let mut result = T::default();
    match call(&mut result) {
        SiftStatus::Ok => Ok(result),
        st => Err(st),
    }
}
