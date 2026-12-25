//! Rust orchestration and unified leaf adapters replacing `src/host_pg/sql_host.c`,
//! `src/host_pg/store_host.c`, and `src/host_pg/par_host.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_WRONG_OBJECT_TYPE, OP_DATUM_CSTR_TEXT,
    OP_DATUM_NUMERIC_IN, OP_DATUM_RESULT_ROW, OP_INSPECT_PREVENT_RO, OP_MCXT_CREATE_ALLOCSET,
    OP_REL_NBLOCKS, OP_SQL_ACTIVE_IDXS, OP_SQL_API_OPEN, OP_SQL_COLLECT_CANDS, OP_SQL_DER_BASE_OID,
    OP_SQL_DER_MAINT, OP_SQL_DER_STATUS, OP_SQL_DESC_EXTRACT, OP_SQL_FG_PACE_ENTER,
    OP_SQL_FG_PACE_PAY, OP_SQL_INSPECT_LW, OP_SQL_INSPECT_MAINT, OP_SQL_INSPECT_SPACE,
    OP_SQL_INSPECT_STATUS, OP_SQL_L0_BACKLOG_DUE, OP_SQL_LOCK_BUSY, OP_SQL_MAINT_F2_PROBE,
    OP_SQL_MAINT_TBL_ACL, OP_SQL_PARTS_RUN, OP_SQL_RELID_IS_DER, OP_SQL_STATUS_EMIT,
    OP_SQL_STATUS_GUARDED, OP_SQL_STATUS_PEEK_OPS, OP_SQL_TBL_OPTS_UNAPP, OP_SRF_INIT,
    Q_MCXT_DELETE, Q_MCXT_RESET, Q_SQL_API_CLOSE, Q_SQL_FG_PACE_LEAVE, Q_SQL_GET_AM_NAME,
    Q_SQL_NOTE_MAINT_OBS, Q_SQL_NOW_AND_WAL, Q_SQL_REL_AM, Q_SQL_REL_CLOSE_SHARE, crt_call, crt_q,
    crt_q_ptr, crt_ret_bool, crt_ret_ptr, crt_ret_u32, crt_ret_u64, crt_void, set_invariant,
    set_pg_err, sift_par_host_pfree, sift_r3_host_check_interrupts,
    sift_r3_host_recovery_in_progress, sift_r3_host_rel_name,
};
use crate::r3_core_ffi::meta_peek::{sift_rs_r3_meta_resolve_major, sift_rs_r3_meta_resolve_minor};
use crate::r3_core_ffi::misc::sift_shrink_block_name;
use crate::r3_core_ffi::{cstr_or_empty, pg_rs_call, st_try};
use crate::r3_csys_ffi::sql_api::{
    CApiRel, CApiSpace, CMaintainResult, sift_rs_api_check_desc, sift_rs_api_percent_str,
    sift_rs_api_ratio_str, sift_rs_index_format, sift_rs_maintain_exec, sift_rs_maintain_f2,
    sift_rs_maintain_status_name, sift_rs_parts_exec, sift_rs_space_exec,
};
use crate::r3_csys_ffi::sql_status::{
    CStatusCandidate, CStatusRow, ST_NCOLS, sift_rs_derived_lag, sift_rs_l0_backlog_due,
    sift_rs_status_one, sift_rs_status_row_unreadable, sift_rs_status_run,
    sift_rs_table_options_unapplied,
};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// =========================================================================
// 1. SQL Host Adapters & Direct C-ABI Entrypoints (`sql_host.c` -> Rust)
// =========================================================================

use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPTZOID};
const XIDOID: u32 = 28;
const REGCLASSOID: u32 = 2205;

pub(super) const MAINTAIN_TYPES: [u32; 7] = [
    BOOLOID, INT8OID, INT4OID, INT4OID, INT8OID, INT8OID, TEXTOID,
];
pub(super) const PART_TYPES: [u32; 14] = [
    INT8OID, INT8OID, INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, BOOLOID,
    BOOLOID, XIDOID, XIDOID, INT8OID,
];
pub(super) const SPACE_TYPES: [u32; 18] = [
    TEXTOID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT4OID,
    INT8OID,
    INT8OID,
    INT8OID,
    BOOLOID,
    TIMESTAMPTZOID,
    TEXTOID,
    INT8OID,
    INT8OID,
];
pub(super) const STATUS_TYPES: [u32; ST_NCOLS + 1] = [
    REGCLASSOID,
    REGCLASSOID,
    TEXTOID,
    INT2OID,
    INT2OID,
    TEXTOID,
    TEXTOID,
    BOOLOID,
    TEXTOID,
    INT8OID,
    INT8OID,
    INT8OID,
    NUMERICOID,
    INT8OID,
    INT8OID,
    NUMERICOID,
    NUMERICOID,
    NUMERICOID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT8OID,
    INT2OID,
    INT8OID,
    BOOLOID,
    TEXTOID,
    INT4OID,
    TIMESTAMPTZOID,
    TIMESTAMPTZOID,
    TEXTOID,
    BOOLOID,
    INT8OID,
    NUMERICOID,
    INT8OID,
    INT2OID,
    INT8OID,
    TEXTOID,
];

