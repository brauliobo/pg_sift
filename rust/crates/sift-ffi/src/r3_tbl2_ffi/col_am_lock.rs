//! Live C-ABI cutover for `src/col/am/lock.c`, backed by `sift-col-am::rel`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::FormatMajor;
use sift_col_am::options::SiftColOptions;
use sift_col_am::rel::{BuildHeapLock, plan_build_heap_lock};
use sift_col_am::route::parse_repack_index_oid;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::{
    INVALID_OID, R3_ERR_EVENT_TRIGGER_PROTOCOL, R3_ERR_LOCK_NOT_AVAILABLE, cstr_str, err_from_buf,
    raise_pg_err,
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParentKey {
    pub table: u32,
    pub att: i16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVxidConflict {
    pub pid: c_int,
    pub proc_number: c_int,
    pub local_xid: u32,
}

const LOCKMODE_SHARE: c_int = 5;
const LOCKMODE_SHARE_ROW_EXCLUSIVE: c_int = 6;
const LOCKMODE_ROW_EXCLUSIVE: c_int = 3;

unsafe extern "C" {
    fn sift_r3_lock_ordinary_col_index(parse: *mut c_void) -> *mut c_void;
    fn sift_r3_lock_db_has_extension_try(out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_lock_build_option_try(
        stmt: *const c_void,
        name: *const c_char,
        out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_build_ops_info_try(
        has_journal_ready: *mut bool,
        tracks_addresses: *mut bool,
        ops_out: *mut *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_stmt_idxname(stmt: *const c_void) -> *const c_char;
    fn sift_r3_lock_child_relid_try(
        stmt: *mut c_void,
        mode: c_int,
        out_oid: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_is_plain_heap_am_try(
        oid: u32,
        out_is_heap: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_is_plain_heap_try(
        oid: u32,
        out_plain: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_held_by_me(oid: u32, mode: c_int) -> bool;
    fn sift_r3_lock_conditional_oid_try(
        oid: u32,
        mode: c_int,
        out_ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_unlock_oid_try(oid: u32, mode: c_int, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_lock_rel_name_try(
        oid: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_collect_auto_parents_try(
        child: u32,
        stmt: *mut c_void,
        out_keys: *mut *mut CParentKey,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_collect_named_parents_try(
        child: u32,
        text: *const c_char,
        out_keys: *mut *mut CParentKey,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_prelock_parent_try(
        table: u32,
        att: i16,
        ops: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_get_conflicts_try(
        relid: u32,
        mode: c_int,
        out_items: *mut *mut CVxidConflict,
        out_count: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_log_waiting_try(
        relid: u32,
        count: c_int,
        detail: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_wait_for_lockers_try(
        relid: u32,
        mode: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_lock_evtrig_parsetree(fcinfo: *mut c_void, out_ok: *mut bool) -> *mut c_void;
}

fn build_option<'a>(
    stmt: *const c_void,
    name: &core::ffi::CStr,
) -> Result<&'a str, sift_host::SiftError> {
    let mut ptr: *const c_char = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_lock_build_option_try(stmt, name.as_ptr(), &mut ptr, eb) }
    })?;
    // SAFETY: `ptr` is valid for the duration of the PG memory context.
    Ok(unsafe { cstr_str(ptr) })
}

fn prepare_connect_impl(stmt: *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut has_ext = false;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_lock_db_has_extension_try(&mut has_ext, eb) }
    })?;
    if !has_ext {
        return Ok(());
    }
    let text = build_option(stmt, c"connect")?;
    if text.is_empty() || text == "off" || text == "auto:" {
        return Ok(());
    }
    let (has_journal_ready, _tracks_addresses, ops) = query_build_ops_info()?;
    if !has_journal_ready {
        return Ok(());
    }
    let mut child: u32 = INVALID_OID;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY` with NoLock (0).
        unsafe { sift_r3_lock_child_relid_try(stmt, 0, &mut child, eb) }
    })?;
    if child == INVALID_OID {
        return Ok(());
    }
    let mut is_heap = false;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_lock_is_plain_heap_am_try(child, &mut is_heap, eb) }
    })?;
    // SAFETY: lock probe does not throw.
    if !is_heap || unsafe { sift_r3_lock_held_by_me(child, LOCKMODE_ROW_EXCLUSIVE) } {
        return Ok(());
    }
    let mut raw_keys: *mut CParentKey = ptr::null_mut();
    let mut nkeys: c_int = 0;
    let st = if text == "auto" {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_lock_collect_auto_parents_try(child, stmt, &mut raw_keys, &mut nkeys, &mut eb)
        }
    } else {
        let c_text = CString::new(text).unwrap_or_default();
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_lock_collect_named_parents_try(
                child,
                c_text.as_ptr(),
                &mut raw_keys,
                &mut nkeys,
                &mut eb,
            )
        }
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut pairs: Vec<(u32, i16)> = Vec::new();
    if !raw_keys.is_null() && nkeys > 0 {
        // SAFETY: `raw_keys` has `nkeys` elements allocated by host callback.
        let slice = unsafe { core::slice::from_raw_parts(raw_keys, nkeys as usize) };
        pairs.extend(slice.iter().map(|k| (k.table, k.att)));
        // SAFETY: frees host-allocated buffer.
        unsafe { sift_r3_lock_pfree(raw_keys.cast()) };
    }
    pairs.sort_by_key(|&(table, _)| table);
    for (table, att) in pairs {
        if table >= child {
            continue;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_prelock_parent_try(table, att, ops, eb) }
        })?;
    }
    Ok(())
}

fn query_build_ops_info() -> Result<(bool, bool, *const c_void), sift_host::SiftError> {
    let mut has_journal_ready = false;
    let mut tracks_addresses = false;
    let mut ops: *const c_void = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_lock_build_ops_info_try(
                &mut has_journal_ready,
                &mut tracks_addresses,
                &mut ops,
                eb,
            )
        }
    })?;
    Ok((has_journal_ready, tracks_addresses, ops))
}

fn lock_child(stmt: *mut c_void, child: u32, mode: c_int) -> Result<u32, sift_host::SiftError> {
    // SAFETY: lock probe does not throw.
    if child == INVALID_OID || !unsafe { sift_r3_lock_held_by_me(child, LOCKMODE_ROW_EXCLUSIVE) } {
        let mut oid = INVALID_OID;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_child_relid_try(stmt, mode, &mut oid, eb) }
        })?;
        return Ok(oid);
    }
    // SAFETY: lock probe does not throw.
    if !unsafe { sift_r3_lock_held_by_me(child, mode) } {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_conditional_oid_try(child, mode, &mut ok, eb) }
        })?;
        if !ok {
            let mut rname: *mut c_char = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_lock_rel_name_try(child, &mut rname, eb) }
            })?;
            // SAFETY: `rname` is null or valid C string from `get_rel_name`.
            let name_str = unsafe { cstr_str(rname) }.to_owned();
            return Err(raise_pg_err(
                R3_ERR_LOCK_NOT_AVAILABLE,
                &format!("could not lock table \"{name_str}\" to build the index"),
                None,
                Some("Run the statement again."),
            ));
        }
    }
    Ok(child)
}

fn lock_build_heap_impl(stmt: *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut child = INVALID_OID;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY` with NoLock (0).
        unsafe { sift_r3_lock_child_relid_try(stmt, 0, &mut child, eb) }
    })?;
    let connect = build_option(stmt, c"connect")?;
    let scope = build_option(stmt, c"scope")?;
    let track = build_option(stmt, c"track_changes")?;
    let list_lookup = build_option(stmt, c"list_lookup")?;
    // SAFETY: reads `stmt->idxname`.
    let idxname = unsafe { cstr_str(sift_r3_lock_stmt_idxname(stmt)) };
    let is_repack = parse_repack_index_oid(idxname).is_some();

    let (_has_journal_ready, tracks_addresses, _ops) = query_build_ops_info()?;

    let mut is_plain = false;
    if child != INVALID_OID {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_is_plain_heap_try(child, &mut is_plain, eb) }
        })?;
    }

    let opts = SiftColOptions {
        track_changes: track.to_owned(),
        connect: connect.to_owned(),
        scope: scope.to_owned(),
        list_lookup: (!list_lookup.is_empty()).then(|| list_lookup.to_owned()),
        ..SiftColOptions::default()
    };
    let build_major = if tracks_addresses {
        FormatMajor::F2
    } else {
        FormatMajor::F1
    };
    let want = plan_build_heap_lock(build_major, &opts, is_repack, is_plain);

    if want == BuildHeapLock::ShareLock {
        // SAFETY: lock probe does not throw.
        if unsafe { sift_r3_lock_held_by_me(child, LOCKMODE_SHARE) } {
            return Ok(());
        }
        child = lock_child(stmt, child, LOCKMODE_SHARE)?;
        if child == INVALID_OID {
            return Ok(());
        }
        let mut still_plain = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_is_plain_heap_try(child, &mut still_plain, eb) }
        })?;
        if still_plain {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_unlock_oid_try(child, LOCKMODE_SHARE, eb) }
        })?;
    }
    let _ = lock_child(stmt, child, LOCKMODE_SHARE_ROW_EXCLUSIVE)?;
    Ok(())
}

