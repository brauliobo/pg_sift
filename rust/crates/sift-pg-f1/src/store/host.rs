pub use STORE_ACCESS_SHARE_LOCK as PG_ACCESS_SHARE_LOCK;
pub use STORE_NOTICE_LEVEL as PG_ELEVEL_NOTICE;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::handles::{SiftPageEdit, SiftSegEntry, SiftSortRunSet};
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
use std::ffi::CString;
pub const STORE_NO_LOCK: i64 = crate::abi::consts::NO_LOCK as i64;
pub const STORE_ACCESS_SHARE_LOCK: i64 = crate::abi::consts::ACCESS_SHARE_LOCK as i64;
pub const PG_ROW_EXCLUSIVE_LOCK: i64 = crate::abi::consts::ROW_EXCLUSIVE_LOCK as i64;
pub const PG_SHARE_UPDATE_EXCLUSIVE_LOCK: i64 =
    crate::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK as i64;
pub const STORE_EXCLUSIVE_LOCK: i64 = crate::abi::consts::EXCLUSIVE_LOCK as i64;
pub const PG_ACCESS_EXCLUSIVE_LOCK: i64 = crate::abi::consts::ACCESS_EXCLUSIVE_LOCK as i64;
pub(crate) const PG_BUF_UNLOCK: u32 = 0;
pub const PG_BUF_SHARE: u32 = 1;
pub const PG_BUF_EXCL: u32 = 2;
pub const PG_BUF_COND: u32 = 3;
pub const PG_ELEVEL_DEBUG2: i64 = 13;
pub const PG_ELEVEL_LOG: i64 = 15;
pub const STORE_NOTICE_LEVEL: i64 = crate::abi::consts::PG_NOTICE as i64;
pub const PG_ELEVEL_WARNING: i64 = 19;
pub const PG_ELEVEL_ERROR: i64 = 21;
pub const PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED: u32 = make_sqlstate(*b"54000");
pub const PG_ERRCODE_FEATURE_NOT_SUPPORTED: u32 = make_sqlstate(*b"0A000");
pub const PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE: u32 = make_sqlstate(*b"55000");
#[cfg(feature = "testing")]
pub(crate) const PG_ERRCODE_OPERATOR_INTERVENTION: u32 = make_sqlstate(*b"57000");
pub const fn make_sqlstate(c: [u8; 5]) -> u32 {
    (((c[0].wrapping_sub(b'0')) & 0x3F) as u32)
        | ((((c[1].wrapping_sub(b'0')) & 0x3F) as u32) << 6)
        | ((((c[2].wrapping_sub(b'0')) & 0x3F) as u32) << 12)
        | ((((c[3].wrapping_sub(b'0')) & 0x3F) as u32) << 18)
        | ((((c[4].wrapping_sub(b'0')) & 0x3F) as u32) << 24)
}
pub const SIFT_METAPAGE_BLKNO: u32 = 0;
pub const SIFT_DIRECTORY_BLKNO: u32 = 1;
pub(crate) use crate::dml::load_ring::{SIFT_ACTIVE_LOCK_BLKNO, SIFT_LOAD_LOCK_BLKNO};
pub const SIFT_TOMB_LOCK_BLKNO: u32 = 4;
pub use crate::abi::consts::FIRST_DATA_BLKNO;
pub(crate) use crate::abi::consts_shared::GENERIC_XLOG_FULL_IMAGE;
pub(crate) use crate::consts::MAX_GENERIC_XLOG_PAGES;
pub const META_PAGE_TYPE: u32 = sift_f1_store::wire::SiftPageType::Meta as u32;
pub const SIFT_PT_DIRECTORY: u32 = 2;
pub use crate::abi::consts::SIFT_PT_SEGHEADER;
pub use crate::abi::consts_shared::SIFT_PT_DATA;
pub const SIFT_PT_LIVE: u32 = 5;
pub(crate) use crate::abi::consts::SIFT_PT_WBUFDATA;
pub(crate) use crate::bm25::consts::SIFT_PT_WBUFHEADER;
pub const SIFT_PT_FREELIST: u32 = 8;
pub const SIFT_WBUFPAGE_SEALED: u16 = 0x0001;
pub const SIFT_WBUFPAGE_PJDIR: u16 = 0x0040;
pub(crate) use crate::bm25::consts::{SIFT_WBUF_SUMMARY_MAGIC, SIFT_WBUF_SUMMARY_OFF};
sift_pg_base::pg_leaf!(
    StoreInterrupts,
    sift_store_pg_interrupts,
    call(err: *mut SiftErrBuf) -> SiftStatus,
);
sift_pg_base::pg_leaf!(StoreBlocks, sift_store_pg_blocks, call(err: *mut SiftErrBuf) -> SiftStatus, out n0: u32, in p0: *mut sift_abi::HostRel);
sift_pg_base::pg_leaf!(StoreBuffer, sift_store_pg_buffer, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in n0: u32, in i1: i64, out i0: i64, in n1: u32, out b0: bool, out p1: *mut core::ffi::c_char, out n2: u32);
sift_pg_base::pg_leaf!(StoreWal, sift_store_pg_wal, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out p1: *mut c_void, in p0: *mut sift_abi::HostRel, out p2: *mut c_void, out i0: i64, in i1: i64, out b0: bool, in u0: u64, in n1: u32, in b1: bool, in i2: i64, in n2: u32, in u1: u64);
sift_pg_base::pg_leaf!(StoreLock, sift_store_pg_lock, call(err: *mut SiftErrBuf) -> SiftStatus, out n0: u32, in p0: *mut c_void, out n1: u32, in b0: bool, out b1: bool, in i0: i64, in n2: u32, in n3: u32, out u0: u64, out p1: *mut c_void);
sift_pg_base::pg_leaf!(StoreTomb, sift_store_pg_tomb, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out p0: *mut c_void, out p1: *mut c_void, out u0: u64, in u1: u64, out n1: u32);
sift_pg_base::pg_leaf!(StoreTransaction, sift_store_pg_transaction, call(err: *mut SiftErrBuf) -> SiftStatus, in n1: u32, in n0: u32, out b0: bool, out b1: bool, in p0: *mut sift_abi::HostSnap);
sift_pg_base::pg_leaf!(StoreCallback, sift_store_pg_callback, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out b0: bool, in p0: *mut c_void, in p1: *mut c_void, in p2: *mut c_void, in n1: u32, out i0: i64, in p3: *mut c_void, in p4: *mut c_void, in u0: u64);
sift_pg_base::pg_leaf!(StoreReport, sift_store_pg_report, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, out p1: *mut core::ffi::c_char, in p2: *mut core::ffi::c_char, in p3: *mut core::ffi::c_char, in n0: u32, in u0: u64, in i0: i64, in n1: u32);
sift_pg_base::pg_leaf!(StoreGate, sift_store_pg_gate, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, in b0: bool, in n1: u32, in i0: i64, in u0: u64);
sift_pg_base::pg_leaf!(StoreBitmap, sift_store_pg_bitmap, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out b0: bool, in p0: *mut c_void, out p2: *mut c_void, in p1: *mut c_void, out i0: i64, out p3: *mut sift_abi::HostMemCtx, in u0: u64);
sift_pg_base::pg_leaf!(StoreCatalog, sift_store_pg_catalog, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out n1: u32, out b0: bool, out i0: i64, out i1: i64, out p2: *mut c_void, in p0: *mut c_void, out p1: *mut c_void, out p3: *mut c_void, out u0: u64, out u1: u64, in b1: bool, out n2: u32);
sift_pg_base::pg_leaf!(StoreColumn, sift_store_pg_column, call(err: *mut SiftErrBuf) -> SiftStatus, in n0: u32, out u0: u64, in p0: *mut c_void, in i0: i64, in i1: i64, in i2: i64, out p2: *mut c_void, out n2: u32, out b0: bool, in p1: *mut c_void, in b2: bool, out b1: bool, out n3: u32, in p3: *mut c_void, in n1: u32, in u1: u64, in u2: u64);
sift_pg_base::pg_leaf!(InspectRelation, sift_inspect_pg_relation, read() -> (), in p0: *mut sift_abi::HostRel, in p1: *mut core::ffi::c_char, in u0: u64, out n0: u32, out n1: u32, out n2: u32, out n3: u32, out b0: bool, out b1: bool, out b2: bool, out b3: bool, out i0: i64, out i1: i64);
sift_pg_base::pg_leaf!(InspectPage, sift_inspect_pg_page, read() -> (), in i0: i64, out p0: *mut core::ffi::c_char, out n0: u32, out n1: u32, out b0: bool, out b1: bool);
sift_pg_base::pg_leaf!(InspectLimits, sift_inspect_pg_limits, read() -> (), out u0: u64, out i0: i64, out i1: i64, out i2: i64, out i3: i64, out n0: u32, out n1: u32, out n2: u32, out b0: bool, out b1: bool, out b2: bool, out b3: bool);
sift_pg_base::pg_leaf!(InspectPageInit, sift_inspect_pg_page_init, read() -> (), in b0: bool, in p0: *mut core::ffi::c_char, in n0: u32, in u0: u64);
sift_pg_base::pg_leaf!(InspectCache, sift_inspect_pg_cache, read() -> (), in n0: u32);
sift_pg_base::pg_leaf!(InspectSnapshot, sift_inspect_pg_snapshot, read() -> (), in p0: *mut sift_abi::HostSnap, in b0: bool, out n0: u32, out i0: i64);
sift_pg_base::pg_leaf!(InspectRuntime, sift_inspect_pg_runtime, read() -> (), in n0: u32, out p0: *mut c_void, out p1: *mut c_void, out i0: i64, out b0: bool, out n1: u32, out u0: u64, out u1: u64, out i1: i64, out b1: bool, out b2: bool, out p2: *mut c_void, out n2: u32, out n3: u32);
pub use super::host_syms::*;
pub(crate) use crate::pg::externs::{
    ReadNextFullTransactionId, UnlockRelation, UnlockRelationOid, UnregisterSnapshot,
};
pub(crate) use sift_pg_base::pg::server::pg_verifymbstr;
#[cfg(feature = "testing")]
pub use sift_pg_base::pg::server::sift_page_edit_end;
pub use sift_pg_table::types::CSiftF1Xlog as CSiftXlog;
unsafe extern "C" {
    /* Direct non-throwing PostgreSQL server symbols */
    pub fn MarkBufferDirty(buffer: i32);
    /* Direct non-throwing sift C helpers in other shards */
    pub fn sift_page_edit_begin(e: *mut SiftPageEdit, buf: i32, headlen: usize);
    pub(crate) fn sift_page_edit_extra(e: *mut SiftPageEdit, off: usize, len: usize);
}
pub(crate) use crate::host::{sift_cache_limit_bytes, sift_mem_maint_kb};
pub(crate) use sift_pg_core::sys::runtime::spool::{sift_spool_close, sift_spool_len};
pub unsafe fn sift_srun_active(s: *const SiftSortRunSet) -> bool {
    let mut a = pg_leaf!(InspectRuntime; n0: 25, p0: s.cast_mut());
    unsafe { a.read() };
    a.b0
}
pub unsafe fn sift_stat_add(id: u32, delta: i64) {
    let mut a = pg_leaf!(InspectRuntime; n0: 26, n1: id, i0: delta);
    unsafe { a.read() };
}
pub unsafe fn sift_tbl_seg_unfrozen(e: *const SiftSegEntry) -> bool {
    let mut a = pg_leaf!(InspectRuntime; n0: 27, p0: e.cast_mut());
    unsafe { a.read() };
    a.b0
}
pub(crate) fn relid_is_sift_table_op(relid: u32) -> Result<bool, SiftError> {
    Ok(unsafe { pg_leaf!(StoreColumn; n0: 19, n1: relid).try_run()? }.b0)
}
pub fn check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = StoreInterrupts::default();
    unsafe { a.call(err) }
}
pub fn rel_nblocks(rel: *mut HostRel, n_out: &mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    match unsafe { pg_leaf!(StoreBlocks; p0: rel).call_checked(err) } {
        Ok(a) => {
            *n_out = a.n0;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) fn try_rel_nblocks(rel: *mut HostRel) -> Result<u32, SiftError> {
    Ok(unsafe { pg_leaf!(StoreBlocks; p0: rel).try_run()? }.n0)
}
pub(crate) fn try_check_interrupts() -> Result<(), SiftError> {
    unsafe { StoreInterrupts::default().try_call() }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct StoreRelationInfo {
    pub oid: u32,
    pub rel_file: u32,
    pub spc_oid: u32,
    pub db_oid: u32,
    pub is_index: bool,
    pub file_is_new: bool,
    pub is_partitioned_index: bool,
    pub is_bm25_am: bool,
    pub indrelid: u32,
    pub is_temp: bool,
    pub indisready_false: bool,
}
pub fn rel_info(rel: *mut HostRel) -> StoreRelationInfo {
    let mut a = pg_leaf!(InspectRelation; p0: rel);
    unsafe { a.read() };
    StoreRelationInfo {
        oid: a.n0,
        rel_file: a.n1,
        spc_oid: a.n2,
        db_oid: a.n3,
        is_index: a.b0,
        file_is_new: a.b1,
        is_partitioned_index: a.b2,
        is_bm25_am: a.b3,
        indrelid: a.i0 as u32,
        is_temp: (a.i1 & 1) != 0,
        indisready_false: (a.i1 & 2) != 0,
    }
}
pub fn rel_name_string(rel: *mut HostRel) -> String {
    let mut buf = [0u8; 128];
    let mut a = pg_leaf!(InspectRelation; p0: rel, p1: buf.as_mut_ptr(), u0: buf.len() as u64);
    unsafe { a.read() };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}
pub fn rel_name_into(rel: *mut HostRel, buf: *mut u8, cap: usize) {
    let mut a = pg_leaf!(InspectRelation; p0: rel, p1: buf, u0: cap as u64);
    unsafe { a.read() };
}
pub fn rel_locator(rel: *mut HostRel) -> CRelFileLocator {
    let r = rel_info(rel);
    CRelFileLocator {
        spc_oid: r.spc_oid,
        db_oid: r.db_oid,
        rel_number: r.rel_file,
    }
}
#[derive(Copy, Clone, Debug)]
pub struct BufPageInfo {
    pub page: *mut u8,
    pub blk: u32,
    pub used: u32,
    pub layout_ok: bool,
    pub is_new: bool,
}
pub fn buf_page_info(buf: i32) -> BufPageInfo {
    let mut a = pg_leaf!(InspectPage; i0: i64::from(buf));
    unsafe { a.read() };
    BufPageInfo {
        page: a.p0.cast(),
        blk: a.n0,
        used: a.n1,
        layout_ok: a.b0,
        is_new: a.b1,
    }
}
#[derive(Debug)]
pub struct ReadBufOpArgs<'a0, 'a1, 'a2> {
    pub rel: *mut HostRel,
    pub blk: u32,
    pub read_kind: i64,
    pub old_buf: i32,
    pub lock_mode: u32,
    pub buf_out: &'a0 mut i32,
    pub page_out: &'a1 mut *mut u8,
    pub cond_ok: &'a2 mut bool,
    pub err: *mut SiftErrBuf,
}
pub fn read_buf_op(
    ReadBufOpArgs {
        rel,
        blk,
        read_kind,
        old_buf,
        lock_mode,
        buf_out,
        page_out,
        cond_ok,
        err,
    }: ReadBufOpArgs<'_, '_, '_>,
) -> SiftStatus {
    match unsafe {
        pg_leaf!(StoreBuffer; p0: rel, n0: blk, i0: read_kind, i1: i64::from(old_buf), n1: lock_mode)
            .call_checked(err)
    } {
        Ok(a) => {
            *buf_out = a.i0 as i32;
            *page_out = a.p1.cast();
            *cond_ok = a.b0;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) fn try_read_buf_full(
    rel: *mut HostRel,
    blk: u32,
    read_kind: i64,
    old_buf: i32,
    lock_mode: u32,
) -> Result<(i32, *mut u8, bool), SiftError> {
    let a = unsafe {
        pg_leaf!(StoreBuffer; p0: rel, n0: blk, i0: read_kind, i1: i64::from(old_buf), n1: lock_mode)
            .try_run()?
    };
    Ok((a.i0 as i32, a.p1.cast(), a.b0))
}
pub(crate) fn try_read_buf(
    rel: *mut HostRel,
    blk: u32,
    read_kind: i64,
    lock_mode: u32,
) -> Result<(i32, *mut u8), SiftError> {
    let (b, p, _) = try_read_buf_full(rel, blk, read_kind, INVALID_BUFFER, lock_mode)?;
    Ok((b, p))
}
pub(crate) fn try_lock_buf(buf: i32, lock_mode: u32) -> Result<bool, SiftError> {
    let (_, _, cond_ok) =
        try_read_buf_full(ptr::null_mut(), INVALID_BLOCK_NUMBER, 0, buf, lock_mode)?;
    Ok(cond_ok)
}
pub fn lock_buf_op(
    buf: i32,
    lock_mode: u32,
    cond_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (mut b, mut pg) = (buf, ptr::null_mut());
    read_buf_op(ReadBufOpArgs {
        rel: ptr::null_mut(),
        blk: INVALID_BLOCK_NUMBER,
        read_kind: 0,
        old_buf: buf,
        lock_mode,
        buf_out: &mut b,
        page_out: &mut pg,
        cond_ok,
        err,
    })
}
pub fn page_init_img(page: *mut u8, ptype: u16, generation: u64) {
    let mut a = InspectPageInit {
        p0: page.cast(),
        n0: u32::from(ptype),
        u0: generation,
        b0: true,
    };
    unsafe { a.read() };
}
pub fn page_set_used(page: *mut u8, used: u32) {
    let mut a = pg_leaf!(InspectPageInit; p0: page, n0: used, b0: false);
    unsafe { a.read() };
}
pub fn xlog_start(rel: *mut HostRel, xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = pg_leaf!(StoreWal; p0: rel, p1: ptr::from_mut(xs), n0: 0);
    unsafe { a.call(err) }
}
pub fn xlog_register(
    xs: &mut CSiftXlog,
    buf: i32,
    flags: i64,
    page_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(StoreWal; p1: ptr::from_mut(xs), i0: i64::from(buf), i1: flags, n0: 1);
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        *page_out = a.p2.cast();
    }
    st
}
pub fn xlog_finish(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = pg_leaf!(StoreWal; p1: ptr::from_mut(xs), n0: 2);
    unsafe { a.call(err) }
}
pub fn xlog_abort(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = pg_leaf!(StoreWal; p1: ptr::from_mut(xs), n0: 3);
    unsafe { a.call(err) }
}
pub fn log_pages(
    rel: *mut HostRel,
    bufs: *const i32,
    pages: *const *mut u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(StoreWal; p0: rel, p1: bufs.cast_mut(), p2: pages.cast_mut(), i0: i64::from(n), n0: 4);
    unsafe { a.call(err) }
}
pub fn lock_page(rel: *mut HostRel, blk: u32, excl: bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = pg_leaf!(StoreLock; p0: rel, n0: 0, n1: blk, b0: excl);
    unsafe { a.call(err) }
}
pub fn cond_lock_page(
    rel: *mut HostRel,
    blk: u32,
    excl: bool,
    got: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(StoreLock; p0: rel, n0: 1, n1: blk, b0: excl);
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        *got = a.b1;
    }
    st
}
pub fn unlock_page(rel: *mut HostRel, blk: u32, excl: bool) {
    unsafe { UnlockPage(rel, blk, if excl { 7 } else { 5 }) };
}
pub fn current_mcxt() -> *mut sift_abi::HostMemCtx {
    let mut a = pg_leaf!(InspectRuntime; n0: 3);
    unsafe { a.read() };
    a.p0.cast()
}
pub fn switch_mcxt(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx {
    let mut a = pg_leaf!(InspectRuntime; n0: 4, p1: cx);
    unsafe { a.read() };
    a.p0.cast()
}
pub fn visit_phase(which: u32) {
    let mut a = pg_leaf!(InspectRuntime; n0: 8, n1: which);
    unsafe { a.read() };
}
#[inline]
pub fn read_next_xid() -> u32 {
    (unsafe { ReadNextFullTransactionId() } & 0xFFFF_FFFF) as u32
}
pub(crate) fn cstr_tmp(s: &str) -> CString {
    CString::new(
        s.as_bytes()
            .iter()
            .copied()
            .filter(|&b| b != 0)
            .collect::<Vec<u8>>(),
    )
    .unwrap_or_default()
}
pub fn raise_damage_data(
    rel: *mut HostRel,
    msg: &str,
    detail: Option<&str>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    raise_damage_op(0, rel, msg, detail, None, err)
}
fn raise_damage_op(
    n0: u32,
    rel: *mut HostRel,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let cd = detail.map(cstr_tmp);
    let ch = hint.map(cstr_tmp);
    let mut a = pg_leaf!(StoreReport; p0: rel, p1: cm.as_ptr().cast_mut());
    let text_ptr = |text: &CString| text.as_ptr().cast_mut().cast();
    a.p2 = cd.as_ref().map_or(ptr::null_mut(), text_ptr);
    a.p3 = ch.as_ref().map_or(ptr::null_mut(), text_ptr);
    a.n0 = n0;
    unsafe { a.call(err) }
}
pub fn raise_damage_index(
    rel: *mut HostRel,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    raise_damage_op(1, rel, msg, detail, hint, err)
}
pub fn raise_seg_corrupt(
    rel: *mut HostRel,
    generation: u64,
    msg: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let mut a = pg_leaf!(StoreReport; p0: rel, p1: cm.as_ptr().cast_mut(), u0: generation, n0: 2);
    unsafe { a.call(err) }
}
pub fn raise_store_corrupt(rel: *mut HostRel, msg: &str, err: *mut SiftErrBuf) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let mut a = pg_leaf!(StoreReport; p0: rel, p1: cm.as_ptr().cast_mut(), n0: 3);
    unsafe { a.call(err) }
}
fn optional_cstr(value: Option<&CStr>) -> *mut c_void {
    value.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast())
}
pub fn raise_ereport(
    elevel: i64,
    sqlstate: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let cd = detail.map(cstr_tmp);
    let ch = hint.map(cstr_tmp);
    let mut a = pg_leaf!(StoreReport; p1: cm.as_ptr().cast_mut(), p2: optional_cstr(cd.as_deref()), p3: optional_cstr(ch.as_deref()), i0: elevel, n0: 4, n1: sqlstate);
    unsafe { a.call(err) }
}
pub fn quote_ident_str(
    rel: *mut HostRel,
    qualified: bool,
    err: &mut SiftErrBuf,
) -> Result<String, SiftStatus> {
    unsafe {
        let mut a = pg_leaf!(StoreReport; p0: rel);
        a.n0 = if qualified { 6 } else { 5 };
        let st = a.call(err);
        st.into_result()?;
        if a.p1.is_null() {
            return Ok(String::new());
        }
        Ok(CStr::from_ptr(a.p1.cast()).to_string_lossy().into_owned())
    }
}
pub fn check_page_rs(
    rel: *mut HostRel,
    buf: i32,
    ptype: impl Into<u32>,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::store::store::sift_rs_f1_store_check_page(
                rel,
                buf,
                ptype.into() as u16,
                generation,
            )
        })
    }
}
/* ---- Direct C-ABI compatibility helpers for `f1_ct_ffi` submodules ---- */
#[inline]
pub(crate) fn sift_f1c_recovery_in_progress() -> bool {
    unsafe { RecoveryInProgress() }
}
#[inline]
pub(crate) fn sift_f1c_unlock_release_buf(buf: i32) {
    unsafe { UnlockReleaseBuffer(buf) };
}
#[inline]
pub(crate) fn with_buffer_unlocked<T>(buf: i32, inspect: impl FnOnce() -> T) -> T {
    unsafe {
        LockBuffer(buf, PG_BUF_UNLOCK as i32);
        let result = inspect();
        LockBuffer(buf, PG_BUF_SHARE as i32);
        result
    }
}
pub(crate) unsafe fn sift_f1c_buf_copy_page(buf: i32, dst: *mut u8) {
    let info = buf_page_info(buf);
    if !info.page.is_null() && !dst.is_null() {
        unsafe { sift_pg_base::guard::copy_opt(info.page, dst, crate::consts::SIFT_BLCKSZ) };
    }
}
pub(crate) unsafe fn sift_f1c_buf_page_info(
    buf: i32,
    blk_out: *mut u32,
    page_out: *mut u8,
    layout_ok_out: *mut bool,
) {
    let info = buf_page_info(buf);
    unsafe {
        if let Some(p) = blk_out.as_mut() {
            *p = info.blk;
        }
        if !info.page.is_null() && !page_out.is_null() {
            sift_pg_base::guard::copy_opt(info.page, page_out, crate::consts::SIFT_BLCKSZ);
        }
        if let Some(p) = layout_ok_out.as_mut() {
            *p = info.layout_ok;
        }
    }
}
pub(crate) fn sift_f1c_dirchain_cache_register() {
    let mut a = InspectCache { n0: 0 };
    unsafe { a.read() };
}
pub(crate) fn sift_f1c_dir_memo_cache_register() {
    let mut a = InspectCache { n0: 1 };
    unsafe { a.read() };
}
pub(crate) fn sift_f1c_limit_max_segments(def: i64) -> i64 {
    let mut a = pg_leaf!(InspectLimits; i0: def);
    unsafe { a.read() };
    a.i0
}
pub(crate) fn open_idx_op(
    relid: u32,
    must_exist: bool,
    lock: i64,
) -> Result<*mut c_void, SiftError> {
    Ok(
        unsafe { pg_leaf!(StoreCatalog; n0: 12, n2: relid, b0: must_exist, i0: lock).try_run()? }
            .p1,
    )
}
pub(crate) fn close_idx_op(idx: *mut HostRel, lock: i64) {
    let _ = unsafe { pg_leaf!(StoreCatalog; n0: 13, p0: idx, i0: lock).try_call() };
}
pub(crate) fn col_rel_key_info(index: *mut HostRel) -> (*mut c_void, c_int) {
    unsafe {
        let mut r = ptr::null_mut();
        sift_pg_base::pg::frame::pg_rs_call(index, |eb| {
            let mut a = pg_leaf!(StoreCatalog; n0: 19, p0: index);
            let st = a.call(eb);
            if st.is_ok() {
                r = a.p1;
            }
            st
        });
        let mut ca = pg_leaf!(InspectRuntime; n0: 18, p0: r);
        ca.read();
        (ca.p1, ca.i0 as i32)
    }
}
pub(crate) fn cseg_open_op(
    rel: *mut HostRel,
    entry: *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    Ok(
        unsafe {
            pg_leaf!(StoreCatalog; n0: 4, p0: rel, p1: entry.cast_mut(), p3: mcxt).try_run()?
        }
        .p2,
    )
}
pub(crate) fn tbl_refresh_dir_op(
    rel: *mut HostRel,
    st_rel: *mut c_void,
    full: bool,
) -> Result<*const c_void, SiftError> {
    unsafe {
        pg_leaf!(StoreCatalog; n0: if full { 8 } else { 7 }, p0: rel, p1: st_rel).try_call()?;
        let mut da = pg_leaf!(InspectRuntime; n0: 19, p0: st_rel);
        da.read();
        Ok(da.p1)
    }
}
pub fn read_buf_mode(
    rel: *mut HostRel,
    blk: u32,
    strategy: i64,
    lock: u32,
    err: *mut SiftErrBuf,
) -> Result<(i32, *mut u8), SiftStatus> {
    let mut b = INVALID_BUFFER;
    let (mut p, mut cond) = (ptr::null_mut(), false);
    let st = read_buf_op(ReadBufOpArgs {
        rel,
        blk,
        read_kind: strategy,
        old_buf: INVALID_BUFFER,
        lock_mode: lock,
        buf_out: &mut b,
        page_out: &mut p,
        cond_ok: &mut cond,
        err,
    });
    if st.is_ok() { Ok((b, p)) } else { Err(st) }
}
pub fn wt_open_op(
    rel: *mut HostRel,
    mode: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut wa = pg_leaf!(StoreLock; n0: 11, n1: mode, p0: rel);
    let st = unsafe { wa.call(err) };
    if st.is_ok() { Ok(wa.p1) } else { Err(st) }
}
pub fn wt_finish_op(wt: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    let mut fa = pg_leaf!(StoreLock; n0: 9, p0: wt);
    unsafe { fa.call(err) }
}
pub(crate) fn try_xlog_start(rel: *mut HostRel) -> Result<CSiftXlog, SiftError> {
    let mut xs = CSiftXlog::default();
    unsafe { pg_leaf!(StoreWal; p0: rel, p1: ptr::from_mut(&mut xs), n0: 0).try_call()? };
    Ok(xs)
}
pub(crate) fn try_xlog_register(
    xs: &mut CSiftXlog,
    buf: i32,
    flags: i64,
) -> Result<*mut u8, SiftError> {
    let a = unsafe {
        pg_leaf!(StoreWal; p1: ptr::from_mut(xs), i0: i64::from(buf), i1: flags, n0: 1).try_run()?
    };
    Ok(a.p2.cast())
}
pub(crate) fn try_xlog_finish(xs: &mut CSiftXlog) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreWal; p1: ptr::from_mut(xs), n0: 2).try_call() }
}
pub(crate) fn try_xlog_abort(xs: &mut CSiftXlog) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreWal; p1: ptr::from_mut(xs), n0: 3).try_call() }
}
pub(crate) fn try_log_pages(
    rel: *mut HostRel,
    bufs: &[i32],
    pages: &[*mut u8],
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(StoreWal; p0: rel, p1: bufs.as_ptr().cast_mut(), p2: pages.as_ptr().cast_mut(), i0: i64::from(bufs.len() as i32), n0: 4)
            .try_call()
    }
}
pub(crate) fn try_lock_page(rel: *mut HostRel, blk: u32, excl: bool) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreLock; p0: rel, n0: 0, n1: blk, b0: excl).try_call() }
}
pub(crate) fn try_cond_lock_page(
    rel: *mut HostRel,
    blk: u32,
    excl: bool,
) -> Result<bool, SiftError> {
    Ok(unsafe { pg_leaf!(StoreLock; p0: rel, n0: 1, n1: blk, b0: excl).try_run()? }.b1)
}
pub(crate) fn try_check_page(
    rel: *mut HostRel,
    buf: i32,
    ptype: impl Into<u32>,
    generation: u64,
) -> Result<(), SiftError> {
    unsafe {
        crate::store::store::sift_rs_f1_store_check_page(rel, buf, ptype.into() as u16, generation)
    }
}
fn try_raise_damage_op(
    n0: u32,
    rel: *mut HostRel,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let cm = cstr_tmp(msg);
    let cd = detail.map(cstr_tmp);
    let ch = hint.map(cstr_tmp);
    unsafe {
        pg_leaf!(StoreReport; p0: rel, p1: cm.as_ptr().cast_mut(), p2: optional_cstr(cd.as_deref()), p3: optional_cstr(ch.as_deref()), n0)
            .try_call()
    }
}
pub(crate) fn try_raise_damage_data(
    rel: *mut HostRel,
    msg: &str,
    detail: Option<&str>,
) -> Result<(), SiftError> {
    try_raise_damage_op(0, rel, msg, detail, None)
}
pub(crate) fn try_raise_damage_index(
    rel: *mut HostRel,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    try_raise_damage_op(1, rel, msg, detail, hint)
}
pub(crate) fn try_raise_seg_corrupt(
    rel: *mut HostRel,
    generation: u64,
    msg: &str,
) -> Result<(), SiftError> {
    let cm = cstr_tmp(msg);
    unsafe {
        pg_leaf!(StoreReport; p0: rel, p1: cm.as_ptr().cast_mut(), u0: generation, n0: 2).try_call()
    }
}
pub(crate) fn try_raise_store_corrupt(rel: *mut HostRel, msg: &str) -> Result<(), SiftError> {
    let cm = cstr_tmp(msg);
    unsafe { pg_leaf!(StoreReport; p0: rel, p1: cm.as_ptr().cast_mut(), n0: 3).try_call() }
}
pub(crate) fn try_raise_ereport(
    elevel: i64,
    sqlstate: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let cm = cstr_tmp(msg);
    let cd = detail.map(cstr_tmp);
    let ch = hint.map(cstr_tmp);
    unsafe {
        pg_leaf!(StoreReport; p1: cm.as_ptr().cast_mut(), p2: optional_cstr(cd.as_deref()), p3: optional_cstr(ch.as_deref()), i0: elevel, n0: 4, n1: sqlstate)
            .try_call()
    }
}
pub(crate) fn try_quote_ident(rel: *mut HostRel, qualified: bool) -> Result<String, SiftError> {
    let a = unsafe { pg_leaf!(StoreReport; p0: rel, n0: if qualified { 6 } else { 5 }).try_run()? };
    if a.p1.is_null() {
        return Ok(String::new());
    }
    Ok(unsafe { CStr::from_ptr(a.p1.cast()) }
        .to_string_lossy()
        .into_owned())
}
pub(crate) fn try_read_checked_meta_or_dir(
    index: *mut HostRel,
    blk: u32,
    ptype: u32,
    mode: i32,
) -> Result<(i32, *mut u8), SiftError> {
    let (b, p) = try_read_buf(index, blk, 1, mode as u32)?;
    if let Err(e) = try_check_page(index, b, ptype, 0) {
        unsafe { UnlockReleaseBuffer(b) };
        return Err(e);
    }
    Ok((b, p))
}
pub(crate) fn try_read_checked_buf(
    rel: *mut HostRel,
    blk: u32,
    mode: u32,
    ptype: u32,
    generation: u64,
) -> Result<(i32, *mut u8), SiftError> {
    let (b, p) = try_read_buf(rel, blk, 0, mode)?;
    if let Err(e) = try_check_page(rel, b, ptype, generation) {
        unsafe { UnlockReleaseBuffer(b) };
        return Err(e);
    }
    Ok((b, p))
}
pub(crate) fn try_xlog_edit_one(
    rel: *mut HostRel,
    buf: i32,
    flags: i64,
    f: impl FnOnce(*mut u8),
) -> Result<(), SiftError> {
    let mut xs = try_xlog_start(rel)?;
    let wp = try_xlog_register(&mut xs, buf, flags)?;
    f(wp);
    try_xlog_finish(&mut xs)
}
pub(crate) fn try_xlog_edit_two(
    rel: *mut HostRel,
    b0: i32,
    b1: i32,
    f: impl FnOnce(*mut u8, *mut u8),
) -> Result<(), SiftError> {
    let mut xs = try_xlog_start(rel)?;
    let p0 = try_xlog_register(&mut xs, b0, 0)?;
    let p1 = if b1 != INVALID_BUFFER {
        try_xlog_register(&mut xs, b1, 0)?
    } else {
        ptr::null_mut()
    };
    f(p0, p1);
    try_xlog_finish(&mut xs)
}
pub(crate) fn try_check_page_loop_bound(
    rel: *mut HostRel,
    vis: u32,
    buf: i32,
    msg: &str,
) -> Result<(), SiftError> {
    if vis > 4096 {
        let nblks = try_rel_nblocks(rel).inspect_err(|_| unsafe { UnlockReleaseBuffer(buf) })?;
        if vis > nblks {
            unsafe { UnlockReleaseBuffer(buf) };
            return try_raise_store_corrupt(rel, msg);
        }
    }
    Ok(())
}
pub(crate) fn try_edit_page_bytes(
    rel: *mut HostRel,
    buf: i32,
    off: usize,
    src: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(StoreWal; p0: rel, p1: src.cast_mut(), i0: i64::from(buf), u0: off as u64, u1: len as u64, n0: 9)
            .try_call()
    }
}
