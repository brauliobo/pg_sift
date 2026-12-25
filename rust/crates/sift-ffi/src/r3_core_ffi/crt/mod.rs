//! Unified PostgreSQL leaf dispatcher and Rust runtime orchestration replacing
//! the 15 `src/host_pg/` core-runtime, SHM, IO, SQL, store, par, and hybrid
//! driver C files.
//!
//! Every PG-throwing C-API call crosses `sift_crt_leaf_op` under a single
//! `SIFT_HOST_TRY`/`SIFT_HOST_CATCH` frame so `siglongjmp` never unwinds across
//! Rust stack frames. Non-throwing PG struct/macro queries cross
//! `sift_crt_leaf_query`.

pub mod cache_prog;
pub(crate) mod cb_hooks;
pub(crate) mod cb_sql;
pub(crate) mod hybrid_driver;
pub(crate) mod io_meta;
pub(crate) mod io_reader;
pub(crate) mod io_stream;
pub(crate) mod leaf_op;
pub(crate) mod leaf_op_ext;
pub(crate) mod leaf_op_io;
pub(crate) mod leaf_op_par;
pub(crate) mod leaf_op_rt;
pub(crate) mod leaf_op_sql;
pub(crate) mod leaf_q;
pub(crate) mod leaf_q_ext;
pub(crate) mod leaf_q_rt;
pub(crate) mod leaf_q_sql;
pub(crate) mod misc_host;
pub(crate) mod opcodes;
pub(crate) mod par_host;
pub(crate) mod pg_syms;
pub(crate) mod prog_sql;
pub(crate) mod prog_sql_emit;
pub(crate) mod prog_sql_rows;
pub(crate) mod runtime;
pub(crate) mod runtime_ext;
pub(crate) mod shm_budget_host;
pub(crate) mod shm_host;
pub(crate) mod sql_entry;
pub(crate) mod sql_host;
pub(crate) mod sql_misc;
pub(crate) mod store_host;
pub(crate) mod worker_par;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{
    SIFT_RS_ERR_DETAIL_CAP, SIFT_RS_ERR_HINT_CAP, SIFT_RS_ERR_MSG_CAP, SiftErrBuf, SiftStatus,
};

use super::{copy_cstr_u8, set_err};

/// Unified argument carrier for `sift_crt_leaf_op` (`src/host_pg/core_rt_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCrtLeafArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 4],
    pub ret: u64,
}