/// Entrypoint for `sift_col_prepare_connect`.
///
/// # Safety
/// `parse` must be a valid PG `Node *`; `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_prepare_connect(
    parse: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: inspects PG `NodeTag` and `IndexStmt` fields.
        let stmt = unsafe { sift_r3_lock_ordinary_col_index(parse) };
        if !stmt.is_null() {
            prepare_connect_impl(stmt)?;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_col_drain_writers`.
///
/// # Safety
/// `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_drain_writers(
    relid: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut items: *mut CVxidConflict = ptr::null_mut();
        let mut count: c_int = 0;
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_lock_get_conflicts_try(relid, mode, &mut items, &mut count, eb)
        })?;
        if count > 0 && !items.is_null() {
            // SAFETY: `items` holds `count` entries from host callback.
            let slice = unsafe { core::slice::from_raw_parts(items, count as usize) };
            let shown = slice.len().min(8);
            let mut detail = String::new();
            for (i, c) in slice[..shown].iter().enumerate() {
                if i > 0 {
                    detail.push_str(", ");
                }
                detail.push_str(&format!(
                    "PID {} (vxid {}/{})",
                    c.pid, c.proc_number, c.local_xid
                ));
            }
            if slice.len() > shown {
                detail.push_str(&format!(", and {} more", slice.len() - shown));
            }
            // SAFETY: frees host-allocated array.
            unsafe { sift_r3_lock_pfree(items.cast()) };
            let c_detail = CString::new(detail).unwrap_or_default();
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_lock_log_waiting_try(relid, count, c_detail.as_ptr(), eb)
            })?;
        } else if !items.is_null() {
            // SAFETY: frees host-allocated array.
            unsafe { sift_r3_lock_pfree(items.cast()) };
        }
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_lock_wait_for_lockers_try(relid, mode, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_build_lock`.
///
/// # Safety
/// `fcinfo` must be a valid PG `FunctionCallInfo`; `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_build_lock(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut is_evtrig = false;
        // SAFETY: checks `CALLED_AS_EVENT_TRIGGER(fcinfo)` and extracts parsetree.
        let parse = unsafe { sift_r3_lock_evtrig_parsetree(fcinfo, &mut is_evtrig) };
        if !is_evtrig {
            return Err(raise_pg_err(
                R3_ERR_EVENT_TRIGGER_PROTOCOL,
                "not fired by the event trigger manager",
                None,
                None,
            ));
        }
        // SAFETY: inspects PG `NodeTag` and `IndexStmt` fields.
        let stmt = unsafe { sift_r3_lock_ordinary_col_index(parse) };
        if !stmt.is_null() {
            prepare_connect_impl(stmt)?;
            lock_build_heap_impl(stmt)?;
        }
        Ok(())
    })
}

use crate::r3_col_ffi::pg_prim::sift_cpg_pfree as sift_r3_lock_pfree;
