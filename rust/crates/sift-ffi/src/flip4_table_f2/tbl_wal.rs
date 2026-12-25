//! Live C-ABI logical replication WAL RMGR `152` (and legacy `128`) implementation,
//! backed by `sift-table-am::wal`.

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::fmt::Write;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_am::wal::{
    SIFT_TBL_CHANGE_HDR_SIZE, SIFT_TBL_LOG_MAX_BYTES, TblChangeHeader, TblWalOp,
    check_log_size_limit,
};

use crate::am_table_ffi::host_helpers::cstr_bytes;
use crate::c_host::sift_host_stringinfo_append;
use crate::ffi_guard;
use crate::guard::opt_slice;
use crate::r3_tbl2_ffi::tbl_am_leaf::identity_tuple_rs;
use crate::r3_tbl2_ffi::tbl_leaf::{
    OP_WAL_ANY_SLOT_DECODES, OP_WAL_DAMAGE, OP_WAL_DECODE_ENQUEUE, OP_WAL_INSERT, OP_WAL_PUB_CHECK,
    Q_REL_NAME, Q_WAL_BUF_REC_INFO, Q_WAL_NEWLEN, Q_WAL_OLDLEN, Q_WAL_REC_INFO, SiftTblLeafArgs,
    heap_freetuple, tbl_call, tbl_q, tbl_q_cstr,
};
use crate::r3_tbl2_ffi::{
    R3_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err, tbl_pg_val, tbl_pg_void,
};

static RMGR_REGISTERED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static DECODES_FOR: Cell<u64> = const { Cell::new(0) };
    static DECODES: Cell<bool> = const { Cell::new(false) };
}

/// Returns the PG WAL `xl_info` byte for `SiftTblOp` (`0=INSERT, 1=UPDATE, 2=DELETE`).
pub fn sift_rs_tbl_wal_info_byte(op: c_int) -> u8 {
    match op {
        0 => TblWalOp::Insert.info_byte(),
        1 => TblWalOp::Update.info_byte(),
        _ => TblWalOp::Delete.info_byte(),
    }
}

/// Returns the `rm_identify` static C string (`"INSERT"`, `"UPDATE"`, `"DELETE"`, or NULL).
pub fn sift_rs_tbl_wal_identify(info: u8) -> *const c_char {
    match TblWalOp::from_info(info) {
        Some(TblWalOp::Insert) => c"INSERT".as_ptr(),
        Some(TblWalOp::Update) => c"UPDATE".as_ptr(),
        Some(TblWalOp::Delete) => c"DELETE".as_ptr(),
        None => ptr::null(),
    }
}

/// Maps `xl_info` to reorder buffer action code: `0=INSERT, 1=UPDATE, 2=DELETE, -1=invalid`.
pub fn sift_rs_tbl_wal_action(info: u8) -> c_int {
    match TblWalOp::from_info(info) {
        Some(TblWalOp::Insert) => 0,
        Some(TblWalOp::Update) => 1,
        Some(TblWalOp::Delete) => 2,
        None => -1,
    }
}

/// Validates a `SiftTblChange` WAL record's opcode and exact byte length.
///
/// # Safety
/// `data` must point to `len` readable bytes when `len > 0`.
pub unsafe fn sift_rs_tbl_wal_validate(info: u8, data: *const u8, len: u32) -> bool {
    if TblWalOp::from_info(info).is_none()
        || data.is_null()
        || (len as usize) < SIFT_TBL_CHANGE_HDR_SIZE
    {
        return false;
    }
    // SAFETY: caller guarantees `data` has at least `SIFT_TBL_CHANGE_HDR_SIZE` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(data, SIFT_TBL_CHANGE_HDR_SIZE) };
    let Ok(hdr) = TblChangeHeader::decode(bytes) else {
        return false;
    };
    (hdr.newlen as u64) + (hdr.oldlen as u64) == (len as usize - SIFT_TBL_CHANGE_HDR_SIZE) as u64
}

