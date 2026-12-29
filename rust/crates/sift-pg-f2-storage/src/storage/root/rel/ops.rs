use crate::abi::{
    SIFT_META_QUARANTINED, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB,
    XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE,
};
use crate::f2::storage::abi::consts::SIFT_META_FLAG_QUARANTINED;
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out, unsupported_err};
use crate::f2::storage::root::leaf;
use crate::guard::run_ffi;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
#[derive(Copy, Clone)]
struct PendingHash {
    index: u32,
    hash: u32,
    subid: u32,
    superseded_by: u32,
}
sift_pg_base::pg_backend_local! {
    static PENDING_HASHES: RefCell<Vec<PendingHash>> = const { RefCell::new(Vec::new()) };
}
use crate::storage::root::rel::prims::{
    relops_cur_ids, relops_hook, relops_rekey_hash, relops_stored_meta, relops_take_leaves,
    relops_write_hash, sift_f2s3_relops_alter_check_try, sift_f2s3_relops_init_rel_try,
    sift_f2s3_relops_inval_try,
};
pub extern "C" fn sift_f2_max_leaves() -> c_int {
    unsafe { leaf::f2r_max_leaves() }
}
pub unsafe extern "C" fn sift_f2_init_rel(
    index: *mut HostRel,
    r: *mut c_void,
    _defs: *const c_void,
    names: *mut *mut c_char,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_relops_init_rel_try(index, r, names, eb)
        })
    };
}
pub unsafe extern "C" fn sift_f2s3_relops_xact_cb_rs(event: c_int) {
    unsafe {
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
            pg_global::call(|eb| {
                run_ffi(eb, || {
                    Err(unsupported_err(
                        "cannot PREPARE a transaction that renamed a column or changed the options of a sift_col index",
                        "Commit the ALTER in its own transaction, then run the prepared work.",
                    ))
                })
            });
            return;
        }
        if event == XACT_EVENT_PRE_COMMIT {
            pg_global::call(|eb| {
                run_ffi(eb, || {
                    let mut done = Vec::new();
                    for p in list.iter().rev() {
                        if p.superseded_by != 0 || done.contains(&p.index) {
                            continue;
                        }
                        relops_write_hash(p.index, p.hash)?;
                        done.push(p.index);
                    }
                    Ok(())
                })
            });
        }
    }
}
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
pub unsafe extern "C" fn sift_f2_schema_hash_forget(index: *mut HostRel) {
    let ids = unsafe { relops_cur_ids(index) };
    PENDING_HASHES.with(|c| {
        for p in c.borrow_mut().iter_mut() {
            if p.index == ids.relid && p.superseded_by == 0 {
                p.superseded_by = ids.subid;
            }
        }
    });
}
unsafe fn defer_schema_hash(index: *mut HostRel, hash: u32) -> Result<(), SiftError> {
    let h = unsafe { relops_hook(index) }?;
    PENDING_HASHES.with(|c| {
        c.borrow_mut().push(PendingHash {
            index: h.relid,
            hash,
            subid: h.subid,
            superseded_by: 0,
        });
    });
    Ok(())
}
pub unsafe extern "C" fn sift_f2_stored_layout(
    index: *mut HostRel,
    hash: *mut u32,
    flags: *mut u32,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let Some((relid, meta_hash, state_flags)) = relops_stored_meta(index)? else {
                    *out = false;
                    return Ok(());
                };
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
pub unsafe extern "C" fn sift_f2_rekey_layout(
    index: *mut HostRel,
    schema: *const c_void,
    hash: u32,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let h = relops_rekey_hash(schema.cast(), attno, from, to)?;
                if h.renamed != hash {
                    *out = false;
                    return Ok(());
                }
                defer_schema_hash(index, h.original)?;
                *out = true;
                Ok(())
            })
        })
    }
}
pub unsafe extern "C" fn sift_f2_take_leaves(index: *mut HostRel) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let sh = relops_take_leaves(index)?;
                if sh.holds_rows {
                    *out = false;
                    return Ok(());
                }
                defer_schema_hash(index, sh.hash)?;
                sift_pg_base::host_result!(sift_f2s3_relops_inval_try(index))?;
                *out = true;
                Ok(())
            })
        })
    }
}
pub unsafe extern "C" fn sift_f2_alter_check(index: *mut HostRel, before: usize) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_relops_alter_check_try(index, before, eb)
        })
    };
}
