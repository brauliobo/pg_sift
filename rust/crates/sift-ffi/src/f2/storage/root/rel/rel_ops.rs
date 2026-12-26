//! Format 2 schema-hash deferral and relation-option operations
//! (replaces `src/host_pg/f2_root_pg_rel_ops.c`).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::{check_eb, err_from_buf, unsupported_err};
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use crate::abi::SIFT_META_QUARANTINED;
use crate::abi::SUBXACT_EVENT_ABORT_SUB;
use crate::abi::SUBXACT_EVENT_COMMIT_SUB;
use crate::abi::XACT_EVENT_PRE_COMMIT;
use crate::abi::XACT_EVENT_PRE_PREPARE;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_QUARANTINED;

#[derive(Copy, Clone)]
struct PendingHash {
    index: u32,
    hash: u32,
    subid: u32,
    superseded_by: u32,
}

thread_local! {
    static PENDING_HASHES: RefCell<Vec<PendingHash>> = const { RefCell::new(Vec::new()) };
}

use super::prims::{
    sift_f2s3_relops_alter_check_try, sift_f2s3_relops_cur_ids, sift_f2s3_relops_hook_try,
    sift_f2s3_relops_init_rel_try, sift_f2s3_relops_inval_try, sift_f2s3_relops_max_leaves,
    sift_f2s3_relops_rekey_hash_try, sift_f2s3_relops_stored_meta_try,
    sift_f2s3_relops_take_leaves_try, sift_f2s3_relops_write_hash_try,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_max_leaves() -> c_int {
    // SAFETY: reads configured limit.
    unsafe { sift_f2s3_relops_max_leaves() }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_init_rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_init_rel(
    index: *mut c_void,
    r: *mut c_void,
    defs: *const c_void,
    names: *mut *mut c_char,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_relops_init_rel_try(index, r, defs, names, eb)
        })
    };
}

/// # Safety
/// Called by PostgreSQL XactCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_relops_xact_cb_rs(event: c_int) {
    let items = PENDING_HASHES.with(|c| {
        let mut v = c.borrow_mut();
        if v.is_empty() {
            return None;
        }
        if event == XACT_EVENT_PRE_PREPARE {
            return Some(Vec::new());
        }
        Some(core::mem::take(&mut *v))
    });
    let Some(list) = items else {
        return;
    };
    if event == XACT_EVENT_PRE_PREPARE {
        PENDING_HASHES.with(|c| c.borrow_mut().clear());
        // SAFETY: raises PG error cleanly with no live Rust locals.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                run_ffi(eb, || {
                    Err(unsupported_err(
                        "cannot PREPARE a transaction that renamed a column or changed the options of a sift_col index",
                        "Commit the ALTER in its own transaction, then run the prepared work.",
                    ))
                })
            });
        }
        return;
    }
    if event == XACT_EVENT_PRE_COMMIT {
        // SAFETY: writes pending schema hashes newest-first, deduplicating by index OID.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                run_ffi(eb, || {
                    let mut done = Vec::new();
                    let mut ceb = SiftErrBuf::zeroed();
                    for p in list.iter().rev() {
                        if p.superseded_by != 0 || done.contains(&p.index) {
                            continue;
                        }
                        let st = sift_f2s3_relops_write_hash_try(p.index, p.hash, &mut ceb);
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        done.push(p.index);
                    }
                    Ok(())
                })
            });
        }
    }
}

/// # Safety
/// Called by PostgreSQL SubXactCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_relops_subxact_cb_rs(
    event: c_int,
    my_subid: u32,
    parent_subid: u32,
) {
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    PENDING_HASHES.with(|c| {
        let mut v = c.borrow_mut();
        v.retain_mut(|p| {
            if p.superseded_by == my_subid {
                p.superseded_by = if event == SUBXACT_EVENT_ABORT_SUB {
                    0
                } else {
                    parent_subid
                };
            }
            if p.subid != my_subid {
                return true;
            }
            if event == SUBXACT_EVENT_ABORT_SUB {
                return false;
            }
            p.subid = parent_subid;
            true
        });
    });
}

/// # Safety
/// `index` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_schema_hash_forget(index: *mut c_void) {
    let mut relid = 0u32;
    let mut subid = 0u32;
    // SAFETY: reads relation OID and current subxid.
    unsafe { sift_f2s3_relops_cur_ids(index, &mut relid, &mut subid) };
    PENDING_HASHES.with(|c| {
        for p in c.borrow_mut().iter_mut() {
            if p.index == relid && p.superseded_by == 0 {
                p.superseded_by = subid;
            }
        }
    });
}

unsafe fn defer_schema_hash(index: *mut c_void, hash: u32) -> Result<(), SiftError> {
    let mut relid = 0u32;
    let mut subid = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_relops_hook_try(index, &mut relid, &mut subid, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    PENDING_HASHES.with(|c| {
        c.borrow_mut().push(PendingHash {
            index: relid,
            hash,
            subid,
            superseded_by: 0,
        });
    });
    Ok(())
}

/// # Safety
/// `index`, `hash`, and `flags` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stored_layout(
    index: *mut c_void,
    hash: *mut u32,
    flags: *mut u32,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let mut has = false;
                let mut relid = 0u32;
                let mut meta_hash = 0u32;
                let mut state_flags = 0u32;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_relops_stored_meta_try(
                    index,
                    &mut has,
                    &mut relid,
                    &mut meta_hash,
                    &mut state_flags,
                    &mut ceb,
                );
                check_eb(st, &ceb)?;
                if !has {
                    *out = false;
                    return Ok(());
                }
                let pending = PENDING_HASHES.with(|c| {
                    c.borrow()
                        .iter()
                        .rev()
                        .find(|p| p.index == relid && p.superseded_by == 0)
                        .map(|p| p.hash)
                });
                *hash = pending.unwrap_or(meta_hash);
                *flags = if (state_flags & SIFT_META_FLAG_QUARANTINED) != 0 {
                    SIFT_META_QUARANTINED
                } else {
                    0
                };
                *out = true;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `index`, `schema`, `from`, and `to` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rekey_layout(
    index: *mut c_void,
    schema: *const c_void,
    hash: u32,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let mut before_hash = 0u32;
                let mut schema_hash = 0u32;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_relops_rekey_hash_try(
                    schema,
                    attno,
                    from,
                    to,
                    &mut before_hash,
                    &mut schema_hash,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if before_hash != hash {
                    *out = false;
                    return Ok(());
                }
                defer_schema_hash(index, schema_hash)?;
                *out = true;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `index` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_take_leaves(index: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let mut holds = false;
                let mut schema_hash = 0u32;
                let mut ceb = SiftErrBuf::zeroed();
                let st =
                    sift_f2s3_relops_take_leaves_try(index, &mut holds, &mut schema_hash, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if holds {
                    *out = false;
                    return Ok(());
                }
                defer_schema_hash(index, schema_hash)?;
                let st = sift_f2s3_relops_inval_try(index, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                *out = true;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `index` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_alter_check(index: *mut c_void, before: usize) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_relops_alter_check_try(index, before, eb)
        })
    };
}