/// Formats `rm_desc` text into `dst[0..cap]`, returning NUL-terminated length written.
///
/// # Safety
/// `data` must be readable for `len` bytes when non-null; `dst` must have `cap` writable bytes.
pub unsafe fn sift_rs_tbl_wal_desc(
    info: u8,
    data: *const u8,
    len: u32,
    dst: *mut c_char,
    cap: usize,
) -> usize {
    if dst.is_null() || cap == 0 {
        return 0;
    }
    let mut text = String::with_capacity(80);
    // SAFETY: caller guarantees `data` has `len` readable bytes when non-null.
    let bytes = unsafe { opt_slice(data, len as usize) };
    let valid = TblWalOp::from_info(info).is_some()
        && bytes.len() >= SIFT_TBL_CHANGE_HDR_SIZE
        && TblChangeHeader::decode(&bytes[..SIFT_TBL_CHANGE_HDR_SIZE])
            .ok()
            .is_some_and(|hdr| {
                u64::from(hdr.newlen) + u64::from(hdr.oldlen)
                    == (bytes.len() - SIFT_TBL_CHANGE_HDR_SIZE) as u64
            });
    if valid {
        if let Ok(hdr) = TblChangeHeader::decode(&bytes[..SIFT_TBL_CHANGE_HDR_SIZE]) {
            let _ = write!(
                text,
                "rel {}/{}/{} new {} old {} bytes",
                hdr.rlocator.spc_oid,
                hdr.rlocator.db_oid,
                hdr.rlocator.rel_number,
                hdr.newlen,
                hdr.oldlen
            );
        }
    } else {
        let _ = write!(text, "invalid: {len} bytes");
    }
    let copy_len = text.len().min(cap - 1);
    // SAFETY: `dst` has `cap` writable bytes (`copy_len + 1 <= cap`).
    unsafe {
        ptr::copy_nonoverlapping(text.as_ptr(), dst.cast::<u8>(), copy_len);
        *dst.add(copy_len) = 0;
    }
    copy_len
}

fn check_size_impl(name: &str, newlen: u64, oldlen: u64) -> Result<(), SiftError> {
    if check_log_size_limit(newlen, oldlen).is_err() {
        let total = newlen.saturating_add(oldlen).saturating_add(64);
        return Err(SiftError::Limit {
            msg: format!(
                "logical replication WAL record for sift_table \"{name}\" is {total} bytes, exceeding the {SIFT_TBL_LOG_MAX_BYTES}-byte limit"
            ),
            detail: format!(
                "sift_table stores wide rows without TOAST; a logical replication change record must fit within {SIFT_TBL_LOG_MAX_BYTES} bytes (new={newlen}, old={oldlen})."
            ),
            hint: format!(
                "Use a primary key REPLICA IDENTITY instead of FULL, keep values above {} MB out of published sift_table columns, or exclude the table from logical publications.",
                SIFT_TBL_LOG_MAX_BYTES / (1024 * 1024)
            ),
        });
    }
    Ok(())
}

/// Enforces `SIFT_TBL_LOG_MAX_BYTES` on a logical replication change record (`log_guard`).
///
/// # Safety
/// `relname` must be a valid C string; `err` must be null or writable.
pub unsafe fn sift_rs_tbl_wal_check_size(
    relname: *const c_char,
    newlen: u64,
    oldlen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `relname` is a valid C string.
        let name = core::str::from_utf8(unsafe { cstr_bytes(relname) }).unwrap_or("");
        check_size_impl(name, newlen, oldlen)
    })
}

fn decoded_impl(rel: *mut c_void) -> Result<bool, SiftError> {
    let chk = tbl_call(OP_WAL_PUB_CHECK, &[rel], &[], &[])?;
    let logical_perm = chk.u[0] != 0;
    let published = chk.u[1] != 0;
    let top = chk.u[2];
    if published {
        return Ok(true);
    }
    if !RMGR_REGISTERED.load(Ordering::Relaxed) || !logical_perm {
        return Ok(false);
    }
    let need_refresh = top == 0 || DECODES_FOR.with(|c| c.get() != top);
    if need_refresh {
        let found = tbl_call(OP_WAL_ANY_SLOT_DECODES, &[], &[], &[])?.u[0] != 0;
        DECODES.with(|c| c.set(found));
        DECODES_FOR.with(|c| c.set(top));
    }
    Ok(DECODES.with(Cell::get))
}

fn log_key_impl(
    rel: *mut c_void,
    op: c_int,
    newrow: *mut c_void,
    key: *mut c_void,
) -> Result<(), SiftError> {
    let newlen = tbl_q(Q_WAL_NEWLEN, newrow, ptr::null(), 0);
    let oldlen = tbl_q(Q_WAL_OLDLEN, key, ptr::null(), 0);
    // SAFETY: reads relation name from `Relation`.
    let name = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
    check_size_impl(name, newlen, oldlen)?;
    let info = sift_rs_tbl_wal_info_byte(op);
    let _ = tbl_call(OP_WAL_INSERT, &[rel, newrow, key], &[u64::from(info)], &[])?;
    Ok(())
}

/// Records whether the `sift_table` custom RMGR was registered at preload time.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_wal_set_active(active: bool) {
    RMGR_REGISTERED.store(active, Ordering::Relaxed);
}

