//! Format 2 key journal identity resolution and DROP NOT NULL guard
//! (replaces `src/host_pg/f2_journal_pg_identity.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::key_journal::identity::{
    named_att_conflicts, peek_jrnl_bound_att, peek_meta_jrnl_blk, resolve_sole_unique,
    select_named_att,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;

use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::common::{err_from_buf, pg_rs_call, pg_rs_call_out, unsupported_err};
use crate::guard::{opt_slice, run_ffi};

use super::prims::{
    CJournalIdentity, CJrnlColRelCache, SIFT_JID_AMBIGUOUS, SIFT_JID_CONFLICT, SIFT_JID_NONE,
    SIFT_JID_NOT_INTEGER, SIFT_JID_OK, rel_or_att_name, sift_f2s3_jrnl_check_drop_nn_try,
    sift_f2s3_jrnl_col_rel_get_try, sift_f2s3_jrnl_consumer_key_try, sift_f2s3_jrnl_peek_pages_try,
    sift_f2s3_jrnl_sole_unique_cands_try, sift_f2s3_jrnl_visit,
};

pub(crate) unsafe fn peek_bound_att(index: *mut c_void) -> Result<i16, SiftError> {
    // SAFETY: testing phase counter (`peek_bound_att_visits`).
    unsafe { sift_f2s3_jrnl_visit(11, 1) };
    if unsafe { crate::host::sift_index_quarantined(index) } {
        return Ok(0);
    }
    let mut eb = SiftErrBuf::zeroed();
    let (st, rf) = unsafe { crate::host::f2_rel_fields(index, true, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let nblocks = rf.u64s[0] as u32;
    let mut has_r = false;
    let mut r = CJrnlColRelCache::default();
    let st = unsafe { sift_f2s3_jrnl_col_rel_get_try(index, true, &mut has_r, &mut r, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if has_r && r.known {
        return Ok(if r.lineage != 0 { r.key_att } else { 0 });
    }
    if nblocks == 0 {
        return Ok(0);
    }
    let mut page = [0u8; BLCKSZ];
    let st = unsafe { sift_f2s3_jrnl_peek_pages_try(index, 0, page.as_mut_ptr(), &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let jrnl_blk = peek_meta_jrnl_blk(&page, nblocks);
    if jrnl_blk == INVALID_BLOCK_NUMBER {
        return Ok(0);
    }
    let st = unsafe { sift_f2s3_jrnl_peek_pages_try(index, jrnl_blk, page.as_mut_ptr(), &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(peek_jrnl_bound_att(&page))
}

unsafe fn check_eligible_att(
    heap: *mut c_void,
    att: i16,
    require_notnull: bool,
) -> Result<(c_int, u32), SiftError> {
    let mut oid = 0u32;
    let mut status = SIFT_JID_NONE;
    crate::guard::host_try(|eb| unsafe {
        sift_jrnl_eligible(heap, att, require_notnull, &mut oid, &mut status, eb)
    })?;
    Ok((status, oid))
}

pub unsafe fn resolve_identity(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
    inspect_header: bool,
) -> Result<CJournalIdentity, SiftError> {
    // SAFETY: testing phase counter (`explicit_key_att_visits`).
    unsafe { sift_f2s3_jrnl_visit(12, 1) };
    let mut eb = SiftErrBuf::zeroed();
    let explicit_att = unsafe { sift_jrnl_explicit(index) };
    let bound_att = if inspect_header {
        unsafe { peek_bound_att(index)? }
    } else {
        0
    };
    let named = select_named_att(bound_att, explicit_att, referenced_key);
    if named != 0 {
        if named_att_conflicts(named, explicit_att, referenced_key) {
            return Ok(CJournalIdentity {
                status: SIFT_JID_CONFLICT,
                attnum: 0,
                unique_oid: 0,
                bound_attnum: named,
            });
        }
        let (status, uoid) = unsafe { check_eligible_att(heap, named, explicit_att == 0)? };
        return Ok(CJournalIdentity {
            status,
            attnum: if status == SIFT_JID_OK { named } else { 0 },
            unique_oid: uoid,
            bound_attnum: 0,
        });
    }

    let mut pk_oid = 0u32;
    let mut pk_att = 0i16;
    crate::guard::host_try(|eb| unsafe { sift_jrnl_primary(heap, &mut pk_oid, &mut pk_att, eb) })?;
    let mut pk_status = SIFT_JID_NONE;
    if pk_oid != 0 {
        let (pst, _) = unsafe { check_eligible_att(heap, pk_att, true)? };
        pk_status = pst;
        if pk_status == SIFT_JID_OK {
            return Ok(CJournalIdentity {
                status: SIFT_JID_OK,
                attnum: pk_att,
                unique_oid: pk_oid,
                bound_attnum: 0,
            });
        }
    }

    let mut atts_ptr = ptr::null_mut();
    let mut oids_ptr = ptr::null_mut();
    let mut nc: c_int = 0;
    let st = unsafe {
        sift_f2s3_jrnl_sole_unique_cands_try(heap, &mut atts_ptr, &mut oids_ptr, &mut nc, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let len = usize::try_from(nc).unwrap_or(0);
    let pairs: Vec<(i16, u32)> = unsafe {
        opt_slice(atts_ptr, len)
            .iter()
            .copied()
            .zip(opt_slice(oids_ptr, len).iter().copied())
            .collect()
    };
    if !atts_ptr.is_null() {
        unsafe { pg_free(atts_ptr.cast()) };
    }
    if !oids_ptr.is_null() {
        unsafe { pg_free(oids_ptr.cast()) };
    }
    let (st_enum, att, uoid) = resolve_sole_unique(&pairs);
    let mut status = st_enum as c_int;
    if status == SIFT_JID_NONE && pk_status == SIFT_JID_NOT_INTEGER {
        status = SIFT_JID_NOT_INTEGER;
    }
    Ok(CJournalIdentity {
        status,
        attnum: att,
        unique_oid: uoid,
        bound_attnum: 0,
    })
}

pub(super) unsafe fn bind_lock_identity(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
    context: &str,
) -> Result<CJournalIdentity, SiftError> {
    let id = unsafe { resolve_identity(heap, index, referenced_key, true)? };
    if id.status != SIFT_JID_OK {
        let idx_name = unsafe { rel_or_att_name(index, 0)? };
        let heap_name = unsafe { rel_or_att_name(heap, 0)? };
        return Err(match id.status {
            SIFT_JID_AMBIGUOUS => SiftError::InvalidParam {
                msg: format!(
                    "{context}: table \"{heap_name}\" has multiple eligible unique integer columns for journal index \"{idx_name}\""
                ),
            },
            SIFT_JID_CONFLICT => {
                let col_name = unsafe { rel_or_att_name(heap, id.bound_attnum)? };
                SiftError::InvalidParam {
                    msg: format!(
                        "{context}: journal on index \"{idx_name}\" is already bound to column \"{col_name}\""
                    ),
                }
            }
            SIFT_JID_NOT_INTEGER => unsupported_err(
                format!(
                    "index \"{idx_name}\" cannot be connected: its key column is not an integer"
                ),
                "The key of the parent index is an int2, int4 or int8 column.",
            ),
            _ => unsupported_err(
                format!("index \"{idx_name}\" cannot be connected: it does not track a key column"),
                "Use a table with an integer primary key or a sole non-null integer unique column, or set track_changes.",
            ),
        });
    }
    crate::guard::host_try(|eb| unsafe { sift_jrnl_lock_key(id.unique_oid, eb) })?;
    let recheck = unsafe { resolve_identity(heap, index, referenced_key, true)? };
    if recheck.status != SIFT_JID_OK
        || recheck.attnum != id.attnum
        || recheck.unique_oid != id.unique_oid
    {
        let idx_name = unsafe { rel_or_att_name(index, 0)? };
        return Err(SiftError::InvalidParam {
            msg: format!("{context}: journal key of index \"{idx_name}\" changed during binding"),
        });
    }
    Ok(id)
}

/// # Safety
/// `heap` and `index` must be valid open PostgreSQL `Relation`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_resolve(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
    inspect_header: bool,
) -> CJournalIdentity {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, CJournalIdentity::default(), |out, eb| {
            run_ffi(eb, || {
                *out = resolve_identity(heap, index, referenced_key, inspect_header)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `heap`, `index`, and `context` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_bind_lock(
    heap: *mut c_void,
    index: *mut c_void,
    referenced_key: i16,
    context: *const c_char,
) -> CJournalIdentity {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, CJournalIdentity::default(), |out, eb| {
            run_ffi(eb, || {
                let ctx = if context.is_null() {
                    "journal"
                } else {
                    CStr::from_ptr(context).to_str().unwrap_or("journal")
                };
                *out = bind_lock_identity(heap, index, referenced_key, ctx)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `heap` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_consumer_key(journal_oid: u32, heap: *mut c_void) -> i16 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(heap, 0i16, |out, eb| {
            run_ffi(eb, || {
                sift_f2s3_jrnl_visit(13, 1);
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_jrnl_consumer_key_try(journal_oid, heap, out, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                Ok(())
            })
        })
    }
}

/// # Safety
/// `heap_oid` is a valid relation OID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_check_drop_notnull(heap_oid: u32, att: i16) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                sift_f2s3_jrnl_visit(14, 1);
                if att <= 0 {
                    return Ok(());
                }
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_jrnl_check_drop_nn_try(heap_oid, att, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                Ok(())
            })
        });
    }
}

/// # Safety
/// `heap`, `index`, and `key` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_journal_key(
    heap: *mut c_void,
    index: *mut c_void,
    key: *mut i16,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, 0u32, |out, eb| {
            run_ffi(eb, || {
                let id = resolve_identity(heap, index, 0, true)?;
                if id.status == SIFT_JID_OK {
                    *key = id.attnum;
                    *out = id.unique_oid;
                } else {
                    *key = 0;
                    *out = 0;
                }
                Ok(())
            })
        })
    }
}

unsafe extern "C" {
    fn sift_jrnl_explicit(index: *mut c_void) -> i16;
    fn sift_jrnl_eligible(
        heap: *mut c_void,
        att: i16,
        require_notnull: bool,
        oid: *mut u32,
        status: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_primary(
        heap: *mut c_void,
        oid: *mut u32,
        att: *mut i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_lock_key(oid: u32, err: *mut SiftErrBuf) -> SiftStatus;
}
