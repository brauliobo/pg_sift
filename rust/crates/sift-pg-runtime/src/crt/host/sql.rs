//! Rust orchestration and unified leaf adapters replacing `src/host_pg/sql_host.c`,
//! `src/host_pg/store_host.c`, and `src/host_pg/par_host.c`.

use crate::crt::host::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::crt::host::ERRCODE_OBJECT_NOT_IN_PREREQ;
use crate::crt::host::ERRCODE_WRONG_OBJECT_TYPE;
use crate::crt::host::set_pg_err;
use crate::crt::host::sift_par_host_pfree;
use crate::crt::host::sift_r3_host_check_interrupts;
use crate::crt::host::sift_r3_host_recovery_in_progress;
use crate::crt::host::sift_r3_host_rel_name;
use crate::crt::meta_peek::{sift_rs_r3_meta_resolve_major, sift_rs_r3_meta_resolve_minor};
use crate::crt::misc::sift_shrink_block_name;
use crate::crt::{cstr_or_empty, pg_rs_call};
use crate::csys::sql_api::{
    CApiRel, CApiSpace, CMaintainResult, sift_rs_api_check_desc, sift_rs_api_percent_str,
    sift_rs_api_ratio_str, sift_rs_maintain_f2,
};
use crate::csys::sql_status::{
    CStatusCandidate, CStatusResult, ST_NCOLS, sift_rs_status_one, sift_rs_status_row_unreadable,
};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// =========================================================================
// 1. SQL Host Adapters & Direct C-ABI Entrypoints (`sql_host.c` -> Rust)
// =========================================================================

use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPTZOID};
const XIDOID: u32 = 28;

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
pub(crate) fn sift_sql_host_get_am_name(amoid: u32) -> *const c_char {
    unsafe {
        ((crate::crt::host::pg_syms::get_am_name((i64::from(amoid)) as u32) as usize as u64)
            as usize as *mut c_void)
            .cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_rel_am(rel: *mut HostRel) -> u32 {
    unsafe { crate::crt::host::leaf::q_sql::sql_rel_am(rel.cast()) as u32 }
}

#[inline]
pub(crate) fn sift_sql_host_shrink_block_name(why: c_int) -> *const c_char {
    // Direct Rust-to-Rust call!
    sift_shrink_block_name(why as u32)
}

#[inline]
pub(crate) fn sift_sql_host_recovery_in_progress() -> bool {
    unsafe { sift_r3_host_recovery_in_progress() }
}

pub(crate) unsafe fn sift_sql_host_rel_nblocks(
    rel: *mut HostRel,
    out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    st_try!(unsafe {
        crate::crt::host::return_value(&mut n, |result| {
            pg::sift_crt_pg_nblocks(rel.cast(), result, err)
        })
    });
    *out = i64::from(n);
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_sql_host_inspect_space(
    r: *const CApiRel,
    sp: *mut CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_sql::sql_inspect_space(r.cast_mut().cast(), sp.cast(), err)
    }
}

pub(crate) unsafe fn sift_sql_host_api_open(
    relid: u32,
    lock: c_int,
    out: *mut CApiRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_sql::sql_api_open(
            out.cast(),
            u64::from(relid),
            i64::from(lock),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_api_close(r: *mut CApiRel, lock: c_int) {
    unsafe { crate::crt::host::leaf::q_sql::sql_api_close(r.cast(), i64::from(lock)) };
}

pub(crate) unsafe fn sift_sql_host_resolve_format(
    rel: *mut HostRel,
    major_out: &mut u16,
    minor_out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // Direct Rust-to-Rust calls!
    st_try!(unsafe { sift_rs_r3_meta_resolve_major(rel, major_out, err) });
    unsafe { sift_rs_r3_meta_resolve_minor(rel, minor_out, err) }
}

pub(crate) unsafe fn sift_sql_host_inspect_long_words(
    r: *const CApiRel,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_long_words(r.cast_mut().cast(), result, err)
        })
    }
}

unsafe fn cstr_to_datum_datum_numeric_in(
    s: *const c_char,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    st_try!(unsafe {
        crate::crt::host::return_value(&mut d, |result| {
            pg::sift_crt_pg_numeric_in(s.cast_mut().cast(), result, err)
        })
    });
    *out = d as usize;
    SiftStatus::Ok
}
unsafe fn cstr_to_datum_datum_cstr_text(
    s: *const c_char,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    st_try!(unsafe {
        crate::crt::host::return_value(&mut d, |result| {
            pg::sift_crt_pg_cstring_text(s.cast_mut().cast(), result, err)
        })
    });
    *out = d as usize;
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_sql_host_text_datum(
    s: *const c_char,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { cstr_to_datum_datum_cstr_text(s, &mut *(out), err) }
}

pub(crate) unsafe fn sift_sql_host_percent_datum(
    part: u64,
    whole: u64,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf: [c_char; 64] = [0; 64];
    unsafe {
        sift_rs_api_percent_str(part, whole, buf.as_mut_ptr(), buf.len());
        cstr_to_datum_datum_numeric_in(buf.as_ptr(), &mut *(out), err)
    }
}

pub(crate) unsafe fn sift_sql_host_ratio_datum(
    num: u64,
    den: u64,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf: [c_char; 64] = [0; 64];
    unsafe {
        sift_rs_api_ratio_str(num, den, buf.as_mut_ptr(), buf.len());
        cstr_to_datum_datum_numeric_in(buf.as_ptr(), &mut *(out), err)
    }
}

pub(crate) unsafe fn sift_sql_host_parts_run(
    r: *const CApiRel,
    row: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_parts(r.cast_mut().cast(), row, err) }
}

pub(crate) unsafe fn sift_sql_host_raise_bm25_no_parts(
    rel: *mut HostRel,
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
    out_can_promote: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out_can_promote, |result| {
            crate::crt::host::leaf::op_sql::sql_maint_f2_probe(u64::from(relid), result, err)
        })
    }
}