#[inline]
pub(crate) unsafe fn sift_sql_host_get_am_name(amoid: u32) -> *const c_char {
    unsafe {
        crt_q_ptr(
            Q_SQL_GET_AM_NAME,
            ptr::null(),
            ptr::null(),
            i64::from(amoid),
        )
        .cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_rel_am(rel: *mut c_void) -> u32 {
    unsafe { crt_q(Q_SQL_REL_AM, rel, ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_shrink_block_name(why: c_int) -> *const c_char {
    // Direct Rust-to-Rust call!
    sift_shrink_block_name(why as u32)
}

#[inline]
pub(crate) unsafe fn sift_sql_host_recovery_in_progress() -> bool {
    unsafe { sift_r3_host_recovery_in_progress() }
}

pub(crate) unsafe fn sift_sql_host_rel_nblocks(
    rel: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    st_try!(unsafe { crt_ret_u32(OP_REL_NBLOCKS, &[rel], &[], &[], &mut n, err) });
    unsafe { *out = i64::from(n) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_sql_host_inspect_space(
    r: *const CApiRel,
    sp: *mut CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_INSPECT_SPACE,
            &[r.cast_mut().cast(), sp.cast()],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_api_open(
    relid: u32,
    lock: c_int,
    out: *mut CApiRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_API_OPEN,
            &[out.cast()],
            &[u64::from(relid)],
            &[i64::from(lock)],
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_api_close(r: *mut CApiRel, lock: c_int) {
    unsafe {
        crt_q(Q_SQL_API_CLOSE, r.cast(), ptr::null(), i64::from(lock));
    }
}

pub(crate) unsafe fn sift_sql_host_resolve_format(
    rel: *mut c_void,
    major_out: *mut u16,
    minor_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // Direct Rust-to-Rust calls!
    st_try!(unsafe { sift_rs_r3_meta_resolve_major(rel, major_out, err) });
    unsafe { sift_rs_r3_meta_resolve_minor(rel, minor_out, err) }
}

pub(crate) unsafe fn sift_sql_host_inspect_long_words(
    r: *const CApiRel,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_SQL_INSPECT_LW,
            &[r.cast_mut().cast()],
            &[],
            &[],
            out,
            err,
        )
    }
}

unsafe fn cstr_to_datum(
    op: u32,
    s: *const c_char,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    st_try!(unsafe { crt_ret_u64(op, &[s.cast_mut().cast()], &[], &[], &mut d, err) });
    unsafe { *out = d as usize };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_sql_host_text_datum(
    s: *const c_char,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { cstr_to_datum(OP_DATUM_CSTR_TEXT, s, out, err) }
}

pub(crate) unsafe fn sift_sql_host_percent_datum(
    part: u64,
    whole: u64,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = [0 as c_char; 64];
    unsafe { sift_rs_api_percent_str(part, whole, buf.as_mut_ptr(), buf.len()) };
    unsafe { cstr_to_datum(OP_DATUM_NUMERIC_IN, buf.as_ptr(), out, err) }
}

pub(crate) unsafe fn sift_sql_host_ratio_datum(
    num: u64,
    den: u64,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = [0 as c_char; 64];
    unsafe { sift_rs_api_ratio_str(num, den, buf.as_mut_ptr(), buf.len()) };
    unsafe { cstr_to_datum(OP_DATUM_NUMERIC_IN, buf.as_ptr(), out, err) }
}

pub(crate) unsafe fn sift_sql_host_parts_run(
    r: *const CApiRel,
    row: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_SQL_PARTS_RUN, &[r.cast_mut().cast(), row], &[], &[], err) }
}

pub(crate) unsafe fn sift_sql_host_raise_bm25_no_parts(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let name = unsafe { cstr_or_empty(sift_r3_host_rel_name(rel)) };
    let msg = format!("\"{name}\" is a sift index, which has segments, not parts");
    unsafe {
        set_pg_err(
            err,
            ERRCODE_WRONG_OBJECT_TYPE,
            &msg,
            None,
            Some("Use sift.segments."),
        )
    }
}

pub(crate) unsafe fn sift_sql_host_maintain_f2_probe(
    relid: u32,
    out_can_promote: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_SQL_MAINT_F2_PROBE,
            &[],
            &[u64::from(relid)],
            &[],
            out_can_promote,
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_prevent_ro_or_recovery(
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_INSPECT_PREVENT_RO,
            &[what.cast_mut().cast()],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_inspect_maintain(
    r: *const CApiRel,
    res: *mut CMaintainResult,
    force: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_INSPECT_MAINT,
            &[r.cast_mut().cast(), res.cast()],
            &[u64::from(force)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_maintain_fg_pace_enter(
    relid: u32,
    out_paced: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_SQL_FG_PACE_ENTER,
            &[],
            &[u64::from(relid)],
            &[],
            out_paced,
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_maintain_fg_pace_pay(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crt_void(OP_SQL_FG_PACE_PAY, &[], &[], &[], err) }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_maintain_fg_pace_leave() {
    unsafe {
        crt_q(Q_SQL_FG_PACE_LEAVE, ptr::null(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_sql_host_relid_is_derived(
    relid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_bool(OP_SQL_RELID_IS_DER, &[], &[u64::from(relid)], &[], out, err) }
}

pub(crate) unsafe fn sift_sql_host_derived_maintain(
    relid: u32,
    res: *mut CMaintainResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_DER_MAINT,
            &[res.cast()],
            &[u64::from(relid)],
            &[],
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_now_and_wal(now_out: *mut i64, wal_out: *mut u64) {
    unsafe {
        crt_q(Q_SQL_NOW_AND_WAL, now_out.cast(), wal_out.cast(), 0);
    }
}

#[repr(C)]
struct CNoteMaintObs {
    relid: u32,
    eff_step: u32,
    start_ts: i64,
    wal_delta: u64,
    duration_ms: u64,
    res: *const CMaintainResult,
}

pub(crate) unsafe fn sift_sql_host_note_maintain_obs(
    relid: u32,
    start_ts: i64,
    wal_delta: u64,
    duration_ms: u64,
    res: *const CMaintainResult,
    eff_step: u32,
) {
    let args = CNoteMaintObs {
        relid,
        eff_step,
        start_ts,
        wal_delta,
        duration_ms,
        res,
    };
    unsafe {
        crt_q(
            Q_SQL_NOTE_MAINT_OBS,
            (&raw const args).cast(),
            ptr::null(),
            0,
        );
    }
}

pub(crate) unsafe fn sift_sql_host_may_inspect(
    relid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { super::sql_misc::may_inspect_inner(relid, err) } {
        Ok(v) => {
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_sql_host_try_open_listed(
    relid: u32,
    out_rel: *mut *mut c_void,
    out_busy: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_rel = ptr::null_mut();
        *out_busy = false;
        // AccessShareLock == 1 in PostgreSQL
        crt_ret_ptr(
            super::OP_INSPECT_TRY_OPEN_LIST,
            &[out_busy.cast()],
            &[u64::from(relid)],
            &[1],
            out_rel,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_relation_close_share(rel: *mut c_void) {
    unsafe {
        crt_q(Q_SQL_REL_CLOSE_SHARE, rel, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_sql_host_status_peek_and_ops(
    r: *mut CApiRel,
    compat_out: *mut bool,
    quar_flag_out: *mut bool,
    quar_reason_out: *mut *const c_char,
    inspect_note_out: *mut *const c_char,
    scope_journal_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_SQL_STATUS_PEEK_OPS, &[r.cast()], &[], &[], err) } {
        Ok(a) => {
            unsafe {
                *compat_out = a.u[0] != 0;
                *quar_flag_out = a.u[1] != 0;
                *quar_reason_out = a.p[1].cast();
                *inspect_note_out = a.p[2].cast();
                *scope_journal_out = a.u[2] != 0;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_sql_host_derived_base_oid(
    heap: *mut c_void,
    relid: u32,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_u32(
            OP_SQL_DER_BASE_OID,
            &[heap],
            &[u64::from(relid)],
            &[],
            out_oid,
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_derived_status(
    row: *mut CStatusRow,
    heap: *mut c_void,
    base: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_DER_STATUS,
            &[row.cast(), heap, base, rel],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_inspect_status(
    row: *mut CStatusRow,
    r: *const CApiRel,
    sp: *const CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_INSPECT_STATUS,
            &[row.cast(), r.cast_mut().cast(), sp.cast_mut().cast()],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_status_collect_candidates(
    has_relid: bool,
    relid: u32,
    out_ptr: *mut *mut CStatusCandidate,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crt_call(
            OP_SQL_COLLECT_CANDS,
            &[],
            &[u64::from(has_relid), u64::from(relid)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *out_ptr = a.p[0].cast();
                *out_n = a.u[0] as usize;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_sql_host_status_active_indexes(
    out_oids: *mut *mut u32,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_SQL_ACTIVE_IDXS, &[], &[], &[], err) } {
        Ok(a) => {
            unsafe {
                *out_oids = a.p[0].cast();
                *out_n = a.u[0] as usize;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_free_c_buf(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { sift_par_host_pfree(ptr) };
    }
}

pub(crate) unsafe extern "C" fn sift_crt_status_one(
    cand: *const CStatusCandidate,
    row: *mut CStatusRow,
    out_emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_status_one(cand, row, out_emit, err) }
}

pub(crate) unsafe extern "C" fn sift_crt_status_row_unreadable(
    row: *mut CStatusRow,
    cand: *const CStatusCandidate,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_status_row_unreadable(row, cand, msg, err) }
}

pub(crate) unsafe fn sift_sql_host_status_guarded(
    cand: *const CStatusCandidate,
    row: *mut CStatusRow,
    scratch: *mut c_void,
    out_emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_SQL_STATUS_GUARDED,
            &[cand.cast_mut().cast(), row.cast(), scratch],
            &[],
            &[],
            out_emit,
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_status_emit_row(
    rsi: *mut c_void,
    row: *const CStatusRow,
    with_health: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_SQL_STATUS_EMIT,
            &[rsi, row.cast_mut().cast()],
            &[u64::from(with_health)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_scratch_create(
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_ptr(
            OP_MCXT_CREATE_ALLOCSET,
            &[ptr::null_mut(), name.cast_mut().cast()],
            &[],
            &[],
            out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_scratch_reset(cx: *mut c_void) {
    unsafe {
        crt_q(Q_MCXT_RESET, cx, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_scratch_delete(cx: *mut c_void) {
    unsafe {
        crt_q(Q_MCXT_DELETE, cx, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_sql_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}

pub(crate) unsafe fn sift_sql_host_table_options_unapplied_rel(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_bool(OP_SQL_TBL_OPTS_UNAPP, &[rel], &[], &[], out, err) }
}

pub(crate) unsafe fn sift_sql_host_l0_backlog_due_rel(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_bool(OP_SQL_L0_BACKLOG_DUE, &[rel], &[], &[], out, err) }
}

// ---- SQL public C-ABI entrypoints ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_open(relid: u32, lock: c_int) -> CApiRel {
    let mut out = CApiRel::default();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_sql_host_api_open(relid, lock, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_close(r: *mut CApiRel, lock: c_int) {
    unsafe { sift_sql_host_api_close(r, lock) };
}

pub(super) unsafe fn check_desc_inner(
    desc: *mut c_void,
    types: &[u32],
    nmin: c_int,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut actual = [0u32; ST_NCOLS + 8];
    let mut natts = 0i32;
    match unsafe {
        crt_call(
            OP_SQL_DESC_EXTRACT,
            &[desc, actual.as_mut_ptr().cast()],
            &[actual.len() as u64],
            &[],
            err,
        )
    } {
        Ok(a) => natts = a.i[0] as i32,
        Err(st) => return st,
    }
    if (natts as usize) <= actual.len()
        && unsafe { sift_rs_api_check_desc(natts, actual.as_ptr(), types.as_ptr(), nmin, ncols) }
    {
        return SiftStatus::Ok;
    }
    let msg = format!(
        "the SQL declaration of this pg_sift function does not match the library (a result row of {natts} columns, the library writes {ncols})"
    );
    unsafe {
        set_pg_err(
            err,
            ERRCODE_OBJECT_NOT_IN_PREREQ,
            &msg,
            None,
            Some("Run ALTER EXTENSION pg_sift UPDATE in this database."),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_check_desc(
    desc: *mut c_void,
    types: *const u32,
    nmin: c_int,
    ncols: c_int,
) {
    unsafe {
        let slice = core::slice::from_raw_parts(types, ncols.max(0) as usize);
        pg_rs_call(ptr::null_mut(), |eb| {
            check_desc_inner(desc, slice, nmin, ncols, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_percent(part: u64, whole: u64) -> usize {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            sift_sql_host_percent_datum(part, whole, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_api_ratio(num: u64, den: u64) -> usize {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            sift_sql_host_ratio_datum(num, den, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inspect_lock_busy(tag: *const c_void, mode: c_int) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crt_ret_bool(
                OP_SQL_LOCK_BUSY,
                &[tag.cast_mut()],
                &[],
                &[i64::from(mode)],
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inspect_maintain_table_acl(rel: *mut c_void) {
    unsafe {
        pg_rs_call(rel, |eb| {
            crt_void(OP_SQL_MAINT_TBL_ACL, &[rel], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maintain_f2(
    relid: u32,
    what: *const c_char,
    force: bool,
    promoted: *mut i32,
    merged: *mut i32,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_maintain_f2(relid, what, force, promoted, merged, out, eb)
        })
    }
}

// ---- SQL SRF orchestration entrypoints (invoked from thin PG_FUNCTION_INFO_V1 in core_rt_pg.c) ----

pub(crate) use super::sql_entry::*;