/// Direct C-ABI entrypoint `sift_tbl_rmgr_active`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_rmgr_active() -> bool {
    RMGR_REGISTERED.load(Ordering::Relaxed)
}

/// Direct C-ABI entrypoint `sift_tbl_published`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_published(rel: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let chk = tbl_call(OP_WAL_PUB_CHECK, &[rel], &[], &[])?;
            Ok(chk.u[1] != 0)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_decoded`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_decoded(rel: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || decoded_impl(rel)) }
}

pub(crate) unsafe fn check_publication_res(rel: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        if !decoded_impl(rel)? {
            return Ok(false);
        }
        if !RMGR_REGISTERED.load(Ordering::Relaxed) {
            let name = cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0));
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                &format!(
                    "sift_table table \"{name}\" is published and wal_level is \"logical\", but pg_sift is not in shared_preload_libraries"
                ),
                Some(
                    "Logical replication of a sift_table table needs the pg_sift resource manager, which is registered only when the library is preloaded.",
                ),
                Some(&format!(
                    "Add pg_sift to shared_preload_libraries (primary and every standby), for example ALTER SYSTEM SET shared_preload_libraries = 'pg_sift' with the libraries it lists now, and restart, or publish a heap staging table instead of \"{name}\"."
                )),
            ));
        }
        Ok(true)
    }
}

/// Direct C-ABI entrypoint `sift_tbl_check_publication`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_check_publication(rel: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || check_publication_res(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_log_key`.
///
/// # Safety
/// `rel`, optional `newrow`, and optional `key` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_log_key(
    rel: *mut c_void,
    op: c_int,
    newrow: *mut c_void,
    key: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_void(rel, || log_key_impl(rel, op, newrow, key)) };
}

/// Direct C-ABI entrypoint `sift_tbl_log_change`.
///
/// # Safety
/// `rel`, optional `newrow`, and optional `old` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_log_change(
    rel: *mut c_void,
    op: c_int,
    newrow: *mut c_void,
    old: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            let mut key = ptr::null_mut();
            let mut should_free = false;
            if !old.is_null() {
                let (k, sf) = identity_tuple_rs(rel, old, false)?;
                key = k;
                should_free = sf;
            }
            let res = log_key_impl(rel, op, newrow, key);
            if should_free && !key.is_null() {
                heap_freetuple(key);
            }
            res
        })
    };
}

/// Direct `RmgrData.rm_identify` callback.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_wal_rm_identify(info: u8) -> *const c_char {
    sift_rs_tbl_wal_identify(info)
}

/// Direct `RmgrData.rm_desc` callback.
///
/// # Safety
/// `buf` and `record` must be valid PostgreSQL `StringInfo` and `XLogReaderState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_wal_rm_desc(buf: *mut c_void, record: *mut c_void) {
    let mut a = SiftTblLeafArgs::default();
    let _ = tbl_q(Q_WAL_REC_INFO, record, (&raw mut a).cast(), 0);
    let info = a.u[0] as u8;
    let data: *const u8 = a.p[0].cast();
    let len = a.u[1] as u32;
    let mut tmp: [c_char; 128] = [0; 128];
    // SAFETY: formats WAL record description into stack buffer and appends to `buf`.
    unsafe {
        let n = sift_rs_tbl_wal_desc(info, data, len, tmp.as_mut_ptr(), tmp.len());
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let _ = sift_host_stringinfo_append(buf, tmp.as_ptr().cast(), n, &mut eb);
    }
}

/// Direct `RmgrData.rm_decode` callback.
///
/// # Safety
/// `ctx` and `buf` must be valid PG `LogicalDecodingContext *` and `XLogRecordBuffer *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_wal_rm_decode(ctx: *mut c_void, buf: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let mut a = SiftTblLeafArgs::default();
            let _ = tbl_q(Q_WAL_BUF_REC_INFO, buf, (&raw mut a).cast(), 0);
            let info = a.u[0] as u8;
            let data: *const u8 = a.p[0].cast();
            let len = a.u[1] as u32;
            if !sift_rs_tbl_wal_validate(info, data, len) {
                let _ = tbl_call(OP_WAL_DAMAGE, &[buf], &[u64::from(len)], &[])?;
                return Ok(());
            }
            let action = sift_rs_tbl_wal_action(info);
            let _ = tbl_call(
                OP_WAL_DECODE_ENQUEUE,
                &[ctx, buf],
                &[],
                &[i64::from(action)],
            )?;
            Ok(())
        })
    };
}