impl Default for SiftCrtLeafArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 6],
            i: [0; 4],
            ret: 0,
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_crt_leaf_op(
        op: u32,
        a: *mut SiftCrtLeafArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_crt_leaf_query(
        op: u32,
        p0: *const c_void,
        p1: *const c_void,
        i0: i64,
    ) -> u64;

    // Preserved cross-module PG leaf symbols (also imported by sibling crates/modules).
    pub(crate) fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
    pub(crate) fn sift_r3_host_rel_oid(rel: *mut c_void) -> u32;
    pub(crate) fn sift_r3_host_now_us() -> i64;
    pub(crate) fn sift_r3_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_r3_host_alloc_exact_cx(
        parent: *mut c_void,
        name: *const c_char,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_host_cache_create_child(
        parent: *mut c_void,
        name: *const c_char,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize;
    pub(crate) fn sift_r3_host_mcxt_chunk_ctx(ptr: *mut c_void) -> *mut c_void;
    pub(crate) fn sift_r3_host_read_next_fxid() -> u64;
    pub(crate) fn sift_r3_host_recovery_in_progress() -> bool;
    pub(crate) fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool);
    pub(crate) fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    pub(crate) fn sift_shm_host_spin_lock(lock: *mut c_void);
    pub(crate) fn sift_shm_host_spin_unlock(lock: *mut c_void);
    pub(crate) fn sift_shm_host_dsa_addr(area: *mut c_void, dp: u64) -> *mut c_void;
    pub(crate) fn sift_shm_host_dsa_alloc_nooom(area: *mut c_void, bytes: usize) -> u64;
    pub(crate) fn sift_shm_host_dsa_alloc_zero_nooom(area: *mut c_void, bytes: usize) -> u64;
    pub(crate) fn sift_shm_host_dsa_free(area: *mut c_void, dp: u64);
    pub(crate) fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
    pub(crate) fn sift_par_host_pfree(p: *mut c_void);
    pub(crate) fn sift_fc_host_my_pid() -> i32;
}

/// Encodes a 5-character PostgreSQL SQLSTATE (`MAKE_SQLSTATE`).
#[inline]
pub(crate) const fn pg_sqlstate(code: &[u8; 5]) -> u32 {
    (((code[0].wrapping_sub(b'0')) & 0x3F) as u32)
        + ((((code[1].wrapping_sub(b'0')) & 0x3F) as u32) << 6)
        + ((((code[2].wrapping_sub(b'0')) & 0x3F) as u32) << 12)
        + ((((code[3].wrapping_sub(b'0')) & 0x3F) as u32) << 18)
        + ((((code[4].wrapping_sub(b'0')) & 0x3F) as u32) << 24)
}

pub(crate) const ERRCODE_WRONG_OBJECT_TYPE: u32 = pg_sqlstate(b"42809");
pub(crate) const ERRCODE_INSUFFICIENT_PRIVILEGE: u32 = pg_sqlstate(b"42501");
pub(crate) const ERRCODE_OBJECT_NOT_IN_PREREQ: u32 = pg_sqlstate(b"55000");
pub(crate) const ERRCODE_FEATURE_NOT_SUPPORTED: u32 = pg_sqlstate(b"0A000");
pub(crate) const ERRCODE_INVALID_PARAM: u32 = pg_sqlstate(b"22023");
pub(crate) const ERRCODE_NULL_NOT_ALLOWED: u32 = pg_sqlstate(b"22004");
pub(crate) const ERRCODE_UNDEFINED_TABLE: u32 = pg_sqlstate(b"42P01");
pub(crate) const ERRCODE_UNDEFINED_FUNCTION: u32 = pg_sqlstate(b"42883");
pub(crate) const ERRCODE_TRIGGER_VIOLATED: u32 = pg_sqlstate(b"39P01");
pub(crate) const ERRCODE_PROGRAM_LIMIT_EXCEEDED: u32 = pg_sqlstate(b"54000");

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

#[inline]
pub(crate) unsafe fn leaf_sub(
    c_op: u32,
    sub: i64,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    a.i[0] = sub;
    // SAFETY: dispatches compacted sub-opcode through `sift_crt_leaf_op`.
    unsafe { sift_crt_leaf_op(c_op, a, err) }
}

#[inline]
pub(crate) unsafe fn leaf_sub_shift(
    c_op: u32,
    sub: i64,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    a.i[1] = a.i[0];
    a.i[0] = sub;
    // SAFETY: dispatches compacted sub-opcode preserving `i[0]` in `i[1]`.
    unsafe { sift_crt_leaf_op(c_op, a, err) }
}

pub(crate) unsafe fn leaf_open_rel(
    sub: i64,
    relid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa = SiftCrtLeafArgs::default();
    oa.i[0] = sub;
    oa.u[0] = u64::from(relid);
    oa.i[1] = i64::from(lock);
    // SAFETY: opens relation via compacted `case 205` under `SIFT_HOST_TRY`.
    let st = unsafe { sift_crt_leaf_op(205, &mut oa, err) };
    if st == SiftStatus::Ok {
        Ok(oa.ret as usize as *mut c_void)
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
    let mut pa = SiftCrtLeafArgs::default();
    pa.i[0] = 0;
    pa.u[0] = bytes as u64;
    // SAFETY: allocates via `case 4` and copies `bytes`.
    let st = unsafe { sift_crt_leaf_op(4, &mut pa, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let dst = pa.ret as usize as *mut u8;
    // SAFETY: `dst` has `bytes` writable bytes and `src` has `bytes` readable bytes.
    unsafe { ptr::copy_nonoverlapping(src, dst, bytes) };
    Ok(dst.cast())
}

pub(crate) unsafe fn crt_create_mcxt(
    op: u32,
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: creates PG MemoryContext under `pg_rs_call_out`.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crt_ret_ptr(op, &[parent, name.cast_mut().cast()], &[], &[], out, eb)
        })
    }
}

pub(crate) unsafe fn crt_put_srf_row(
    rsi: *mut c_void,
    vals: &[usize],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `tuplestore_putvalues` via `OP_TUPLESTORE_PUT`.
    unsafe {
        crt_void(
            OP_TUPLESTORE_PUT,
            &[
                rsi,
                vals.as_ptr().cast_mut().cast(),
                nulls.as_ptr().cast_mut().cast(),
            ],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn crt_pg_void3(op: u32, p0: *mut c_void, p1: *const c_char, p2: *const c_char) {
    // SAFETY: invokes 3-pointer throwing leaf op under `pg_rs_call`.
    unsafe {
        super::pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                op,
                &[p0, p1.cast_mut().cast(), p2.cast_mut().cast()],
                &[],
                &[],
                eb,
            )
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

// ---- Unified ergonomic leaf call helpers ----

#[inline]
pub(crate) unsafe fn crt_call(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> Result<SiftCrtLeafArgs, SiftStatus> {
    let mut a = SiftCrtLeafArgs::default();
    for (idx, &v) in p.iter().enumerate() {
        a.p[idx] = v;
    }
    for (idx, &v) in u.iter().enumerate() {
        a.u[idx] = v;
    }
    for (idx, &v) in i.iter().enumerate() {
        a.i[idx] = v;
    }
    // SAFETY: dispatches through Rust leaf adapters to `sift_crt_leaf_op` under `SIFT_HOST_TRY`.
    let st = if op < OP_EXT_BASE {
        unsafe { leaf_op::dispatch_op_part1(op, &mut a, err) }
    } else {
        unsafe { leaf_op_ext::dispatch_op_part2(op, &mut a, err) }
    };
    if st == SiftStatus::Ok { Ok(a) } else { Err(st) }
}

#[inline]
pub(crate) unsafe fn crt_void(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `crt_call`.
    match unsafe { crt_call(op, p, u, i, err) } {
        Ok(_) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn crt_ret_ptr(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `crt_call` and writes valid `out`.
    match unsafe { crt_call(op, p, u, i, err) } {
        Ok(a) => {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is valid and writable.
                unsafe { *out = a.ret as usize as *mut c_void };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn crt_ret_bool(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `crt_call` and writes valid `out`.
    match unsafe { crt_call(op, p, u, i, err) } {
        Ok(a) => {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is valid and writable.
                unsafe { *out = a.ret != 0 };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn crt_ret_u32(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `crt_call` and writes valid `out`.
    match unsafe { crt_call(op, p, u, i, err) } {
        Ok(a) => {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is valid and writable.
                unsafe { *out = a.ret as u32 };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn crt_ret_i32(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `crt_call` and writes valid `out`.
    match unsafe { crt_call(op, p, u, i, err) } {
        Ok(a) => {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is valid and writable.
                unsafe { *out = a.ret as c_int };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn crt_ret_u64(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `crt_call` and writes valid `out`.
    match unsafe { crt_call(op, p, u, i, err) } {
        Ok(a) => {
            if !out.is_null() {
                // SAFETY: caller guarantees `out` is valid and writable.
                unsafe { *out = a.ret };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn crt_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: dispatches non-throwing PG queries via direct symbols or `sift_crt_leaf_query`.
    if op < Q_EXT_BASE {
        unsafe { leaf_q::dispatch_q_part1(op, p0, p1, i0) }
    } else {
        unsafe { leaf_q_ext::dispatch_q_part2(op, p0, p1, i0) }
    }
}

#[inline]
pub(crate) unsafe fn crt_q_bool(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> bool {
    // SAFETY: forwards to `crt_q`.
    unsafe { crt_q(op, p0, p1, i0) != 0 }
}

#[inline]
pub(crate) unsafe fn crt_q_ptr(
    op: u32,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> *mut c_void {
    // SAFETY: forwards to `crt_q`.
    unsafe { crt_q(op, p0, p1, i0) as usize as *mut c_void }
}

pub(crate) use opcodes::*;
