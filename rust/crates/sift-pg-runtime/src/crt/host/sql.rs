use crate::crt::cstr_or_empty;
use crate::crt::host::leaf::{actions, op_sql, q_sql};
use crate::crt::host::{
    ERRCODE_OBJECT_NOT_IN_PREREQ, ERRCODE_WRONG_OBJECT_TYPE, pg_err, sift_par_host_pfree,
    sift_r3_host_recovery_in_progress, sift_r3_host_rel_name, write_res,
};
use crate::crt::host::{pg, pg_syms, sql_inspect};
use crate::crt::meta_peek::{sift_rs_r3_meta_resolve_major, sift_rs_r3_meta_resolve_minor};
use crate::crt::misc::sift_shrink_block_name;
use crate::csys::sql_api::{
    CApiRel, CApiSpace, CMaintainResult, sift_rs_api_check_desc, sift_rs_api_percent_str,
    sift_rs_api_ratio_str, sift_rs_maintain_f2,
};
use crate::csys::sql_status::{CStatusCandidate, CStatusResult, ST_NCOLS};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, write_error};
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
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
    unsafe { pg_syms::get_am_name(amoid) }
}
#[inline]
pub(crate) unsafe fn sift_sql_host_rel_am(rel: *mut HostRel) -> u32 {
    unsafe { q_sql::sql_rel_am(rel.cast()) as u32 }
}
#[inline]
pub(crate) fn sift_sql_host_shrink_block_name(why: c_int) -> *const c_char {
    sift_shrink_block_name(why as u32)
}
#[inline]
pub(crate) fn sift_sql_host_recovery_in_progress() -> bool {
    unsafe { sift_r3_host_recovery_in_progress() }
}
pub(crate) unsafe fn sift_sql_host_rel_nblocks(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    unsafe { pg::sift_crt_pg_nblocks(rel.cast()) }
        .map(i64::from)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_inspect_space(
    r: *const CApiRel,
    sp: *mut CApiSpace,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_space(r.cast_mut().cast(), sp.cast()) }
        .map(|_| ())
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_api_open(
    relid: u32,
    lock: c_int,
    out: *mut CApiRel,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { op_sql::sql_api_open(out.cast(), u64::from(relid), i64::from(lock)) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
#[inline]
pub(crate) unsafe fn sift_sql_host_api_close(r: *mut CApiRel, lock: c_int) {
    unsafe { q_sql::sql_api_close(r.cast(), i64::from(lock)) };
}
pub(crate) unsafe fn sift_sql_host_resolve_format(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(u16, u16), SiftStatus> {
    let (mut major, mut minor) = (0u16, 0u16);
    unsafe {
        sift_rs_r3_meta_resolve_major(rel, &mut major, err).into_result()?;
        sift_rs_r3_meta_resolve_minor(rel, &mut minor, err).into_result()?;
    }
    Ok((major, minor))
}
pub(crate) unsafe fn sift_sql_host_inspect_long_words(
    r: *const CApiRel,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { pg::sift_crt_pg_long_words(r.cast_mut().cast()) }
        .map(|v| v != 0)
        .map_err(|e| unsafe { write_error(err, &e) })
}
unsafe fn numeric_in_datum(s: *const c_char, err: &mut SiftErrBuf) -> Result<usize, SiftStatus> {
    unsafe { pg::sift_crt_pg_numeric_in(s.cast_mut().cast()) }
        .map(|d| d as usize)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_text_datum(
    s: *const c_char,
    err: &mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    unsafe { pg::sift_crt_pg_cstring_text(s.cast_mut().cast()) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_percent_datum(
    part: u64,
    whole: u64,
    err: &mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut buf: [c_char; 64] = [0; 64];
    unsafe {
        sift_rs_api_percent_str(part, whole, buf.as_mut_ptr(), buf.len());
        numeric_in_datum(buf.as_ptr(), err)
    }
}
pub(crate) unsafe fn sift_sql_host_ratio_datum(
    num: u64,
    den: u64,
    err: &mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut buf: [c_char; 64] = [0; 64];
    unsafe {
        sift_rs_api_ratio_str(num, den, buf.as_mut_ptr(), buf.len());
        numeric_in_datum(buf.as_ptr(), err)
    }
}
pub(crate) unsafe fn sift_sql_host_parts_run(
    r: *const CApiRel,
    row: *mut u8,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_parts(r.cast_mut().cast(), row.cast()) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_raise_bm25_no_parts(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let name = cstr_or_empty(sift_r3_host_rel_name(rel));
        let msg = format!("\"{name}\" is a sift index, which has segments, not parts");
        Err(write_res(
            err,
            Err(pg_err(
                ERRCODE_WRONG_OBJECT_TYPE,
                &msg,
                None,
                Some("Use sift.segments."),
            )),
        ))
    }
}
pub(crate) unsafe fn sift_sql_host_maintain_f2_probe(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    op_sql::sql_maint_f2_probe(u64::from(relid)).map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_prevent_ro_or_recovery(
    what: *const c_char,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_prevent_write(what.cast_mut().cast()) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_inspect_maintain(
    r: *const CApiRel,
    res: *mut CMaintainResult,
    force: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_maintain(r.cast_mut().cast(), res.cast(), u64::from(force)) }
        .map(|_| ())
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_maintain_fg_pace_enter(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { pg::sift_crt_pg_pace_enter(u64::from(relid), 0) }
        .map(|v| v != 0)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_maintain_fg_pace_pay(
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_pace_pay() }.map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) use crate::crt::host::pg_syms::sift_f2_pace_fg_leave as sift_sql_host_maintain_fg_pace_leave;
pub(crate) unsafe fn sift_sql_host_relid_is_derived(
    relid: u32,
    _err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    Ok(op_sql::sql_relid_is_der(u64::from(relid)))
}
pub(crate) unsafe fn sift_sql_host_derived_maintain(
    relid: u32,
    res: *mut CMaintainResult,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_derived_maintain(res.cast(), u64::from(relid)) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
#[inline]
pub(crate) unsafe fn sift_sql_host_now_and_wal(now_out: *mut i64, wal_out: *mut u64) {
    unsafe { q_sql::sql_now_and_wal(now_out.cast(), wal_out.cast()) };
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
    unsafe { q_sql::sql_note_maint_obs((&raw const args).cast()) };
}
pub(crate) unsafe fn sift_sql_host_may_inspect(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { sql_inspect::may_inspect_inner(relid) }.map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_try_open_listed(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<(*mut HostRel, bool), SiftStatus> {
    let mut busy = false;
    let rel = unsafe {
        actions::inspect_try_open(
            pg::sift_crt_pg_try_relation,
            (&raw mut busy).cast(),
            u64::from(relid),
            1,
        )
    }
    .map_err(|e| unsafe { write_error(err, &e) })?;
    Ok((rel, busy))
}
#[inline]
pub(crate) unsafe fn sift_sql_host_relation_close_share(rel: *mut HostRel) {
    unsafe { q_sql::sql_rel_close_share(rel.cast()) };
}
pub(crate) unsafe fn sift_sql_host_status_peek_and_ops(
    r: *mut CApiRel,
    _err: &mut SiftErrBuf,
) -> Result<(bool, bool, *const c_char, *const c_char, bool), SiftStatus> {
    let (p1, p2, u0, u1, u2) = unsafe { op_sql::sql_status_peek_ops(r.cast()) };
    Ok((u0 != 0, u1 != 0, p1.cast(), p2.cast(), u2 != 0))
}
pub(crate) unsafe fn sift_sql_host_derived_base_oid(
    heap: *mut HostRel,
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe { pg::sift_crt_pg_derived_base(heap.cast(), u64::from(relid)) }
        .map(|v| v as u32)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_derived_status(
    row: *mut CStatusResult,
    heap: *mut HostRel,
    base: *mut u8,
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_derived_status(row.cast(), heap.cast(), base.cast(), rel.cast()) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_inspect_status(
    row: *mut CStatusResult,
    r: *const CApiRel,
    sp: *const CApiSpace,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_status(r.cast_mut().cast(), row.cast(), sp.cast_mut().cast()) }
        .map(|_| ())
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_status_collect_candidates(
    has_relid: bool,
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<(*mut CStatusCandidate, usize), SiftStatus> {
    let (p0, u0) = unsafe { op_sql::sql_collect_cands(u64::from(has_relid), u64::from(relid)) }
        .map_err(|e| unsafe { write_error(err, &e) })?;
    Ok((p0.cast(), u0 as usize))
}
pub(crate) unsafe fn sift_sql_host_status_active_indexes(
    err: &mut SiftErrBuf,
) -> Result<(*mut u32, usize), SiftStatus> {
    let (p0, u0) =
        unsafe { op_sql::sql_active_idxs() }.map_err(|e| unsafe { write_error(err, &e) })?;
    Ok((p0.cast(), u0 as usize))
}
#[inline]
pub(crate) unsafe fn sift_sql_host_free_c_buf(ptr: *mut u8) {
    if !ptr.is_null() {
        unsafe { sift_par_host_pfree(ptr.cast()) };
    }
}
pub(crate) unsafe fn sift_sql_host_status_guarded(
    cand: *const CStatusCandidate,
    row: *mut CStatusResult,
    scratch: *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { op_sql::sql_status_guarded(cand.cast_mut().cast(), row.cast(), scratch) }
        .map(|v| v != 0)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_status_emit_row(
    rsi: *mut u8,
    row: *const CStatusResult,
    with_health: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { op_sql::sql_status_emit(rsi, row.cast_mut().cast(), u64::from(with_health)) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_scratch_create(
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> Result<*mut sift_abi::HostMemCtx, SiftStatus> {
    unsafe { pg::sift_crt_pg_create_allocset(ptr::null_mut(), name.cast_mut().cast()) }
        .map_err(|e| unsafe { write_error(err, &e) })
}
#[inline]
pub(crate) unsafe fn sift_sql_host_scratch_reset(cx: *mut sift_abi::HostMemCtx) {
    unsafe { super::pg_syms::MemoryContextReset(cx) };
}
pub(crate) unsafe fn sift_sql_host_table_options_unapplied_rel(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { op_sql::sql_tbl_opts_unapp(rel.cast()) }
        .map(|v| v != 0)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub(crate) unsafe fn sift_sql_host_l0_backlog_due_rel(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { op_sql::sql_l0_backlog_due(rel.cast()) }
        .map(|v| v != 0)
        .map_err(|e| unsafe { write_error(err, &e) })
}
pub unsafe extern "C" fn sift_api_open(relid: u32, lock: c_int) -> CApiRel {
    let mut out = CApiRel::default();
    unsafe {
        pg_global::result(|| op_sql::sql_api_open(&mut out, u64::from(relid), i64::from(lock)))
    };
    out
}
pub unsafe extern "C" fn sift_api_close(r: *mut CApiRel, lock: c_int) {
    unsafe { sift_sql_host_api_close(r, lock) };
}
pub(super) unsafe fn check_desc_inner(
    desc: *mut u8,
    types: &[u32],
    nmin: c_int,
    ncols: c_int,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let mut actual = [0u32; ST_NCOLS + 8];
        let natts =
            pg::sift_crt_pg_attr_types(desc.cast_const().cast(), actual.as_mut_ptr().cast()) as i32;
        if (natts as usize) <= actual.len()
            && sift_rs_api_check_desc(
                natts,
                opt_slice(actual.as_ptr(), natts as usize),
                types.as_ptr(),
                nmin,
                ncols,
            )
        {
            return Ok(());
        }
        let msg = format!(
            "the SQL declaration of this pg_sift function does not match the library (a result row of {natts} columns, the library writes {ncols})"
        );
        Err(write_res(
            err,
            Err(pg_err(
                ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
                &msg,
                None,
                Some("Run ALTER EXTENSION pg_sift UPDATE in this database."),
            )),
        ))
    }
}
pub unsafe extern "C" fn sift_api_check_desc(
    desc: *mut sift_abi::PgTupleDesc,
    types: *const u32,
    nmin: c_int,
    ncols: c_int,
) {
    let desc: *mut u8 = desc.cast();
    unsafe {
        let slice = sift_pg_base::guard::opt_slice(types, ncols.max(0) as usize);
        pg_global::call(|eb| {
            check_desc_inner(desc, slice, nmin, ncols, eb)
                .err()
                .unwrap_or(SiftStatus::Ok)
        });
    }
}
pub unsafe extern "C" fn sift_api_percent(part: u64, whole: u64) -> usize {
    unsafe {
        pg_global::call_out(0usize, |out, eb| {
            match sift_sql_host_percent_datum(part, whole, eb) {
                Ok(v) => {
                    *out = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        })
    }
}
pub unsafe extern "C" fn sift_api_ratio(num: u64, den: u64) -> usize {
    unsafe {
        pg_global::call_out(0usize, |out, eb| {
            match sift_sql_host_ratio_datum(num, den, eb) {
                Ok(v) => {
                    *out = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        })
    }
}
pub unsafe extern "C" fn sift_inspect_lock_busy(tag: *const c_void, mode: c_int) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_conflicts(tag.cast_mut().cast(), i64::from(mode))? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_inspect_maintain_table_acl(rel: *mut HostRel) {
    unsafe { pg_result(rel, || op_sql::sql_maint_tbl_acl(rel.cast())) };
}
pub unsafe extern "C" fn sift_maintain_f2(
    relid: u32,
    what: *const c_char,
    force: bool,
    promoted: *mut i32,
    merged: *mut i32,
) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            match sift_rs_maintain_f2(relid, what, force, eb) {
                Ok(Some((p, m))) => {
                    *promoted = p;
                    *merged = m;
                    *out = true;
                    SiftStatus::Ok
                }
                Ok(None) => SiftStatus::Ok,
                Err(st) => st,
            }
        })
    }
}
use crate::abi::consts::REGCLASSOID;
pub(crate) use crate::crt::host::sql_entry::*;
