use crate::am::leaf::with_identity_tuple;
use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err, tbl_pg_val, tbl_pg_void};
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt as _};
use sift_pg_base::pg::wal::{WalRecord, WalText};
use sift_pg_sys::pg::{HeapTupleData, MinimalTupleData};
use sift_table_am::wal::{
    SIFT_TBL_CHANGE_HDR_SIZE, SIFT_TBL_LOG_MAX_BYTES, TblChangeHeader, TblWalOp, check_log_size_limit,
};
static RMGR_REGISTERED: AtomicBool = AtomicBool::new(false);
sift_pg_base::pg_backend_local! {
    static DECODES_FOR: Cell<u64> = const { Cell::new(0) };
    static DECODES: Cell<bool> = const { Cell::new(false) };
}
pub fn sift_rs_tbl_wal_info_byte(op: c_int) -> u8 {
    match op {
        0 => TblWalOp::Insert.info_byte(),
        1 => TblWalOp::Update.info_byte(),
        _ => TblWalOp::Delete.info_byte(),
    }
}
pub fn sift_rs_tbl_wal_identify(info: u8) -> Option<&'static core::ffi::CStr> {
    Some(match TblWalOp::from_info(info)? {
        TblWalOp::Insert => c"INSERT",
        TblWalOp::Update => c"UPDATE",
        TblWalOp::Delete => c"DELETE",
    })
}
pub fn sift_rs_tbl_wal_action(info: u8) -> c_int {
    match TblWalOp::from_info(info) {
        Some(TblWalOp::Insert) => 0,
        Some(TblWalOp::Update) => 1,
        Some(TblWalOp::Delete) => 2,
        None => -1,
    }
}
/// The header of a change, when the record is one and has the bytes that its header says.
fn change_header(info: u8, data: &[u8]) -> Option<TblChangeHeader> {
    TblWalOp::from_info(info)?;
    let (header, rows) = data.split_at_checked(SIFT_TBL_CHANGE_HDR_SIZE)?;
    let header = TblChangeHeader::decode(header).ok()?;
    (u64::from(header.newlen) + u64::from(header.oldlen) == rows.len() as u64).then_some(header)
}
pub fn sift_rs_tbl_wal_validate(info: u8, data: &[u8]) -> bool {
    change_header(info, data).is_some()
}
pub fn sift_rs_tbl_wal_desc(info: u8, data: &[u8]) -> String {
    change_header(info, data).map_or_else(
        || format!("invalid: {} bytes", data.len()),
        |hdr| {
            let rel = &hdr.rlocator;
            format!("rel {}/{}/{} new {} old {} bytes", rel.spc_oid, rel.db_oid, rel.rel_number, hdr.newlen, hdr.oldlen)
        },
    )
}
fn check_size_impl(name: &str, newlen: u64, oldlen: u64) -> Result<(), SiftError> {
    if check_log_size_limit(newlen, oldlen).is_err() {
        let total = newlen.saturating_add(oldlen).saturating_add(64);
        return Err(SiftError::limit(format!(
                "logical replication WAL record for sift_table \"{name}\" is {total} bytes, exceeding the {SIFT_TBL_LOG_MAX_BYTES}-byte limit"
            ), format!(
                "Use a primary key REPLICA IDENTITY instead of FULL, keep values above {} MB out of published sift_table columns, or exclude the table from logical publications.",
                SIFT_TBL_LOG_MAX_BYTES / (1024 * 1024)
            )).with_detail(format!(
                "sift_table stores wide rows without TOAST; a logical replication change record must fit within {SIFT_TBL_LOG_MAX_BYTES} bytes (new={newlen}, old={oldlen})."
            )));
    }
    Ok(())
}
fn decoded_impl(rel: &HostRel) -> Result<bool, SiftError> {
    let chk = crate::f2::pg::publication(rel.as_ptr())?;
    let (logical_perm, published, top) = (chk.ok, chk.published, chk.xid);
    if published {
        return Ok(true);
    }
    if !RMGR_REGISTERED.load(Ordering::Relaxed) || !logical_perm {
        return Ok(false);
    }
    let need_refresh = top == 0 || DECODES_FOR.with(|c| c.get() != top);
    if need_refresh {
        let found = crate::f2::pg::slot_decodes()?;
        DECODES.with(|c| c.set(found));
        DECODES_FOR.with(|c| c.set(top));
    }
    Ok(DECODES.with(Cell::get))
}
fn log_key_impl(
    rel: &HostRel,
    op: c_int,
    newrow: Option<PgRef<'_, MinimalTupleData>>,
    key: Option<PgRef<'_, HeapTupleData>>,
) -> Result<(), SiftError> {
    let newlen = newrow.map_or(0, |t| u64::from(unsafe { (*t.as_ptr()).t_len }));
    let oldlen = key.map_or(0, |t| u64::from(unsafe { (*t.as_ptr()).t_len }));
    let name = crate::f2::leaf_fast::relation_name(rel);
    check_size_impl(name, newlen, oldlen)?;
    let info = sift_rs_tbl_wal_info_byte(op);
    crate::f2::pg::log_change(
        rel.as_ptr(),
        newrow.map_or(ptr::null_mut(), PgRef::as_ptr),
        key.map_or(ptr::null_mut(), PgRef::as_ptr),
        info,
    )
}
pub extern "C" fn sift_tbl_wal_set_active(active: bool) {
    RMGR_REGISTERED.store(active, Ordering::Relaxed);
}
pub extern "C" fn sift_tbl_rmgr_active() -> bool {
    RMGR_REGISTERED.load(Ordering::Relaxed)
}
pub fn sift_tbl_published(rel: &HostRel) -> bool {
    unsafe { tbl_pg_val(rel.as_ptr(), || Ok(crate::f2::pg::publication(rel.as_ptr())?.published)) }
}
pub fn sift_tbl_decoded(rel: &HostRel) -> bool {
    unsafe { tbl_pg_val(rel.as_ptr(), || decoded_impl(rel)) }
}
pub fn check_publication_res(rel: &HostRel) -> Result<bool, SiftError> {
    if !decoded_impl(rel)? {
        return Ok(false);
    }
    if !RMGR_REGISTERED.load(Ordering::Relaxed) {
        let name = crate::f2::leaf_fast::relation_name(rel);
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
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
pub unsafe extern "C" fn sift_tbl_check_publication(rel: *mut HostRel) -> bool {
    unsafe { tbl_pg_val(rel, || check_publication_res(&*rel)) }
}
pub extern "C" fn sift_tbl_log_key(
    rel: Option<&HostRel>,
    op: c_int,
    newrow: Option<PgRef<'_, MinimalTupleData>>,
    key: Option<PgRef<'_, HeapTupleData>>,
) {
    let Some(rel) = rel else { return };
    unsafe { tbl_pg_void(rel.as_ptr(), || log_key_impl(rel, op, newrow, key)) };
}
pub fn log_change(
    rel: &HostRel,
    op: c_int,
    newrow: Option<PgRef<'_, MinimalTupleData>>,
    old: Option<PgRef<'_, HeapTupleData>>,
) -> Result<(), SiftError> {
    let Some(old) = old else {
        return log_key_impl(rel, op, newrow, None);
    };
    with_identity_tuple(rel, old, |key| log_key_impl(rel, op, newrow, key))
}
pub extern "C" fn sift_tbl_wal_rm_identify(info: u8) -> *const c_char {
    sift_rs_tbl_wal_identify(info).map_or(ptr::null(), core::ffi::CStr::as_ptr)
}
pub extern "C" fn sift_tbl_wal_rm_desc(
    buf: Option<PgRef<'_, sift_abi::ffi::CStringInfoData>>,
    record: Option<PgRef<'_, sift_pg_sys::pg::XLogReaderState>>,
) {
    // SAFETY: PostgreSQL passes the text to add to and the reader at the record to describe.
    unsafe {
        let (mut text, record) = (WalText::new(buf.as_ptr().cast()), WalRecord::new(record.as_ptr().cast()));
        tbl_pg_void(ptr::null_mut(), || text.push(&sift_rs_tbl_wal_desc(record.op(), record.data())));
    }
}
pub extern "C" fn sift_tbl_wal_rm_decode(
    ctx: Option<PgRef<'_, sift_pg_sys::pg::LogicalDecodingContext>>,
    buf: Option<PgRef<'_, sift_pg_sys::pg::XLogRecordBuffer>>,
) {
    let buf = buf.as_ptr();
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let record = WalRecord::new(sift_table_pg_buffer_record(buf).cast());
            let info = record.op();
            if !sift_rs_tbl_wal_validate(info, record.data()) {
                crate::f2::pg::damaged_change(buf, record.data().len() as u32)?;
                return Ok(());
            }
            let action = sift_rs_tbl_wal_action(info);
            crate::f2::pg::enqueue_change(ctx.as_ptr(), buf, action)?;
            Ok(())
        })
    };
}
sift_pg_base::pg_extern! {
    fn sift_table_pg_buffer_record(buf: *mut sift_pg_sys::pg::XLogRecordBuffer) -> *mut sift_pg_sys::pg::XLogReaderState;
}