pub(crate) unsafe fn sift_sql_host_prevent_ro_or_recovery(
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_prevent_write(what.cast_mut().cast(), err) }
}

pub(crate) unsafe fn sift_sql_host_inspect_maintain(
    r: *const CApiRel,
    res: *mut CMaintainResult,
    force: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_sql::sql_inspect_maint(
            r.cast_mut().cast(),
            res.cast(),
            u64::from(force),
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
        crate::crt::host::return_value(out_paced, |result| {
            crate::crt::host::leaf::op_sql::sql_fg_pace_enter(u64::from(relid), result, err)
        })
    }
}

pub(crate) unsafe fn sift_sql_host_maintain_fg_pace_pay(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::sift_crt_pg_pace_pay(err) }
}

#[inline]
pub(crate) fn sift_sql_host_maintain_fg_pace_leave() {
    crate::crt::host::pg_syms::sift_f2_pace_fg_leave();
}

pub(crate) unsafe fn sift_sql_host_relid_is_derived(
    relid: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            crate::crt::host::leaf::op_sql::sql_relid_is_der(u64::from(relid), result, err)
        })
    }
}

pub(crate) unsafe fn sift_sql_host_derived_maintain(
    relid: u32,
    res: *mut CMaintainResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_derived_maintain(res.cast(), u64::from(relid), err) }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_now_and_wal(now_out: *mut i64, wal_out: *mut u64) {
    unsafe { crate::crt::host::leaf::q_sql::sql_now_and_wal(now_out.cast(), wal_out.cast()) };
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

pub(crate) fn sift_sql_host_note_maintain_obs(
    relid: u32,
    start_ts: i64,
    wal_delta: u64,
    duration_ms: u64,
    res: &CMaintainResult,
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
    unsafe { crate::crt::host::leaf::q_sql::sql_note_maint_obs((&raw const args).cast()) };
}

pub(crate) unsafe fn sift_sql_host_may_inspect(
    relid: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crate::crt::host::sql_inspect::may_inspect_inner(relid, err) } {
        Ok(v) => {
            *out = v;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_sql_host_try_open_listed(
    relid: u32,
    out_rel: &mut *mut HostRel,
    out_busy: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_rel = ptr::null_mut();
        *out_busy = false;
        // AccessShareLock == 1 in PostgreSQL
        crate::crt::host::return_value(out_rel, |result| {
            crate::crt::host::leaf::actions::inspect_try_open(
                pg::sift_crt_pg_try_relation,
                out_busy.cast(),
                u64::from(relid),
                1,
                result,
                err,
            )
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_relation_close_share(rel: *mut HostRel) {
    unsafe { crate::crt::host::leaf::q_sql::sql_rel_close_share(rel.cast()) };
}

pub(crate) unsafe fn sift_sql_host_status_peek_and_ops(
    r: *mut CApiRel,
    compat_out: &mut bool,
    quar_flag_out: &mut bool,
    quar_reason_out: &mut *const c_char,
    inspect_note_out: &mut *const c_char,
    scope_journal_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::crt::host::outputs(|(result_u0, result_u1, result_p1, result_p2, result_u2)| {
            crate::crt::host::leaf::op_sql::sql_status_peek_ops(
                r.cast(),
                result_p1,
                result_p2,
                result_u0,
                result_u1,
                result_u2,
                err,
            )
        })
    } {
        Ok((result_u0, result_u1, result_p1, result_p2, result_u2)) => {
            *compat_out = result_u0 != 0;
            *quar_flag_out = result_u1 != 0;
            *quar_reason_out = result_p1.cast();
            *inspect_note_out = result_p2.cast();
            *scope_journal_out = result_u2 != 0;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_sql_host_derived_base_oid(
    heap: *mut HostRel,
    relid: u32,
    out_oid: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out_oid, |result| {
            pg::sift_crt_pg_derived_base(heap.cast(), u64::from(relid), result, err)
        })
    }
}

pub(crate) unsafe fn sift_sql_host_derived_status(
    row: *mut CStatusResult,
    heap: *mut HostRel,
    base: *mut c_void,
    rel: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_derived_status(row.cast(), heap.cast(), base, rel.cast(), err) }
}

pub(crate) unsafe fn sift_sql_host_inspect_status(
    row: *mut CStatusResult,
    r: *const CApiRel,
    sp: *const CApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_sql::sql_inspect_status(
            row.cast(),
            r.cast_mut().cast(),
            sp.cast_mut().cast(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_status_collect_candidates(
    has_relid: bool,
    relid: u32,
    out_ptr: &mut *mut CStatusCandidate,
    out_n: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::crt::host::outputs(|(result_p0, result_u0)| {
            crate::crt::host::leaf::op_sql::sql_collect_cands(
                u64::from(has_relid),
                u64::from(relid),
                result_p0,
                result_u0,
                err,
            )
        })
    } {
        Ok((result_p0, result_u0)) => {
            *out_ptr = result_p0.cast();
            *out_n = result_u0 as usize;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_sql_host_status_active_indexes(
    out_oids: &mut *mut u32,
    out_n: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::crt::host::outputs(|(result_p0, result_u0)| {
            crate::crt::host::leaf::op_sql::sql_active_idxs(result_p0, result_u0, err)
        })
    } {
        Ok((result_p0, result_u0)) => {
            *out_oids = result_p0.cast();
            *out_n = result_u0 as usize;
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

pub(crate) unsafe fn sift_crt_status_one(
    cand: *const CStatusCandidate,
    row: *mut CStatusResult,
    out_emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_status_one(cand, row, out_emit, err) }
}

pub(crate) unsafe fn sift_crt_status_row_unreadable(
    row: *mut CStatusResult,
    cand: *const CStatusCandidate,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_status_row_unreadable(row, cand, msg, err) }
}

pub(crate) unsafe fn sift_sql_host_status_guarded(
    cand: *const CStatusCandidate,
    row: *mut CStatusResult,
    scratch: *mut sift_abi::HostMemCtx,
    out_emit: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out_emit, |result| {
            crate::crt::host::leaf::op_sql::sql_status_guarded(
                cand.cast_mut().cast(),
                row.cast(),
                scratch,
                result,
                err,
            )
        })
    }
}

pub(crate) unsafe fn sift_sql_host_status_emit_row(
    rsi: *mut c_void,
    row: *const CStatusResult,
    with_health: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op_sql::sql_status_emit(
            rsi,
            row.cast_mut().cast(),
            u64::from(with_health),
            err,
        )
    }
}

pub(crate) unsafe fn sift_sql_host_scratch_create(
    name: *const c_char,
    out: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_create_allocset(ptr::null_mut(), name.cast_mut().cast(), result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_sql_host_scratch_reset(cx: *mut sift_abi::HostMemCtx) {
    unsafe { crate::crt::host::leaf::q::mcxt_reset(cx) };
}

#[inline]
pub(crate) unsafe fn sift_sql_host_scratch_delete(cx: *mut sift_abi::HostMemCtx) {
    unsafe { crate::crt::host::leaf::q::mcxt_delete(cx) };
}

pub(crate) unsafe fn sift_sql_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}

pub(crate) unsafe fn sift_sql_host_table_options_unapplied_rel(
    rel: *mut HostRel,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            crate::crt::host::leaf::op_sql::sql_tbl_opts_unapp(rel.cast(), result, err)
        })
    }
}

pub(crate) unsafe fn sift_sql_host_l0_backlog_due_rel(
    rel: *mut HostRel,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            crate::crt::host::leaf::op_sql::sql_l0_backlog_due(rel.cast(), result, err)
        })
    }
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
    let natts = unsafe { pg::sift_crt_pg_attr_types(desc, actual.as_mut_ptr().cast()) as i32 };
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
            ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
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
            crate::crt::host::return_value(out, |result| {
                crate::crt::host::pg::sift_crt_pg_conflicts(
                    tag.cast_mut(),
                    i64::from(mode),
                    result,
                    eb,
                )
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_inspect_maintain_table_acl(rel: *mut HostRel) {
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::crt::host::leaf::op_sql::sql_maint_tbl_acl(rel.cast(), eb)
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

use crate::abi::consts::REGCLASSOID;
pub(crate) use crate::crt::host::sql_entry::*;
